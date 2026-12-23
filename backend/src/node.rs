//! Everything the extension asks of Wings, the service that runs on each node.

use futures_util::StreamExt;
use serde::Serialize;
use shared::{
    jwt::BasePayload,
    models::{ByUuid, UpdatableModel, node::Node, server::Server},
    response::DisplayError,
};
use std::collections::HashMap;
use tokio::io::AsyncReadExt;
use wings_api::{
    CopyFile, DirectoryEntry, ServerPowerAction, ServerState,
    client::{ApiHttpError, AsyncRequestReader, WingsClient},
};

/// Largest config file that is read, larger ones are data rather than settings.
pub const MAX_TEXT_BYTES: u64 = 512 * 1024;
const MAX_CONFIG_FILES: u64 = 4000;
/// Where Wings moves deleted files.
const TRASH: &str = ".trash";
const PAGE_SIZE: u64 = 500;

/// Files that can hold credentials, addresses, or ports.
const CONFIG_FILES: [&str; 15] = [
    "**/*.properties",
    "**/*.toml",
    "**/*.yml",
    "**/*.yaml",
    "**/*.json",
    "**/*.json5",
    "**/*.jsonc",
    "**/*.conf",
    "**/*.cfg",
    "**/*.ini",
    "**/*.txt",
    "**/*.env",
    "**/.env",
    "**/*.hocon",
    "**/*.secret",
];

/// Generated or bundled content that never holds settings of this server.
const IGNORED_FILES: [&str; 17] = [
    "/libraries/",
    "/versions/",
    "/logs/",
    "/crash-reports/",
    "/cache/",
    "/.cache/",
    "/.fabric/",
    "/mods/",
    "/usercache.json",
    "/usernamecache.json",
    "/ops.json",
    "/whitelist.json",
    "/banned-players.json",
    "/banned-ips.json",
    "/eula.txt",
    "lang/",
    "node_modules/",
];

/// Files that decide how a server behaves, which is what comparisons look at.
const TRACKED_FILES: [&str; 14] = [
    "**/*.jar",
    "**/*.jar.disabled",
    "**/*.zip",
    "**/*.js",
    "**/*.ts",
    "**/*.zs",
    "**/*.sk",
    "**/*.lua",
    "**/*.groovy",
    "**/*.snbt",
    "**/*.mcfunction",
    "**/*.mcmeta",
    "**/*.sh",
    "**/*.secret",
];

/// Downloads, caches, and player data, which change without anyone deciding to.
const UNTRACKED_FILES: [&str; 14] = [
    "/libraries/",
    "/versions/",
    "/logs/",
    "/crash-reports/",
    "/cache/",
    "/.cache/",
    "/.fabric/",
    "/bluemap/",
    "/dynmap/",
    "/usercache.json",
    "/usernamecache.json",
    "userdata/",
    "playerdata/",
    "node_modules/",
];
const MAX_TRACKED_FILES: u64 = 10_000;
/// Fingerprints are requested in the URL, which has a limited length.
const MAX_FINGERPRINT_QUERY: usize = 4000;
const MAX_FINGERPRINT_FILES: usize = 40;

/// Whether comparisons would look at a file with this name.
pub fn is_tracked(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);

    CONFIG_FILES.iter().chain(&TRACKED_FILES).any(|pattern| {
        let pattern = pattern.trim_start_matches("**/");
        match pattern.strip_prefix('*') {
            Some(extension) => name.ends_with(extension),
            None => name == pattern,
        }
    })
}

/// Turns a failed call into a message that can be shown without exposing internals.
pub fn node_error(action: &str, error: ApiHttpError) -> anyhow::Error {
    tracing::warn!("a node could not {action}: {error:?}");

    DisplayError::new(match error {
        ApiHttpError::Http(_, error) => format!("The node could not {action}: {}.", error.error),
        _ => format!("The node could not {action} because the connection to it failed."),
    })
    .with_status(axum::http::StatusCode::BAD_GATEWAY)
    .into()
}

pub async fn client(state: &shared::State, server: &Server) -> Result<WingsClient, anyhow::Error> {
    server
        .node
        .fetch_cached(&state.database)
        .await?
        .api_client(&state.database)
        .await
}

pub async fn server_state(
    client: &WingsClient,
    server_uuid: uuid::Uuid,
) -> Result<ServerState, anyhow::Error> {
    client
        .get_servers_server(server_uuid)
        .await
        .map(|server| server.state)
        .map_err(|error| node_error("report the state of the server", error))
}

/// The state of one server right now, or nothing when its node does not answer.
pub async fn live_server_state(
    state: &shared::State,
    node_uuid: uuid::Uuid,
    server_uuid: uuid::Uuid,
) -> Option<ServerState> {
    let live = async {
        let node = Node::by_uuid_optional_cached(&state.database, node_uuid)
            .await?
            .ok_or_else(|| anyhow::anyhow!("node {node_uuid} no longer exists"))?;
        let client = node.api_client(&state.database).await?;

        server_state(&client, server_uuid).await
    };

    tokio::time::timeout(std::time::Duration::from_secs(5), live)
        .await
        .ok()?
        .ok()
}

/// States of every server on a node, empty when the node does not answer. The panel caches these
/// for 15 seconds.
pub async fn server_states(
    state: &shared::State,
    node_uuid: uuid::Uuid,
) -> HashMap<uuid::Uuid, ServerState> {
    let resources = async {
        let node = Node::by_uuid_optional_cached(&state.database, node_uuid)
            .await?
            .ok_or_else(|| anyhow::anyhow!("node {node_uuid} no longer exists"))?;

        node.fetch_server_resources(&state.database).await
    };

    match tokio::time::timeout(std::time::Duration::from_secs(5), resources).await {
        Ok(Ok(resources)) => resources
            .into_iter()
            .map(|(uuid, usage)| (uuid, usage.state))
            .collect(),
        Ok(Err(error)) => {
            tracing::warn!("failed to read server states from node {node_uuid}: {error:#}");
            HashMap::new()
        }
        Err(_) => HashMap::new(),
    }
}

/// Whether a top-level entry can be part of a copy.
pub fn is_copyable(entry: &DirectoryEntry) -> bool {
    // Mounts are shared with other servers. Nodes keep the trash to themselves, but a copy should
    // not depend on that.
    !entry.r#virtual && entry.name != TRASH
}

pub async fn list_directory(
    client: &WingsClient,
    server_uuid: uuid::Uuid,
    directory: &str,
) -> Result<Vec<DirectoryEntry>, anyhow::Error> {
    let mut entries = Vec::new();

    for page in 1.. {
        let response = client
            .get_servers_server_files_list(
                server_uuid,
                &wings_api::servers_server_files_list::get::Query {
                    directory: Some(directory.into()),
                    per_page: Some(PAGE_SIZE),
                    page: Some(page),
                    ..Default::default()
                },
            )
            .await
            .map_err(|error| node_error("list the server's files", error))?;
        let is_last = response.entries.len() < PAGE_SIZE as usize;
        entries.extend(response.entries);

        if is_last || entries.len() as u64 >= response.total {
            break;
        }
    }

    Ok(entries)
}

/// Returns the paths out of `paths` that exist.
pub async fn existing_paths(
    client: &WingsClient,
    server_uuid: uuid::Uuid,
    paths: &[String],
) -> Result<Vec<String>, anyhow::Error> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }

    let response = client
        .post_servers_server_files_stat(
            server_uuid,
            &wings_api::servers_server_files_stat::post::RequestBody {
                root: "/".into(),
                files: paths.iter().map(|path| path.as_str().into()).collect(),
            },
        )
        .await
        .map_err(|error| node_error("check which files exist", error))?;

    Ok(response
        .entries
        .into_iter()
        .map(|entry| entry.name.into())
        .collect())
}

pub async fn delete_files(
    client: &WingsClient,
    server_uuid: uuid::Uuid,
    root: &str,
    files: Vec<String>,
) -> Result<(), anyhow::Error> {
    if files.is_empty() {
        return Ok(());
    }

    client
        .post_servers_server_files_delete(
            server_uuid,
            &wings_api::servers_server_files_delete::post::RequestBody {
                root: root.into(),
                files: files.into_iter().map(Into::into).collect(),
            },
        )
        .await
        .map_err(|error| node_error("remove files", error))?;

    Ok(())
}

pub async fn find_configs(
    client: &WingsClient,
    server_uuid: uuid::Uuid,
    worlds: &[String],
) -> Result<(Vec<String>, bool), anyhow::Error> {
    let (files, is_truncated) = search_files(
        client,
        server_uuid,
        CONFIG_FILES.to_vec(),
        &IGNORED_FILES,
        worlds,
        &["serverconfig"],
        Some(MAX_TEXT_BYTES),
        MAX_CONFIG_FILES,
    )
    .await?;

    Ok((
        files.into_iter().map(|(path, _)| path).collect(),
        is_truncated,
    ))
}

/// Finds the files that comparisons look at, with their sizes.
pub async fn find_tracked(
    client: &WingsClient,
    server_uuid: uuid::Uuid,
    worlds: &[String],
) -> Result<(Vec<(String, u64)>, bool), anyhow::Error> {
    search_files(
        client,
        server_uuid,
        CONFIG_FILES.into_iter().chain(TRACKED_FILES).collect(),
        &UNTRACKED_FILES,
        worlds,
        &["serverconfig", "datapacks"],
        None,
        MAX_TRACKED_FILES,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn search_files(
    client: &WingsClient,
    server_uuid: uuid::Uuid,
    include: Vec<&str>,
    exclude: &[&str],
    worlds: &[String],
    world_folders: &[&str],
    max_size: Option<u64>,
    limit: u64,
) -> Result<(Vec<(String, u64)>, bool), anyhow::Error> {
    let response = client
        .post_servers_server_files_search(
            server_uuid,
            &wings_api::servers_server_files_search::post::RequestBody {
                root: "/".into(),
                path_filter: Some(
                    wings_api::servers_server_files_search::post::RequestBodyPathFilter {
                        include: include.into_iter().map(Into::into).collect(),
                        exclude: exclude
                            .iter()
                            .map(|&glob| glob.into())
                            .chain(
                                worlds
                                    .iter()
                                    .map(|world| format!("/{}/*", escape_glob(world)).into()),
                            )
                            .chain(
                                // Worlds keep per-world mod configs and datapacks.
                                worlds.iter().flat_map(|world| {
                                    world_folders.iter().map(move |folder| {
                                        format!("!/{}/{folder}/", escape_glob(world)).into()
                                    })
                                }),
                            )
                            .collect(),
                        case_insensitive: true,
                    },
                ),
                size_filter: max_size.map(|max| {
                    wings_api::servers_server_files_search::post::RequestBodySizeFilter {
                        min: 1,
                        max,
                    }
                }),
                content_filter: None,
                per_page: limit,
            },
        )
        .await
        .map_err(|error| node_error("search the server's files", error))?;
    let is_truncated = response.results.len() as u64 >= limit;

    Ok((
        response
            .results
            .into_iter()
            .filter(|entry| entry.file)
            .map(|entry| (entry.name.trim_start_matches('/').to_string(), entry.size))
            .collect(),
        is_truncated,
    ))
}

/// SHA-256 hashes of files. Files that no longer exist are missing from the result.
pub async fn fingerprints(
    client: &WingsClient,
    server_uuid: uuid::Uuid,
    paths: Vec<String>,
) -> Result<HashMap<String, String>, anyhow::Error> {
    let mut batches: Vec<Vec<String>> = Vec::new();
    let mut length = 0;
    for path in paths {
        // Escaping can triple the length of a name.
        let path_length = path.len() * 3 + 7;
        match batches.last_mut() {
            Some(batch)
                if batch.len() < MAX_FINGERPRINT_FILES
                    && length + path_length <= MAX_FINGERPRINT_QUERY =>
            {
                length += path_length;
                batch.push(path);
            }
            _ => {
                length = path_length;
                batches.push(vec![path]);
            }
        }
    }

    let mut responses = futures_util::stream::iter(batches)
        .map(|batch| async move {
            client
                .get_servers_server_files_fingerprints(
                    server_uuid,
                    &wings_api::servers_server_files_fingerprints::get::Query {
                        algorithm: Some(wings_api::Algorithm::Sha256),
                        files: Some(batch.into_iter().map(Into::into).collect()),
                        ..Default::default()
                    },
                )
                .await
        })
        .buffer_unordered(4);

    let mut hashes = HashMap::new();
    while let Some(response) = responses.next().await {
        hashes.extend(
            response
                .map_err(|error| node_error("compare the server's files", error))?
                .fingerprints
                .into_iter()
                .map(|(path, hash)| (path.to_string(), hash.to_string())),
        );
    }

    Ok(hashes)
}

fn escape_glob(name: &str) -> String {
    let mut escaped = String::with_capacity(name.len());
    for character in name.chars() {
        if matches!(
            character,
            '*' | '?' | '[' | ']' | '{' | '}' | '\\' | '!' | '#' | ' '
        ) {
            escaped.push('\\');
        }
        escaped.push(character);
    }

    escaped
}

/// Reads a text file, returning nothing for binary or unusually large files.
pub async fn read_text(
    client: &WingsClient,
    server_uuid: uuid::Uuid,
    path: &str,
) -> Result<Option<String>, anyhow::Error> {
    let reader = client
        .get_servers_server_files_contents(
            server_uuid,
            &wings_api::servers_server_files_contents::get::Query {
                file: Some(path.into()),
                max_size: Some(MAX_TEXT_BYTES),
                ..Default::default()
            },
        )
        .await
        .map_err(|error| node_error(&format!("read {path}"), error))?;

    let mut bytes = Vec::new();
    reader
        .take(MAX_TEXT_BYTES + 1)
        .read_to_end(&mut bytes)
        .await?;
    if bytes.len() as u64 > MAX_TEXT_BYTES || bytes.contains(&0) {
        return Ok(None);
    }

    Ok(String::from_utf8(bytes).ok())
}

/// Reads text that may contain anything, such as the output of a server.
pub async fn read_lossy(
    reader: impl tokio::io::AsyncRead + Unpin,
    max_bytes: u64,
) -> Result<String, anyhow::Error> {
    let mut bytes = Vec::new();
    reader.take(max_bytes).read_to_end(&mut bytes).await?;

    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub async fn write_text(
    client: &WingsClient,
    server_uuid: uuid::Uuid,
    path: &str,
    text: String,
) -> Result<(), anyhow::Error> {
    write_text_as(client, server_uuid, path, text, None).await
}

/// Wings names the user in the history of the file.
pub async fn write_text_as(
    client: &WingsClient,
    server_uuid: uuid::Uuid,
    path: &str,
    text: String,
    user: Option<uuid::Uuid>,
) -> Result<(), anyhow::Error> {
    client
        .post_servers_server_files_write(
            server_uuid,
            AsyncRequestReader::new(std::io::Cursor::new(text.into_bytes())),
            &wings_api::servers_server_files_write::post::Query {
                file: Some(path.into()),
                user,
                ..Default::default()
            },
        )
        .await
        .map_err(|error| node_error(&format!("write {path}"), error))?;

    Ok(())
}

/// Reads several files at once. Unreadable files are returned separately so they can be reported.
pub async fn read_all(
    client: &WingsClient,
    server_uuid: uuid::Uuid,
    paths: Vec<String>,
) -> (Vec<(String, String)>, Vec<String>) {
    let mut texts = Vec::new();
    let mut unreadable = Vec::new();
    let mut reads = futures_util::stream::iter(paths)
        .map(|path| async move {
            let text = read_text(client, server_uuid, &path).await;
            (path, text)
        })
        .buffer_unordered(8);

    while let Some((path, text)) = reads.next().await {
        match text {
            Ok(Some(text)) => texts.push((path, text)),
            // Not text, so there is nothing to review in it.
            Ok(None) => {}
            Err(_) => unreadable.push(path),
        }
    }

    (texts, unreadable)
}

/// Copies files into the same directory of another server. Returns once every byte is written, or
/// the copy failed.
///
/// Wings skips names that contain a slash without an error, so each directory needs its own copy.
pub async fn copy_files(
    state: &shared::State,
    source: &Server,
    destination: &Server,
    directory: &str,
    names: Vec<String>,
) -> Result<(), anyhow::Error> {
    #[derive(Serialize)]
    struct TransferJwt<'a> {
        #[serde(flatten)]
        base: BasePayload,
        server: uuid::Uuid,
        root: &'a str,
        destination_path: &'a str,
        ignored_files: &'a [&'a str],
    }

    let is_same_node = source.node.uuid == destination.node.uuid;
    let destination_node = destination.node.fetch_cached(&state.database).await?;
    let now = chrono::Utc::now().timestamp();
    let token = destination_node
        .create_jwt(
            &state.database,
            &state.jwt,
            &TransferJwt {
                base: BasePayload {
                    scope: "transfer".into(),
                    issuer: "panel".into(),
                    subject: Some(destination.uuid.to_string().into()),
                    audience: Vec::new(),
                    expiration_time: Some(now + 600),
                    not_before: None,
                    issued_at: Some(now),
                    jwt_id: destination_node.uuid.to_string().into(),
                },
                server: source.uuid,
                root: directory,
                destination_path: directory,
                ignored_files: &[],
            },
        )
        .await?;

    client(state, source)
        .await?
        .post_servers_server_files_copy_remote_with(
            source.uuid,
            &wings_api::servers_server_files_copy_remote::post::RequestBody {
                url: if is_same_node {
                    Default::default()
                } else {
                    destination_node
                        .url("/api/transfers/files")
                        .to_string()
                        .into()
                },
                token: format!("Bearer {token}").into(),
                archive_format: if is_same_node {
                    wings_api::TransferArchiveFormat::Tar
                } else {
                    wings_api::TransferArchiveFormat::TarGz
                },
                compression_level: None,
                root: directory.into(),
                files: names
                    .into_iter()
                    .map(|name| CopyFile {
                        from: name.as_str().into(),
                        to: name.into(),
                    })
                    .collect(),
                destination_server: destination.uuid,
                destination_path: directory.into(),
                foreground: true,
            },
            &wings_api::servers_server_files_copy_remote::post::Extra {
                overwrite: true,
                ..Default::default()
            },
        )
        .await
        .map_err(|error| node_error("finish copying the files", error))?;

    Ok(())
}

/// Bytes copied from one server to another so far, and the total.
///
/// The generated client drops the contents of operations, so they are read from the raw response.
pub async fn copy_progress(
    client: &WingsClient,
    server_uuid: uuid::Uuid,
    destination_uuid: uuid::Uuid,
) -> Option<(i64, i64)> {
    let response = client
        .request_raw(
            axum::http::Method::GET,
            format!("/api/servers/{server_uuid}/files/operations"),
        )
        .timeout(std::time::Duration::from_secs(5))
        .send()
        .await
        .ok()?;
    let body: serde_json::Value = serde_json::from_slice(&response.bytes().await.ok()?).ok()?;

    body.get("operations")?
        .as_array()?
        .iter()
        .find_map(|operation| {
            let is_ours = operation.get("type")?.as_str()? == "copy_remote"
                && operation.get("destination_server")?.as_str()? == destination_uuid.to_string();
            if !is_ours {
                return None;
            }

            Some((
                operation.get("bytes_processed")?.as_i64()?,
                operation.get("bytes_total")?.as_i64()?,
            ))
        })
}

pub async fn send_power(
    client: &WingsClient,
    server_uuid: uuid::Uuid,
    action: ServerPowerAction,
) -> Result<(), anyhow::Error> {
    client
        .post_servers_server_power(
            server_uuid,
            &wings_api::servers_server_power::post::RequestBody {
                action,
                wait_seconds: None,
            },
        )
        .await
        .map_err(|error| node_error("change the power state", error))?;

    Ok(())
}

/// Suspends or unsuspends a server and waits until its node enforces it.
pub async fn set_suspended(
    state: &shared::State,
    server_uuid: uuid::Uuid,
    suspended: bool,
) -> Result<(), anyhow::Error> {
    let mut server = Server::by_uuid(&state.database, server_uuid).await?;
    server
        .update(
            state,
            shared::models::server::UpdateServerOptions {
                suspended: Some(suspended),
                ..Default::default()
            },
        )
        .await?;

    Server::by_uuid(&state.database, server_uuid)
        .await?
        .sync(state)
        .await
}

/// Stops every copy into a server and leaves it suspended.
///
/// Wings aborts file operations at the moment a server becomes locked, so one that is already
/// suspended has to be unlocked first.
pub async fn abort_copies(
    state: &shared::State,
    server_uuid: uuid::Uuid,
) -> Result<(), anyhow::Error> {
    set_suspended(state, server_uuid, false).await?;
    set_suspended(state, server_uuid, true).await
}
