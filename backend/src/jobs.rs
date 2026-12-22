//! Work that outlives a request: creating experiments, deleting them, and enforcing expiry.

use crate::{
    LABEL,
    apply::{self, Application},
    compare,
    experiment::{CopySource, Experiment, ExperimentStatus, Plan, now},
    node,
    review::{Finding, PortMapping, scan_file, scan_variable},
    runs,
};
use futures_util::FutureExt;
use serde_json::json;
use shared::{
    models::{
        ByUuid, CreatableModel, DeletableModel, UpdatableModel,
        node_allocation::NodeAllocation,
        server::{
            AdminApiServerLimits, CreateServerOptions, DeleteServerOptions, Server,
            ServerAutoStartBehavior, ServerStatus, UpdateServerOptions,
        },
        server_allocation::ServerAllocation,
        server_backup::{ServerBackup, ServerBackupRestoreOptions},
        server_variable::ServerVariable,
    },
    response::{DisplayError, extract_readable_message},
};
use std::{collections::BTreeMap, panic::AssertUnwindSafe, sync::Mutex, time::Duration};
use wings_api::{ServerPowerAction, ServerState};

const TICK: Duration = Duration::from_secs(2);
const SWEEP_INTERVAL: Duration = Duration::from_secs(30);
/// How long a job may stay silent before it counts as lost, for example after a panel restart.
const LOST_AFTER: chrono::Duration = chrono::Duration::minutes(2);
const LAST_COMPARISON: Duration = Duration::from_secs(20);
/// How long an expired server gets to stop by itself.
const STOP_GRACE: chrono::Duration = chrono::Duration::minutes(5);

#[derive(Clone, Copy)]
enum Stage {
    Preparing,
    Copying(uuid::Uuid),
    Restoring,
    Reviewing,
}

impl Stage {
    fn name(self) -> &'static str {
        match self {
            Self::Preparing => "preparing",
            Self::Copying(_) => "copying",
            Self::Restoring => "restoring",
            Self::Reviewing => "reviewing",
        }
    }

    /// Stopping half-way through the others could leave a server that nothing keeps track of.
    fn can_stop(self) -> bool {
        matches!(self, Self::Copying(_) | Self::Reviewing)
    }
}

enum Interrupt {
    Cancelled,
    Lost,
    SourceStarted,
}

fn error(message: impl Into<String>) -> anyhow::Error {
    DisplayError::new(message.into()).into()
}

pub fn describe(error: &anyhow::Error) -> String {
    extract_readable_message(error).map_or_else(
        || "Something went wrong inside the panel. Its log has the details.".into(),
        |(message, _)| message,
    )
}

pub fn start_creation(state: shared::State, experiment: Experiment) {
    tokio::spawn(async move {
        let result = AssertUnwindSafe(create(&state, &experiment))
            .catch_unwind()
            .await
            .unwrap_or_else(|_| Err(anyhow::anyhow!("the creation job panicked")));

        if let Err(error) = result {
            tracing::error!(experiment = %experiment.uuid, "failed to create an experiment: {error:?}");
            give_up(&state, &experiment, &describe(&error)).await;
        }
    });
}

/// Marks the experiment as failed, and makes sure a partial copy can never be started.
async fn give_up(state: &shared::State, experiment: &Experiment, message: &str) {
    if let Err(error) = experiment.fail(&state.database, message).await {
        tracing::error!(experiment = %experiment.uuid, "failed to store an experiment's error: {error:?}");
    }

    match Experiment::by_uuid(&state.database, experiment.uuid).await {
        Ok(Some(Experiment {
            server_uuid: Some(server_uuid),
            ..
        })) => {
            if let Err(error) = node::abort_copies(state, server_uuid).await {
                tracing::error!(experiment = %experiment.uuid, "failed to lock a failed experiment: {error:?}");
            }
        }
        Ok(_) => {}
        Err(error) => tracing::error!("failed to load an experiment: {error:?}"),
    }
}

async fn create(state: &shared::State, experiment: &Experiment) -> Result<(), anyhow::Error> {
    let source_uuid = experiment
        .source_server_uuid
        .ok_or_else(|| error("The original server no longer exists."))?;
    let source = Server::by_uuid(&state.database, source_uuid).await?;
    let stage = Mutex::new(Stage::Preparing);

    let interrupt = tokio::select! {
        result = build(state, experiment, &source, &stage) => return result,
        interrupt = watch(state, experiment, &source, &stage) => interrupt,
    };

    let server_uuid = Experiment::by_uuid(&state.database, experiment.uuid)
        .await?
        .and_then(|experiment| experiment.server_uuid);
    match interrupt {
        Interrupt::Cancelled => {
            if let Some(server_uuid) = server_uuid {
                node::abort_copies(state, server_uuid).await?;
                Server::by_uuid(&state.database, server_uuid)
                    .await?
                    .delete(state, DeleteServerOptions { force: false })
                    .await?;
            }
            experiment
                .transition(
                    &state.database,
                    &[ExperimentStatus::Creating],
                    ExperimentStatus::Deleted,
                )
                .await?;

            Ok(())
        }
        // The sweep already recorded why, only the copy itself is left to stop.
        Interrupt::Lost => match server_uuid {
            Some(server_uuid) => node::abort_copies(state, server_uuid).await,
            None => Ok(()),
        },
        Interrupt::SourceStarted => Err(source_started()),
    }
}

fn source_started() -> anyhow::Error {
    error(
        "The original server was started while its files were being copied, so the copy may be \
        inconsistent. Delete this experiment and create it again, or use a backup as the source.",
    )
}

/// Reports progress until the job has to stop early.
async fn watch(
    state: &shared::State,
    experiment: &Experiment,
    source: &Server,
    stage: &Mutex<Stage>,
) -> Interrupt {
    loop {
        tokio::time::sleep(TICK).await;
        let current = *stage.lock().unwrap_or_else(|error| error.into_inner());
        let mut progress = None;

        if let Stage::Copying(server_uuid) = current {
            if let Ok(client) = node::client(state, source).await
                && let Ok(source_state) = node::server_state(&client, source.uuid).await
                && !matches!(source_state, ServerState::Offline)
            {
                return Interrupt::SourceStarted;
            }

            // The original's node lists the copy as well, so the experiment's node is not needed.
            if let Ok(client) = node::client(state, source).await {
                progress = node::copy_progress(&client, source.uuid, server_uuid).await;
            }
        }

        match experiment
            .beat(&state.database, current.name(), progress)
            .await
        {
            Ok(Some(true)) if current.can_stop() => return Interrupt::Cancelled,
            Ok(None) if current.can_stop() => return Interrupt::Lost,
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(experiment = %experiment.uuid, "failed to store progress: {error:?}")
            }
        }
    }
}

async fn build(
    state: &shared::State,
    experiment: &Experiment,
    source: &Server,
    stage: &Mutex<Stage>,
) -> Result<(), anyhow::Error> {
    let set_stage = |next| *stage.lock().unwrap_or_else(|error| error.into_inner()) = next;
    let plan = &experiment.plan.0;
    let mut warnings = Vec::new();

    // Applying checks for new copies after it is recorded, so one of the two always notices.
    if Application::is_active_on(&state.database, source.uuid).await? {
        return Err(error(
            "Changes are being applied to the original right now. Create the experiment again when that is done.",
        ));
    }

    let (server, ports) = create_server(state, experiment, source).await?;
    experiment
        .set_server(&state.database, server.uuid, &ports)
        .await?;
    let mut server = server;
    server
        .update(
            state,
            UpdateServerOptions {
                auto_start_behavior: Some(ServerAutoStartBehavior::Never),
                ..Default::default()
            },
        )
        .await?;

    match &plan.source {
        CopySource::Files => {
            node::set_suspended(state, server.uuid, true).await?;
            set_stage(Stage::Copying(server.uuid));
            copy_from_files(state, source, &server, plan, &mut warnings).await?;
        }
        CopySource::Backup { uuid } => {
            // Wings refuses to restore onto a suspended server, so it is locked right afterwards.
            Server::by_uuid(&state.database, server.uuid)
                .await?
                .sync(state)
                .await?;
            set_stage(Stage::Restoring);
            restore_backup(state, source, &server, *uuid).await?;
            node::set_suspended(state, server.uuid, true).await?;
            prune(&node::client(state, &server).await?, server.uuid, plan).await?;
        }
    }

    set_stage(Stage::Reviewing);
    warnings.extend(source_warnings(state, source).await?);
    let findings = scan(state, &server, &ports, &mut warnings).await?;
    // The server was updated above, so its settings are read again.
    let server = Server::by_uuid(&state.database, server.uuid).await?;
    warnings.extend(compare::capture(state, experiment, &server).await?);

    if !experiment
        .finish_creation(&state.database, &findings, &warnings)
        .await?
    {
        let is_cancelled = Experiment::by_uuid(&state.database, experiment.uuid)
            .await?
            .is_some_and(|experiment| experiment.cancel_requested);
        if !is_cancelled {
            return Err(error(
                "The experiment's server was deleted while it was being created.",
            ));
        }
        // The watcher picks the cancellation up within its next tick.
        std::future::pending::<()>().await;
    }

    Ok(())
}

async fn create_server(
    state: &shared::State,
    experiment: &Experiment,
    source: &Server,
) -> Result<(Server, Vec<PortMapping>), anyhow::Error> {
    let plan = &experiment.plan.0;
    let node = shared::models::node::Node::by_uuid(&state.database, plan.node_uuid).await?;
    let owner_uuid: Option<uuid::Uuid> =
        sqlx::query_scalar("SELECT created_by FROM server_experiments WHERE uuid = $1")
            .bind(experiment.uuid)
            .fetch_one(state.database.write())
            .await?;
    let owner_uuid =
        owner_uuid.ok_or_else(|| error("The user who created this no longer exists."))?;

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

    let variables =
        ServerVariable::all_by_server_uuid_egg_uuid(&state.database, source.uuid, source.egg.uuid)
            .await?
            .into_iter()
            .map(|variable| (variable.variable.uuid, variable.value.into()))
            .collect::<std::collections::HashMap<_, _>>();

    for attempt in 1.. {
        let allocation_uuids = if source_ports.is_empty() {
            Vec::new()
        } else {
            let used = NodeAllocation::used_by_node_any_ip(state, &node).await?;
            NodeAllocation::get_random(
                &state.database,
                node.uuid,
                1,
                u16::MAX,
                source_ports.len() as i64,
                &used,
                None,
            )
            .await
            .map_err(|_| {
                error(format!(
                    "{} does not have {} unused allocations on one IP address.",
                    node.name,
                    source_ports.len()
                ))
            })?
        };

        let mut ports = Vec::with_capacity(allocation_uuids.len());
        for (uuid, (_, from)) in allocation_uuids.iter().zip(&source_ports) {
            let to: i32 = sqlx::query_scalar("SELECT port FROM node_allocations WHERE uuid = $1")
                .bind(uuid)
                .fetch_one(state.database.read())
                .await?;
            ports.push(PortMapping {
                from: *from,
                to: to as u16,
            });
        }

        let options = CreateServerOptions {
            node_uuid: node.uuid,
            owner_uuid,
            egg_uuid: source.egg.uuid,
            backup_configuration_uuid: None,
            allocation_uuid: allocation_uuids.first().copied(),
            allocation_uuids: allocation_uuids.iter().skip(1).copied().collect(),
            start_on_completion: false,
            skip_installer: true,
            external_id: None,
            name: experiment.name.as_str().into(),
            description: Some(format!("Experiment copied from {}", source.name).into()),
            limits: AdminApiServerLimits {
                cpu: plan.limits.cpu,
                memory: plan.limits.memory,
                memory_overhead: source.memory_overhead,
                swap: source.swap,
                disk: plan.limits.disk,
                io_weight: source.io_weight,
                bandwidth: None,
            },
            pinned_cpus: Vec::new(),
            startup: source.startup.clone(),
            image: source.image.clone(),
            labels: [(LABEL.into(), experiment.uuid.to_string().into())]
                .into_iter()
                .collect(),
            timezone: source
                .timezone
                .as_ref()
                .and_then(|timezone| timezone.parse().ok()),
            trash: None,
            hugepages_passthrough_enabled: false,
            kvm_passthrough_enabled: false,
            // Databases and schedules are left out on purpose, both can reach production.
            feature_limits: serde_json::from_value(json!({
                "allocations": source_ports.len(),
                "databases": 0,
                "backups": 2,
                "schedules": 0,
            }))?,
            variables: variables.clone(),
        };

        match Server::create(state, options).await {
            Ok(server) => return Ok((server, ports)),
            // Another server took one of the allocations in the meantime.
            Err(error) if error.is_unique_violation() && attempt < 3 => {}
            Err(create_error) => {
                let create_error = anyhow::Error::from(create_error);
                if extract_readable_message(&create_error).is_some() {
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

/// Paths that keep a world's seed and datapacks without any of its chunks.
fn fresh_world_paths(world: &str) -> [String; 3] {
    [
        format!("{world}/level.dat"),
        format!("{world}/datapacks"),
        format!("{world}/data/minecraft/world_gen_settings.dat"),
    ]
}

async fn copy_from_files(
    state: &shared::State,
    source: &Server,
    destination: &Server,
    plan: &Plan,
    warnings: &mut Vec<String>,
) -> Result<(), anyhow::Error> {
    let client = node::client(state, source).await?;
    if !matches!(
        node::server_state(&client, source.uuid).await?,
        ServerState::Offline
    ) {
        return Err(error(
            "The original server has to be stopped before its files are copied.",
        ));
    }

    let mut files: Vec<String> = node::list_directory(&client, source.uuid, "/")
        .await?
        .into_iter()
        // Mounts are shared with other servers, so they never become part of a copy.
        .filter(|entry| !entry.r#virtual)
        .map(|entry| entry.name.to_string())
        .filter(|name| !plan.skip.contains(name) && !plan.fresh_worlds.contains(name))
        .collect();
    let fresh: Vec<String> = plan
        .fresh_worlds
        .iter()
        .flat_map(|world| fresh_world_paths(world))
        .collect();
    files.extend(node::existing_paths(&client, source.uuid, &fresh).await?);
    if files.is_empty() {
        return Err(error("There is nothing to copy with this selection."));
    }

    let mut directories: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for file in &files {
        let (directory, name) = file.rsplit_once('/').unwrap_or(("", file));
        directories
            .entry(format!("/{directory}"))
            .or_default()
            .push(name.to_string());
    }
    for (directory, names) in directories {
        node::copy_files(state, source, destination, &directory, names).await?;
    }

    if !matches!(
        node::server_state(&client, source.uuid).await?,
        ServerState::Offline
    ) {
        return Err(source_started());
    }

    let destination_client = node::client(state, destination).await?;
    let copied = node::existing_paths(&destination_client, destination.uuid, &files).await?;
    let missing: Vec<&str> = files
        .iter()
        .filter(|file| !copied.contains(file))
        .map(String::as_str)
        .collect();
    if !missing.is_empty() {
        warnings.push(format!("These were not copied: {}.", missing.join(", ")));
    }

    Ok(())
}

async fn restore_backup(
    state: &shared::State,
    source: &Server,
    destination: &Server,
    backup_uuid: uuid::Uuid,
) -> Result<(), anyhow::Error> {
    let backup = ServerBackup::by_server_uuid_uuid(&state.database, source.uuid, backup_uuid)
        .await?
        .ok_or_else(|| error("The backup no longer exists."))?;
    let mut server = Server::by_uuid(&state.database, destination.uuid).await?;

    let mut transaction = state.database.write().begin().await?;
    if !server
        .try_set_status(&mut *transaction, None, Some(ServerStatus::RestoringBackup))
        .await?
    {
        return Err(error("The experiment's server is busy."));
    }
    backup
        .restore(
            state,
            &mut transaction,
            server,
            ServerBackupRestoreOptions {
                truncate_directory: true,
                restore_startup: false,
            },
        )
        .await?;
    transaction.commit().await?;
    Server::invalidate_cached(&state.database, destination.uuid).await;

    loop {
        tokio::time::sleep(TICK).await;

        match Server::by_uuid(&state.database, destination.uuid)
            .await?
            .status
        {
            None => return Ok(()),
            Some(ServerStatus::RestoringBackup) => {}
            Some(_) => {
                return Err(error(
                    "The backup could not be restored. The node's log has the details.",
                ));
            }
        }
    }
}

/// Removes what the plan leaves out, for sources that can only be restored whole.
async fn prune(
    client: &wings_api::client::WingsClient,
    server_uuid: uuid::Uuid,
    plan: &Plan,
) -> Result<(), anyhow::Error> {
    node::delete_files(client, server_uuid, "/", plan.skip.clone()).await?;

    for world in &plan.fresh_worlds {
        let kept = fresh_world_paths(world);
        for directory in [
            world.clone(),
            format!("{world}/data"),
            format!("{world}/data/minecraft"),
        ] {
            if node::existing_paths(client, server_uuid, std::slice::from_ref(&directory))
                .await?
                .is_empty()
            {
                continue;
            }

            let removed = node::list_directory(client, server_uuid, &directory)
                .await?
                .into_iter()
                .map(|entry| entry.name.to_string())
                .filter(|name| {
                    let path = format!("{directory}/{name}");
                    !kept
                        .iter()
                        .any(|kept| *kept == path || kept.starts_with(&format!("{path}/")))
                })
                .collect();
            node::delete_files(client, server_uuid, &directory, removed).await?;
        }
    }

    Ok(())
}

/// Describes parts of the original that an experiment intentionally does not get.
async fn source_warnings(
    state: &shared::State,
    source: &Server,
) -> Result<Vec<String>, anyhow::Error> {
    let (databases, mounts): (i64, i64) = sqlx::query_as(
        "SELECT
            (SELECT COUNT(*) FROM server_databases WHERE server_uuid = $1)
                + (SELECT COUNT(*) FROM server_database_instances WHERE server_uuid = $1),
            (SELECT COUNT(*) FROM server_mounts WHERE server_uuid = $1)",
    )
    .bind(source.uuid)
    .fetch_one(state.database.read())
    .await?;

    let mut warnings = Vec::new();
    if databases > 0 {
        warnings.push(format!(
            "The original has {databases} panel database(s), which were not copied. Configs that \
            still point at them would use production data."
        ));
    }
    if mounts > 0 {
        warnings.push(format!(
            "The original has {mounts} mount(s), which were not attached because they are shared."
        ));
    }
    if !source.egg.file_denylist.is_empty() {
        warnings.push(format!(
            "The egg protects some files, which may not have been copied: {}.",
            source.egg.file_denylist.join(", ")
        ));
    }

    Ok(warnings)
}

/// Finds which of the given top-level directories are Minecraft worlds.
pub async fn find_worlds(
    client: &wings_api::client::WingsClient,
    server_uuid: uuid::Uuid,
    directories: &[String],
) -> Result<Vec<String>, anyhow::Error> {
    let level_files: Vec<String> = directories
        .iter()
        .map(|directory| format!("{directory}/level.dat"))
        .collect();

    Ok(node::existing_paths(client, server_uuid, &level_files)
        .await?
        .into_iter()
        .filter_map(|path| Some(path.strip_suffix("/level.dat")?.to_string()))
        .collect())
}

/// Looks through the experiment's configs and startup variables for ties to production.
pub async fn scan(
    state: &shared::State,
    server: &Server,
    ports: &[PortMapping],
    warnings: &mut Vec<String>,
) -> Result<Vec<Finding>, anyhow::Error> {
    let client = node::client(state, server).await?;
    let directories: Vec<String> = node::list_directory(&client, server.uuid, "/")
        .await?
        .into_iter()
        .filter(|entry| entry.directory)
        .map(|entry| entry.name.to_string())
        .collect();
    let worlds = find_worlds(&client, server.uuid, &directories).await?;
    let (paths, is_truncated) = node::find_configs(&client, server.uuid, &worlds).await?;
    if is_truncated {
        warnings.push("There are too many config files to review all of them.".into());
    }

    let (texts, mut unreadable) = node::read_all(&client, server.uuid, paths).await;
    if !unreadable.is_empty() {
        unreadable.sort();
        warnings.push(format!(
            "These configs could not be read, so they were not reviewed: {}.",
            unreadable.join(", ")
        ));
    }

    let mut findings: Vec<Finding> = texts
        .iter()
        .flat_map(|(path, text)| scan_file(path, text, ports))
        .map(|found| found.finding)
        .collect();
    findings.extend(
        ServerVariable::all_by_server_uuid_egg_uuid(&state.database, server.uuid, server.egg.uuid)
            .await?
            .iter()
            .filter_map(|variable| {
                scan_variable(&variable.variable.env_variable, &variable.value, ports)
            })
            .map(|found| found.finding),
    );
    findings.sort_by(|a, b| (&a.target, a.line).cmp(&(&b.target, b.line)));

    Ok(findings)
}

/// Deletes the experiment's server, keeping the experiment itself as history.
pub async fn delete(
    state: &shared::State,
    experiment: &Experiment,
    force: bool,
) -> Result<(), anyhow::Error> {
    let Some(server_uuid) = experiment.server_uuid else {
        experiment
            .transition(
                &state.database,
                &[ExperimentStatus::Deleting],
                ExperimentStatus::Deleted,
            )
            .await?;
        return Ok(());
    };
    if Some(server_uuid) == experiment.source_server_uuid {
        return Err(anyhow::anyhow!(
            "an experiment may never delete its original"
        ));
    }

    let result = async {
        let server = Server::by_uuid(&state.database, server_uuid).await?;
        // The history keeps a list of the changes. Deleting never waits long for it.
        if matches!(
            experiment.status,
            ExperimentStatus::Review | ExperimentStatus::Ready
        ) && !force
        {
            match tokio::time::timeout(
                LAST_COMPARISON,
                compare::compare(state, experiment, &server),
            )
            .await
            {
                Ok(Ok(_)) => {}
                Ok(Err(error)) => tracing::warn!("failed to compare before deleting: {error:?}"),
                Err(_) => tracing::warn!("comparing before deleting took too long"),
            }
        }

        // A copy can still be running if the panel was restarted while it was in progress.
        if experiment.status == ExperimentStatus::Failed
            && let Err(error) = node::abort_copies(state, server_uuid).await
            && !force
        {
            return Err(error);
        }

        server.delete(state, DeleteServerOptions { force }).await
    }
    .await;

    match result {
        Ok(()) => {
            experiment
                .transition(
                    &state.database,
                    &[ExperimentStatus::Deleting],
                    ExperimentStatus::Deleted,
                )
                .await?;

            Ok(())
        }
        Err(delete_error) => {
            experiment
                .transition(
                    &state.database,
                    &[ExperimentStatus::Deleting],
                    experiment.status,
                )
                .await?;
            tracing::error!(experiment = %experiment.uuid, "failed to delete an experiment: {delete_error:?}");

            Err(error(
                "The node could not delete the server. Try again, or force the deletion if the node is gone.",
            ))
        }
    }
}

pub async fn sweep_forever(state: shared::State) -> Result<(), anyhow::Error> {
    tokio::time::sleep(SWEEP_INTERVAL).await;

    recover_lost_jobs(&state).await?;
    runs::recover_lost(&state).await?;
    apply::recover_lost(&state).await?;
    lock_unapproved(&state).await?;
    expire(&state).await
}

async fn recover_lost_jobs(state: &shared::State) -> Result<(), anyhow::Error> {
    let lost: Vec<Experiment> = sqlx::query_as(
        "SELECT * FROM server_experiments
        WHERE status IN ('creating', 'deleting') AND heartbeat < $1",
    )
    .bind(now() - LOST_AFTER)
    .fetch_all(state.database.write())
    .await?;

    for experiment in lost {
        // A server that was created right before the panel stopped is only known by its label.
        if experiment.server_uuid.is_none() {
            sqlx::query(
                "UPDATE server_experiments SET server_uuid = servers.uuid
                FROM servers
                WHERE server_experiments.uuid = $1 AND servers.labels->>$2 = $3",
            )
            .bind(experiment.uuid)
            .bind(LABEL)
            .bind(experiment.uuid.to_string())
            .execute(state.database.write())
            .await?;
        }

        let message = match experiment.status {
            ExperimentStatus::Deleting => {
                "The panel stopped while this experiment was being deleted."
            }
            _ => "The panel stopped while this experiment was being created, so it is incomplete.",
        };
        give_up(state, &experiment, message).await;
    }

    // Servers that were deleted from the regular server pages.
    sqlx::query(
        "UPDATE server_experiments SET status = 'deleted', ended = $1
        WHERE status IN ('review', 'ready') AND server_uuid IS NULL",
    )
    .bind(now())
    .execute(state.database.write())
    .await?;

    // Copied configs are of no use without the server.
    sqlx::query(
        "DELETE FROM server_experiment_baselines USING server_experiments
        WHERE server_experiments.uuid = experiment_uuid AND server_experiments.status = 'deleted'",
    )
    .execute(state.database.write())
    .await?;

    Ok(())
}

/// Suspends experiments that were unlocked elsewhere before their review was approved.
async fn lock_unapproved(state: &shared::State) -> Result<(), anyhow::Error> {
    let unlocked: Vec<uuid::Uuid> = sqlx::query_scalar(
        "SELECT servers.uuid FROM server_experiments
        JOIN servers ON servers.uuid = server_experiments.server_uuid
        WHERE server_experiments.status IN ('review', 'failed') AND NOT servers.suspended",
    )
    .fetch_all(state.database.write())
    .await?;

    for server_uuid in unlocked {
        if let Err(error) = node::set_suspended(state, server_uuid, true).await {
            tracing::error!(
                "failed to lock the unapproved experiment server {server_uuid}: {error:?}"
            );
        }
    }

    Ok(())
}

/// Stops experiments whose time is up. Their files stay until someone deletes them.
async fn expire(state: &shared::State) -> Result<(), anyhow::Error> {
    let due: Vec<Experiment> = sqlx::query_as(
        "SELECT server_experiments.* FROM server_experiments
        JOIN servers ON servers.uuid = server_experiments.server_uuid
        WHERE server_experiments.status = 'ready' AND server_experiments.expires <= $1
            AND NOT servers.suspended",
    )
    .bind(now())
    .fetch_all(state.database.write())
    .await?;

    for experiment in due {
        if let Err(error) = expire_one(state, &experiment).await {
            tracing::error!(experiment = %experiment.uuid, "failed to stop an expired experiment: {error:?}");
        }
    }

    Ok(())
}

async fn expire_one(state: &shared::State, experiment: &Experiment) -> Result<(), anyhow::Error> {
    let Some(server_uuid) = experiment.server_uuid else {
        return Ok(());
    };
    let server = Server::by_uuid(&state.database, server_uuid).await?;
    let client = node::client(state, &server).await?;
    let is_offline = matches!(
        node::server_state(&client, server_uuid).await?,
        ServerState::Offline
    );

    match experiment.expired {
        None if !is_offline => {
            sqlx::query("UPDATE server_experiments SET expired = $2 WHERE uuid = $1")
                .bind(experiment.uuid)
                .bind(now())
                .execute(state.database.write())
                .await?;
            node::send_power(&client, server_uuid, ServerPowerAction::Stop).await
        }
        Some(expired) if !is_offline && now() - expired < STOP_GRACE => Ok(()),
        _ => node::set_suspended(state, server_uuid, true).await,
    }
}
