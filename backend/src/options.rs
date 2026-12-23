//! The settings of an experiment's server, the same ones the panel asks for when it creates one.

use crate::{LABEL, review::PortMapping};
use rule_validator::Validator;
use serde::Deserialize;
use shared::{
    models::{
        ByUuid,
        backup_configuration::BackupConfiguration,
        nest_egg::NestEgg,
        nest_egg_variable::NestEggVariable,
        node::Node,
        node_allocation::NodeAllocation,
        server::{AdminApiServerLimits, ApiServerFeatureLimits, CreateServerOptions, Server},
        server_allocation::ServerAllocation,
        server_variable::ServerVariable,
        user::User,
    },
    response::DisplayError,
};
use std::collections::{BTreeMap, HashMap, HashSet};

const MAX_VARIABLE_BYTES: usize = 4096;

#[derive(Clone, Debug, Deserialize)]
pub struct Variable {
    env_variable: String,
    value: String,
}

#[derive(Clone, Deserialize)]
pub struct ServerOptions {
    pub owner_uuid: uuid::Uuid,
    pub egg_uuid: uuid::Uuid,
    backup_configuration_uuid: Option<uuid::Uuid>,
    /// The first one is the primary. Without a list, the experiment gets as many unused ones as
    /// the original has.
    allocation_uuids: Option<Vec<uuid::Uuid>>,
    external_id: Option<String>,
    description: Option<String>,
    pub limits: AdminApiServerLimits,
    pinned_cpus: Vec<i16>,
    startup: String,
    image: String,
    #[serde(default)]
    labels: BTreeMap<String, String>,
    timezone: Option<String>,
    hugepages_passthrough_enabled: bool,
    kvm_passthrough_enabled: bool,
    feature_limits: ApiServerFeatureLimits,
    pub skip_installer: bool,
    pub start_on_completion: bool,
    variables: Vec<Variable>,
}

fn error(message: impl Into<String>) -> anyhow::Error {
    DisplayError::new(message.into()).into()
}

fn filled(text: &Option<String>) -> Option<&str> {
    text.as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

impl ServerOptions {
    fn build(
        &self,
        node_uuid: uuid::Uuid,
        name: &str,
        experiment_uuid: uuid::Uuid,
        allocation_uuids: &[uuid::Uuid],
        variables: &[NestEggVariable],
    ) -> Result<CreateServerOptions, anyhow::Error> {
        let mut labels = self.labels.clone();
        labels.insert(LABEL.into(), experiment_uuid.to_string());

        Ok(CreateServerOptions {
            node_uuid,
            owner_uuid: self.owner_uuid,
            egg_uuid: self.egg_uuid,
            backup_configuration_uuid: self.backup_configuration_uuid,
            allocation_uuid: allocation_uuids.first().copied(),
            allocation_uuids: allocation_uuids.iter().skip(1).copied().collect(),
            // The server is locked until its review, and the installer may only run after the
            // files are copied. Both happen later.
            start_on_completion: false,
            skip_installer: true,
            external_id: filled(&self.external_id).map(Into::into),
            name: name.into(),
            description: filled(&self.description).map(Into::into),
            limits: self.limits,
            pinned_cpus: self.pinned_cpus.clone(),
            startup: self.startup.as_str().into(),
            image: self.image.as_str().into(),
            labels: labels
                .into_iter()
                .map(|(key, value)| (key.into(), value.into()))
                .collect(),
            timezone: filled(&self.timezone)
                .map(str::parse)
                .transpose()
                .map_err(|_| error("Unknown timezone."))?,
            trash: None,
            hugepages_passthrough_enabled: self.hugepages_passthrough_enabled,
            kvm_passthrough_enabled: self.kvm_passthrough_enabled,
            feature_limits: self.feature_limits.clone(),
            variables: self
                .variables
                .iter()
                .filter_map(|variable| {
                    let known = variables
                        .iter()
                        .find(|known| known.env_variable == variable.env_variable)?;
                    Some((known.uuid, variable.value.as_str().into()))
                })
                .collect(),
        })
    }

    /// Finds everything that would make the creation fail before anything is created.
    pub async fn check(
        &self,
        state: &shared::State,
        source: &Server,
        node: &Node,
        name: &str,
    ) -> Result<(), anyhow::Error> {
        let database = &state.database;
        User::by_uuid_optional(database, self.owner_uuid)
            .await?
            .ok_or_else(|| error("The owner no longer exists."))?;
        NestEgg::by_uuid_optional(database, self.egg_uuid)
            .await?
            .ok_or_else(|| error("The egg no longer exists."))?;
        if let Some(uuid) = self.backup_configuration_uuid {
            BackupConfiguration::by_uuid_optional(database, uuid)
                .await?
                .ok_or_else(|| error("The backup configuration no longer exists."))?;
        }
        if self
            .limits
            .bandwidth
            .is_some_and(|limits| limits.upload != 0 || limits.download != 0)
        {
            node.ensure_bandwidth_ready(database).await?;
        }
        if let Some(external_id) = filled(&self.external_id) {
            let is_taken: bool =
                sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM servers WHERE external_id = $1)")
                    .bind(external_id)
                    .fetch_one(database.write())
                    .await?;
            if is_taken {
                return Err(error("Another server already has this external ID."));
            }
        }
        if self.labels.contains_key(LABEL) {
            return Err(error(format!("The label {LABEL} is reserved.")));
        }

        let variables = NestEggVariable::all_by_egg_uuid(database, self.egg_uuid).await?;
        self.check_variables(state, source, &variables).await?;
        let allocation_uuids = self.allocation_uuids.as_deref().unwrap_or_default();
        self.check_allocations(state, node, allocation_uuids)
            .await?;

        let options = self.build(
            node.uuid,
            name,
            uuid::Uuid::nil(),
            allocation_uuids,
            &variables,
        )?;
        shared::utils::validate_data(&options).map_err(|errors| error(errors.join(", ")))
    }

    async fn check_variables(
        &self,
        state: &shared::State,
        source: &Server,
        variables: &[NestEggVariable],
    ) -> Result<(), anyhow::Error> {
        let given: HashMap<&str, &str> = self
            .variables
            .iter()
            .map(|variable| (variable.env_variable.as_str(), variable.value.as_str()))
            .collect();
        if let Some((name, _)) = given
            .iter()
            .find(|(_, value)| value.len() > MAX_VARIABLE_BYTES)
        {
            return Err(error(format!("The variable {name} is too long.")));
        }

        let validator = Validator::new(
            variables
                .iter()
                .map(|variable| {
                    let value = given
                        .get(variable.env_variable.as_str())
                        .copied()
                        .or(variable.default_value.as_deref())
                        .unwrap_or_default();
                    (
                        variable.env_variable.as_str(),
                        (variable.rules.as_slice(), value),
                    )
                })
                .collect(),
        )
        .map_err(|message| error(message.to_string()))?;
        let Err(message) = validator.validate() else {
            return Ok(());
        };

        // Eggs change over time. Values that already run on the original are always accepted.
        let is_unchanged = self.egg_uuid == source.egg.uuid
            && ServerVariable::all_by_server_uuid_egg_uuid(
                &state.database,
                source.uuid,
                source.egg.uuid,
            )
            .await?
            .iter()
            .all(|variable| {
                given.get(variable.variable.env_variable.as_str()) == Some(&variable.value.as_str())
            });

        match is_unchanged {
            true => Ok(()),
            false => Err(error(message.to_string())),
        }
    }

    async fn check_allocations(
        &self,
        state: &shared::State,
        node: &Node,
        allocation_uuids: &[uuid::Uuid],
    ) -> Result<(), anyhow::Error> {
        let free: HashSet<uuid::Uuid> = sqlx::query_scalar(
            "SELECT node_allocations.uuid FROM node_allocations
            LEFT JOIN server_allocations ON server_allocations.allocation_uuid = node_allocations.uuid
            WHERE node_allocations.uuid = ANY($1) AND node_allocations.node_uuid = $2
                AND server_allocations.uuid IS NULL",
        )
        .bind(allocation_uuids)
        .bind(node.uuid)
        .fetch_all(state.database.write())
        .await?
        .into_iter()
        .collect();

        match free.len() == allocation_uuids.len() {
            true => Ok(()),
            false => Err(error(
                "One of the allocations is selected twice, already in use, or on another node.",
            )),
        }
    }

    /// Creates the server, and tells which port replaces which one of the original.
    pub async fn create_server(
        &self,
        state: &shared::State,
        source: &Server,
        node: &Node,
        name: &str,
        experiment_uuid: uuid::Uuid,
    ) -> Result<(Server, Vec<PortMapping>), anyhow::Error> {
        use shared::models::CreatableModel;

        let primary_uuid = source.allocation.as_ref().map(|allocation| allocation.uuid);
        let mut source_ports: Vec<(bool, u16)> =
            ServerAllocation::all_by_server_uuid(&state.database, source.uuid)
                .await?
                .into_iter()
                .map(|allocation| {
                    (
                        Some(allocation.uuid) != primary_uuid,
                        allocation.allocation.port as u16,
                    )
                })
                .collect();
        source_ports.sort_unstable();
        let variables = NestEggVariable::all_by_egg_uuid(&state.database, self.egg_uuid).await?;

        for attempt in 1.. {
            let allocation_uuids = match &self.allocation_uuids {
                Some(uuids) => uuids.clone(),
                None => pick_allocations(state, node, source_ports.len()).await?,
            };

            let mut ports = Vec::with_capacity(allocation_uuids.len());
            for (uuid, (_, from)) in allocation_uuids.iter().zip(&source_ports) {
                let to: i32 =
                    sqlx::query_scalar("SELECT port FROM node_allocations WHERE uuid = $1")
                        .bind(uuid)
                        .fetch_one(state.database.read())
                        .await?;
                ports.push(PortMapping {
                    from: *from,
                    to: to as u16,
                });
            }

            let options = self.build(
                node.uuid,
                name,
                experiment_uuid,
                &allocation_uuids,
                &variables,
            )?;
            match Server::create(state, options).await {
                Ok(server) => return Ok((server, ports)),
                // Another server took one of the allocations in the meantime.
                Err(create_error)
                    if create_error.is_unique_violation()
                        && self.allocation_uuids.is_none()
                        && attempt < 3 => {}
                Err(create_error) => {
                    let create_error = anyhow::Error::from(create_error);
                    if shared::response::extract_readable_message(&create_error).is_some() {
                        return Err(create_error);
                    }
                    tracing::error!("failed to create an experiment's server: {create_error:?}");
                    return Err(error(format!(
                        "The experiment's server could not be created on {}. The panel's log has the details.",
                        node.name
                    )));
                }
            }
        }

        unreachable!("the last attempt always returns")
    }
}

async fn pick_allocations(
    state: &shared::State,
    node: &Node,
    count: usize,
) -> Result<Vec<uuid::Uuid>, anyhow::Error> {
    if count == 0 {
        return Ok(Vec::new());
    }

    let used = NodeAllocation::used_by_node_any_ip(state, node).await?;
    NodeAllocation::get_random(
        &state.database,
        node.uuid,
        1,
        u16::MAX,
        count as i64,
        &used,
        None,
    )
    .await
    .map_err(|_| {
        error(format!(
            "{} does not have {count} unused allocations on one IP address.",
            node.name,
        ))
    })
}
