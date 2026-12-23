use crate::{
    PACKAGE_NAME,
    apply::{self, Application, Editor, Selection},
    compare::{self, Against, Item, Location},
    experiment::{
        CopySource, Experiment, ExperimentStatus, Filter, NewExperiment, Plan, PlanLimits, now,
    },
    jobs, node,
    options::ServerOptions,
    results::{self, Outcome, TestResult},
    review::{
        FindingLocation, FindingState, apply_fixes, merge_findings, scan_file, scan_variable,
    },
    runs::{self, Options, Run},
    settings::ExperimentSettings,
};
use axum::{
    extract::{Path, Query, Request},
    http::StatusCode,
    middleware::Next,
    response::{IntoResponse, Response},
    routing::{get, patch, post},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use shared::{
    GetState, Payload, State,
    models::{
        ByUuid,
        admin_activity::GetAdminActivityLogger,
        node::Node,
        server::Server,
        server_backup::{ServerBackup, ServerBackupKind},
        server_variable::ServerVariable,
        user::{GetPermissionManager, GetUser},
    },
    response::{ApiResponse, ApiResponseResult},
};
use std::{collections::HashMap, time::Duration};
use utoipa_axum::router::OpenApiRouter;
use wings_api::{ServerPowerAction, ServerState};

const MAX_NAME_CHARS: usize = 255;
const MAX_TITLE_CHARS: usize = 200;
const MAX_RESULTS: usize = 200;
const MAX_NOTES_CHARS: usize = 10_000;
const MAX_EXPIRY_DAYS: u32 = 365;
const MIB: u64 = 1024 * 1024;

pub fn router() -> OpenApiRouter<State> {
    OpenApiRouter::new()
        .route("/settings", get(get_settings).put(update_settings))
        .route("/sources/{server}", get(inspect_source))
        .route("/experiments", get(list).post(create))
        .route(
            "/experiments/{experiment}",
            get(show).patch(update).delete(delete),
        )
        .route("/experiments/{experiment}/cancel", post(cancel))
        .route("/experiments/{experiment}/power", post(power))
        .route("/experiments/{experiment}/findings", post(resolve_findings))
        .route("/experiments/{experiment}/rescan", post(rescan))
        .route("/experiments/{experiment}/approve", post(approve))
        .route("/experiments/{experiment}/changes", get(show_changes))
        .route("/experiments/{experiment}/diff", get(show_diff))
        .route("/experiments/{experiment}/revert", post(revert))
        .route(
            "/experiments/{experiment}/apply",
            get(show_candidates).post(apply_changes),
        )
        .route("/experiments/{experiment}/apply/preview", post(preview))
        .route(
            "/experiments/{experiment}/applications",
            get(list_applications),
        )
        .route("/applications/{application}/undo", post(undo_application))
        .route("/experiments/{experiment}/report", get(show_report))
        .route("/runs", get(list_all_runs))
        .route("/runs/{run}", get(show_run).delete(delete_run))
        .route("/runs/{run}/cancel", post(cancel_run))
        .route("/runs/{run}/log", get(show_run_log))
        .route(
            "/experiments/{experiment}/runs",
            get(list_runs).post(start_run),
        )
        .route("/experiments/{experiment}/results", post(add_result))
        .route(
            "/experiments/{experiment}/results/{result}",
            patch(update_result).delete(delete_result),
        )
        .route_layer(axum::middleware::from_fn(require_superuser))
}

/// Guards every route. Roles and API keys never count, whatever permissions they carry.
async fn require_superuser(
    permissions: GetPermissionManager,
    request: Request,
    next: Next,
) -> Response {
    // Later panel versions let API keys pass the first check.
    if !permissions.is_unrestricted_admin() || !permissions.scope().is_session() {
        return ApiResponse::error("only superusers signed in to the panel can use experiments")
            .with_status(StatusCode::FORBIDDEN)
            .into_response();
    }
    if !request.method().is_safe()
        && let Err(response) = permissions.deny_while_impersonating()
    {
        return response.into_response();
    }

    next.run(request).await
}

fn refuse(message: impl Into<String>) -> ApiResponse {
    ApiResponse::error(message.into()).with_status(StatusCode::CONFLICT)
}

fn invalid(message: impl Into<String>) -> ApiResponse {
    ApiResponse::error(message.into())
}

async fn find(state: &State, uuid: uuid::Uuid) -> Result<Experiment, ApiResponse> {
    Experiment::by_uuid(&state.database, uuid)
        .await?
        .ok_or_else(|| {
            ApiResponse::error("experiment not found").with_status(StatusCode::NOT_FOUND)
        })
}

/// The experiment's own server, which is the only one that any route changes.
async fn find_server(state: &State, experiment: &Experiment) -> Result<Server, ApiResponse> {
    let server_uuid = experiment
        .server_uuid
        .filter(|uuid| Some(*uuid) != experiment.source_server_uuid)
        .ok_or_else(|| refuse("The experiment has no server."))?;

    Ok(Server::by_uuid(&state.database, server_uuid).await?)
}

async fn respond(state: &State, uuid: uuid::Uuid) -> ApiResponseResult {
    let experiment = find(state, uuid).await?;
    let results = TestResult::all(&state.database, uuid).await?;
    let mut experiment = Experiment::into_api(state, vec![experiment], true)
        .await?
        .pop()
        .unwrap_or_default();
    experiment["results"] = json!(results);

    ApiResponse::new_serialized(json!({ "experiment": experiment })).ok()
}

async fn load_settings(state: &State) -> Result<ExperimentSettings, ApiResponse> {
    let settings = state.settings.get().await?;

    Ok(*settings.get_extension_settings::<ExperimentSettings>(PACKAGE_NAME)?)
}

async fn get_settings(state: GetState) -> ApiResponseResult {
    ApiResponse::new_serialized(json!({ "settings": load_settings(&state).await? })).ok()
}

async fn update_settings(
    state: GetState,
    activity: GetAdminActivityLogger,
    Payload(settings): Payload<ExperimentSettings>,
) -> ApiResponseResult {
    settings.validate().map_err(invalid)?;

    let mut current = state.settings.get_mut().await?;
    *current.get_mut_extension_settings::<ExperimentSettings>(PACKAGE_NAME)? = settings;
    current.save().await?;
    activity
        .log("experiment:settings.update", json!(settings))
        .await;

    ApiResponse::new_serialized(json!({ "settings": settings })).ok()
}

#[derive(Deserialize)]
struct ListQuery {
    #[serde(default = "first_page")]
    page: i64,
    #[serde(default = "default_per_page")]
    per_page: i64,
    search: Option<String>,
    source: Option<uuid::Uuid>,
    filter: Option<String>,
}

fn first_page() -> i64 {
    1
}

fn default_per_page() -> i64 {
    25
}

async fn list(state: GetState, Query(query): Query<ListQuery>) -> ApiResponseResult {
    let page = query.page.max(1);
    let per_page = query.per_page.clamp(1, 100);
    let filter = match query.filter.as_deref() {
        Some("active") => Filter::Active,
        Some("previous") => Filter::Previous,
        None | Some("all") => Filter::All,
        Some(_) => return Err(invalid("the filter must be active, previous, or all")),
    };
    let search = query
        .search
        .as_deref()
        .map(str::trim)
        .filter(|search| !search.is_empty());

    let (total, experiments) = Experiment::list(
        &state.database,
        query.source,
        search,
        filter,
        page,
        per_page,
    )
    .await?;

    ApiResponse::new_serialized(json!({
        "experiments": {
            "total": total,
            "per_page": per_page,
            "page": page,
            "data": Experiment::into_api(&state, experiments, false).await?,
        }
    }))
    .ok()
}

async fn show(state: GetState, Path(uuid): Path<uuid::Uuid>) -> ApiResponseResult {
    respond(&state, uuid).await
}

/// Why a server cannot be copied at all.
async fn source_problem(state: &State, source: &Server) -> Result<Option<String>, ApiResponse> {
    if Experiment::is_experiment_server(&state.database, source.uuid).await? {
        return Ok(Some("This server already is an experiment.".into()));
    }
    if source.destination_node.is_some() {
        return Ok(Some(
            "This server is being transferred to another node.".into(),
        ));
    }
    if source.status.is_some() {
        return Ok(Some(
            "This server is being installed or restored, or that failed.".into(),
        ));
    }
    if Application::is_active_on(&state.database, source.uuid).await? {
        return Ok(Some(
            "Changes of an experiment are being applied to this server.".into(),
        ));
    }

    Ok(None)
}

#[derive(Serialize)]
struct SourceEntry {
    name: String,
    directory: bool,
    /// Wings only reports folders that hold a noticeable share of the server.
    size: Option<u64>,
    world: bool,
}

struct SourceFiles {
    entries: Vec<SourceEntry>,
    /// Without the trash and files the egg protects, which nodes count but never hand out.
    size: u64,
    /// Wings counts folders every few minutes. Until then, for example after a restart, sizes are
    /// far too low.
    is_measured: bool,
}

async fn read_source_files(state: &State, source: &Server) -> Result<SourceFiles, ApiResponse> {
    let client = node::client(state, source).await?;
    let mut entries = node::list_directory(&client, source.uuid, "/").await?;
    entries.retain(node::is_copyable);
    let sizes = client
        .get_servers_server_files_directory_sizes(
            source.uuid,
            &wings_api::servers_server_files_directory_sizes::get::Query {
                directory: Some("/".into()),
                depth: Some(1),
                ..Default::default()
            },
        )
        .await
        .map_err(|error| node::node_error("measure the server's files", error))?;
    let directory_sizes: HashMap<&str, u64> = sizes
        .children
        .iter()
        .map(|child| (child.name.as_str(), child.size))
        .collect();
    let directories: Vec<String> = entries
        .iter()
        .filter(|entry| entry.directory)
        .map(|entry| entry.name.to_string())
        .collect();
    let worlds = jobs::find_worlds(&client, source.uuid, &directories).await?;

    Ok(SourceFiles {
        // Every folder that was counted is reported, either by itself or as one of the others.
        is_measured: sizes.children.len() as u64 + sizes.other_count >= directories.len() as u64,
        entries: entries
            .into_iter()
            .map(|entry| SourceEntry {
                size: match entry.directory {
                    true => directory_sizes.get(entry.name.as_str()).copied(),
                    false => Some(entry.size),
                },
                world: worlds.iter().any(|world| world == entry.name.as_str()),
                directory: entry.directory,
                name: entry.name.into(),
            })
            .collect(),
        size: sizes.size.saturating_sub(sizes.inaccessible_size),
    })
}

fn is_usable(backup: &ServerBackup) -> bool {
    backup.kind == ServerBackupKind::Server
        && backup.successful
        && backup.completed.is_some()
        && backup.deleting.is_none()
        && backup.deleted.is_none()
}

async fn node_stats(state: &State, node: &Node) -> Option<wings_api::SystemStats> {
    let stats = async {
        let client = node.api_client(&state.database).await?;
        let response = client.get_system_stats().await?;

        Ok::<_, anyhow::Error>(response.stats)
    };

    match tokio::time::timeout(Duration::from_secs(5), stats).await {
        Ok(Ok(stats)) => Some(stats),
        Ok(Err(error)) => {
            tracing::warn!("failed to read stats from node {}: {error:#}", node.uuid);
            None
        }
        Err(_) => None,
    }
}

/// Everything the creation form needs to know about a server.
async fn inspect_source(state: GetState, Path(uuid): Path<uuid::Uuid>) -> ApiResponseResult {
    let source = Server::by_uuid_optional(&state.database, uuid)
        .await?
        .ok_or_else(|| ApiResponse::error("server not found").with_status(StatusCode::NOT_FOUND))?;
    let settings = load_settings(&state).await?;
    let problem = source_problem(&state, &source).await?;
    let live = node::client(&state, &source)
        .await?
        .get_servers_server(source.uuid)
        .await
        .map_err(|error| node::node_error("report the state of the server", error))?;
    let files = read_source_files(&state, &source).await?;

    let (allocations, mounts, databases): (i64, i64, i64) = sqlx::query_as(
        "SELECT
            (SELECT COUNT(*) FROM server_allocations WHERE server_uuid = $1),
            (SELECT COUNT(*) FROM server_mounts WHERE server_uuid = $1),
            (SELECT COUNT(*) FROM server_databases WHERE server_uuid = $1)
                + (SELECT COUNT(*) FROM server_database_instances WHERE server_uuid = $1)",
    )
    .bind(source.uuid)
    .fetch_one(state.database.read())
    .await?;
    // An experiment gets all of its allocations on one address, like the panel does elsewhere.
    let free_allocations: HashMap<uuid::Uuid, i64> = sqlx::query_as(
        "SELECT node_uuid, MAX(free) FROM (
            SELECT node_allocations.node_uuid, COUNT(*) AS free
            FROM node_allocations
            LEFT JOIN server_allocations ON server_allocations.allocation_uuid = node_allocations.uuid
            WHERE server_allocations.uuid IS NULL
            GROUP BY node_allocations.node_uuid, node_allocations.ip
        ) AS addresses GROUP BY node_uuid",
    )
    .fetch_all(state.database.read())
    .await?
    .into_iter()
    .collect();

    let backups: Vec<_> = ServerBackup::all_by_server_uuid(&state.database, source.uuid)
        .await?
        .into_iter()
        .filter(is_usable)
        .map(|backup| {
            json!({
                "uuid": backup.uuid,
                "name": backup.name,
                "bytes": backup.bytes,
                "shared": backup.shared,
                "node_uuid": backup.node.uuid,
                "created": backup.created.and_utc(),
            })
        })
        .collect();

    let nodes = Node::all_with_pagination(&state.database, 1, 100, None)
        .await?
        .data;
    let stats =
        futures_util::future::join_all(nodes.iter().map(|node| node_stats(&state, node))).await;
    let nodes: Vec<_> = nodes
        .iter()
        .zip(stats)
        .map(|(node, stats)| {
            json!({
                "uuid": node.uuid,
                "name": node.name,
                "maintenance": node.maintenance_enabled,
                "free_allocations": free_allocations.get(&node.uuid).copied().unwrap_or(0),
                "disk": stats.as_ref().map(|stats| json!({
                    "used": stats.disk.used, "total": stats.disk.total,
                })),
                "memory": stats.as_ref().map(|stats| json!({
                    "used": stats.memory.used, "total": stats.memory.total,
                })),
            })
        })
        .collect();

    ApiResponse::new_serialized(json!({
        "source": {
            "uuid": source.uuid,
            "name": source.name,
            "node_uuid": source.node.uuid,
            "state": live.state,
            "trash": live.utilization.trash_bytes,
            "problem": problem,
            "allocations": allocations,
            "mounts": mounts,
            "databases": databases,
            "size": files.size,
            "is_measured": files.is_measured,
            "entries": files.entries,
            "backups": backups,
        },
        "nodes": nodes,
        "settings": settings,
    }))
    .ok()
}

#[derive(Deserialize)]
struct CreateRequest {
    source_server: uuid::Uuid,
    name: String,
    #[serde(default)]
    notes: String,
    node_uuid: uuid::Uuid,
    source: CopySource,
    #[serde(default)]
    skip: Vec<String>,
    #[serde(default)]
    fresh_worlds: Vec<String>,
    server: ServerOptions,
    /// 0 keeps the experiment until it is deleted.
    expires_in_days: u32,
    /// Accepts too little reported space, for nodes that keep servers on another disk.
    #[serde(default)]
    ignore_disk_space: bool,
}

fn validate_name(name: &str) -> Result<&str, ApiResponse> {
    let name = name.trim();
    if name.is_empty()
        || name.chars().count() > MAX_NAME_CHARS
        || name.chars().any(char::is_control)
    {
        return Err(invalid(format!(
            "The name must have 1 to {MAX_NAME_CHARS} characters."
        )));
    }

    Ok(name)
}

fn validate_notes(notes: &str) -> Result<(), ApiResponse> {
    if notes.chars().count() > MAX_NOTES_CHARS {
        return Err(invalid(format!(
            "The notes must have at most {MAX_NOTES_CHARS} characters."
        )));
    }

    Ok(())
}

fn expiry(days: u32) -> Result<Option<chrono::NaiveDateTime>, ApiResponse> {
    match days {
        0 => Ok(None),
        1..=MAX_EXPIRY_DAYS => Ok(Some(now() + chrono::Duration::days(days.into()))),
        _ => Err(invalid(format!(
            "An experiment can be kept for at most {MAX_EXPIRY_DAYS} days."
        ))),
    }
}

/// These end up in file paths on the node, so nothing but a plain name is accepted.
fn is_plain_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\', '\0'])
}

async fn create(
    state: GetState,
    user: GetUser,
    activity: GetAdminActivityLogger,
    Payload(data): Payload<CreateRequest>,
) -> ApiResponseResult {
    let name = validate_name(&data.name)?;
    validate_notes(&data.notes)?;
    let expires = expiry(data.expires_in_days)?;
    if !data
        .skip
        .iter()
        .chain(&data.fresh_worlds)
        .all(|name| is_plain_name(name))
    {
        return Err(invalid(
            "Only files and folders at the top level can be selected.",
        ));
    }

    let source = Server::by_uuid_optional(&state.database, data.source_server)
        .await?
        .ok_or_else(|| ApiResponse::error("server not found").with_status(StatusCode::NOT_FOUND))?;
    if let Some(problem) = source_problem(&state, &source).await? {
        return Err(refuse(problem));
    }
    let node = Node::by_uuid_optional(&state.database, data.node_uuid)
        .await?
        .ok_or_else(|| ApiResponse::error("node not found").with_status(StatusCode::NOT_FOUND))?;
    if node.maintenance_enabled {
        return Err(refuse("The node is in maintenance mode."));
    }

    match &data.source {
        CopySource::Files { allow_running } => {
            let client = node::client(&state, &source).await?;
            if !allow_running
                && !matches!(
                    node::server_state(&client, source.uuid).await?,
                    ServerState::Offline
                )
            {
                return Err(refuse(
                    "Stop the original server first, use one of its backups, or allow copying while it runs.",
                ));
            }
        }
        CopySource::Backup { uuid } => {
            let backup = ServerBackup::by_server_uuid_uuid(&state.database, source.uuid, *uuid)
                .await?
                .filter(is_usable)
                .ok_or_else(|| refuse("The backup is not finished, or no longer exists."))?;
            if !backup.shared && backup.node.uuid != node.uuid {
                return Err(refuse(
                    "This backup is stored on its node, so it can only be restored on that node.",
                ));
            }
        }
    }

    if let Err(problem) = data.server.check(&state, &source, &node, name).await {
        return Err(problem.into());
    }

    let files = read_source_files(&state, &source).await?;
    if !files.is_measured && !data.ignore_disk_space {
        return Err(refuse(
            "The original's node has not measured all of its files yet. Try again in a few minutes.",
        ));
    }
    let left_out: u64 = match &data.source {
        CopySource::Files { .. } => files
            .entries
            .iter()
            .filter(|entry| {
                data.skip.contains(&entry.name) || data.fresh_worlds.contains(&entry.name)
            })
            .filter_map(|entry| entry.size)
            .sum(),
        // A backup is restored whole before anything is removed from it.
        CopySource::Backup { .. } => 0,
    };
    let required = files.size.saturating_sub(left_out);
    let disk_limit = u64::try_from(data.server.limits.disk).unwrap_or_default();
    if disk_limit > 0 && disk_limit.saturating_mul(MIB) < required {
        return Err(refuse(format!(
            "The copy needs about {} MiB, which is more than its disk limit.",
            required.div_ceil(MIB)
        )));
    }

    let settings = load_settings(&state).await?;
    let stats = node_stats(&state, &node)
        .await
        .ok_or_else(|| refuse("The node is not answering."))?;
    let reserve = stats.disk.total / 100 * u64::from(settings.disk_reserve_percent);
    let free = stats.disk.total.saturating_sub(stats.disk.used);
    if free < required.saturating_add(reserve) && !data.ignore_disk_space {
        return Err(refuse(format!(
            "{} reports {} MiB of free space, but the copy needs about {} MiB and {} MiB have to stay free.",
            node.name,
            free / MIB,
            required.div_ceil(MIB),
            reserve / MIB,
        )));
    }

    let plan = Plan {
        node_uuid: node.uuid,
        source: data.source,
        skip: data.skip,
        fresh_worlds: data.fresh_worlds,
        limits: PlanLimits {
            memory: data.server.limits.memory,
            cpu: data.server.limits.cpu,
            disk: data.server.limits.disk,
        },
        run_installer: !data.server.skip_installer,
        start_when_unlocked: data.server.start_on_completion,
    };
    let experiment = Experiment::create(
        &state.database,
        NewExperiment {
            name,
            notes: data.notes.trim(),
            source: &source,
            node: &node,
            created_by: user.uuid,
            created_by_name: user.username.as_str(),
            plan: &plan,
            expires,
        },
        settings.max_experiments,
    )
    .await?
    .ok_or_else(|| {
        refuse(format!(
            "There can be at most {} experiments at a time. Delete one first, or raise the limit.",
            settings.max_experiments
        ))
    })?;
    activity
        .log(
            "experiment:create",
            json!({
                "uuid": experiment.uuid,
                "name": experiment.name,
                "source_server_uuid": source.uuid,
                "node_uuid": node.uuid,
                "owner_uuid": data.server.owner_uuid,
                "egg_uuid": data.server.egg_uuid,
                "plan": plan,
            }),
        )
        .await;

    let uuid = experiment.uuid;
    jobs::start_creation(state.0.clone(), experiment, data.server);

    respond(&state, uuid).await
}

#[derive(Deserialize)]
struct UpdateRequest {
    name: Option<String>,
    notes: Option<String>,
    expires_in_days: Option<u32>,
    conclusion: Option<String>,
    /// An empty string takes the verdict back.
    verdict: Option<String>,
}

async fn update(
    state: GetState,
    activity: GetAdminActivityLogger,
    Path(uuid): Path<uuid::Uuid>,
    Payload(data): Payload<UpdateRequest>,
) -> ApiResponseResult {
    let experiment = find(&state, uuid).await?;
    let name = data.name.as_deref().map(validate_name).transpose()?;
    if let Some(notes) = &data.notes {
        validate_notes(notes)?;
    }
    if let Some(conclusion) = &data.conclusion {
        validate_notes(conclusion)?;
    }
    if let Some(verdict) = &data.verdict
        && !matches!(
            verdict.as_str(),
            "" | "success" | "failure" | "inconclusive"
        )
    {
        return Err(invalid("Unknown verdict."));
    }
    let expires = data.expires_in_days.map(expiry).transpose()?;
    if expires.is_some() && experiment.status == ExperimentStatus::Deleted {
        return Err(refuse("The experiment no longer exists."));
    }

    sqlx::query(
        "UPDATE server_experiments
        SET name = COALESCE($2, name),
            notes = COALESCE($3, notes),
            conclusion = COALESCE($4, conclusion),
            verdict = CASE WHEN $5::text IS NULL THEN verdict ELSE NULLIF($5, '') END
        WHERE uuid = $1",
    )
    .bind(uuid)
    .bind(name)
    .bind(data.notes.as_deref().map(str::trim))
    .bind(data.conclusion.as_deref().map(str::trim))
    .bind(data.verdict.as_deref())
    .execute(state.database.write())
    .await?;

    if let Some(expires) = expires {
        sqlx::query("UPDATE server_experiments SET expires = $2, expired = NULL WHERE uuid = $1")
            .bind(uuid)
            .bind(expires)
            .execute(state.database.write())
            .await?;
        if experiment.is_expired() && experiment.status == ExperimentStatus::Ready {
            let server = find_server(&state, &experiment).await?;
            node::set_suspended(&state, server.uuid, false).await?;
        }
    }

    activity
        .log(
            "experiment:update",
            json!({ "uuid": uuid, "name": name, "expires_in_days": data.expires_in_days, "verdict": data.verdict }),
        )
        .await;

    respond(&state, uuid).await
}

async fn cancel(
    state: GetState,
    activity: GetAdminActivityLogger,
    Path(uuid): Path<uuid::Uuid>,
) -> ApiResponseResult {
    let updated = sqlx::query(
        "UPDATE server_experiments SET cancel_requested = true
        WHERE uuid = $1 AND status = 'creating'",
    )
    .bind(uuid)
    .execute(state.database.write())
    .await?
    .rows_affected();
    if updated == 0 {
        return Err(refuse("The experiment is not being created anymore."));
    }
    activity
        .log("experiment:cancel", json!({ "uuid": uuid }))
        .await;

    respond(&state, uuid).await
}

#[derive(Deserialize)]
struct PowerRequest {
    action: ServerPowerAction,
}

async fn power(
    state: GetState,
    activity: GetAdminActivityLogger,
    Path(uuid): Path<uuid::Uuid>,
    Payload(data): Payload<PowerRequest>,
) -> ApiResponseResult {
    let experiment = find(&state, uuid).await?;
    if experiment.status != ExperimentStatus::Ready {
        return Err(refuse("Approve the experiment's review first."));
    }
    refuse_while_testing(&state, uuid).await?;
    if experiment.is_expired()
        && matches!(
            data.action,
            ServerPowerAction::Start | ServerPowerAction::Restart
        )
    {
        return Err(refuse("The experiment expired. Extend it to use it again."));
    }

    let server = find_server(&state, &experiment).await?;
    let client = node::client(&state, &server).await?;
    node::send_power(&client, server.uuid, data.action).await?;
    activity
        .log(
            "experiment:power",
            json!({ "uuid": uuid, "action": data.action }),
        )
        .await;

    ApiResponse::new_serialized(json!({})).ok()
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Resolution {
    /// Replaces the value with its suggestion.
    Fix,
    /// Accepts the value as it is.
    Keep,
    Reopen,
}

#[derive(Deserialize)]
struct FindingsRequest {
    action: Resolution,
    ids: Vec<String>,
}

async fn resolve_findings(
    state: GetState,
    activity: GetAdminActivityLogger,
    Path(uuid): Path<uuid::Uuid>,
    Payload(data): Payload<FindingsRequest>,
) -> ApiResponseResult {
    let experiment = find(&state, uuid).await?;
    if !matches!(
        experiment.status,
        ExperimentStatus::Review | ExperimentStatus::Ready
    ) {
        return Err(refuse("The experiment cannot be reviewed right now."));
    }
    let server = find_server(&state, &experiment).await?;
    let mut findings = experiment.findings.0.clone();
    if !data
        .ids
        .iter()
        .all(|id| findings.iter().any(|finding| finding.id == *id))
    {
        return Err(refuse(
            "The review changed in the meantime. Reload the page.",
        ));
    }

    let mut failed = Vec::new();
    if let Resolution::Fix = data.action {
        let mut targets: Vec<(FindingLocation, String)> = Vec::new();
        for finding in findings
            .iter()
            .filter(|finding| data.ids.contains(&finding.id))
        {
            let target = (finding.location, finding.target.clone());
            if !targets.contains(&target) {
                targets.push(target);
            }
        }

        for (location, target) in targets {
            let (previous, others): (Vec<_>, Vec<_>) = findings
                .into_iter()
                .partition(|finding| finding.location == location && finding.target == target);
            let result = fix_target(
                &state,
                &experiment,
                &server,
                location,
                &target,
                &data.ids,
                previous.clone(),
            )
            .await;
            findings = others;
            findings.extend(match result {
                Ok(updated) => updated,
                Err(error) => {
                    tracing::warn!(experiment = %uuid, "failed to fix {target}: {error:?}");
                    failed.push(target);
                    previous
                }
            });
        }
        findings.sort_by(|a, b| (&a.target, a.line).cmp(&(&b.target, b.line)));
    } else {
        for finding in &mut findings {
            if data.ids.contains(&finding.id) && finding.state != FindingState::Fixed {
                finding.state = match data.action {
                    Resolution::Keep => FindingState::Kept,
                    _ => FindingState::Open,
                };
            }
        }
    }

    experiment.save_findings(&state.database, &findings).await?;
    let changed: Vec<_> = experiment
        .findings
        .iter()
        .filter(|finding| data.ids.contains(&finding.id))
        .map(
            |finding| json!({ "target": finding.target, "line": finding.line, "key": finding.key }),
        )
        .collect();
    activity
        .log(
            "experiment:review.resolve",
            json!({ "uuid": uuid, "action": data.action, "findings": changed, "failed": failed }),
        )
        .await;
    if !failed.is_empty() {
        return Err(refuse(format!(
            "These could not be changed: {}. Scan again to see their current contents.",
            failed.join(", ")
        )));
    }

    respond(&state, uuid).await
}

/// Rewrites values in one file or variable and returns its new findings.
async fn fix_target(
    state: &State,
    experiment: &Experiment,
    server: &Server,
    location: FindingLocation,
    target: &str,
    ids: &[String],
    mut previous: Vec<crate::review::Finding>,
) -> Result<Vec<crate::review::Finding>, anyhow::Error> {
    let ports = &experiment.port_map.0;
    let wanted: Vec<String> = previous
        .iter()
        .filter(|finding| ids.contains(&finding.id) && finding.state != FindingState::Fixed)
        .map(|finding| finding.id.clone())
        .collect();
    let scan = |text: &str| match location {
        FindingLocation::File => scan_file(target, text, ports),
        FindingLocation::Variable => scan_variable(target, text, ports).into_iter().collect(),
    };
    let ensure_found = |fixed: &[String]| match wanted.iter().all(|id| fixed.contains(id)) {
        true => Ok(()),
        false => Err(anyhow::anyhow!("{target} changed since it was reviewed")),
    };

    let text = match location {
        FindingLocation::File => {
            let client = node::client(state, server).await?;
            let text = node::read_text(&client, server.uuid, target)
                .await?
                .ok_or_else(|| anyhow::anyhow!("{target} is no longer a text file"))?;
            let (text, fixed) = apply_fixes(&text, &scan(&text), &wanted);
            ensure_found(&fixed)?;
            node::write_text(&client, server.uuid, target, text.clone()).await?;

            text
        }
        FindingLocation::Variable => {
            let variable = ServerVariable::all_by_server_uuid_egg_uuid(
                &state.database,
                server.uuid,
                server.egg.uuid,
            )
            .await?
            .into_iter()
            .find(|variable| variable.variable.env_variable == target)
            .ok_or_else(|| anyhow::anyhow!("the variable {target} no longer exists"))?;
            let (text, fixed) = apply_fixes(&variable.value, &scan(&variable.value), &wanted);
            ensure_found(&fixed)?;
            ServerVariable::create(&state.database, server.uuid, variable.variable.uuid, &text)
                .await?;
            Server::by_uuid(&state.database, server.uuid)
                .await?
                .sync(state)
                .await?;

            text
        }
    };

    for finding in &mut previous {
        if wanted.contains(&finding.id) {
            finding.state = FindingState::Fixed;
        }
    }

    Ok(merge_findings(
        &previous,
        scan(&text).into_iter().map(|found| found.finding).collect(),
    ))
}

async fn rescan(state: GetState, Path(uuid): Path<uuid::Uuid>) -> ApiResponseResult {
    let experiment = find(&state, uuid).await?;
    if !matches!(
        experiment.status,
        ExperimentStatus::Review | ExperimentStatus::Ready
    ) {
        return Err(refuse("The experiment cannot be reviewed right now."));
    }
    let server = find_server(&state, &experiment).await?;

    let mut warnings = Vec::new();
    let scanned = jobs::scan(&state, &server, &experiment.port_map, &mut warnings).await?;
    experiment
        .save_findings(
            &state.database,
            &merge_findings(&experiment.findings, scanned),
        )
        .await?;
    warnings.retain(|warning| !experiment.warnings.contains(warning));
    if !warnings.is_empty() {
        sqlx::query("UPDATE server_experiments SET warnings = warnings || $2 WHERE uuid = $1")
            .bind(uuid)
            .bind(sqlx::types::Json(warnings))
            .execute(state.database.write())
            .await?;
    }

    respond(&state, uuid).await
}

#[derive(Deserialize)]
struct ApproveRequest {
    #[serde(default)]
    accept_open: bool,
}

async fn approve(
    state: GetState,
    activity: GetAdminActivityLogger,
    Path(uuid): Path<uuid::Uuid>,
    Payload(data): Payload<ApproveRequest>,
) -> ApiResponseResult {
    let experiment = find(&state, uuid).await?;
    let server = find_server(&state, &experiment).await?;
    let open = experiment
        .findings
        .iter()
        .filter(|finding| finding.state == FindingState::Open)
        .count();
    if open > 0 && !data.accept_open {
        return Err(refuse(format!(
            "{open} finding(s) are still open. Resolve them, or confirm that they are safe."
        )));
    }
    if experiment.is_expired() {
        return Err(refuse("The experiment expired. Extend it first."));
    }
    if !experiment
        .transition(
            &state.database,
            &[ExperimentStatus::Review],
            ExperimentStatus::Ready,
        )
        .await?
    {
        return Err(refuse("The experiment is not waiting for approval."));
    }

    if let Err(error) = node::set_suspended(&state, server.uuid, false).await {
        experiment
            .transition(
                &state.database,
                &[ExperimentStatus::Ready],
                ExperimentStatus::Review,
            )
            .await?;
        return Err(error.into());
    }
    activity
        .log(
            "experiment:approve",
            json!({ "uuid": uuid, "open_findings": open }),
        )
        .await;

    if experiment.plan.start_when_unlocked
        && let Err(error) = async {
            let client = node::client(&state, &server).await?;
            node::send_power(&client, server.uuid, ServerPowerAction::Start).await
        }
        .await
    {
        return Err(refuse(format!(
            "The experiment is unlocked, but could not be started. {}",
            jobs::describe(&error)
        )));
    }

    respond(&state, uuid).await
}

/// The experiment and its server, when its files can be looked at.
async fn find_comparable(
    state: &State,
    uuid: uuid::Uuid,
) -> Result<(Experiment, Server), ApiResponse> {
    let experiment = find(state, uuid).await?;
    if !matches!(
        experiment.status,
        ExperimentStatus::Review | ExperimentStatus::Ready
    ) {
        return Err(refuse("The experiment cannot be compared right now."));
    }
    let server = find_server(state, &experiment).await?;

    Ok((experiment, server))
}

async fn show_changes(state: GetState, Path(uuid): Path<uuid::Uuid>) -> ApiResponseResult {
    let experiment = find(&state, uuid).await?;
    // Only the list is left of an experiment that no longer exists.
    let comparison = match experiment.status {
        ExperimentStatus::Deleted => experiment.changes.map(|changes| changes.0),
        _ => {
            let (experiment, server) = find_comparable(&state, uuid).await?;
            Some(compare::compare(&state, &experiment, &server).await?)
        }
    };

    ApiResponse::new_serialized(json!({ "comparison": comparison })).ok()
}

#[derive(Deserialize)]
struct DiffQuery {
    location: Location,
    path: String,
    against: Against,
}

async fn show_diff(
    state: GetState,
    Path(uuid): Path<uuid::Uuid>,
    Query(query): Query<DiffQuery>,
) -> ApiResponseResult {
    let (experiment, server) = find_comparable(&state, uuid).await?;
    let item = Item {
        location: query.location,
        path: query.path,
    };
    let (before, after) =
        compare::versions(&state, &experiment, &server, &item, query.against).await?;

    ApiResponse::new_serialized(json!({ "before": before, "after": after })).ok()
}

#[derive(Deserialize)]
struct RevertRequest {
    items: Vec<Item>,
}

async fn revert(
    state: GetState,
    activity: GetAdminActivityLogger,
    Path(uuid): Path<uuid::Uuid>,
    Payload(data): Payload<RevertRequest>,
) -> ApiResponseResult {
    let (experiment, server) = find_comparable(&state, uuid).await?;
    if data.items.is_empty() {
        return Err(invalid("Select what to revert."));
    }
    refuse_while_testing(&state, uuid).await?;

    // Runs to its end even when the browser disconnects.
    let items = data.items.clone();
    let job = tokio::spawn({
        let state = state.0.clone();
        async move { compare::revert(&state, &experiment, &server, &items).await }
    });
    let failed = job.await??;
    activity
        .log(
            "experiment:revert",
            json!({ "uuid": uuid, "items": data.items, "failed": failed }),
        )
        .await;
    if !failed.is_empty() {
        return Err(refuse(format!(
            "These could not be reverted: {}.",
            failed.join(", ")
        )));
    }

    ApiResponse::new_serialized(json!({})).ok()
}

/// The original of a comparable experiment, which is only changed after a confirmed preview.
async fn find_original(state: &State, experiment: &Experiment) -> Result<Server, ApiResponse> {
    let uuid = experiment
        .source_server_uuid
        .filter(|uuid| Some(*uuid) != experiment.server_uuid)
        .ok_or_else(|| refuse("The original server was deleted."))?;

    Server::by_uuid_optional(&state.database, uuid)
        .await?
        .ok_or_else(|| refuse("The original server was deleted."))
}

async fn show_candidates(state: GetState, Path(uuid): Path<uuid::Uuid>) -> ApiResponseResult {
    let (experiment, server) = find_comparable(&state, uuid).await?;
    let original = find_original(&state, &experiment).await?;
    let problem = match apply::problem(&experiment) {
        Some(problem) => Some(problem.to_string()),
        None => source_problem(&state, &original).await?,
    };
    let candidates = apply::candidates(&state, &experiment, &server, &original).await?;

    ApiResponse::new_serialized(json!({ "problem": problem, "candidates": candidates })).ok()
}

/// Refuses everything that must be settled before changes are previewed or applied.
async fn find_applicable(
    state: &State,
    uuid: uuid::Uuid,
) -> Result<(Experiment, Server, Server), ApiResponse> {
    let (experiment, server) = find_comparable(state, uuid).await?;
    if let Some(problem) = apply::problem(&experiment) {
        return Err(refuse(problem));
    }
    refuse_while_testing(state, uuid).await?;
    let original = find_original(state, &experiment).await?;
    if let Some(problem) = source_problem(state, &original).await? {
        return Err(refuse(problem));
    }

    Ok((experiment, server, original))
}

#[derive(Deserialize)]
struct PreviewRequest {
    files: Vec<Selection>,
}

async fn preview(
    state: GetState,
    Path(uuid): Path<uuid::Uuid>,
    Payload(data): Payload<PreviewRequest>,
) -> ApiResponseResult {
    let (experiment, server, original) = find_applicable(&state, uuid).await?;
    let edits = apply::plan(&state, &experiment, &server, &original, &data.files).await?;
    let client = node::client(&state, &original).await?;
    let is_stopped = matches!(
        node::server_state(&client, original.uuid).await?,
        ServerState::Offline
    );

    ApiResponse::new_serialized(json!({
        "files": apply::describe_edits(&edits),
        "token": apply::token(original.uuid, &edits),
        "server_name": original.name,
        "is_stopped": is_stopped,
    }))
    .ok()
}

#[derive(Deserialize)]
struct ApplyRequest {
    files: Vec<Selection>,
    /// From the preview that was confirmed.
    token: String,
    /// The original's name, entered to confirm.
    name: String,
}

async fn apply_changes(
    state: GetState,
    user: GetUser,
    activity: GetAdminActivityLogger,
    Path(uuid): Path<uuid::Uuid>,
    Payload(data): Payload<ApplyRequest>,
) -> ApiResponseResult {
    let (experiment, server, original) = find_applicable(&state, uuid).await?;
    if data.name.trim() != original.name.trim() {
        return Err(invalid("Enter the original server's name to confirm."));
    }
    let edits = apply::plan(&state, &experiment, &server, &original, &data.files).await?;
    if apply::token(original.uuid, &edits) != data.token {
        return Err(refuse(
            "Something changed since the preview. Look at a new preview before you apply it.",
        ));
    }

    // Runs to its end even when the browser disconnects.
    let paths: Vec<String> = edits.iter().map(|edit| edit.path.clone()).collect();
    let original_uuid = original.uuid;
    let editor = Editor {
        uuid: user.uuid,
        name: user.username.to_string(),
    };
    let job = tokio::spawn({
        let state = state.0.clone();
        async move { apply::apply(&state, &experiment, &original, edits, &editor).await }
    });
    let result = job.await?;
    activity
        .log(
            "experiment:apply",
            json!({
                "uuid": uuid,
                "server_uuid": original_uuid,
                "files": paths,
                "successful": result.is_ok(),
            }),
        )
        .await;

    ApiResponse::new_serialized(json!({ "application": result?.into_api() })).ok()
}

async fn list_applications(state: GetState, Path(uuid): Path<uuid::Uuid>) -> ApiResponseResult {
    let applications: Vec<_> = Application::all(&state.database, uuid)
        .await?
        .into_iter()
        .map(Application::into_api)
        .collect();

    ApiResponse::new_serialized(json!({ "applications": applications })).ok()
}

#[derive(Deserialize)]
struct UndoRequest {
    /// Replaces files that were changed in the same places since then.
    #[serde(default)]
    overwrite: bool,
}

async fn undo_application(
    state: GetState,
    user: GetUser,
    activity: GetAdminActivityLogger,
    Path(uuid): Path<uuid::Uuid>,
    Payload(data): Payload<UndoRequest>,
) -> ApiResponseResult {
    let application = Application::by_uuid(&state.database, uuid)
        .await?
        .ok_or_else(|| {
            ApiResponse::error("application not found").with_status(StatusCode::NOT_FOUND)
        })?;
    if let Some(server_uuid) = application.server_uuid {
        let original = Server::by_uuid(&state.database, server_uuid).await?;
        if let Some(problem) = source_problem(&state, &original).await? {
            return Err(refuse(problem));
        }
    }

    // Runs to its end even when the browser disconnects.
    let editor = Editor {
        uuid: user.uuid,
        name: user.username.to_string(),
    };
    let (experiment_uuid, server_uuid) = (application.experiment_uuid, application.server_uuid);
    let job = tokio::spawn({
        let state = state.0.clone();
        async move { apply::undo(&state, &application, data.overwrite, &editor).await }
    });
    let result = job.await?;
    activity
        .log(
            "experiment:apply.undo",
            json!({
                "uuid": experiment_uuid,
                "application": uuid,
                "server_uuid": server_uuid,
                "overwrite": data.overwrite,
                "successful": result.is_ok(),
            }),
        )
        .await;
    result?;

    ApiResponse::new_serialized(json!({})).ok()
}

async fn show_report(state: GetState, Path(uuid): Path<uuid::Uuid>) -> ApiResponseResult {
    let mut experiment = find(&state, uuid).await?;
    let mut diffs = HashMap::new();
    if matches!(
        experiment.status,
        ExperimentStatus::Review | ExperimentStatus::Ready
    ) {
        let server = find_server(&state, &experiment).await?;
        let comparison = compare::compare(&state, &experiment, &server).await?;
        diffs = compare::diffs(&state, &experiment, &server, &comparison.rows).await?;
        experiment.changes = Some(sqlx::types::Json(comparison));
    }
    let results = TestResult::all(&state.database, uuid).await?;
    let runs = Run::all(&state.database, uuid).await?;
    let applications = Application::all(&state.database, uuid).await?;
    let report = results::report(
        &experiment,
        &results,
        &runs,
        &applications,
        experiment.changes.as_deref(),
        &diffs,
    );

    ApiResponse::new_serialized(json!({ "report": report })).ok()
}

#[derive(Deserialize)]
struct ResultRequest {
    title: String,
    outcome: Outcome,
    #[serde(default)]
    details: String,
}

async fn refuse_while_testing(state: &State, uuid: uuid::Uuid) -> Result<(), ApiResponse> {
    if Run::is_running(&state.database, uuid).await? {
        return Err(refuse("A test is running. Wait for it or cancel it first."));
    }

    Ok(())
}

async fn find_run(state: &State, uuid: uuid::Uuid) -> Result<Run, ApiResponse> {
    Run::by_uuid(&state.database, uuid)
        .await?
        .ok_or_else(|| ApiResponse::error("test not found").with_status(StatusCode::NOT_FOUND))
}

fn respond_with_runs(runs: Vec<Run>) -> ApiResponseResult {
    let runs: Vec<_> = runs.into_iter().map(Run::into_api).collect();

    ApiResponse::new_serialized(json!({ "runs": runs })).ok()
}

async fn list_runs(state: GetState, Path(uuid): Path<uuid::Uuid>) -> ApiResponseResult {
    respond_with_runs(Run::list(&state.database, Some(uuid)).await?)
}

/// The runs of every experiment, to compare them with each other.
async fn list_all_runs(state: GetState) -> ApiResponseResult {
    respond_with_runs(Run::list(&state.database, None).await?)
}

async fn show_run(state: GetState, Path(uuid): Path<uuid::Uuid>) -> ApiResponseResult {
    let run = find_run(&state, uuid).await?;

    ApiResponse::new_serialized(json!({ "run": run.into_api() })).ok()
}

async fn show_run_log(state: GetState, Path(uuid): Path<uuid::Uuid>) -> ApiResponseResult {
    let log = runs::log(&state.database, uuid).await?.ok_or_else(|| {
        ApiResponse::error("this test has no log").with_status(StatusCode::NOT_FOUND)
    })?;

    ApiResponse::new_serialized(json!({ "log": log })).ok()
}

#[derive(Deserialize)]
struct RunRequest {
    name: String,
    #[serde(flatten)]
    options: Options,
}

async fn start_run(
    state: GetState,
    user: GetUser,
    activity: GetAdminActivityLogger,
    Path(uuid): Path<uuid::Uuid>,
    Payload(data): Payload<RunRequest>,
) -> ApiResponseResult {
    let experiment = find(&state, uuid).await?;
    let name = validate_name(&data.name)?;
    data.options.validate().map_err(invalid)?;
    if experiment.status != ExperimentStatus::Ready {
        return Err(refuse("Approve the experiment's review first."));
    }
    if experiment.is_expired() {
        return Err(refuse("The experiment expired. Extend it to use it again."));
    }
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM server_experiment_runs WHERE experiment_uuid = $1",
    )
    .bind(uuid)
    .fetch_one(state.database.write())
    .await?;
    if count >= runs::MAX_RUNS {
        return Err(refuse(format!(
            "An experiment keeps at most {} tests. Delete one first.",
            runs::MAX_RUNS
        )));
    }

    let server = find_server(&state, &experiment).await?;
    let client = node::client(&state, &server).await?;
    if !matches!(
        node::server_state(&client, server.uuid).await?,
        ServerState::Offline
    ) {
        return Err(refuse(
            "Stop the experiment first, so that its start can be tested.",
        ));
    }

    let run = Run::create(&state.database, uuid, name, &data.options, &user.username)
        .await?
        .ok_or_else(|| refuse("A test is already running."))?;
    runs::start(state.0.clone(), experiment, run.clone());
    activity
        .log(
            "experiment:test",
            json!({ "uuid": uuid, "run": run.uuid, "name": run.name, "options": run.options }),
        )
        .await;

    ApiResponse::new_serialized(json!({ "run": run.into_api() })).ok()
}

async fn cancel_run(state: GetState, Path(uuid): Path<uuid::Uuid>) -> ApiResponseResult {
    let cancelled = sqlx::query(
        "UPDATE server_experiment_runs SET cancel_requested = true
        WHERE uuid = $1 AND status = 'running'",
    )
    .bind(uuid)
    .execute(state.database.write())
    .await?;
    if cancelled.rows_affected() == 0 {
        return Err(refuse("This test is not running anymore."));
    }

    ApiResponse::new_serialized(json!({})).ok()
}

async fn delete_run(state: GetState, Path(uuid): Path<uuid::Uuid>) -> ApiResponseResult {
    let deleted =
        sqlx::query("DELETE FROM server_experiment_runs WHERE uuid = $1 AND status <> 'running'")
            .bind(uuid)
            .execute(state.database.write())
            .await?;
    if deleted.rows_affected() == 0 {
        find_run(&state, uuid).await?;
        return Err(refuse("Cancel the test before you delete it."));
    }

    ApiResponse::new_serialized(json!({})).ok()
}

fn validate_result(data: &ResultRequest) -> Result<(), ApiResponse> {
    let length = data.title.trim().chars().count();
    if length == 0 || length > MAX_TITLE_CHARS {
        return Err(invalid(format!(
            "Describe the test in 1 to {MAX_TITLE_CHARS} characters."
        )));
    }

    validate_notes(&data.details)
}

async fn add_result(
    state: GetState,
    user: GetUser,
    Path(uuid): Path<uuid::Uuid>,
    Payload(data): Payload<ResultRequest>,
) -> ApiResponseResult {
    let experiment = find(&state, uuid).await?;
    validate_result(&data)?;
    if TestResult::all(&state.database, uuid).await?.len() >= MAX_RESULTS {
        return Err(refuse(format!(
            "An experiment can have at most {MAX_RESULTS} tests."
        )));
    }

    TestResult::create(
        &state.database,
        experiment.uuid,
        data.title.trim(),
        data.outcome,
        data.details.trim(),
        &user.username,
    )
    .await?;

    respond(&state, uuid).await
}

async fn update_result(
    state: GetState,
    Path((uuid, result)): Path<(uuid::Uuid, uuid::Uuid)>,
    Payload(data): Payload<ResultRequest>,
) -> ApiResponseResult {
    validate_result(&data)?;
    let updated = sqlx::query(
        "UPDATE server_experiment_results SET title = $3, outcome = $4, details = $5
        WHERE uuid = $2 AND experiment_uuid = $1",
    )
    .bind(uuid)
    .bind(result)
    .bind(data.title.trim())
    .bind(data.outcome)
    .bind(data.details.trim())
    .execute(state.database.write())
    .await?
    .rows_affected();
    if updated == 0 {
        return Err(refuse("The test no longer exists."));
    }

    respond(&state, uuid).await
}

async fn delete_result(
    state: GetState,
    Path((uuid, result)): Path<(uuid::Uuid, uuid::Uuid)>,
) -> ApiResponseResult {
    sqlx::query("DELETE FROM server_experiment_results WHERE uuid = $2 AND experiment_uuid = $1")
        .bind(uuid)
        .bind(result)
        .execute(state.database.write())
        .await?;

    respond(&state, uuid).await
}

#[derive(Deserialize)]
struct DeleteRequest {
    /// Has to repeat the experiment's name.
    #[serde(default)]
    name: String,
    #[serde(default)]
    force: bool,
}

async fn delete(
    state: GetState,
    activity: GetAdminActivityLogger,
    Path(uuid): Path<uuid::Uuid>,
    Payload(data): Payload<DeleteRequest>,
) -> ApiResponseResult {
    let experiment = find(&state, uuid).await?;
    if Application::is_active_for(&state.database, uuid).await? {
        return Err(refuse(
            "Changes are being applied to the original. Wait until that is done.",
        ));
    }

    // The server is gone already, so this only removes the entry from the history.
    if experiment.status == ExperimentStatus::Deleted {
        sqlx::query("DELETE FROM server_experiments WHERE uuid = $1 AND status = 'deleted'")
            .bind(uuid)
            .execute(state.database.write())
            .await?;
        activity
            .log(
                "experiment:history.delete",
                json!({ "uuid": uuid, "name": experiment.name }),
            )
            .await;

        return ApiResponse::new_serialized(json!({})).ok();
    }

    if data.name.trim() != experiment.name {
        return Err(invalid("Enter the experiment's name to delete it."));
    }
    // An unreachable node would keep the test waiting, so forcing does not depend on it.
    if !data.force {
        refuse_while_testing(&state, uuid).await?;
    }
    if !experiment
        .transition(
            &state.database,
            &[
                ExperimentStatus::Review,
                ExperimentStatus::Ready,
                ExperimentStatus::Failed,
            ],
            ExperimentStatus::Deleting,
        )
        .await?
    {
        return Err(refuse(
            "The experiment is busy. Cancel its creation first, or wait.",
        ));
    }

    // Runs to its end even when the browser disconnects.
    let job = tokio::spawn({
        let state = state.0.clone();
        let experiment = experiment.clone();
        async move { jobs::delete(&state, &experiment, data.force).await }
    });
    job.await??;
    activity
        .log(
            "experiment:delete",
            json!({
                "uuid": uuid,
                "name": experiment.name,
                "server_uuid": experiment.server_uuid,
                "force": data.force,
            }),
        )
        .await;

    ApiResponse::new_serialized(json!({})).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_names_reach_the_node() {
        assert!(
            ["world", "server.properties", ".env", "my world"]
                .iter()
                .all(|n| is_plain_name(n))
        );
        assert!(
            ["", ".", "..", "a/b", "../x", "a\\b", "a\0"]
                .iter()
                .all(|n| !is_plain_name(n))
        );
    }

    #[test]
    fn names_and_expiry_are_bounded() {
        assert_eq!(
            validate_name("  Create 6 test ").ok(),
            Some("Create 6 test")
        );
        assert!(validate_name(" ").is_err());
        assert!(validate_name(&"a".repeat(MAX_NAME_CHARS + 1)).is_err());
        assert!(expiry(0).is_ok_and(|expires| expires.is_none()));
        assert!(expiry(7).is_ok_and(|expires| expires.is_some()));
        assert!(expiry(MAX_EXPIRY_DAYS + 1).is_err());
    }
}
