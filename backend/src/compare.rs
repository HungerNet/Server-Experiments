//! What an experiment changed, compared with the moment it was copied and with its original.

use crate::{
    diff,
    experiment::{Experiment, now},
    jobs, node,
    review::{FindingLocation, reviewed_text},
};
use futures_util::future::join_all;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use shared::{
    models::{ByUuid, UpdatableModel, server::Server, server_variable::ServerVariable},
    response::DisplayError,
};
use sqlx::types::Json;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use wings_api::{ServerState, client::WingsClient};

/// Text that is kept for each experiment. Files beyond this are compared by their hash only.
const MAX_STORED_TEXT: usize = 32 * 1024 * 1024;
const PARALLEL_READS: usize = 8;
const IMAGE: &str = "Docker image";
const STARTUP: &str = "Startup command";

type Files = BTreeMap<String, FileRecord>;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct FileRecord {
    pub size: u64,
    pub hash: String,
}

/// Texts can hold secrets, so they are only stored encrypted.
#[derive(Default, Deserialize, Serialize)]
pub struct Contents {
    pub texts: BTreeMap<String, String>,
    /// The settings the experiment was created with, which a revert goes back to.
    settings: BTreeMap<String, String>,
    /// What the original had at that time. Older experiments always got the same settings.
    #[serde(default)]
    original_settings: Option<BTreeMap<String, String>>,
}

impl Contents {
    fn original_settings(&self) -> &BTreeMap<String, String> {
        self.original_settings.as_ref().unwrap_or(&self.settings)
    }
}

pub struct Baseline {
    pub files: Files,
    pub contents: Contents,
    pub is_complete: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Location {
    Setting,
    File,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Setting,
    Config,
    Mod,
    Datapack,
    Script,
    Other,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Change {
    Added,
    Changed,
    Removed,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Row {
    pub location: Location,
    pub path: String,
    pub kind: Kind,
    /// What the experiment did since it was copied.
    pub change: Option<Change>,
    /// What happened to the original since then.
    pub original_change: Option<Change>,
    pub matches_original: bool,
    pub size: Option<u64>,
    pub is_text: bool,
    pub can_revert: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Comparison {
    pub compared: chrono::DateTime<chrono::Utc>,
    pub rows: Vec<Row>,
    pub warnings: Vec<String>,
    /// Why the original is missing from the comparison.
    pub original_problem: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Against {
    Copy,
    Original,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Item {
    pub location: Location,
    pub path: String,
}

fn error(message: impl Into<String>) -> anyhow::Error {
    DisplayError::new(message.into())
        .with_status(axum::http::StatusCode::CONFLICT)
        .into()
}

fn hash(text: &str) -> String {
    hex::encode(Sha256::digest(text))
}

fn is_archive(path: &str) -> bool {
    [".jar", ".jar.disabled", ".zip"]
        .iter()
        .any(|extension| path.to_ascii_lowercase().ends_with(extension))
}

fn is_text(path: &str, size: u64) -> bool {
    !is_archive(path) && size <= node::MAX_TEXT_BYTES
}

pub fn kind(path: &str) -> Kind {
    let lower = path.to_ascii_lowercase();

    if lower.contains("datapacks/") {
        Kind::Datapack
    } else if is_archive(path) {
        match lower.starts_with("mods/") || lower.starts_with("plugins/") {
            true => Kind::Mod,
            false => Kind::Other,
        }
    } else if [".js", ".ts", ".zs", ".sk", ".lua", ".groovy", ".sh"]
        .iter()
        .any(|extension| lower.ends_with(extension))
    {
        Kind::Script
    } else {
        Kind::Config
    }
}

/// Java rewrites properties files with a new date and order on every start, which is no change.
fn is_same_text(path: &str, a: &str, b: &str) -> bool {
    let entries = |text: &str| -> BTreeSet<String> {
        text.lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .map(str::to_string)
            .collect()
    };

    a == b || (path.ends_with(".properties") && entries(a) == entries(b))
}

fn change<T>(
    before: Option<T>,
    after: Option<T>,
    is_same: impl Fn(T, T) -> bool,
) -> Option<Change> {
    match (before, after) {
        (None, None) => None,
        (None, Some(_)) => Some(Change::Added),
        (Some(_), None) => Some(Change::Removed),
        (Some(before), Some(after)) => (!is_same(before, after)).then_some(Change::Changed),
    }
}

struct Inventory {
    files: Files,
    is_complete: bool,
}

async fn inventory(
    client: &WingsClient,
    server_uuid: uuid::Uuid,
) -> Result<Inventory, anyhow::Error> {
    let directories: Vec<String> = node::list_directory(client, server_uuid, "/")
        .await?
        .into_iter()
        .filter(|entry| entry.directory)
        .map(|entry| entry.name.to_string())
        .collect();
    let worlds = jobs::find_worlds(client, server_uuid, &directories).await?;
    let (found, is_truncated) = node::find_tracked(client, server_uuid, &worlds).await?;
    let mut hashes = node::fingerprints(
        client,
        server_uuid,
        found.iter().map(|(path, _)| path.clone()).collect(),
    )
    .await?;

    Ok(Inventory {
        files: found
            .into_iter()
            .filter_map(|(path, size)| {
                let hash = hashes.remove(&path)?;
                Some((path, FileRecord { size, hash }))
            })
            .collect(),
        is_complete: !is_truncated,
    })
}

async fn settings(
    state: &shared::State,
    server: &Server,
) -> Result<BTreeMap<String, String>, anyhow::Error> {
    let mut settings: BTreeMap<String, String> =
        ServerVariable::all_by_server_uuid_egg_uuid(&state.database, server.uuid, server.egg.uuid)
            .await?
            .into_iter()
            .map(|variable| (variable.variable.env_variable.to_string(), variable.value))
            .collect();
    settings.insert(IMAGE.into(), server.image.to_string());
    settings.insert(STARTUP.into(), server.startup.to_string());

    Ok(settings)
}

/// Remembers the state right after copying, which later comparisons and reverts rely on.
pub async fn capture(
    state: &shared::State,
    experiment: &Experiment,
    source: &Server,
    server: &Server,
) -> Result<Vec<String>, anyhow::Error> {
    let client = node::client(state, server).await?;
    let inventory = inventory(&client, server.uuid).await?;

    let mut stored = 0;
    let paths: Vec<String> = inventory
        .files
        .iter()
        .filter(|(path, file)| {
            is_text(path, file.size) && {
                stored += file.size as usize;
                stored <= MAX_STORED_TEXT
            }
        })
        .map(|(path, _)| path.clone())
        .collect();
    let (texts, _) = node::read_all(&client, server.uuid, paths).await;
    let contents = Contents {
        texts: texts.into_iter().collect(),
        settings: settings(state, server).await?,
        original_settings: Some(settings(state, source).await?),
    };
    let encrypted = state
        .database
        .encrypt(serde_json::to_vec(&contents)?)
        .await?;

    sqlx::query(
        "INSERT INTO server_experiment_baselines
            (experiment_uuid, files, contents, is_complete, created)
        VALUES ($1, $2, $3, $4, $5)
        ON CONFLICT (experiment_uuid) DO NOTHING",
    )
    .bind(experiment.uuid)
    .bind(Json(&inventory.files))
    .bind(encrypted)
    .bind(inventory.is_complete)
    .bind(now())
    .execute(state.database.write())
    .await?;

    let mut warnings = Vec::new();
    if !inventory.is_complete {
        warnings.push(
            "There are too many files to track all of them, so comparisons are incomplete.".into(),
        );
    }
    if stored > MAX_STORED_TEXT {
        warnings.push(
            "There is too much config text to keep all of it, so some files cannot be reverted."
                .into(),
        );
    }

    Ok(warnings)
}

pub async fn load_baseline(
    state: &shared::State,
    experiment: &Experiment,
) -> Result<Baseline, anyhow::Error> {
    let row: Option<(Json<Files>, Vec<u8>, bool)> = sqlx::query_as(
        "SELECT files, contents, is_complete FROM server_experiment_baselines
        WHERE experiment_uuid = $1",
    )
    .bind(experiment.uuid)
    .fetch_optional(state.database.write())
    .await?;
    let Some((files, contents, is_complete)) = row else {
        return Err(error(
            "This experiment was created before changes were tracked. Create a new one to compare it.",
        ));
    };

    Ok(Baseline {
        files: files.0,
        contents: serde_json::from_slice(&state.database.decrypt_raw(contents).await?)?,
        is_complete,
    })
}

/// The text a revert restores, or nothing when the copy did not have the file as text.
pub fn restored_text(experiment: &Experiment, baseline: &Baseline, path: &str) -> Option<String> {
    Some(reviewed_text(
        FindingLocation::File,
        path,
        baseline.contents.texts.get(path)?,
        &experiment.port_map,
        &experiment.findings,
    ))
}

/// One of the baseline's settings with the review's changes.
fn reviewed_setting(
    experiment: &Experiment,
    settings: &BTreeMap<String, String>,
    name: &str,
) -> Option<String> {
    let copied = settings.get(name)?;

    Some(match name {
        IMAGE | STARTUP => copied.clone(),
        _ => reviewed_text(
            FindingLocation::Variable,
            name,
            copied,
            &experiment.port_map,
            &experiment.findings,
        ),
    })
}

struct Original {
    server: Server,
    client: WingsClient,
    inventory: Inventory,
    settings: BTreeMap<String, String>,
}

async fn load_original(
    state: &shared::State,
    experiment: &Experiment,
) -> Result<Original, anyhow::Error> {
    let uuid = experiment
        .source_server_uuid
        .ok_or_else(|| error("The original server was deleted."))?;
    let server = Server::by_uuid(&state.database, uuid).await?;
    let client = node::client(state, &server).await?;

    Ok(Original {
        inventory: inventory(&client, uuid).await?,
        settings: settings(state, &server).await?,
        server,
        client,
    })
}

/// Paths the experiment left out on purpose, which would otherwise look removed.
fn is_left_out(experiment: &Experiment, path: &str) -> bool {
    let top = path.split('/').next().unwrap_or(path);

    experiment
        .plan
        .skip
        .iter()
        .chain(&experiment.plan.fresh_worlds)
        .any(|name| name == top)
}

/// Compares the experiment with its copied state and its original. Both are only read.
pub async fn compare(
    state: &shared::State,
    experiment: &Experiment,
    server: &Server,
) -> Result<Comparison, anyhow::Error> {
    let baseline = load_baseline(state, experiment).await?;
    let client = node::client(state, server).await?;
    let (current, original) = tokio::join!(
        inventory(&client, server.uuid),
        load_original(state, experiment)
    );
    let current = current?;
    let (original, original_problem) = match original {
        Ok(original) => (Some(original), None),
        Err(error) => (
            None,
            Some(match error.downcast_ref::<DisplayError>() {
                Some(_) => jobs::describe(&error),
                None => {
                    tracing::warn!("failed to read an original server: {error:?}");
                    "The original server could not be read.".into()
                }
            }),
        ),
    };

    let is_complete = baseline.is_complete
        && current.is_complete
        && original
            .as_ref()
            .is_none_or(|original| original.inventory.is_complete);
    let mut warnings = Vec::new();
    if !is_complete {
        warnings.push(
            "There are too many files to compare all of them. Added and removed files are not listed."
                .to_string(),
        );
    }

    let restored: HashMap<&String, String> = baseline
        .contents
        .texts
        .keys()
        .filter_map(|path| Some((path, restored_text(experiment, &baseline, path)?)))
        .collect();

    // Properties files need their contents, because their hash changes on every start.
    let properties = |files: &Files| -> Vec<String> {
        files
            .iter()
            .filter(|(path, file)| {
                path.ends_with(".properties")
                    && file.size <= node::MAX_TEXT_BYTES
                    && baseline
                        .files
                        .get(*path)
                        .is_some_and(|copied| copied != *file)
            })
            .map(|(path, _)| path.clone())
            .collect()
    };
    let current_texts: HashMap<String, String> =
        node::read_all(&client, server.uuid, properties(&current.files))
            .await
            .0
            .into_iter()
            .collect();
    let original_texts: HashMap<String, String> = match &original {
        Some(original) => node::read_all(
            &original.client,
            original.server.uuid,
            properties(&original.inventory.files),
        )
        .await
        .0
        .into_iter()
        .collect(),
        None => HashMap::new(),
    };

    let mut rows = Vec::new();
    let none = BTreeMap::new();
    let original_files = original
        .as_ref()
        .map_or(&none, |original| &original.inventory.files);
    let paths: BTreeSet<&String> = baseline
        .files
        .keys()
        .chain(current.files.keys())
        .chain(original_files.keys())
        .collect();
    for path in paths {
        let copied = baseline.files.get(path);
        let now = current.files.get(path);
        let source = original_files.get(path);

        let experiment_change = change(copied, now, |copied, now| match restored.get(path) {
            Some(restored) => {
                hash(restored) == now.hash
                    || current_texts
                        .get(path)
                        .is_some_and(|text| is_same_text(path, restored, text))
            }
            None => copied.hash == now.hash,
        });
        let original_change = match &original {
            Some(_) if copied.is_some() || !is_left_out(experiment, path) => {
                change(copied, source, |copied, source| {
                    copied.hash == source.hash
                        || original_texts.get(path).is_some_and(|text| {
                            baseline
                                .contents
                                .texts
                                .get(path)
                                .is_some_and(|copied| is_same_text(path, copied, text))
                        })
                })
            }
            _ => None,
        };
        let is_listed = |change: &Change| is_complete || *change == Change::Changed;
        let change = experiment_change.filter(is_listed);
        let original_change = original_change.filter(is_listed);
        if change.is_none() && original_change.is_none() {
            continue;
        }

        let size = now.or(copied).or(source).map(|file| file.size);
        rows.push(Row {
            location: Location::File,
            path: path.clone(),
            kind: kind(path),
            change,
            original_change,
            matches_original: now.map(|file| &file.hash) == source.map(|file| &file.hash),
            size,
            is_text: [copied, now, source]
                .into_iter()
                .flatten()
                .all(|file| is_text(path, file.size)),
            can_revert: change.is_some()
                && (copied.is_none()
                    || restored.contains_key(path)
                    // Only text is kept, everything else has to come from the original.
                    || copied.map(|file| &file.hash) == source.map(|file| &file.hash)),
        });
    }

    let current_settings = settings(state, server).await?;
    let original_settings = original.as_ref().map(|original| &original.settings);
    let copied_settings = baseline.contents.original_settings();
    let names: BTreeSet<&String> = copied_settings
        .keys()
        .chain(current_settings.keys())
        .collect();
    for name in names {
        let now = current_settings.get(name);
        let copied = copied_settings.get(name);
        let restored = reviewed_setting(experiment, &baseline.contents.settings, name);
        // Settings can already differ from the original since the experiment was created.
        let experiment_change = change(
            reviewed_setting(experiment, copied_settings, name).as_ref(),
            now,
            |a, b| a == b,
        );
        let original_change = original_settings
            .and_then(|settings| change(copied, settings.get(name), |a, b| a == b));
        if experiment_change.is_none() && original_change.is_none() {
            continue;
        }

        rows.push(Row {
            location: Location::Setting,
            path: name.clone(),
            kind: Kind::Setting,
            change: experiment_change,
            original_change,
            matches_original: original_settings.is_some_and(|settings| settings.get(name) == now),
            size: None,
            is_text: true,
            // A different egg has different variables, which a revert cannot bring back.
            can_revert: experiment_change.is_some()
                && now.is_some()
                && restored.is_some()
                && restored.as_ref() != now,
        });
    }
    rows.sort_by(|a, b| (a.location, &a.path).cmp(&(b.location, &b.path)));

    let comparison = Comparison {
        compared: chrono::Utc::now(),
        rows,
        warnings,
        original_problem,
    };
    // The list outlives the server, so the history can still tell what was tried.
    sqlx::query("UPDATE server_experiments SET changes = $2 WHERE uuid = $1")
        .bind(experiment.uuid)
        .bind(Json(&comparison))
        .execute(state.database.write())
        .await?;

    Ok(comparison)
}

/// Both versions of one item without their secrets.
pub async fn versions(
    state: &shared::State,
    experiment: &Experiment,
    server: &Server,
    item: &Item,
    against: Against,
) -> Result<(String, String), anyhow::Error> {
    let baseline = load_baseline(state, experiment).await?;

    versions_with(state, experiment, server, &baseline, item, against).await
}

async fn versions_with(
    state: &shared::State,
    experiment: &Experiment,
    server: &Server,
    baseline: &Baseline,
    item: &Item,
    against: Against,
) -> Result<(String, String), anyhow::Error> {
    let original = match against {
        Against::Copy => None,
        Against::Original => {
            let uuid = experiment
                .source_server_uuid
                .ok_or_else(|| error("The original server was deleted."))?;
            Some(Server::by_uuid(&state.database, uuid).await?)
        }
    };

    if item.location == Location::Setting {
        let before = match &original {
            Some(original) => settings(state, original).await?.remove(&item.path),
            None => reviewed_setting(
                experiment,
                baseline.contents.original_settings(),
                &item.path,
            ),
        };
        let after = settings(state, server).await?.remove(&item.path);
        // The name decides whether the value is a secret.
        let line = |value: Option<String>| match value {
            Some(value) if item.path == IMAGE || item.path == STARTUP => value,
            Some(value) => format!("{}={value}", item.path),
            None => String::new(),
        };

        return Ok(diff::mask("startup.env", &line(before), &line(after)));
    }

    let before = match &original {
        Some(original) => read_version(state, original, &item.path).await?,
        None => match baseline.files.contains_key(&item.path) {
            true => restored_text(experiment, baseline, &item.path)
                .ok_or_else(|| error("The copied version of this file was not kept as text."))?,
            false => String::new(),
        },
    };

    Ok(diff::mask(
        &item.path,
        &before,
        &read_version(state, server, &item.path).await?,
    ))
}

/// The current text of a file, empty when it does not exist.
async fn read_version(
    state: &shared::State,
    server: &Server,
    path: &str,
) -> Result<String, anyhow::Error> {
    let client = node::client(state, server).await?;
    if node::existing_paths(&client, server.uuid, &[path.to_string()])
        .await?
        .is_empty()
    {
        return Ok(String::new());
    }

    node::read_text(&client, server.uuid, path)
        .await?
        .ok_or_else(|| error("This file is not text, or it is too large to show."))
}

/// Unified diffs of everything the experiment changed, in the order of the rows.
pub async fn diffs(
    state: &shared::State,
    experiment: &Experiment,
    server: &Server,
    rows: &[Row],
) -> Result<HashMap<(Location, String), String>, anyhow::Error> {
    let baseline = load_baseline(state, experiment).await?;
    let items: Vec<Item> = rows
        .iter()
        .filter(|row| row.change.is_some() && row.is_text)
        .map(|row| Item {
            location: row.location,
            path: row.path.clone(),
        })
        .collect();

    let mut diffs = HashMap::new();
    for items in items.chunks(PARALLEL_READS) {
        let versions =
            join_all(items.iter().map(|item| {
                versions_with(state, experiment, server, &baseline, item, Against::Copy)
            }))
            .await;
        for (item, versions) in items.iter().zip(versions) {
            // Files that cannot be shown stay in the list of changes.
            if let Ok((before, after)) = versions {
                diffs.insert(
                    (item.location, item.path.clone()),
                    diff::unified(&before, &after),
                );
            }
        }
    }

    Ok(diffs)
}

/// Puts items back to their copied state, with the review's changes. Returns what could not be.
pub async fn revert(
    state: &shared::State,
    experiment: &Experiment,
    server: &Server,
    items: &[Item],
) -> Result<Vec<String>, anyhow::Error> {
    if Some(server.uuid) == experiment.source_server_uuid {
        return Err(anyhow::anyhow!("a revert may never change the original"));
    }
    let client = node::client(state, server).await?;
    if !matches!(
        node::server_state(&client, server.uuid).await?,
        ServerState::Offline
    ) {
        return Err(error(
            "Stop the experiment first. A running server overwrites its files when it stops.",
        ));
    }

    // Looks at the current state again, because the page can be outdated.
    let comparison = compare(state, experiment, server).await?;
    let baseline = load_baseline(state, experiment).await?;
    let mut failed = Vec::new();
    let mut from_original: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut variables_changed = false;

    for item in items {
        let Some(row) = comparison.rows.iter().find(|row| {
            row.location == item.location && row.path == item.path && row.change.is_some()
        }) else {
            // Someone else reverted it already.
            continue;
        };
        if !row.can_revert {
            failed.push(item.path.clone());
            continue;
        }

        let result = match (item.location, row.change) {
            (Location::Setting, _) => {
                variables_changed = true;
                revert_setting(state, experiment, server, &baseline, &item.path).await
            }
            (Location::File, Some(Change::Added)) => {
                node::delete_files(&client, server.uuid, "/", vec![item.path.clone()]).await
            }
            (Location::File, _) => match restored_text(experiment, &baseline, &item.path) {
                Some(text) => node::write_text(&client, server.uuid, &item.path, text).await,
                None => {
                    let (directory, name) = item.path.rsplit_once('/').unwrap_or(("", &item.path));
                    from_original
                        .entry(format!("/{directory}"))
                        .or_default()
                        .push(name.to_string());
                    Ok(())
                }
            },
        };
        if let Err(error) = result {
            tracing::warn!(experiment = %experiment.uuid, "failed to revert {}: {error:?}", item.path);
            failed.push(item.path.clone());
        }
    }

    if variables_changed {
        Server::by_uuid(&state.database, server.uuid)
            .await?
            .sync(state)
            .await?;
    }
    if !from_original.is_empty() {
        let uuid = experiment
            .source_server_uuid
            .ok_or_else(|| error("The original server was deleted."))?;
        let original = Server::by_uuid(&state.database, uuid).await?;
        for (directory, names) in from_original {
            let paths: Vec<String> = names
                .iter()
                .map(|name| {
                    format!("{directory}/{name}")
                        .trim_start_matches('/')
                        .to_string()
                })
                .collect();
            if let Err(error) = node::copy_files(state, &original, server, &directory, names).await
            {
                tracing::warn!(experiment = %experiment.uuid, "failed to copy files back: {error:?}");
            }

            // The original could have changed between comparing and copying.
            let hashes = node::fingerprints(&client, server.uuid, paths.clone()).await?;
            failed.extend(paths.into_iter().filter(|path| {
                hashes.get(path) != baseline.files.get(path).map(|file| &file.hash)
            }));
        }
    }

    Ok(failed)
}

async fn revert_setting(
    state: &shared::State,
    experiment: &Experiment,
    server: &Server,
    baseline: &Baseline,
    name: &str,
) -> Result<(), anyhow::Error> {
    let value = reviewed_setting(experiment, &baseline.contents.settings, name)
        .ok_or_else(|| anyhow::anyhow!("the copy had no setting {name}"))?;

    if name == IMAGE || name == STARTUP {
        let mut options = shared::models::server::UpdateServerOptions::default();
        match name {
            IMAGE => options.image = Some(value.into()),
            _ => options.startup = Some(value.into()),
        }
        Server::by_uuid(&state.database, server.uuid)
            .await?
            .update(state, options)
            .await?;

        return Ok(());
    }

    let variable =
        ServerVariable::all_by_server_uuid_egg_uuid(&state.database, server.uuid, server.egg.uuid)
            .await?
            .into_iter()
            .find(|variable| variable.variable.env_variable == name)
            .ok_or_else(|| anyhow::anyhow!("the variable {name} no longer exists"))?;
    ServerVariable::create(&state.database, server.uuid, variable.variable.uuid, &value).await?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewritten_properties_are_no_change() {
        let before = "#Minecraft server properties\n#Mon Dec 21\na=1\nb=2\n";

        assert!(is_same_text(
            "server.properties",
            before,
            "#Minecraft server properties\n#Tue Dec 22\nb=2\na=1\n"
        ));
        assert!(!is_same_text("server.properties", before, "a=1\nb=3\n"));
        assert!(!is_same_text("config/a.yml", "# a\nb: 1\n", "b: 1\n"));
    }

    #[test]
    fn files_are_sorted_into_kinds() {
        for (path, expected) in [
            ("mods/create.jar", Kind::Mod),
            ("plugins/Essentials.jar.disabled", Kind::Mod),
            ("plugins/Essentials/config.yml", Kind::Config),
            ("world/datapacks/a/data/x.json", Kind::Datapack),
            ("world/datapacks/a.zip", Kind::Datapack),
            ("kubejs/server_scripts/a.js", Kind::Script),
            ("server.jar", Kind::Other),
        ] {
            assert_eq!(kind(path), expected, "{path}");
        }
    }
}
