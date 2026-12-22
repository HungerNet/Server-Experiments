//! Automatic tests: starts an experiment, watches it, loads chunks, and keeps what the log says.

use crate::{
    console::{self, Console, Reply, Severity, Summary},
    experiment::{Experiment, now},
    jobs, node,
};
use chrono::NaiveDateTime;
use futures_util::FutureExt;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::json;
use shared::{
    database::Database,
    models::{ByUuid, server::Server},
    response::DisplayError,
};
use sqlx::types::Json;
use std::{
    collections::{BTreeSet, HashSet},
    fmt::Write,
    panic::AssertUnwindSafe,
    sync::LazyLock,
    time::{Duration, Instant},
};
use wings_api::{Crash, ServerPowerAction, ServerState, client::WingsClient};

pub const MAX_CHUNKS: usize = 400;
pub const MAX_RADIUS: u32 = 8;
pub const MAX_RUNS: i64 = 30;
/// Minecraft's world border limit, in chunks.
const MAX_COORDINATE: i32 = 1_874_999;

const TICK: Duration = Duration::from_secs(2);
const FAST_TICK: Duration = Duration::from_millis(400);
/// How long the node may be unreachable before the test gives up.
const MAX_SILENCE: Duration = Duration::from_secs(60);
const LOST_AFTER: chrono::Duration = chrono::Duration::minutes(2);
const START_REACTION: Duration = Duration::from_secs(30);
/// Eggs without a matching startup text only report that the server is running.
const RUNNING_WITHOUT_TEXT: Duration = Duration::from_secs(60);
const CHUNK_TIMEOUT: Duration = Duration::from_secs(90);
const STOP_TIMEOUT: Duration = Duration::from_secs(180);
/// A server that hangs will not stop either.
const STOP_TIMEOUT_AFTER_FAILURE: Duration = Duration::from_secs(60);
const CRASH_RECORD_TIMEOUT: Duration = Duration::from_secs(10);
/// Wings restarts a crashed server once, so it has to stay offline for a while.
const STAYS_OFFLINE: Duration = Duration::from_secs(8);
const QUERY_TIMEOUT: Duration = Duration::from_secs(5);
const TAIL_LINES: u64 = 1000;
const MAX_LOG_BYTES: u64 = 32 * 1024 * 1024;
const MAX_CRASH_FILES: usize = 5;

static DIMENSION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9_.\-]{1,64}:[a-z0-9_.\-/]{1,128}$").unwrap());

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum RunStatus {
    Running,
    Passed,
    Failed,
    Cancelled,
}

/// A chunk by its chunk coordinates, not by blocks.
#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub struct Chunk {
    pub dimension: String,
    pub x: i32,
    pub z: i32,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Options {
    #[serde(default)]
    pub chunks: Vec<Chunk>,
    /// Also tests this many chunks around each one.
    #[serde(default)]
    pub radius: u32,
    /// Removes the region files of the chunks first, so that they are generated again.
    #[serde(default)]
    pub regenerate: bool,
    pub watch_minutes: u32,
    pub startup_minutes: u32,
    #[serde(default)]
    pub keep_running: bool,
}

impl Options {
    pub fn validate(&self) -> Result<(), String> {
        if !(1..=60).contains(&self.startup_minutes) {
            return Err("The startup limit must be between 1 and 60 minutes.".into());
        }
        if self.watch_minutes > 120 {
            return Err("The server can be watched for at most 120 minutes.".into());
        }
        if self.radius > MAX_RADIUS {
            return Err(format!("The radius must be at most {MAX_RADIUS} chunks."));
        }
        for chunk in &self.chunks {
            let is_path = chunk
                .dimension
                .split([':', '/'])
                .all(|part| !matches!(part, "" | "." | ".."));
            if !DIMENSION.is_match(&chunk.dimension) || !is_path {
                return Err(
                    "Enter dimensions like minecraft:overworld, in lower case letters.".into(),
                );
            }
            if [chunk.x, chunk.z]
                .iter()
                .any(|value| !(-MAX_COORDINATE..=MAX_COORDINATE).contains(value))
            {
                return Err("These coordinates are outside of the world.".into());
            }
        }
        if self.chunks.len() > MAX_CHUNKS || self.all_chunks().len() > MAX_CHUNKS {
            return Err(format!(
                "A test can load at most {MAX_CHUNKS} chunks. Use fewer coordinates or a smaller radius."
            ));
        }

        Ok(())
    }

    /// Every chunk to test, starting with the ones that were asked for.
    fn all_chunks(&self) -> Vec<Chunk> {
        let radius = self.radius.min(MAX_RADIUS) as i32;
        let mut offsets: Vec<(i32, i32)> = (-radius..=radius)
            .flat_map(|x| (-radius..=radius).map(move |z| (x, z)))
            .collect();
        offsets.sort_by_key(|(x, z)| x.abs().max(z.abs()));

        let mut seen = HashSet::new();
        offsets
            .iter()
            .flat_map(|(x, z)| {
                self.chunks.iter().map(move |chunk| Chunk {
                    dimension: chunk.dimension.clone(),
                    x: (chunk.x + x).clamp(-MAX_COORDINATE, MAX_COORDINATE),
                    z: (chunk.z + z).clamp(-MAX_COORDINATE, MAX_COORDINATE),
                })
            })
            .filter(|chunk| seen.insert(chunk.clone()))
            .collect()
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ChunkResult {
    #[serde(flatten)]
    pub chunk: Chunk,
    /// Missing when the test ended before it was this chunk's turn.
    pub loaded: Option<bool>,
    pub milliseconds: Option<u64>,
    /// Errors that were logged while the chunk was loading.
    pub errors: usize,
    pub message: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Report {
    /// From the start command until the server was ready, so it includes loading the mods.
    pub startup_ms: Option<u64>,
    pub watched_seconds: u64,
    pub memory_peak_bytes: u64,
    pub memory_limit_bytes: u64,
    /// Both of these only cover the time after the startup.
    pub cpu_average: Option<f64>,
    pub cpu_peak: Option<f64>,
    /// Newer versions pause while nobody is online, which makes them look faster than they are.
    pub was_paused: bool,
    pub exit_code: Option<i32>,
    pub crash_files: Vec<String>,
    pub removed_files: usize,
    pub chunks: Vec<ChunkResult>,
    pub errors: usize,
    pub warnings: usize,
    #[serde(flatten)]
    pub summary: Summary,
}

#[derive(Clone, Debug, sqlx::FromRow)]
pub struct Run {
    pub uuid: uuid::Uuid,
    pub experiment_uuid: uuid::Uuid,
    pub experiment_name: String,
    pub name: String,
    pub status: RunStatus,
    pub stage: Option<String>,
    pub error: Option<String>,
    pub options: Json<Options>,
    pub report: Option<Json<Report>>,
    pub created_by_name: String,
    pub created: NaiveDateTime,
    pub finished: Option<NaiveDateTime>,
}

/// Everything but the log, which is only read to download it.
const COLUMNS: &str = "uuid, experiment_uuid, name, status, stage, error, options, report,
    created_by_name, created, finished,
    (SELECT server_experiments.name FROM server_experiments
        WHERE server_experiments.uuid = experiment_uuid) AS experiment_name";
/// The same without the parts of the report that only the page of one test shows.
const SHORT_COLUMNS: &str = "uuid, experiment_uuid, name, status, stage, error, options,
    CASE WHEN report IS NULL THEN NULL
        ELSE report || '{\"issues\": [], \"chunks\": []}'::jsonb END AS report,
    created_by_name, created, finished,
    (SELECT server_experiments.name FROM server_experiments
        WHERE server_experiments.uuid = experiment_uuid) AS experiment_name";

impl Run {
    pub async fn by_uuid(
        database: &Database,
        uuid: uuid::Uuid,
    ) -> Result<Option<Self>, sqlx::Error> {
        sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM server_experiment_runs WHERE uuid = $1"
        )))
        .bind(uuid)
        .fetch_optional(database.write())
        .await
    }

    /// The runs of one experiment with everything in them, for the report.
    pub async fn all(
        database: &Database,
        experiment_uuid: uuid::Uuid,
    ) -> Result<Vec<Self>, sqlx::Error> {
        sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM server_experiment_runs WHERE experiment_uuid = $1
            ORDER BY created, uuid"
        )))
        .bind(experiment_uuid)
        .fetch_all(database.write())
        .await
    }

    /// The latest runs of one experiment, or of all of them.
    pub async fn list(
        database: &Database,
        experiment_uuid: Option<uuid::Uuid>,
    ) -> Result<Vec<Self>, sqlx::Error> {
        sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT {SHORT_COLUMNS} FROM server_experiment_runs
            WHERE $1::uuid IS NULL OR experiment_uuid = $1
            ORDER BY created DESC, uuid LIMIT 500"
        )))
        .bind(experiment_uuid)
        .fetch_all(database.write())
        .await
    }

    pub async fn is_running(
        database: &Database,
        experiment_uuid: uuid::Uuid,
    ) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM server_experiment_runs
                WHERE experiment_uuid = $1 AND status = 'running')",
        )
        .bind(experiment_uuid)
        .fetch_one(database.write())
        .await
    }

    /// Returns nothing when a test is already running or the experiment is not ready anymore.
    pub async fn create(
        database: &Database,
        experiment_uuid: uuid::Uuid,
        name: &str,
        options: &Options,
        created_by_name: &str,
    ) -> Result<Option<Self>, sqlx::Error> {
        sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "INSERT INTO server_experiment_runs
                (experiment_uuid, name, status, stage, options, created_by_name, heartbeat, created)
            SELECT uuid, $2, 'running', 'Preparing', $3, $4, $5, $5
            FROM server_experiments WHERE uuid = $1 AND status = 'ready'
            ON CONFLICT DO NOTHING
            RETURNING {COLUMNS}"
        )))
        .bind(experiment_uuid)
        .bind(name)
        .bind(Json(options))
        .bind(created_by_name)
        .bind(now())
        .fetch_optional(database.write())
        .await
    }

    /// Returns whether the test should stop, or nothing when it was given up already.
    async fn beat(&self, database: &Database, stage: &str) -> Result<Option<bool>, sqlx::Error> {
        sqlx::query_scalar(
            "UPDATE server_experiment_runs SET heartbeat = $2, stage = $3
            WHERE uuid = $1 AND status = 'running' RETURNING cancel_requested",
        )
        .bind(self.uuid)
        .bind(now())
        .bind(stage)
        .fetch_optional(database.write())
        .await
    }

    async fn finish(
        &self,
        database: &Database,
        status: RunStatus,
        error: Option<&str>,
        report: Option<&Report>,
        log: Option<&str>,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE server_experiment_runs
            SET status = $2, error = $3, report = $4, log = $5, stage = NULL, finished = $6
            WHERE uuid = $1 AND status = 'running'",
        )
        .bind(self.uuid)
        .bind(status)
        .bind(error)
        .bind(report.map(Json))
        .bind(log)
        .bind(now())
        .execute(database.write())
        .await?;

        Ok(())
    }

    pub fn into_api(self) -> serde_json::Value {
        json!({
            "uuid": self.uuid,
            "experiment_uuid": self.experiment_uuid,
            "experiment_name": self.experiment_name,
            "name": self.name,
            "status": self.status,
            "stage": self.stage,
            "error": self.error,
            "options": self.options,
            "report": self.report,
            "created_by_name": self.created_by_name,
            "created": self.created.and_utc(),
            "finished": self.finished.map(|finished| finished.and_utc()),
        })
    }
}

enum Halt {
    Cancelled,
    /// The sweep gave the test up already and stopped the server.
    Lost,
    Failed(String),
}

impl From<anyhow::Error> for Halt {
    fn from(error: anyhow::Error) -> Self {
        tracing::warn!("an experiment's test ended early: {error:?}");
        Self::Failed(jobs::describe(&error))
    }
}

impl From<sqlx::Error> for Halt {
    fn from(error: sqlx::Error) -> Self {
        anyhow::Error::from(error).into()
    }
}

struct Usage {
    memory_peak: u64,
    memory_limit: u64,
    cpu: Vec<f64>,
}

struct Runner<'a> {
    state: &'a shared::State,
    run: &'a Run,
    server_uuid: uuid::Uuid,
    client: WingsClient,
    stage: String,
    console: Console,
    /// What the console still showed from an earlier start, on nodes that keep stopped containers.
    old_log: Vec<String>,
    usage: Usage,
    is_ready: bool,
    /// Whether it went offline by itself, after which the node may start it again.
    has_ended: bool,
    known_crashes: Option<HashSet<i64>>,
    crash: Option<Crash>,
    last_contact: Instant,
    report: Report,
}

pub fn start(state: shared::State, experiment: Experiment, run: Run) {
    tokio::spawn(async move {
        let result = AssertUnwindSafe(execute(&state, &experiment, &run))
            .catch_unwind()
            .await
            .unwrap_or_else(|_| Err(anyhow::anyhow!("the test job panicked")));

        if let Err(error) = result {
            tracing::error!(run = %run.uuid, "failed to test an experiment: {error:?}");
            let message = jobs::describe(&error);
            if let Err(error) = run
                .finish(
                    &state.database,
                    RunStatus::Failed,
                    Some(&message),
                    None,
                    None,
                )
                .await
            {
                tracing::error!(run = %run.uuid, "failed to store a test's error: {error:?}");
            }
        }
    });
}

async fn execute(
    state: &shared::State,
    experiment: &Experiment,
    run: &Run,
) -> Result<(), anyhow::Error> {
    let server_uuid = experiment
        .server_uuid
        .filter(|uuid| Some(*uuid) != experiment.source_server_uuid)
        .ok_or_else(|| DisplayError::new("The experiment has no server."))?;
    let server = Server::by_uuid(&state.database, server_uuid).await?;
    let mut runner = Runner {
        state,
        run,
        server_uuid,
        client: node::client(state, &server).await?,
        stage: "Preparing".into(),
        console: Console::default(),
        old_log: Vec::new(),
        usage: Usage {
            memory_peak: 0,
            memory_limit: 0,
            cpu: Vec::new(),
        },
        is_ready: false,
        has_ended: false,
        known_crashes: None,
        crash: None,
        last_contact: Instant::now(),
        report: Report::default(),
    };

    let crash_files = runner.list_crash_files().await;
    let mut halt = runner.test().await.err();
    if matches!(halt, Some(Halt::Lost)) {
        return Ok(());
    }
    if halt.is_some() || !run.options.keep_running {
        let was_stopped = runner.stop(halt.as_ref()).await;
        halt = halt.or(was_stopped.err());
        if matches!(halt, Some(Halt::Lost)) {
            return Ok(());
        }
    }

    runner.conclude(halt, crash_files).await
}

impl Runner<'_> {
    async fn test(&mut self) -> Result<(), Halt> {
        let chunks = self.run.options.all_chunks();
        self.report.chunks = chunks
            .iter()
            .map(|chunk| ChunkResult {
                chunk: chunk.clone(),
                loaded: None,
                milliseconds: None,
                errors: 0,
                message: None,
            })
            .collect();

        self.beat().await?;
        self.known_crashes = self.list_crashes().await.map(|crashes| {
            crashes
                .into_iter()
                .map(|crash| crash.id)
                .collect::<HashSet<_>>()
        });
        if self.run.options.regenerate && !chunks.is_empty() {
            self.remove_regions(&chunks).await?;
        }

        self.start_up().await?;
        for index in 0..chunks.len() {
            self.stage = format!("Loading chunk {} of {}", index + 1, chunks.len());
            self.load_chunk(index).await?;
        }
        self.watch().await?;

        let failed = self
            .report
            .chunks
            .iter()
            .filter(|chunk| chunk.loaded != Some(true))
            .count();
        if failed > 0 {
            return Err(Halt::Failed(format!(
                "{failed} of {} chunks could not be loaded.",
                chunks.len()
            )));
        }

        Ok(())
    }

    async fn beat(&self) -> Result<(), Halt> {
        match self.run.beat(&self.state.database, &self.stage).await? {
            Some(false) => Ok(()),
            Some(true) => Err(Halt::Cancelled),
            None => Err(Halt::Lost),
        }
    }

    /// Returns nothing when the node keeps no crash history, or cannot be reached.
    async fn list_crashes(&self) -> Option<Vec<Crash>> {
        self.client
            .get_servers_server_logs_crashes(self.server_uuid)
            .await
            .ok()
            .map(|response| response.crashes)
    }

    async fn list_crash_files(&self) -> BTreeSet<String> {
        node::list_directory(&self.client, self.server_uuid, "/crash-reports")
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|entry| entry.name.to_string())
            .filter(|name| name.ends_with(".txt"))
            .collect()
    }

    async fn read_log(&self, lines: Option<u64>) -> Result<Vec<String>, anyhow::Error> {
        let query = wings_api::servers_server_logs::get::Query {
            lines,
            ..Default::default()
        };
        let reader = self
            .client
            .get_servers_server_logs(self.server_uuid, &query)
            .await
            .map_err(|error| node::node_error("read the console", error))?;

        Ok(Console::split(
            &node::read_lossy(reader, MAX_LOG_BYTES).await?,
        ))
    }

    async fn follow_log(&mut self) -> Result<(), anyhow::Error> {
        // The end alone is enough later on, but the start of the log may be longer than that.
        let is_first = self.console.position() == 0;
        let lines = self.read_log((!is_first).then_some(TAIL_LINES)).await?;
        if is_first && lines == self.old_log {
            return Ok(());
        }
        if !self.console.append(&lines, is_first) {
            let everything = self.read_log(None).await?;
            self.console.append(&everything, true);
        }

        Ok(())
    }

    /// Updates everything that is known about the server.
    async fn observe(&mut self) -> Result<Option<ServerState>, anyhow::Error> {
        let usage = self
            .client
            .get_servers_server_utilization(self.server_uuid)
            .await
            .map_err(|error| node::node_error("report the server's usage", error))?
            .utilization;
        self.usage.memory_peak = self.usage.memory_peak.max(usage.memory_bytes);
        self.usage.memory_limit = self.usage.memory_limit.max(usage.memory_limit_bytes);
        if self.is_ready && matches!(usage.state, ServerState::Running) {
            self.usage.cpu.push(usage.cpu_absolute);
        }
        self.follow_log().await?;

        if self.crash.is_none()
            && let Some(known) = &self.known_crashes
        {
            self.crash = self
                .list_crashes()
                .await
                .unwrap_or_default()
                .into_iter()
                .find(|crash| !known.contains(&crash.id));
        }

        Ok(Some(usage.state))
    }

    /// Waits, then looks at the server. A node that is briefly gone does not end the test.
    async fn poll(&mut self, wait: Duration) -> Result<Option<ServerState>, Halt> {
        tokio::time::sleep(wait).await;
        self.beat().await?;

        match self.observe().await {
            Ok(state) => {
                self.last_contact = Instant::now();
                Ok(state)
            }
            Err(error) if self.last_contact.elapsed() > MAX_SILENCE => Err(error.into()),
            Err(_) => Ok(None),
        }
    }

    /// Like `poll`, but for the time in which the server has to be online.
    async fn poll_online(&mut self, wait: Duration) -> Result<Option<ServerState>, Halt> {
        let state = self.poll(wait).await?;
        // Starting again means that it was offline for less than a poll takes.
        self.has_ended = self.crash.is_some()
            || matches!(state, Some(ServerState::Offline))
            || self.is_ready && matches!(state, Some(ServerState::Starting));
        if !self.has_ended {
            return Ok(state);
        }

        // The node records a crash only after the server is offline.
        let since = Instant::now();
        while self.crash.is_none()
            && self.known_crashes.is_some()
            && since.elapsed() < CRASH_RECORD_TIMEOUT
        {
            self.poll(TICK / 2).await?;
        }

        Err(Halt::Failed(self.describe_end()))
    }

    fn describe_end(&self) -> String {
        let moment = match (self.is_ready, self.stage.strip_prefix("Loading ")) {
            (false, _) => "while it was starting".to_string(),
            (true, Some(chunk)) => format!("while it was loading {chunk}"),
            (true, None) => "after it had started".to_string(),
        };

        match &self.crash {
            Some(crash) if crash.oom_killed => {
                format!("The server used more memory than it may, so it was stopped {moment}.")
            }
            // Nodes can be set up to treat every unexpected end as a crash.
            Some(crash) if crash.exit_code != 0 => format!(
                "The server crashed {moment} (exit code {}).",
                crash.exit_code
            ),
            _ => format!("The server stopped {moment}."),
        }
    }

    async fn power(&self, action: ServerPowerAction) -> Result<(), anyhow::Error> {
        node::send_power(&self.client, self.server_uuid, action).await
    }

    async fn command(&self, command: String) -> Result<(), anyhow::Error> {
        self.client
            .post_servers_server_commands(
                self.server_uuid,
                &wings_api::servers_server_commands::post::RequestBody {
                    commands: vec![command.into()],
                },
            )
            .await
            .map_err(|error| node::node_error("send a command to the server", error))?;

        Ok(())
    }

    async fn remove_regions(&mut self, chunks: &[Chunk]) -> Result<(), Halt> {
        self.stage = "Removing the old chunks".into();
        self.beat().await?;

        let properties = node::read_text(&self.client, self.server_uuid, "server.properties")
            .await
            .ok()
            .flatten();
        let level = level_name(properties.as_deref().unwrap_or_default());
        let paths: Vec<String> = region_paths(&level, chunks).into_iter().collect();

        for paths in paths.chunks(200) {
            let existing = node::existing_paths(&self.client, self.server_uuid, paths).await?;
            self.report.removed_files += existing.len();
            node::delete_files(&self.client, self.server_uuid, "/", existing).await?;
            self.beat().await?;
        }

        Ok(())
    }

    async fn start_up(&mut self) -> Result<(), Halt> {
        self.stage = "Starting the server".into();
        let limit = Duration::from_secs(u64::from(self.run.options.startup_minutes) * 60);
        let started = Instant::now();
        let mut running_since: Option<Instant> = None;
        let mut has_reacted = false;
        self.old_log = self.read_log(None).await?;
        self.power(ServerPowerAction::Start).await?;

        loop {
            let state = if has_reacted {
                self.poll_online(TICK / 2).await?
            } else {
                self.poll(TICK / 2).await?
            };
            has_reacted |= matches!(
                state,
                Some(ServerState::Starting | ServerState::Running | ServerState::Stopping)
            ) || self.crash.is_some()
                || self.console.position() > 0;

            if self
                .console
                .lines()
                .iter()
                .any(|line| console::is_started(line))
            {
                break;
            }
            match (state, running_since) {
                (Some(ServerState::Running), None) => running_since = Some(Instant::now()),
                (Some(ServerState::Running), Some(since))
                    if since.elapsed() > RUNNING_WITHOUT_TEXT =>
                {
                    break;
                }
                _ => {}
            }
            if !has_reacted && started.elapsed() > START_REACTION {
                return Err(Halt::Failed(
                    "The server did not start, or it stopped right away. Its console may say why."
                        .into(),
                ));
            }
            if started.elapsed() > limit {
                return Err(Halt::Failed(format!(
                    "The server did not finish starting within {} minutes.",
                    self.run.options.startup_minutes
                )));
            }
        }

        self.is_ready = true;
        self.report.startup_ms = Some(started.elapsed().as_millis() as u64);

        Ok(())
    }

    /// Sends a command and waits for the first line that answers it.
    async fn ask<T>(
        &mut self,
        command: String,
        timeout: Duration,
        answer: impl Fn(&str) -> Option<T>,
    ) -> Result<Option<T>, Halt> {
        self.follow_log().await?;
        let position = self.console.position();
        let since = Instant::now();
        self.command(command).await?;

        while since.elapsed() < timeout {
            self.poll_online(FAST_TICK).await?;
            if let Some(found) = self
                .console
                .since(position)
                .iter()
                .find_map(|line| answer(line))
            {
                return Ok(Some(found));
            }
        }

        Ok(None)
    }

    async fn load_chunk(&mut self, index: usize) -> Result<(), Halt> {
        let position = self.console.position();
        let since = Instant::now();
        let outcome = self.ask_for_chunk(index).await;
        let errors = console::summarize(self.console.since(position))
            .issues
            .iter()
            .filter(|issue| issue.severity == Severity::Error)
            .map(|issue| issue.count as usize)
            .sum();

        let result = &mut self.report.chunks[index];
        result.errors = errors;
        match outcome {
            Ok(None) => {
                result.loaded = Some(true);
                result.milliseconds = Some(since.elapsed().as_millis() as u64);
            }
            Ok(Some(message)) => {
                result.loaded = Some(false);
                result.message = Some(message);
            }
            Err(halt) => {
                if let Halt::Failed(message) = &halt {
                    result.loaded = Some(false);
                    result.message = Some(message.clone());
                }
                return Err(halt);
            }
        }

        Ok(())
    }

    /// Returns why the chunk did not load.
    async fn ask_for_chunk(&mut self, index: usize) -> Result<Option<String>, Halt> {
        let Chunk { dimension, x, z } = self.report.chunks[index].chunk.clone();
        let (x, z) = (x * 16, z * 16);
        let timed_out = || {
            Halt::Failed(format!(
                "The server did not finish loading a chunk within {} seconds.",
                CHUNK_TIMEOUT.as_secs()
            ))
        };

        let was_marked = match self
            .ask(
                format!("execute in {dimension} run forceload add {x} {z}"),
                CHUNK_TIMEOUT,
                |line| {
                    console::chunk_reply(line)
                        .filter(|reply| matches!(reply, Reply::Marked(_) | Reply::Refused(_)))
                },
            )
            .await?
        {
            Some(Reply::Marked(is_new)) => is_new,
            Some(Reply::Refused(message)) => return Ok(Some(message)),
            _ => return Err(timed_out()),
        };

        // Marking a chunk does not promise that it is there, so this asks for a block in it.
        let since = Instant::now();
        loop {
            match self
                .ask(
                    format!("execute in {dimension} if block {x} 0 {z} minecraft:air"),
                    CHUNK_TIMEOUT,
                    |line| {
                        console::chunk_reply(line)
                            .filter(|reply| !matches!(reply, Reply::Marked(_)))
                    },
                )
                .await?
            {
                Some(Reply::Loaded) => break,
                Some(Reply::NotLoaded) if since.elapsed() < CHUNK_TIMEOUT => {}
                Some(Reply::Refused(message)) => return Ok(Some(message)),
                _ => return Err(timed_out()),
            }
        }
        if was_marked {
            self.command(format!(
                "execute in {dimension} run forceload remove {x} {z}"
            ))
            .await?;
        }

        Ok(None)
    }

    async fn watch(&mut self) -> Result<(), Halt> {
        self.stage = "Watching the server".into();
        let duration = Duration::from_secs(u64::from(self.run.options.watch_minutes) * 60);
        let since = Instant::now();
        while since.elapsed() < duration {
            self.poll_online(TICK).await?;
            self.report.watched_seconds = since.elapsed().as_secs();
        }

        // Unknown commands only print a line, so nothing has to be known about the version.
        self.stage = "Measuring the tick time".into();
        let loader = console::summarize(self.console.lines()).loader;
        let queries = match loader
            .as_deref()
            .and_then(|loader| loader.split(' ').next())
        {
            Some("Forge") => vec!["tick query", "forge tps"],
            Some("NeoForge") => vec!["tick query", "neoforge tps"],
            _ => vec!["tick query"],
        };
        for query in queries {
            self.ask(query.into(), QUERY_TIMEOUT, |line| {
                ["P99: ", "Overall: ", "Unknown or incomplete command"]
                    .iter()
                    .any(|text| line.contains(text))
                    .then_some(())
            })
            .await?;
        }

        Ok(())
    }

    /// Stops the server. A test that failed only has to make sure that it stays offline.
    async fn stop(&mut self, halt: Option<&Halt>) -> Result<(), Halt> {
        self.stage = "Stopping the server".into();
        // The way it ended is decided already, so cancelling cannot interrupt this anymore.
        let action = match self.has_ended {
            true => ServerPowerAction::Kill,
            false => ServerPowerAction::Stop,
        };
        let has_passed = halt.is_none();
        let timeout = match halt {
            Some(Halt::Failed(_)) => STOP_TIMEOUT_AFTER_FAILURE,
            _ => STOP_TIMEOUT,
        };
        // Not every node keeps a record of crashes, so any failure may have been one.
        let may_restart = matches!(halt, Some(Halt::Failed(_)));
        let since = Instant::now();
        let mut offline_since: Option<Instant> = None;
        let mut was_killed = false;
        let is_offline = matches!(self.observe().await, Ok(Some(ServerState::Offline)));
        if !is_offline {
            self.power(action).await?;
        }

        loop {
            tokio::time::sleep(FAST_TICK).await;
            if self
                .run
                .beat(&self.state.database, &self.stage)
                .await?
                .is_none()
            {
                return Err(Halt::Lost);
            }
            match self.observe().await {
                Ok(Some(ServerState::Offline)) => {
                    let offline_since = *offline_since.get_or_insert_with(Instant::now);
                    if !may_restart || offline_since.elapsed() > STAYS_OFFLINE {
                        break;
                    }
                }
                Ok(_) => {
                    if offline_since.take().is_some() || self.has_ended {
                        let _ = self.power(ServerPowerAction::Kill).await;
                    }
                }
                Err(error) if since.elapsed() > timeout + MAX_SILENCE => {
                    return Err(error.into());
                }
                Err(_) => {}
            }
            if since.elapsed() > timeout && !was_killed {
                was_killed = true;
                let _ = self.power(ServerPowerAction::Kill).await;
            }
        }

        if has_passed && was_killed {
            return Err(Halt::Failed(format!(
                "The server did not stop within {} minutes, so it was killed.",
                STOP_TIMEOUT.as_secs() / 60
            )));
        }
        if has_passed && self.crash.is_some() {
            return Err(Halt::Failed(
                "The server crashed right before it was stopped.".into(),
            ));
        }

        Ok(())
    }

    async fn conclude(
        mut self,
        halt: Option<Halt>,
        known_files: BTreeSet<String>,
    ) -> Result<(), anyhow::Error> {
        if let Some(crash) = &self.crash
            && let Ok(reader) = self
                .client
                .get_servers_server_logs_crashes_crash(self.server_uuid, crash.id)
                .await
            && let Ok(text) = node::read_lossy(reader, MAX_LOG_BYTES).await
        {
            // The log can end in the middle of a line here.
            self.console.complete(Console::split(&format!("{text}\n")));
        }

        let mut reason = None;
        let mut attachments = Vec::new();
        let new_files: Vec<String> = self
            .list_crash_files()
            .await
            .difference(&known_files)
            .take(MAX_CRASH_FILES)
            .map(|name| format!("crash-reports/{name}"))
            .collect();
        for path in &new_files {
            if let Ok(Some(text)) = node::read_text(&self.client, self.server_uuid, path).await {
                reason = reason.or_else(|| console::crash_reason(&text));
                attachments.push(format!("\n---------- {path} ----------"));
                attachments.extend(text.lines().map(console::clean));
            }
        }

        let (mut status, mut error) = match halt {
            None => (RunStatus::Passed, None),
            Some(Halt::Failed(message)) => (RunStatus::Failed, Some(message)),
            Some(Halt::Cancelled | Halt::Lost) => (RunStatus::Cancelled, None),
        };
        if status == RunStatus::Passed && !new_files.is_empty() {
            status = RunStatus::Failed;
            error = Some("The server wrote a crash report.".into());
        }
        if let Some(message) = &mut error {
            if let Some(reason) = reason {
                let _ = write!(message, " {}", console::mask(&[reason]).join(""));
            }
            if let Some(reason) = console::explain(self.console.lines()) {
                let _ = write!(message, " {reason}");
            }
        }

        let console = std::mem::take(&mut self.console);
        let (summary, log) = tokio::task::spawn_blocking(move || {
            let lines = console::mask(&console.into_lines());
            let summary = console::summarize(&lines);
            let mut log = lines.join("\n");
            for line in console::mask(&attachments) {
                log.push('\n');
                log.push_str(&line);
            }

            // Postgres cannot store this character in text.
            (summary, log.replace('\0', ""))
        })
        .await?;

        let count = |severity| {
            summary
                .issues
                .iter()
                .filter(|issue| issue.severity == severity)
                .map(|issue| issue.count as usize)
                .sum()
        };
        let cpu = &self.usage.cpu;
        let report = Report {
            memory_peak_bytes: self.usage.memory_peak,
            memory_limit_bytes: self.usage.memory_limit,
            cpu_average: (!cpu.is_empty()).then(|| cpu.iter().sum::<f64>() / cpu.len() as f64),
            cpu_peak: cpu.iter().copied().reduce(f64::max),
            was_paused: log.contains("Server empty for "),
            exit_code: self.crash.as_ref().map(|crash| crash.exit_code),
            crash_files: new_files,
            errors: count(Severity::Error),
            warnings: count(Severity::Warning),
            summary,
            ..self.report
        };
        self.run
            .finish(
                &self.state.database,
                status,
                error.as_deref(),
                Some(&report),
                Some(&log),
            )
            .await?;

        Ok(())
    }
}

/// Reads `level-name`, but only trusts a plain folder name.
fn level_name(properties: &str) -> String {
    properties
        .lines()
        .filter_map(|line| line.trim().strip_prefix("level-name"))
        .filter_map(|rest| rest.trim_start().strip_prefix('='))
        .map(str::trim)
        .find(|name| {
            !name.is_empty() && !matches!(*name, "." | "..") && !name.contains(['/', '\\', '\0'])
        })
        .unwrap_or("world")
        .to_string()
}

/// Every place where some version or fork of Minecraft may keep the region of a chunk.
fn region_paths(level: &str, chunks: &[Chunk]) -> BTreeSet<String> {
    let mut paths = BTreeSet::new();
    for chunk in chunks {
        let (namespace, name) = chunk
            .dimension
            .split_once(':')
            .unwrap_or(("minecraft", &chunk.dimension));
        let mut folders = vec![format!("{level}/dimensions/{namespace}/{name}")];
        match chunk.dimension.as_str() {
            "minecraft:overworld" => folders.push(level.to_string()),
            "minecraft:the_nether" => {
                folders.extend([format!("{level}/DIM-1"), format!("{level}_nether/DIM-1")])
            }
            "minecraft:the_end" => {
                folders.extend([format!("{level}/DIM1"), format!("{level}_the_end/DIM1")]);
            }
            _ => {}
        }

        for folder in folders {
            for kind in ["region", "entities", "poi"] {
                paths.insert(format!(
                    "{folder}/{kind}/r.{}.{}.mca",
                    chunk.x >> 5,
                    chunk.z >> 5
                ));
            }
        }
    }

    paths
}

/// Ends tests whose panel stopped in the meantime, and stops the servers they had started.
pub async fn recover_lost(state: &shared::State) -> Result<(), anyhow::Error> {
    let lost: Vec<uuid::Uuid> = sqlx::query_scalar(
        "UPDATE server_experiment_runs SET status = 'failed', stage = NULL, finished = $1,
            error = 'The panel stopped while this test was running.'
        WHERE status = 'running' AND heartbeat < $2 RETURNING experiment_uuid",
    )
    .bind(now())
    .bind(now() - LOST_AFTER)
    .fetch_all(state.database.write())
    .await?;

    for experiment_uuid in lost {
        let stopped = async {
            let Some(server_uuid) = Experiment::by_uuid(&state.database, experiment_uuid)
                .await?
                .and_then(|experiment| experiment.server_uuid)
            else {
                return Ok(());
            };
            let server = Server::by_uuid(&state.database, server_uuid).await?;
            let client = node::client(state, &server).await?;

            node::send_power(&client, server_uuid, ServerPowerAction::Stop).await
        };
        if let Err(error) = stopped.await {
            tracing::error!(experiment = %experiment_uuid, "failed to stop a lost test: {error:?}");
        }
    }

    Ok(())
}

/// The log of a finished test, with its secrets hidden already.
pub async fn log(database: &Database, uuid: uuid::Uuid) -> Result<Option<String>, sqlx::Error> {
    let log: Option<Option<String>> =
        sqlx::query_scalar("SELECT log FROM server_experiment_runs WHERE uuid = $1")
            .bind(uuid)
            .fetch_optional(database.write())
            .await?;

    Ok(log.flatten())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(chunks: Vec<Chunk>, radius: u32) -> Options {
        Options {
            chunks,
            radius,
            regenerate: false,
            watch_minutes: 1,
            startup_minutes: 10,
            keep_running: false,
        }
    }

    fn chunk(dimension: &str, x: i32, z: i32) -> Chunk {
        Chunk {
            dimension: dimension.into(),
            x,
            z,
        }
    }

    #[test]
    fn dimensions_cannot_leave_the_world_or_add_commands() {
        for name in ["minecraft:overworld", "terralith:sky/islands", "a.b:c-d_e"] {
            assert!(options(vec![chunk(name, 0, 0)], 0).validate().is_ok());
        }
        for name in [
            "overworld",
            "a:../../..",
            "a:b/..",
            "..:b",
            "a:b\nstop",
            "a:b run stop",
            "a:/b",
            "A:b",
            "",
        ] {
            assert!(options(vec![chunk(name, 0, 0)], 0).validate().is_err());
        }
        assert!(
            options(vec![chunk("a:b", MAX_COORDINATE + 1, 0)], 0)
                .validate()
                .is_err()
        );
    }

    #[test]
    fn chunks_around_a_point_are_added_once() {
        let chunks = options(vec![chunk("a:b", 0, 0), chunk("a:b", 1, 0)], 1).all_chunks();

        assert_eq!(chunks.len(), 12);
        assert_eq!(chunks[..2], [chunk("a:b", 0, 0), chunk("a:b", 1, 0)]);
        let many = options(vec![chunk("a:b", 0, 0), chunk("a:b", 90, 0)], MAX_RADIUS);
        assert!(many.validate().is_err());
    }

    #[test]
    fn regions_are_found_in_every_layout() {
        let paths = region_paths("world", &[chunk("minecraft:the_nether", -1, 32)]);

        assert!(paths.contains("world/DIM-1/region/r.-1.1.mca"));
        assert!(paths.contains("world_nether/DIM-1/poi/r.-1.1.mca"));
        assert!(paths.contains("world/dimensions/minecraft/the_nether/entities/r.-1.1.mca"));
        assert!(!paths.iter().any(|path| path.starts_with("world/region")));
    }

    #[test]
    fn only_plain_level_names_are_used() {
        assert_eq!(level_name("a=b\nlevel-name = My World \n"), "My World");
        assert_eq!(level_name("level-name=../other"), "world");
        assert_eq!(level_name(""), "world");
    }
}
