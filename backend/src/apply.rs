//! Applies config changes of a successful experiment to its original.
//!
//! This is the only part that writes to an original. It only touches the files that were confirmed
//! in a preview, keeps their previous texts first, and puts everything back if anything fails.

use crate::{
    compare::{self, Baseline, Change, Kind, Location},
    diff,
    experiment::{Experiment, ExperimentStatus, now},
    jobs::describe,
    merge::{self, Part, PartState, PartView, Versions},
    node,
    results::Verdict,
    review::{FindingLocation, reviewed_text},
};
use chrono::NaiveDateTime;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use shared::{
    database::Database,
    models::{ByUuid, server::Server},
    response::DisplayError,
};
use sqlx::types::Json;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use wings_api::{ServerState, client::WingsClient};

const MAX_FILES: usize = 200;
const LOST_AFTER: chrono::Duration = chrono::Duration::minutes(2);
/// Stands for a file that is not text, for example one that was only written in part. Real texts
/// never contain this character.
const NOT_TEXT: &str = "\0";
const PATHS_PER_REQUEST: usize = 500;
const COLUMNS: &str = "uuid, experiment_uuid, server_uuid, status, error, files, created_by_name, \
    undone_by_name, created, undone";

/// Lists of players and consent, which look like configs but are no settings to try out.
const PROTECTED_FILES: [&str; 5] = [
    "ops.json",
    "whitelist.json",
    "banned-players.json",
    "banned-ips.json",
    "eula.txt",
];

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum ApplicationStatus {
    Applying,
    Applied,
    /// Nothing was changed, or everything was put back.
    Failed,
    Undoing,
    Undone,
    /// Some files may have been changed and others not.
    Interrupted,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct AppliedFile {
    pub path: String,
    pub is_new: bool,
    /// Without secrets.
    pub diff: String,
}

#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
pub struct Application {
    pub uuid: uuid::Uuid,
    pub experiment_uuid: uuid::Uuid,
    pub server_uuid: Option<uuid::Uuid>,
    pub status: ApplicationStatus,
    pub error: Option<String>,
    pub files: Json<Vec<AppliedFile>>,
    pub created_by_name: String,
    pub undone_by_name: Option<String>,
    pub created: NaiveDateTime,
    pub undone: Option<NaiveDateTime>,
}

/// The texts of one file. A missing one means that the file does not exist.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Edit {
    pub path: String,
    pub before: Option<String>,
    pub after: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct Selection {
    pub path: String,
    /// What the listed parts belong to, so that they cannot mean something else by now.
    pub version: String,
    pub parts: Vec<usize>,
}

#[derive(Serialize)]
pub struct Candidate {
    pub path: String,
    pub is_new: bool,
    pub version: String,
    pub parts: Vec<PartView>,
}

#[derive(Serialize)]
pub struct Excluded {
    pub location: Location,
    pub path: String,
    pub change: Change,
    pub reason: String,
}

#[derive(Serialize)]
pub struct Candidates {
    pub files: Vec<Candidate>,
    pub excluded: Vec<Excluded>,
    pub warnings: Vec<String>,
}

fn error(message: impl Into<String>) -> anyhow::Error {
    DisplayError::new(message.into())
        .with_status(axum::http::StatusCode::CONFLICT)
        .into()
}

fn digest<'a>(texts: impl IntoIterator<Item = Option<&'a str>>) -> String {
    let mut hasher = Sha256::new();
    for text in texts {
        // The length keeps neighbouring texts apart.
        hasher.update(
            text.map_or(u64::MAX, |text| text.len() as u64)
                .to_le_bytes(),
        );
        hasher.update(text.unwrap_or_default());
    }

    hex::encode(hasher.finalize())
}

/// Why the experiment may not be applied at all.
pub fn problem(experiment: &Experiment) -> Option<&'static str> {
    if experiment.status != ExperimentStatus::Ready {
        return Some("Only a reviewed experiment can be applied.");
    }
    if experiment.verdict != Some(Verdict::Success) {
        return Some(
            "Choose \"It works\" on the Results tab first. Only successful experiments can be applied.",
        );
    }

    None
}

fn is_plain_path(path: &str) -> bool {
    !path.contains(['\\', '\0'])
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

fn exclusion(kind: Kind, path: &str) -> Option<&'static str> {
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();

    match kind {
        Kind::Setting => Some("Startup settings are changed on the original's own startup page."),
        Kind::Mod | Kind::Datapack | Kind::Script | Kind::Other => {
            Some("Only configs can be applied. Update this one yourself.")
        }
        Kind::Config if PROTECTED_FILES.contains(&name.as_str()) => {
            Some("This is a list of players or a consent, not a config.")
        }
        Kind::Config if name.ends_with(".secret") => Some("This file only holds a secret."),
        Kind::Config => None,
    }
}

const IN_WORLD: &str = "This is part of a world, and worlds of the original are never changed.";

/// The given paths that are somewhere inside a world.
async fn in_worlds(
    client: &WingsClient,
    server_uuid: uuid::Uuid,
    paths: &[String],
) -> Result<HashSet<String>, anyhow::Error> {
    let parents = |path: &str| -> Vec<String> {
        path.match_indices('/')
            .map(|(end, _)| path[..end].to_string())
            .collect()
    };
    let level_files: Vec<String> = paths
        .iter()
        .flat_map(|path| parents(path))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|directory| format!("{directory}/level.dat"))
        .collect();

    let mut worlds = HashSet::new();
    for files in level_files.chunks(PATHS_PER_REQUEST) {
        worlds.extend(
            node::existing_paths(client, server_uuid, files)
                .await?
                .into_iter()
                .filter_map(|path| Some(path.strip_suffix("/level.dat")?.to_string())),
        );
    }

    Ok(paths
        .iter()
        .filter(|path| parents(path).iter().any(|parent| worlds.contains(parent)))
        .cloned()
        .collect())
}

/// One file on both servers.
struct File {
    path: String,
    copied: Option<String>,
    reviewed: Option<String>,
    isolated: Option<String>,
    experiment: Option<String>,
    original: Option<String>,
    version: String,
    parts: Vec<Part>,
}

impl File {
    fn versions(&self) -> Versions<'_> {
        Versions {
            path: &self.path,
            copied: self.copied.as_deref(),
            reviewed: self.reviewed.as_deref(),
            isolated: self.isolated.as_deref(),
            experiment: self.experiment.as_deref(),
            original: self.original.as_deref(),
        }
    }
}

struct Servers<'a> {
    experiment: (&'a WingsClient, uuid::Uuid),
    original: (&'a WingsClient, uuid::Uuid),
}

/// The current texts of files. Files that do not exist are missing.
async fn read_texts(
    client: &WingsClient,
    server_uuid: uuid::Uuid,
    paths: &[String],
) -> Result<HashMap<String, Result<String, &'static str>>, anyhow::Error> {
    let mut existing = Vec::new();
    for paths in paths.chunks(PATHS_PER_REQUEST) {
        existing.extend(node::existing_paths(client, server_uuid, paths).await?);
    }
    let (texts, unreadable) = node::read_all(client, server_uuid, existing.clone()).await;
    if let Some(path) = unreadable.first() {
        return Err(error(format!("{path} could not be read.")));
    }

    let mut texts: HashMap<_, _> = texts.into_iter().collect();
    Ok(existing
        .into_iter()
        .map(|path| {
            let text = texts
                .remove(&path)
                .ok_or("This file is not text, or it is too large.");
            (path, text)
        })
        .collect())
}

/// Works out what could be applied to each file, or why nothing can.
async fn load_files(
    experiment: &Experiment,
    baseline: &Baseline,
    servers: &Servers<'_>,
    paths: Vec<String>,
) -> Result<Vec<Result<File, (String, String)>>, anyhow::Error> {
    let (tests, originals) = (servers.experiment, servers.original);
    let (test_worlds, original_worlds, mut test_texts, mut original_texts) = tokio::try_join!(
        in_worlds(tests.0, tests.1, &paths),
        in_worlds(originals.0, originals.1, &paths),
        read_texts(tests.0, tests.1, &paths),
        read_texts(originals.0, originals.1, &paths),
    )?;
    let ports: Vec<u16> = experiment
        .port_map
        .iter()
        .filter(|port| port.from != port.to)
        .map(|port| port.to)
        .collect();

    Ok(paths
        .into_iter()
        .map(|path| {
            let result = (|| {
                if test_worlds.contains(&path) || original_worlds.contains(&path) {
                    return Err(IN_WORLD);
                }
                let copied = baseline.contents.texts.get(&path).cloned();
                if copied.is_none() && (baseline.files.contains_key(&path) || !baseline.is_complete)
                {
                    return Err("The copied version of this file was not kept.");
                }
                let mut file = File {
                    reviewed: compare::restored_text(experiment, baseline, &path),
                    isolated: copied.as_deref().map(|copied| {
                        // Without any decisions, everything that is recognized gets replaced.
                        reviewed_text(
                            FindingLocation::File,
                            &path,
                            copied,
                            &experiment.port_map,
                            &[],
                        )
                    }),
                    copied,
                    experiment: test_texts.remove(&path).transpose()?,
                    original: original_texts.remove(&path).transpose()?,
                    version: String::new(),
                    parts: Vec::new(),
                    path: path.clone(),
                };
                file.version = digest([file.experiment.as_deref(), file.original.as_deref()]);
                file.parts = merge::parts(&file.versions(), &ports)?;

                Ok(file)
            })();

            result.map_err(|reason| (path, reason.to_string()))
        })
        .collect())
}

/// Lists everything the experiment changed, with what can be applied. Both servers are only read.
pub async fn candidates(
    state: &shared::State,
    experiment: &Experiment,
    server: &Server,
    original: &Server,
) -> Result<Candidates, anyhow::Error> {
    let comparison = compare::compare(state, experiment, server).await?;
    if let Some(problem) = comparison.original_problem {
        return Err(error(problem));
    }

    let mut excluded = Vec::new();
    let mut changes = BTreeMap::new();
    for row in comparison.rows {
        let Some(change) = row.change else { continue };
        let reason =
            exclusion(row.kind, &row.path).or((!row.is_text).then_some("This file is too large."));
        match reason {
            Some(reason) => excluded.push(Excluded {
                location: row.location,
                path: row.path,
                change,
                reason: reason.into(),
            }),
            None => {
                changes.insert(row.path, change);
            }
        }
    }

    let baseline = compare::load_baseline(state, experiment).await?;
    let (client, original_client) =
        tokio::try_join!(node::client(state, server), node::client(state, original))?;
    let servers = Servers {
        experiment: (&client, server.uuid),
        original: (&original_client, original.uuid),
    };
    let mut files = Vec::new();
    for file in load_files(
        experiment,
        &baseline,
        &servers,
        changes.keys().cloned().collect(),
    )
    .await?
    {
        let (path, reason) = match file {
            Ok(file) if file.parts.iter().any(|part| part.state != PartState::Done) => {
                files.push(Candidate {
                    is_new: file.original.is_none(),
                    parts: merge::view(&file.versions(), &file.parts),
                    version: file.version,
                    path: file.path,
                });
                continue;
            }
            Ok(file) => (file.path, "The original has this change already.".into()),
            Err(problem) => problem,
        };
        excluded.push(Excluded {
            location: Location::File,
            change: changes.get(&path).copied().unwrap_or(Change::Changed),
            path,
            reason,
        });
    }

    Ok(Candidates {
        files,
        excluded,
        warnings: comparison.warnings,
    })
}

/// The exact texts that applying the selection writes.
pub async fn plan(
    state: &shared::State,
    experiment: &Experiment,
    server: &Server,
    original: &Server,
    selections: &[Selection],
) -> Result<Vec<Edit>, anyhow::Error> {
    if selections.is_empty() || selections.iter().any(|file| file.parts.is_empty()) {
        return Err(error("Select what to apply."));
    }
    if selections.len() > MAX_FILES {
        return Err(error(format!("Apply at most {MAX_FILES} files at a time.")));
    }
    let paths: BTreeSet<&String> = selections.iter().map(|file| &file.path).collect();
    if paths.len() != selections.len() {
        return Err(error("A file was selected twice."));
    }
    for path in &paths {
        if !is_plain_path(path) || !node::is_tracked(path) {
            return Err(error(format!("{path} is not a config.")));
        }
        if let Some(reason) = exclusion(compare::kind(path), path) {
            return Err(error(format!("{path} cannot be applied. {reason}")));
        }
    }

    let baseline = compare::load_baseline(state, experiment).await?;
    let (client, original_client) =
        tokio::try_join!(node::client(state, server), node::client(state, original))?;
    let servers = Servers {
        experiment: (&client, server.uuid),
        original: (&original_client, original.uuid),
    };
    let files = load_files(
        experiment,
        &baseline,
        &servers,
        paths.into_iter().cloned().collect(),
    )
    .await?;

    let mut edits = Vec::new();
    for file in files {
        let file =
            file.map_err(|(path, reason)| error(format!("{path} cannot be applied. {reason}")))?;
        let Some(selection) = selections.iter().find(|item| item.path == file.path) else {
            continue;
        };
        if selection.version != file.version {
            return Err(error(format!(
                "{} changed in the meantime. Load the changes again.",
                file.path
            )));
        }

        let after = merge::apply(
            &file.path,
            file.original.as_deref(),
            &file.parts,
            &selection.parts,
        )
        .map_err(error)?;
        if merge::breaks_syntax(
            &file.path,
            file.experiment.as_deref().unwrap_or_default(),
            &after,
        ) {
            return Err(error(format!(
                "{} would not be valid anymore with only these changes. Select more of its changes, or change it by hand.",
                file.path
            )));
        }
        if after.len() as u64 > node::MAX_TEXT_BYTES {
            return Err(error(format!("{} would get too large.", file.path)));
        }
        edits.push(Edit {
            path: file.path,
            before: file.original,
            after: Some(after),
        });
    }

    Ok(edits)
}

/// Identifies exactly these edits, so that nothing else than the preview can be confirmed.
pub fn token(server_uuid: uuid::Uuid, edits: &[Edit]) -> String {
    let server_uuid = server_uuid.to_string();

    digest(
        std::iter::once(Some(server_uuid.as_str())).chain(edits.iter().flat_map(|edit| {
            [
                Some(edit.path.as_str()),
                edit.before.as_deref(),
                edit.after.as_deref(),
            ]
        })),
    )
}

pub fn describe_edits(edits: &[Edit]) -> Vec<AppliedFile> {
    edits
        .iter()
        .map(|edit| {
            let (before, after) = diff::mask(
                &edit.path,
                edit.before.as_deref().unwrap_or_default(),
                edit.after.as_deref().unwrap_or_default(),
            );
            let mut diff = diff::unified(&before, &after);
            if diff.is_empty() {
                diff = "Only line breaks change.\n".into();
            }

            AppliedFile {
                path: edit.path.clone(),
                is_new: edit.before.is_none(),
                diff,
            }
        })
        .collect()
}

impl Application {
    pub async fn all(
        database: &Database,
        experiment_uuid: uuid::Uuid,
    ) -> Result<Vec<Self>, sqlx::Error> {
        sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM server_experiment_applications
            WHERE experiment_uuid = $1 ORDER BY created DESC"
        )))
        .bind(experiment_uuid)
        .fetch_all(database.write())
        .await
    }

    pub async fn by_uuid(
        database: &Database,
        uuid: uuid::Uuid,
    ) -> Result<Option<Self>, sqlx::Error> {
        sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM server_experiment_applications WHERE uuid = $1"
        )))
        .bind(uuid)
        .fetch_optional(database.write())
        .await
    }

    /// Whether the files of this original are being changed right now.
    pub async fn is_active_on(
        database: &Database,
        server_uuid: uuid::Uuid,
    ) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM server_experiment_applications
                WHERE server_uuid = $1 AND status IN ('applying', 'undoing'))",
        )
        .bind(server_uuid)
        .fetch_one(database.write())
        .await
    }

    /// Whether changes of this experiment are being applied or undone right now.
    pub async fn is_active_for(
        database: &Database,
        experiment_uuid: uuid::Uuid,
    ) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM server_experiment_applications
                WHERE experiment_uuid = $1 AND status IN ('applying', 'undoing'))",
        )
        .bind(experiment_uuid)
        .fetch_one(database.write())
        .await
    }

    pub fn into_api(self) -> serde_json::Value {
        serde_json::json!({
            "uuid": self.uuid,
            "has_server": self.server_uuid.is_some(),
            "status": self.status,
            "error": self.error,
            "files": self.files,
            "created_by_name": self.created_by_name,
            "undone_by_name": self.undone_by_name,
            "created": self.created.and_utc(),
            "undone": self.undone.map(|date| date.and_utc()),
        })
    }

    /// Returns false once the application was given up, after which nothing may be written.
    async fn beat(&self, database: &Database) -> Result<bool, sqlx::Error> {
        let updated = sqlx::query(
            "UPDATE server_experiment_applications SET heartbeat = $2
            WHERE uuid = $1 AND status IN ('applying', 'undoing')",
        )
        .bind(self.uuid)
        .bind(now())
        .execute(database.write())
        .await?;

        Ok(updated.rows_affected() == 1)
    }

    async fn finish(
        &self,
        database: &Database,
        status: ApplicationStatus,
        error: Option<&str>,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE server_experiment_applications
            SET status = $2, error = $3, undone = CASE WHEN $2 = 'undone' THEN $4 ELSE undone END
            WHERE uuid = $1 AND status IN ('applying', 'undoing')",
        )
        .bind(self.uuid)
        .bind(status)
        .bind(error)
        .bind(now())
        .execute(database.write())
        .await?;

        Ok(())
    }
}

/// Who changes the original. Wings lists them in the history of each file.
#[derive(Clone)]
pub struct Editor {
    pub uuid: uuid::Uuid,
    pub name: String,
}

struct Failure {
    message: String,
    /// Files that are neither as before nor as planned.
    unclear: Vec<String>,
}

/// Writes files of the original, or puts all of them back.
struct Writer<'a> {
    state: &'a shared::State,
    application: &'a Application,
    client: &'a WingsClient,
    server_uuid: uuid::Uuid,
    editor: &'a Editor,
}

impl Writer<'_> {
    async fn read(&self, path: &str) -> Result<Option<String>, anyhow::Error> {
        let path = path.to_string();

        Ok(
            read_texts(self.client, self.server_uuid, std::slice::from_ref(&path))
                .await?
                .remove(&path)
                .map(|text| text.unwrap_or_else(|_| NOT_TEXT.into())),
        )
    }

    async fn check_is_stopped(&self) -> Result<(), anyhow::Error> {
        match node::server_state(self.client, self.server_uuid).await? {
            ServerState::Offline => Ok(()),
            _ => Err(error(
                "The original server is running. Stop it first, because a running server does not read its configs again and may overwrite them.",
            )),
        }
    }

    async fn put(&self, path: &str, text: Option<&str>) -> Result<(), anyhow::Error> {
        if text == Some(NOT_TEXT) {
            return Err(anyhow::anyhow!(
                "the previous content of {path} is not known"
            ));
        }
        match text {
            Some(text) => {
                node::write_text_as(
                    self.client,
                    self.server_uuid,
                    path,
                    text.to_string(),
                    Some(self.editor.uuid),
                )
                .await?
            }
            None => {
                node::delete_files(self.client, self.server_uuid, "/", vec![path.to_string()])
                    .await?
            }
        }
        if self.read(path).await?.as_deref() != text {
            return Err(error(format!("{path} was not written correctly.")));
        }

        Ok(())
    }

    async fn check(&self, edit: &Edit) -> Result<(), anyhow::Error> {
        if !self.application.beat(&self.state.database).await? {
            return Err(error("This took too long, so it was given up."));
        }
        self.check_is_stopped().await?;
        if self.read(&edit.path).await? != edit.before {
            return Err(error(format!("{} changed in the meantime.", edit.path)));
        }

        Ok(())
    }

    async fn run(&self, edits: &[Edit]) -> Result<(), Failure> {
        let mut written: Vec<&Edit> = Vec::new();
        let mut failed = None;
        for edit in edits {
            if let Err(error) = self.check(edit).await {
                failed = Some(error);
                break;
            }
            written.push(edit);
            if let Err(error) = self.put(&edit.path, edit.after.as_deref()).await {
                failed = Some(error);
                break;
            }
        }
        let Some(error) = failed else { return Ok(()) };
        tracing::warn!(application = %self.application.uuid, "failed to change an original: {error:?}");

        let mut unclear = Vec::new();
        for (index, edit) in written.iter().enumerate().rev() {
            let restored = async {
                let current = self.read(&edit.path).await?;
                if current == edit.before {
                    return Ok(());
                }
                // Only the last file can be half written. Others were changed by someone else.
                if current != edit.after && index + 1 != written.len() {
                    return Err(anyhow::anyhow!("the file was changed by someone else"));
                }

                self.put(&edit.path, edit.before.as_deref()).await
            };
            if let Err(error) = restored.await {
                tracing::error!(application = %self.application.uuid, "failed to put {} back: {error:?}", edit.path);
                unclear.push(edit.path.clone());
            }
        }

        Err(Failure {
            message: describe(&error),
            unclear,
        })
    }
}

/// Keeps the current texts, then writes the new ones.
pub async fn apply(
    state: &shared::State,
    experiment: &Experiment,
    original: &Server,
    edits: Vec<Edit>,
    editor: &Editor,
) -> Result<Application, anyhow::Error> {
    if Some(original.uuid) != experiment.source_server_uuid {
        return Err(anyhow::anyhow!(
            "changes only go to the experiment's original"
        ));
    }
    let client = node::client(state, original).await?;
    let contents = state.database.encrypt(serde_json::to_vec(&edits)?).await?;
    let application: Application = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "INSERT INTO server_experiment_applications
            (experiment_uuid, server_uuid, status, files, contents, created_by_name, heartbeat, created)
        SELECT uuid, source_server_uuid, 'applying', $3, $4, $5, $6, $6
        FROM server_experiments
        WHERE uuid = $1 AND source_server_uuid = $2 AND status = 'ready' AND verdict = 'success'
        ON CONFLICT DO NOTHING
        RETURNING {COLUMNS}"
    )))
    .bind(experiment.uuid)
    .bind(original.uuid)
    .bind(Json(describe_edits(&edits)))
    .bind(contents)
    .bind(&editor.name)
    .bind(now())
    .fetch_optional(state.database.write())
    .await?
    .ok_or_else(|| error("The original is being changed already, or the experiment is not successful anymore."))?;

    let writer = Writer {
        state,
        application: &application,
        client: &client,
        server_uuid: original.uuid,
        editor,
    };
    let result = match is_being_copied(state, original.uuid).await {
        Ok(false) => writer.run(&edits).await,
        Ok(true) => Err(Failure {
            message:
                "The original is being copied for another experiment. Wait until that is done."
                    .into(),
            unclear: Vec::new(),
        }),
        Err(error) => Err(Failure {
            message: describe(&error),
            unclear: Vec::new(),
        }),
    };
    let (status, message) = match &result {
        Ok(()) => (ApplicationStatus::Applied, None),
        Err(failure) if failure.unclear.is_empty() => (
            ApplicationStatus::Failed,
            Some(format!(
                "{} Nothing was changed on the original.",
                failure.message
            )),
        ),
        Err(failure) => (
            ApplicationStatus::Interrupted,
            Some(format!(
                "{} These files could not be put back: {}. Undo this to restore them.",
                failure.message,
                failure.unclear.join(", ")
            )),
        ),
    };
    application
        .finish(&state.database, status, message.as_deref())
        .await?;
    if let Some(message) = message {
        return Err(error(message));
    }

    Application::by_uuid(&state.database, application.uuid)
        .await?
        .ok_or_else(|| anyhow::anyhow!("the application is gone"))
}

async fn is_being_copied(
    state: &shared::State,
    server_uuid: uuid::Uuid,
) -> Result<bool, anyhow::Error> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM server_experiments
            WHERE source_server_uuid = $1 AND status = 'creating')",
    )
    .bind(server_uuid)
    .fetch_one(state.database.write())
    .await?)
}

/// What has to be written to take one edit back, keeping what was changed since then. Fails when
/// that is not clear, unless the kept text should simply replace the file.
fn undo_edit(edit: &Edit, current: Option<String>, overwrite: bool) -> Result<Option<Edit>, ()> {
    if current == edit.before {
        return Ok(None);
    }
    let result = |after: Option<String>| {
        Ok(Some(Edit {
            path: edit.path.clone(),
            before: current.clone(),
            after,
        }))
    };
    if current == edit.after || overwrite {
        return result(edit.before.clone());
    }
    let (Some(before), Some(after), Some(now)) = (&edit.before, &edit.after, &current) else {
        return Err(());
    };
    if now == NOT_TEXT {
        return Err(());
    }

    let versions = Versions {
        path: &edit.path,
        copied: Some(after),
        reviewed: Some(after),
        isolated: Some(after),
        experiment: Some(before),
        original: Some(now),
    };
    let parts = merge::parts(&versions, &[]).map_err(|_| ())?;
    if parts.iter().any(|part| part.state == PartState::Blocked) {
        return Err(());
    }
    let ready: Vec<usize> = (0..parts.len())
        .filter(|index| parts[*index].state == PartState::Ready)
        .collect();
    if ready.is_empty() {
        return Ok(None);
    }

    let text = merge::apply(&edit.path, Some(now), &parts, &ready).map_err(|_| ())?;
    if merge::breaks_syntax(&edit.path, now, &text) {
        return Err(());
    }

    result(Some(text))
}

/// Takes an application back. Files that changed since then are only overwritten when asked to.
pub async fn undo(
    state: &shared::State,
    application: &Application,
    overwrite: bool,
    editor: &Editor,
) -> Result<(), anyhow::Error> {
    let server_uuid = application
        .server_uuid
        .ok_or_else(|| error("The original server was deleted."))?;
    let original = Server::by_uuid(&state.database, server_uuid).await?;
    let client = node::client(state, &original).await?;
    let contents: Vec<u8> =
        sqlx::query_scalar("SELECT contents FROM server_experiment_applications WHERE uuid = $1")
            .bind(application.uuid)
            .fetch_one(state.database.write())
            .await?;
    let kept: Vec<Edit> = serde_json::from_slice(&state.database.decrypt_raw(contents).await?)?;

    let started: Option<bool> = sqlx::query_scalar(
        "UPDATE server_experiment_applications
        SET status = 'undoing', undone_by_name = $2, heartbeat = $3
        WHERE uuid = $1 AND status IN ('applied', 'interrupted')
            AND NOT EXISTS (SELECT 1 FROM server_experiment_applications AS others
                WHERE others.server_uuid = $4 AND others.status IN ('applying', 'undoing'))
        RETURNING true",
    )
    .bind(application.uuid)
    .bind(&editor.name)
    .bind(now())
    .bind(server_uuid)
    .fetch_optional(state.database.write())
    .await?;
    if started.is_none() {
        return Err(error(
            "This was undone already, or the original is being changed right now.",
        ));
    }

    let writer = Writer {
        state,
        application,
        client: &client,
        server_uuid,
        editor,
    };
    let result = async {
        let failure = |message: String| Failure {
            message,
            unclear: Vec::new(),
        };
        if is_being_copied(state, server_uuid)
            .await
            .map_err(|error| failure(describe(&error)))?
        {
            return Err(failure(
                "The original is being copied for another experiment. Wait until that is done."
                    .into(),
            ));
        }

        let mut edits = Vec::new();
        let mut changed = Vec::new();
        for edit in &kept {
            let current = writer
                .read(&edit.path)
                .await
                .map_err(|error| failure(describe(&error)))?;
            match undo_edit(edit, current, overwrite) {
                Ok(edit) => edits.extend(edit),
                Err(()) => changed.push(edit.path.as_str()),
            }
        }
        if !changed.is_empty() {
            return Err(failure(format!(
                "These files were changed in the same places since then: {}. Choose to overwrite them, or change them by hand.",
                changed.join(", ")
            )));
        }

        writer.run(&edits).await
    }
    .await;

    match result {
        Ok(()) => {
            application
                .finish(&state.database, ApplicationStatus::Undone, None)
                .await?;

            Ok(())
        }
        Err(Failure { message, unclear }) => {
            // What this attempt wrote was put back, so the previous status still describes it.
            let (status, stored) = match unclear.is_empty() {
                true => (application.status, application.error.clone()),
                false => (
                    ApplicationStatus::Interrupted,
                    Some(format!(
                        "{message} These files are unclear: {}. Undo this again to restore them.",
                        unclear.join(", ")
                    )),
                ),
            };
            application
                .finish(&state.database, status, stored.as_deref())
                .await?;

            Err(error(
                stored.filter(|_| !unclear.is_empty()).unwrap_or(message),
            ))
        }
    }
}

/// Marks applications that the panel did not finish. Their kept texts can still be restored.
pub async fn recover_lost(state: &shared::State) -> Result<(), anyhow::Error> {
    sqlx::query(
        "UPDATE server_experiment_applications SET status = 'interrupted',
            error = 'The panel stopped while the original was being changed, so only some files may have the new version. Undo this to restore all of them.'
        WHERE status IN ('applying', 'undoing') AND heartbeat < $1",
    )
    .bind(now() - LOST_AFTER)
    .execute(state.database.write())
    .await?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(path: &str, before: Option<&str>, after: Option<&str>) -> Edit {
        Edit {
            path: path.into(),
            before: before.map(Into::into),
            after: after.map(Into::into),
        }
    }

    fn undone(edit: &Edit, current: Option<&str>, overwrite: bool) -> Result<Option<Edit>, ()> {
        undo_edit(edit, current.map(Into::into), overwrite)
    }

    #[test]
    fn only_configs_outside_of_worlds_are_offered() {
        for (path, is_offered) in [
            ("config/create-server.toml", true),
            ("server.properties", true),
            ("plugins/Essentials/config.yml", true),
            ("ops.json", false),
            ("WhiteList.json", false),
            ("eula.txt", false),
            ("config/forwarding.secret", false),
            ("mods/create.jar", false),
            ("kubejs/server_scripts/a.js", false),
            ("world/datapacks/a/data/x.json", false),
        ] {
            assert_eq!(
                exclusion(compare::kind(path), path).is_none(),
                is_offered,
                "{path}"
            );
        }
        for path in [
            "../a.toml",
            "/a.toml",
            "a//b.toml",
            "a/./b.toml",
            "",
            "a\\b.toml",
        ] {
            assert!(!is_plain_path(path), "{path}");
        }
        assert!(is_plain_path("config/a b/ü.toml"));
    }

    #[test]
    fn a_confirmation_only_fits_its_preview() {
        let server = uuid::Uuid::nil();
        let edits = [edit("a", Some("1"), Some("2")), edit("b", None, Some("3"))];
        let confirmed = token(server, &edits);

        assert_eq!(confirmed, token(server, &edits.clone()));
        for other in [
            vec![edits[0].clone()],
            vec![edits[1].clone(), edits[0].clone()],
            vec![
                edit("a", Some("1"), Some("2")),
                edit("b", Some(""), Some("3")),
            ],
            vec![edit("a", Some("12"), Some("")), edit("b", None, Some("3"))],
        ] {
            assert_ne!(confirmed, token(server, &other));
        }
        assert_ne!(confirmed, token(uuid::Uuid::max(), &edits));
    }

    #[test]
    fn undoing_keeps_later_changes() {
        let applied = edit(
            "a.toml",
            Some("a = 1\nb = 1\nc = 1\n"),
            Some("a = 2\nb = 1\nc = 1\n"),
        );

        assert_eq!(
            undone(&applied, Some("a = 1\nb = 1\nc = 1\n"), false),
            Ok(None)
        );
        let result = undone(&applied, Some("a = 2\nb = 1\nc = 5\n"), false)
            .unwrap()
            .unwrap();
        assert_eq!(result.after.as_deref(), Some("a = 1\nb = 1\nc = 5\n"));
        // Changed in the same place, or deleted.
        assert!(undone(&applied, Some("a = 3\nb = 1\nc = 1\n"), false).is_err());
        assert!(undone(&applied, None, false).is_err());
        assert!(undone(&applied, Some(NOT_TEXT), false).is_err());
        for current in [Some("a = 3\n"), Some(NOT_TEXT), None] {
            let result = undone(&applied, current, true).unwrap().unwrap();
            assert_eq!(result.after, applied.before);
        }
    }

    #[test]
    fn undoing_only_deletes_untouched_new_files() {
        let applied = edit("a.toml", None, Some("a = 1\n"));

        assert_eq!(
            undone(&applied, Some("a = 1\n"), false)
                .unwrap()
                .unwrap()
                .after,
            None
        );
        assert_eq!(undone(&applied, None, false), Ok(None));
        assert!(undone(&applied, Some("a = 2\n"), false).is_err());
    }

    #[test]
    fn descriptions_hide_secrets() {
        let files = describe_edits(&[edit(
            "a.toml",
            Some("password = \"hunter2-production\"\na = 1\n"),
            Some("password = \"hunter2-production\"\na = 2\n"),
        )]);

        assert!(files[0].diff.contains("-a = 1\n+a = 2\n"));
        assert!(!files[0].diff.contains("hunter2"));
    }
}
