use crate::{
    compare::Comparison,
    results::Verdict,
    review::{Finding, PortMapping},
};
use chrono::{NaiveDateTime, Utc};
use futures_util::future::join_all;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use shared::{
    database::Database,
    models::{node::Node, server::Server},
};
use sqlx::types::Json;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum ExperimentStatus {
    Creating,
    Review,
    Ready,
    Failed,
    Deleting,
    Deleted,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CopySource {
    /// Copies the files of the original, which has to be stopped unless the user accepts the risk.
    Files {
        #[serde(default)]
        allow_running: bool,
    },
    /// Restores one of the original's finished backups, which leaves the original running.
    Backup { uuid: uuid::Uuid },
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub struct PlanLimits {
    pub memory: i64,
    pub cpu: i32,
    pub disk: i64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Plan {
    pub node_uuid: uuid::Uuid,
    pub source: CopySource,
    /// Top-level files and folders that are left out.
    pub skip: Vec<String>,
    /// Top-level worlds that keep their seed and datapacks but generate new chunks.
    pub fresh_worlds: Vec<String>,
    pub limits: PlanLimits,
    /// Runs the egg's install script on top of the copied files.
    #[serde(default)]
    pub run_installer: bool,
    #[serde(default)]
    pub start_when_unlocked: bool,
}

#[derive(Clone, sqlx::FromRow)]
pub struct Experiment {
    pub uuid: uuid::Uuid,
    pub name: String,
    pub notes: String,
    pub status: ExperimentStatus,
    pub stage: Option<String>,
    pub error: Option<String>,
    pub server_uuid: Option<uuid::Uuid>,
    pub source_server_uuid: Option<uuid::Uuid>,
    pub source_name: String,
    pub node_uuid: Option<uuid::Uuid>,
    pub node_name: String,
    pub created_by_name: String,
    pub plan: Json<Plan>,
    pub port_map: Json<Vec<PortMapping>>,
    pub findings: Json<Vec<Finding>>,
    pub warnings: Json<Vec<String>>,
    pub verdict: Option<Verdict>,
    pub conclusion: String,
    /// The last comparison, which stays available after the server is deleted.
    pub changes: Option<Json<Comparison>>,
    pub progress_bytes: i64,
    pub progress_total: i64,
    pub cancel_requested: bool,
    pub created: NaiveDateTime,
    pub approved: Option<NaiveDateTime>,
    pub expires: Option<NaiveDateTime>,
    pub expired: Option<NaiveDateTime>,
    pub ended: Option<NaiveDateTime>,
}

pub struct NewExperiment<'a> {
    pub name: &'a str,
    pub notes: &'a str,
    pub source: &'a Server,
    pub node: &'a Node,
    pub created_by: uuid::Uuid,
    pub created_by_name: &'a str,
    pub plan: &'a Plan,
    pub expires: Option<NaiveDateTime>,
}

#[derive(Clone, Copy)]
pub enum Filter {
    All,
    Active,
    Previous,
}

pub fn now() -> NaiveDateTime {
    Utc::now().naive_utc()
}

impl Experiment {
    pub async fn by_uuid(
        database: &Database,
        uuid: uuid::Uuid,
    ) -> Result<Option<Self>, sqlx::Error> {
        sqlx::query_as("SELECT * FROM server_experiments WHERE uuid = $1")
            .bind(uuid)
            .fetch_optional(database.write())
            .await
    }

    /// Whether the server is, or ever was, the copy side of an experiment.
    pub async fn is_experiment_server(
        database: &Database,
        server_uuid: uuid::Uuid,
    ) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM server_experiments WHERE server_uuid = $1)",
        )
        .bind(server_uuid)
        .fetch_one(database.write())
        .await
    }

    pub async fn list(
        database: &Database,
        source_server_uuid: Option<uuid::Uuid>,
        search: Option<&str>,
        filter: Filter,
        page: i64,
        per_page: i64,
    ) -> Result<(i64, Vec<Self>), sqlx::Error> {
        let ended = match filter {
            Filter::All => None,
            Filter::Active => Some(false),
            Filter::Previous => Some(true),
        };

        let total = sqlx::query_scalar(
            "SELECT COUNT(*) FROM server_experiments
            WHERE ($1::uuid IS NULL OR source_server_uuid = $1)
                AND ($2::text IS NULL OR STRPOS(LOWER(name || ' ' || source_name), LOWER($2)) > 0)
                AND ($3::boolean IS NULL OR (status = 'deleted') = $3)",
        )
        .bind(source_server_uuid)
        .bind(search)
        .bind(ended)
        .fetch_one(database.read())
        .await?;
        let experiments = sqlx::query_as(
            "SELECT * FROM server_experiments
            WHERE ($1::uuid IS NULL OR source_server_uuid = $1)
                AND ($2::text IS NULL OR STRPOS(LOWER(name || ' ' || source_name), LOWER($2)) > 0)
                AND ($3::boolean IS NULL OR (status = 'deleted') = $3)
            ORDER BY created DESC, uuid
            LIMIT $4 OFFSET $5",
        )
        .bind(source_server_uuid)
        .bind(search)
        .bind(ended)
        .bind(per_page)
        .bind((page - 1).saturating_mul(per_page))
        .fetch_all(database.read())
        .await?;

        Ok((total, experiments))
    }

    /// Inserts the experiment unless the limit is reached, counting and inserting under one lock.
    pub async fn create(
        database: &Database,
        options: NewExperiment<'_>,
        max_experiments: u32,
    ) -> Result<Option<Self>, sqlx::Error> {
        let mut transaction = database.write().begin().await?;
        sqlx::query("LOCK TABLE server_experiments IN SHARE ROW EXCLUSIVE MODE")
            .execute(&mut *transaction)
            .await?;

        let active: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM server_experiments
            WHERE server_uuid IS NOT NULL OR status = 'creating'",
        )
        .fetch_one(&mut *transaction)
        .await?;
        if active >= i64::from(max_experiments) {
            return Ok(None);
        }

        let now = now();
        let experiment = sqlx::query_as(
            "INSERT INTO server_experiments
                (name, notes, status, stage, source_server_uuid, source_name, node_uuid, node_name,
                    created_by, created_by_name, plan, heartbeat, created, expires)
            VALUES ($1, $2, 'creating', 'preparing', $3, $4, $5, $6, $7, $8, $9, $10, $10, $11)
            RETURNING *",
        )
        .bind(options.name)
        .bind(options.notes)
        .bind(options.source.uuid)
        .bind(options.source.name.as_str())
        .bind(options.node.uuid)
        .bind(options.node.name.as_str())
        .bind(options.created_by)
        .bind(options.created_by_name)
        .bind(Json(options.plan))
        .bind(now)
        .bind(options.expires)
        .fetch_one(&mut *transaction)
        .await?;
        transaction.commit().await?;

        Ok(Some(experiment))
    }

    pub async fn set_server(
        &self,
        database: &Database,
        server_uuid: uuid::Uuid,
        port_map: &[PortMapping],
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE server_experiments SET server_uuid = $2, port_map = $3 WHERE uuid = $1",
        )
        .bind(self.uuid)
        .bind(server_uuid)
        .bind(Json(port_map))
        .execute(database.write())
        .await?;

        Ok(())
    }

    /// Records that the creation job is alive. Returns whether it was cancelled, or nothing when
    /// the experiment is no longer being created and the job lost its claim on it.
    pub async fn beat(
        &self,
        database: &Database,
        stage: &str,
        progress: Option<(i64, i64)>,
    ) -> Result<Option<bool>, sqlx::Error> {
        let (bytes, total) = progress.unwrap_or_default();
        sqlx::query_scalar(
            "UPDATE server_experiments
            SET stage = $2, progress_bytes = $3, progress_total = $4, heartbeat = $5
            WHERE uuid = $1 AND status = 'creating'
            RETURNING cancel_requested",
        )
        .bind(self.uuid)
        .bind(stage)
        .bind(bytes)
        .bind(total)
        .bind(now())
        .fetch_optional(database.write())
        .await
    }

    pub async fn finish_creation(
        &self,
        database: &Database,
        findings: &[Finding],
        warnings: &[String],
    ) -> Result<bool, sqlx::Error> {
        let updated = sqlx::query(
            "UPDATE server_experiments
            SET status = 'review', stage = NULL, findings = $2, warnings = $3
            WHERE uuid = $1 AND status = 'creating' AND NOT cancel_requested
                AND server_uuid IS NOT NULL",
        )
        .bind(self.uuid)
        .bind(Json(findings))
        .bind(Json(warnings))
        .execute(database.write())
        .await?
        .rows_affected();

        Ok(updated == 1)
    }

    pub async fn fail(&self, database: &Database, error: &str) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE server_experiments SET status = 'failed', stage = NULL, error = $2
            WHERE uuid = $1 AND status IN ('creating', 'deleting')",
        )
        .bind(self.uuid)
        .bind(error)
        .execute(database.write())
        .await?;

        Ok(())
    }

    /// Moves between two statuses, returning false if something else changed it first.
    pub async fn transition(
        &self,
        database: &Database,
        from: &[ExperimentStatus],
        to: ExperimentStatus,
    ) -> Result<bool, sqlx::Error> {
        let from: Vec<String> = from
            .iter()
            .filter_map(|status| Some(serde_json::to_value(status).ok()?.as_str()?.to_string()))
            .collect();
        let updated = sqlx::query(
            "UPDATE server_experiments
            SET status = $3,
                stage = NULL,
                heartbeat = $4,
                approved = CASE WHEN $3 = 'ready' THEN $4 ELSE approved END,
                ended = CASE WHEN $3 = 'deleted' THEN $4 ELSE ended END
            WHERE uuid = $1 AND status = ANY($2)",
        )
        .bind(self.uuid)
        .bind(from)
        .bind(to)
        .bind(now())
        .execute(database.write())
        .await?
        .rows_affected();

        Ok(updated == 1)
    }

    pub async fn save_findings(
        &self,
        database: &Database,
        findings: &[Finding],
    ) -> Result<(), sqlx::Error> {
        sqlx::query("UPDATE server_experiments SET findings = $2 WHERE uuid = $1")
            .bind(self.uuid)
            .bind(Json(findings))
            .execute(database.write())
            .await?;

        Ok(())
    }

    pub fn is_expired(&self) -> bool {
        self.expired.is_some() || self.expires.is_some_and(|expires| expires <= now())
    }

    /// Turns experiments into API objects, including the live state of their servers.
    pub async fn into_api(
        state: &shared::State,
        experiments: Vec<Self>,
        detailed: bool,
    ) -> Result<Vec<Value>, anyhow::Error> {
        let uuids: Vec<uuid::Uuid> = experiments
            .iter()
            .flat_map(|experiment| [experiment.server_uuid, experiment.source_server_uuid])
            .flatten()
            .collect();
        let servers: Vec<(uuid::Uuid, i32, uuid::Uuid, bool)> = sqlx::query_as(
            "SELECT uuid, uuid_short, node_uuid, suspended FROM servers WHERE uuid = ANY($1)",
        )
        .bind(&uuids)
        .fetch_all(state.database.write())
        .await?;
        let servers: HashMap<_, _> = servers
            .into_iter()
            .map(|(uuid, short, node, suspended)| (uuid, (short, node, suspended)))
            .collect();

        let located = experiments.iter().filter_map(|experiment| {
            let uuid = experiment.server_uuid?;
            Some((uuid, servers.get(&uuid)?.1))
        });
        let states: HashMap<_, _> = if detailed {
            join_all(located.map(|(uuid, node)| async move {
                Some((
                    uuid,
                    crate::node::live_server_state(state, node, uuid).await?,
                ))
            }))
            .await
            .into_iter()
            .flatten()
            .collect()
        } else {
            let nodes: HashSet<uuid::Uuid> = located.map(|(_, node)| node).collect();
            join_all(
                nodes
                    .into_iter()
                    .map(|node| crate::node::server_states(state, node)),
            )
            .await
            .into_iter()
            .flatten()
            .collect()
        };

        Ok(experiments
            .into_iter()
            .map(|experiment| {
                let server = experiment
                    .server_uuid
                    .and_then(|uuid| Some((uuid, servers.get(&uuid)?)));
                let source = experiment
                    .source_server_uuid
                    .and_then(|uuid| Some((uuid, servers.get(&uuid)?)));
                let open_findings = experiment
                    .findings
                    .iter()
                    .filter(|finding| finding.state == crate::review::FindingState::Open)
                    .count();

                let mut value = json!({
                    "uuid": experiment.uuid,
                    "name": experiment.name,
                    "notes": experiment.notes,
                    "status": experiment.status,
                    "stage": experiment.stage,
                    "error": experiment.error,
                    "server": server.map(|(uuid, (short, _, suspended))| json!({
                        "uuid": uuid,
                        "uuid_short": format!("{short:08x}"),
                        "state": states.get(&uuid),
                        "suspended": suspended,
                    })),
                    "source": {
                        "uuid": source.map(|(uuid, _)| uuid),
                        "name": experiment.source_name,
                    },
                    "node": { "uuid": experiment.node_uuid, "name": experiment.node_name },
                    "created_by": experiment.created_by_name,
                    "progress": {
                        "bytes": experiment.progress_bytes,
                        "total": experiment.progress_total,
                    },
                    "cancel_requested": experiment.cancel_requested,
                    "open_findings": open_findings,
                    "verdict": experiment.verdict,
                    "is_expired": experiment.is_expired(),
                    "created": experiment.created.and_utc(),
                    "approved": experiment.approved.map(|date| date.and_utc()),
                    "expires": experiment.expires.map(|date| date.and_utc()),
                    "ended": experiment.ended.map(|date| date.and_utc()),
                });
                if detailed {
                    value["plan"] = json!(experiment.plan);
                    value["ports"] = json!(experiment.port_map);
                    value["findings"] = json!(experiment.findings);
                    value["warnings"] = json!(experiment.warnings);
                    value["conclusion"] = json!(experiment.conclusion);
                }

                value
            })
            .collect())
    }
}
