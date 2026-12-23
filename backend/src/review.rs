//! Finds values in a copied configuration that could reach production, and rewrites them.
//!
//! A scan never keeps a secret: findings only hold where a value is, and fixing one scans the file
//! again to locate it.

use crate::address;
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    ops::Range,
    sync::{LazyLock, OnceLock},
};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingKind {
    DiscordWebhook,
    DiscordToken,
    Database,
    Secret,
    Endpoint,
    Port,
    OfflineMode,
    Rcon,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingState {
    Open,
    Fixed,
    Kept,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingLocation {
    File,
    Variable,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Finding {
    pub id: String,
    pub location: FindingLocation,
    /// File path, or the name of the startup variable.
    pub target: String,
    pub line: usize,
    pub key: String,
    pub kind: FindingKind,
    pub preview: String,
    pub suggestion: String,
    pub state: FindingState,
    /// A keyed hash of the value, so that a decision only counts for the value it was made for.
    /// Findings from before `1.0-alpha.5` do not have it.
    #[serde(default)]
    pub fingerprint: Option<String>,
}

impl Finding {
    /// Whether this is the same value in the same place.
    fn covers(&self, other: &Self) -> bool {
        self.id == other.id
            && self
                .fingerprint
                .as_ref()
                .is_none_or(|fingerprint| Some(fingerprint) == other.fingerprint.as_ref())
    }
}

static FINGERPRINT_KEY: OnceLock<[u8; 32]> = OnceLock::new();

/// Without a key, short passwords could be guessed from their fingerprints.
pub fn set_fingerprint_key(panel_key: &str) {
    let _ = FINGERPRINT_KEY
        .set(Sha256::digest(format!("server-experiments findings\0{panel_key}")).into());
}

fn fingerprint(value: &str) -> Option<String> {
    let mut hasher = Sha256::new();
    hasher.update(FINGERPRINT_KEY.get()?);
    hasher.update(value);

    Some(hex::encode(&hasher.finalize()[..16]))
}

const NEW_SECRET_PREFIX: &str = "experiment-";

/// A secret of its own for the experiment, for programs that do not start without one. The same
/// value always gets the same one, so that a revert restores what the review wrote.
fn new_secret(value: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(FINGERPRINT_KEY.get().unwrap_or(&[0; 32]));
    hasher.update("new secret\0");
    hasher.update(value);

    format!(
        "{NEW_SECRET_PREFIX}{}",
        hex::encode(&hasher.finalize()[..16])
    )
}

fn is_new_secret(value: &str) -> bool {
    value
        .strip_prefix(NEW_SECRET_PREFIX)
        .is_some_and(|rest| rest.len() == 32 && rest.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

/// A port of the original server and the port that takes its place on the experiment.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PortMapping {
    pub from: u16,
    pub to: u16,
}

#[derive(Debug)]
pub struct Match {
    pub range: Range<usize>,
    pub replacement: String,
    pub finding: Finding,
}

static WEBHOOK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"https?://(?:\w+\.)?discord(?:app)?\.com/api/(?:v\d+/)?webhooks/\d+/[\w-]+")
        .unwrap()
});
static BOT_TOKEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\w-]{23,30}\.[\w-]{6}\.[\w-]{27,45}").unwrap());
static DATABASE_URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)(?:jdbc:(?:mysql|mariadb|postgresql|sqlserver|oracle)[^\s"',]*|(?:mysql|mariadb|postgres|postgresql|mongodb(?:\+srv)?|rediss?|amqps?)://[^\s"',]+)"#,
    )
    .unwrap()
});
static URL_CREDENTIALS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"://([^/\s:@"']*:[^/\s@"']+)@"#).unwrap());
static PRIVATE_KEY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?(?:-----END [A-Z ]*-----|\z)").unwrap()
});
static SECRET_ARGUMENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)([\w.-]*(?:passw|secret|token|api-?key|access-?key|private-?key)[\w.-]*)[= ]([^\s"'&,;]+)"#,
    )
    .unwrap()
});
static KEY_LINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^\s*(?:-\s+)?(?:"([^"]+)"|'([^']+)'|([A-Za-z_][\w.\- ]*?))\s*[:=]\s*(.*)$"#)
        .unwrap()
});
static QUOTED_PAIR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#""([^"\\]+)"\s*:\s*"((?:[^"\\]|\\.)*)""#).unwrap());
static PORT_KEY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|[-_. ])[Pp][Oo][Rr][Tt]$|[a-z]Port$").unwrap());
static LIST_ITEM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*-\s+(.*)$").unwrap());
static SECTION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*\[+([^\[\]]+)\]+\s*(?:#.*)?$").unwrap());
/// Quoted text with the name in front of it, as in inline tables and XML attributes.
static QUOTED_VALUE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?:([\w.\-]+)\s*[=:]\s*)?(?:"((?:[^"\\]|\\.)*)"|'([^']*)')"#).unwrap()
});

const SECRET_KEYS: [&str; 10] = [
    "password",
    "passwd",
    "secret",
    "token",
    "apikey",
    "accesskey",
    "privatekey",
    "licensekey",
    "webhook",
    "credentials",
];

fn is_placeholder(value: &str) -> bool {
    let value = value.trim();

    value.is_empty()
        || matches!(
            value.to_ascii_lowercase().as_str(),
            "true" | "false" | "null" | "none" | "~" | "[]" | "{}" | "[" | "{" | "|" | ">"
        )
        || (value.starts_with("${") && value.ends_with('}'))
        || (value.starts_with("{{") && value.ends_with("}}"))
        || (value.starts_with('<') && value.ends_with('>'))
}

/// The value inside a line, without its quotes, trailing comma, or comment.
fn value_range(path: &str, line: &str, raw: Range<usize>) -> Range<usize> {
    let raw_text = &line[raw.clone()];
    let trimmed_start = raw.start + (raw_text.len() - raw_text.trim_start().len());
    let text = &line[trimmed_start..raw.end];

    if let Some(quote) = text.chars().next().filter(|c| matches!(c, '"' | '\'')) {
        let mut escaped = false;
        for (index, character) in text.char_indices().skip(1) {
            if escaped {
                escaped = false;
            } else if character == '\\' && quote == '"' {
                escaped = true;
            } else if character == quote {
                return trimmed_start + 1..trimmed_start + index;
            }
        }
    }

    // `#` is an ordinary character in a properties value.
    let mut text = if path.ends_with(".properties") {
        text
    } else {
        text.split(" #").next().unwrap_or(text)
    }
    .trim_end();
    if path.ends_with(".json") || path.ends_with(".json5") {
        text = text.trim_end_matches(',').trim_end();
    }

    trimmed_start..trimmed_start + text.len()
}

fn hidden(value: &str) -> String {
    format!("hidden, {} characters", value.chars().count())
}

/// Shows where a database URL points without the credentials in it.
fn database_preview(url: &str) -> String {
    let base = url.split(['?', ';']).next().unwrap_or(url);

    match base.split_once("://") {
        Some((scheme, rest)) => {
            let host = rest.rsplit_once('@').map_or(rest, |(_, host)| host);
            format!("{scheme}://{host}")
        }
        None => base.split(':').take(2).collect::<Vec<_>>().join(":"),
    }
}

fn is_secret(key: &str, value: &str) -> bool {
    let normalized: String = key
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect();

    // `forwarding-secret-file` names the file that has the secret.
    let is_location = (normalized.ends_with("file") && !normalized.ends_with("profile"))
        || normalized.ends_with("filename")
        || normalized.ends_with("path");

    // Plain numbers are limits such as `max-tokens`, unless they are a password.
    !is_location
        && SECRET_KEYS.iter().any(|secret| normalized.contains(secret))
        && !is_placeholder(value)
        && (normalized.contains("passw") || value.parse::<f64>().is_err())
}

struct Classified {
    kind: FindingKind,
    preview: String,
    replacement: String,
}

fn classify(path: &str, key: &str, value: &str, ports: &[PortMapping]) -> Option<Classified> {
    let file_name = path.rsplit('/').next().unwrap_or(path);

    if file_name == "server.properties" {
        let flag = match (key, value) {
            ("online-mode", "false") => Some((FindingKind::OfflineMode, "true")),
            ("enable-rcon", "true") => Some((FindingKind::Rcon, "false")),
            _ => None,
        };
        if let Some((kind, replacement)) = flag {
            return Some(Classified {
                kind,
                preview: value.into(),
                replacement: replacement.into(),
            });
        }
    }

    if PORT_KEY.is_match(key)
        && let Ok(port) = value.parse::<u16>()
    {
        return ports
            .iter()
            .find(|mapping| mapping.from == port && mapping.from != mapping.to)
            .map(|mapping| Classified {
                kind: FindingKind::Port,
                preview: value.into(),
                replacement: mapping.to.to_string(),
            });
    }

    if is_placeholder(value) {
        return None;
    }

    if is_secret(key, value) {
        // Sentences are messages about a password, except where the format is known.
        let is_text = value.contains(' ') && file_name != "server.properties";
        if !is_text {
            return Some(Classified {
                kind: FindingKind::Secret,
                preview: hidden(value),
                replacement: String::new(),
            });
        }
    }

    None
}

/// Everything in one value that could reach production, with its place in the value.
fn classify_all(
    context: address::Context,
    value: &str,
    ports: &[PortMapping],
) -> Vec<(Range<usize>, Classified)> {
    if let Some(classified) = classify(context.path, context.key, value, ports) {
        return vec![(0..value.len(), classified)];
    }

    address::find(context, value)
        .into_iter()
        .map(|(range, address)| {
            let kind = match address.has_credentials {
                true => FindingKind::Secret,
                false => FindingKind::Endpoint,
            };
            let classified = Classified {
                kind,
                preview: address.preview,
                replacement: address.replacement,
            };
            (range, classified)
        })
        .collect()
}

/// The settings that a line is nested in, as far as the indentation and sections tell.
#[derive(Default)]
struct Parents {
    section: String,
    open: Vec<(usize, String)>,
}

impl Parents {
    /// List items can be as far to the left as the name of their list.
    fn of(&self, indentation: usize, is_item: bool) -> &str {
        self.open
            .iter()
            .rev()
            .find(|(open, _)| *open < indentation || (is_item && *open == indentation))
            .map_or(&self.section, |(_, key)| key)
    }

    fn enter_section(&mut self, name: &str) {
        let name = name.rsplit('.').next().unwrap_or(name);
        self.section = name.trim().trim_matches(['"', '\'']).into();
        self.open.clear();
    }

    fn add(&mut self, indentation: usize, key: &str, is_open: bool) {
        self.open.retain(|(open, _)| *open < indentation);
        if is_open {
            self.open.push((indentation, key.into()));
        }
    }
}

fn finding_id(
    location: FindingLocation,
    target: &str,
    line: usize,
    key: &str,
    kind: FindingKind,
) -> String {
    let digest = Sha256::digest(format!("{location:?}\0{target}\0{line}\0{key}\0{kind:?}"));

    hex::encode(&digest[..12])
}

fn is_comment(line: &str) -> bool {
    let line = line.trim_start();

    line.starts_with('#')
        || line.starts_with("//")
        || line.starts_with(';')
        || line.starts_with('!')
}

pub fn scan_file(path: &str, text: &str, ports: &[PortMapping]) -> Vec<Match> {
    let mut matches: Vec<Match> = Vec::new();

    let mut parents = Parents::default();

    let mut add = |range: Range<usize>, line: usize, key: &str, classified: Classified| {
        if matches
            .iter()
            .any(|found| range.start < found.range.end && found.range.start < range.end)
        {
            return;
        }

        let fingerprint = fingerprint(&text[range.clone()]);
        matches.push(Match {
            range,
            replacement: classified.replacement.clone(),
            finding: Finding {
                id: finding_id(FindingLocation::File, path, line, key, classified.kind),
                location: FindingLocation::File,
                target: path.into(),
                line,
                key: key.into(),
                kind: classified.kind,
                preview: classified.preview,
                suggestion: classified.replacement,
                state: FindingState::Open,
                fingerprint,
            },
        });
    };

    // Velocity keeps its forwarding secret as the only content of this file, and does not start
    // when the file is empty.
    if path.rsplit('/').next() == Some("forwarding.secret") && !text.trim().is_empty() {
        if is_new_secret(text.trim()) {
            return matches;
        }
        add(
            0..text.len(),
            1,
            "forwarding.secret",
            Classified {
                kind: FindingKind::Secret,
                preview: hidden(text.trim()),
                replacement: new_secret(text.trim()),
            },
        );
        return matches;
    }

    let mut offset = 0;
    for (index, full_line) in text.split_inclusive('\n').enumerate() {
        let start = offset;
        offset += full_line.len();
        let line = full_line.trim_end_matches(['\r', '\n']);
        let number = index + 1;

        if is_comment(line) {
            continue;
        }

        let key_line = KEY_LINE.captures(line);
        let key = key_line
            .as_ref()
            .and_then(|captures| {
                captures
                    .get(1)
                    .or_else(|| captures.get(2))
                    .or_else(|| captures.get(3))
            })
            .map_or("", |key| key.as_str().trim());

        for (regex, kind) in [
            (&*WEBHOOK, FindingKind::DiscordWebhook),
            (&*DATABASE_URL, FindingKind::Database),
            (&*BOT_TOKEN, FindingKind::DiscordToken),
        ] {
            for (occurrence, found) in regex.find_iter(line).enumerate() {
                let value = found.as_str();
                let key = match occurrence {
                    0 => key.to_string(),
                    _ => format!("{key} #{}", occurrence + 1),
                };
                add(
                    start + found.start()..start + found.end(),
                    number,
                    &key,
                    Classified {
                        kind,
                        preview: match kind {
                            FindingKind::Database => database_preview(value),
                            _ => hidden(value),
                        },
                        replacement: String::new(),
                    },
                );
            }
        }

        if let Some(captures) = SECTION.captures(line)
            && path.ends_with(".toml")
        {
            parents.enter_section(&captures[1]);
            continue;
        }

        let indentation = line.len() - line.trim_start().len();
        let item = LIST_ITEM
            .captures(line)
            .and_then(|captures| captures.get(1));
        let parent = parents.of(indentation, item.is_some()).to_string();
        // Parts of the line that were already looked at with a better idea of their name.
        let mut seen: Vec<Range<usize>> = Vec::new();
        let mut look_at = |range: Range<usize>, key: &str| {
            if seen
                .iter()
                .any(|seen| range.start < seen.end && seen.start < range.end)
            {
                return;
            }

            let context = address::Context {
                path,
                key,
                parent: &parent,
            };
            let label = if key.is_empty() { &parent } else { key };
            let value = &line[range.clone()];
            for (found, classified) in classify_all(context, value, ports) {
                add(
                    start + range.start + found.start..start + range.start + found.end,
                    number,
                    label,
                    classified,
                );
            }
            // Lists and tables hold more values, which are looked at one by one.
            if !value.starts_with(['[', '{']) {
                seen.push(range);
            }
        };

        // `- db.example.net:3306` is one value, although it looks like a name and a number.
        if let Some(item) = item {
            let range = value_range(path, line, item.range());
            let context = address::Context {
                path,
                key: "",
                parent: &parent,
            };
            if !address::find(context, &line[range.clone()]).is_empty() {
                look_at(range, "");
            }
        }
        if let Some(raw) = key_line.as_ref().and_then(|captures| captures.get(4)) {
            look_at(value_range(path, line, raw.range()), key);
        }
        for captures in QUOTED_PAIR.captures_iter(line) {
            if let (Some(key), Some(value)) = (captures.get(1), captures.get(2)) {
                look_at(value.range(), key.as_str());
            }
        }
        for captures in QUOTED_VALUE.captures_iter(line) {
            let (Some(all), Some(value)) = (captures.get(0), captures.get(2).or(captures.get(3)))
            else {
                continue;
            };
            // Quoted names are not values.
            if !line[all.end()..].trim_start().starts_with([':', '=']) {
                look_at(
                    value.range(),
                    captures.get(1).map_or("", |key| key.as_str()),
                );
            }
        }

        if let Some(raw) = key_line.as_ref().and_then(|captures| captures.get(4)) {
            let value = raw.as_str().trim();
            let is_open = value.is_empty() || value.starts_with('#') || value.ends_with(['[', '{']);
            parents.add(indentation, key, is_open);
        }
    }

    for found in &mut matches {
        // An unquoted value cannot be blank in YAML without turning into null.
        if found.replacement.is_empty()
            && (path.ends_with(".yml") || path.ends_with(".yaml"))
            && !text[..found.range.start].ends_with(['"', '\''])
            && text[..found.range.start].ends_with([' ', '\t', ':'])
            && text[found.range.end..]
                .lines()
                .next()
                .is_none_or(|rest| rest.trim().is_empty() || rest.trim_start().starts_with('#'))
        {
            found.replacement = "\"\"".into();
        }
    }

    matches.sort_by_key(|found| found.range.start);
    // Minified files repeat the same key on one line.
    let mut seen = HashMap::new();
    for found in &mut matches {
        let occurrence = seen.entry(found.finding.id.clone()).or_insert(0);
        *occurrence += 1;
        if *occurrence > 1 {
            found.finding.id = format!("{}-{occurrence}", found.finding.id);
        }
    }
    matches
}

/// Everything that has to be hidden before a text is shown or exported. This is stricter than the
/// review: comments count too, and so do sentences, which can be passphrases.
pub fn secret_ranges(path: &str, text: &str) -> Vec<Range<usize>> {
    let mut ranges: Vec<Range<usize>> = scan_file(path, text, &[])
        .into_iter()
        .filter(|found| {
            matches!(
                found.finding.kind,
                FindingKind::DiscordWebhook
                    | FindingKind::DiscordToken
                    | FindingKind::Database
                    | FindingKind::Secret
            )
        })
        .map(|found| found.range)
        .collect();

    for regex in [&*WEBHOOK, &*DATABASE_URL, &*BOT_TOKEN, &*PRIVATE_KEY] {
        ranges.extend(regex.find_iter(text).map(|found| found.range()));
    }
    ranges.extend(
        URL_CREDENTIALS
            .captures_iter(text)
            .filter_map(|captures| Some(captures.get(1)?.range())),
    );
    ranges.extend(SECRET_ARGUMENT.captures_iter(text).filter_map(|captures| {
        let (key, value) = (captures.get(1)?, captures.get(2)?);
        // `key value` only counts for command line flags, otherwise it is a sentence.
        let is_argument = text[key.end()..].starts_with('=') || key.as_str().starts_with('-');
        (is_argument && is_secret(key.as_str(), value.as_str())).then(|| value.range())
    }));

    let mut offset = 0;
    for full_line in text.split_inclusive('\n') {
        let start = offset;
        offset += full_line.len();
        let line = full_line.trim_end_matches(['\r', '\n']);
        let content = line.trim_start_matches(['#', '/', ';', '!', ' ', '\t']);
        let start = start + line.len() - content.len();

        if let Some(captures) = KEY_LINE.captures(content)
            && let Some(key) = captures
                .get(1)
                .or_else(|| captures.get(2))
                .or_else(|| captures.get(3))
            && let Some(raw) = captures.get(4)
        {
            let range = value_range(path, content, raw.range());
            if is_secret(key.as_str(), &content[range.clone()]) {
                ranges.push(start + range.start..start + range.end);
            }
        }
        for captures in QUOTED_PAIR.captures_iter(content) {
            if let (Some(key), Some(value)) = (captures.get(1), captures.get(2))
                && is_secret(key.as_str(), value.as_str())
            {
                ranges.push(start + value.start()..start + value.end());
            }
        }
    }
    ranges.retain(|range| !range.is_empty());

    ranges
}

/// The text that a revert restores: the copied text with the review's changes. Values the review
/// does not know are changed too, so a revert never brings back an unreviewed tie to production.
pub fn reviewed_text(
    location: FindingLocation,
    target: &str,
    copied: &str,
    ports: &[PortMapping],
    findings: &[Finding],
) -> String {
    let matches = match location {
        FindingLocation::File => scan_file(target, copied, ports),
        FindingLocation::Variable => scan_variable(target, copied, ports).into_iter().collect(),
    };
    let ids: Vec<String> = matches
        .iter()
        .map(|found| &found.finding)
        .filter(|found| {
            !findings
                .iter()
                .any(|finding| finding.covers(found) && finding.state != FindingState::Fixed)
        })
        .map(|found| found.id.clone())
        .collect();

    apply_fixes(copied, &matches, &ids).0
}

/// The addresses in a startup variable as one finding.
fn classify_list(name: &str, value: &str) -> Option<Classified> {
    let context = address::Context {
        path: "",
        key: name,
        parent: "",
    };
    let mut found = classify_all(context, value, &[]);
    let mut result = value.to_string();
    let mut previews = Vec::new();
    for (range, classified) in found.iter().rev() {
        result.replace_range(range.clone(), &classified.replacement);
        previews.insert(0, classified.preview.as_str());
    }
    let preview = previews.join(", ");
    let kind = found
        .iter()
        .map(|(_, classified)| classified.kind)
        .find(|kind| *kind == FindingKind::Secret);

    found.pop().map(|(_, last)| Classified {
        kind: kind.unwrap_or(last.kind),
        preview,
        replacement: result,
    })
}

/// Startup variables hold a bare value, so the whole value is replaced.
pub fn scan_variable(name: &str, value: &str, ports: &[PortMapping]) -> Option<Match> {
    let classified = if WEBHOOK.is_match(value) {
        Some((FindingKind::DiscordWebhook, hidden(value)))
    } else if DATABASE_URL.is_match(value) {
        Some((FindingKind::Database, database_preview(value)))
    } else if BOT_TOKEN.is_match(value) {
        Some((FindingKind::DiscordToken, hidden(value)))
    } else {
        None
    }
    .map(|(kind, preview)| Classified {
        kind,
        preview,
        replacement: String::new(),
    })
    .or_else(|| classify("", name, value, ports))
    .or_else(|| classify_list(name, value))?;

    Some(Match {
        range: 0..value.len(),
        replacement: classified.replacement.clone(),
        finding: Finding {
            id: finding_id(FindingLocation::Variable, name, 0, name, classified.kind),
            location: FindingLocation::Variable,
            target: name.into(),
            line: 0,
            key: name.into(),
            kind: classified.kind,
            preview: classified.preview,
            suggestion: classified.replacement,
            state: FindingState::Open,
            fingerprint: fingerprint(value),
        },
    })
}

/// Applies the matches with the given ids, returning the new text and the ids that were found.
pub fn apply_fixes(text: &str, matches: &[Match], ids: &[String]) -> (String, Vec<String>) {
    let mut result = String::with_capacity(text.len());
    let mut fixed = Vec::new();
    let mut position = 0;

    for found in matches {
        if !ids.contains(&found.finding.id) {
            continue;
        }

        result.push_str(&text[position..found.range.start]);
        result.push_str(&found.replacement);
        position = found.range.end;
        fixed.push(found.finding.id.clone());
    }
    result.push_str(&text[position..]);

    (result, fixed)
}

/// Carries decisions over to a fresh scan. Fixed values stay listed, because they differ from the
/// original on purpose.
pub fn merge_findings(previous: &[Finding], scanned: Vec<Finding>) -> Vec<Finding> {
    let mut merged: Vec<Finding> = previous
        .iter()
        .filter(|finding| {
            finding.state == FindingState::Fixed
                && !scanned.iter().any(|scanned| scanned.id == finding.id)
        })
        .cloned()
        .collect();

    merged.extend(scanned.into_iter().map(|mut finding| {
        let Some(old) = previous.iter().find(|old| old.id == finding.id) else {
            return finding;
        };
        match old.state {
            FindingState::Kept if old.covers(&finding) => finding.state = FindingState::Kept,
            // Two ports can trade places, which makes the new one look like an original again.
            FindingState::Fixed if old.suggestion == finding.preview => return old.clone(),
            _ => {}
        }
        finding
    }));
    merged.sort_by(|a, b| (&a.target, a.line).cmp(&(&b.target, b.line)));

    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    const PORTS: [PortMapping; 2] = [
        PortMapping {
            from: 25565,
            to: 25600,
        },
        PortMapping {
            from: 24454,
            to: 25601,
        },
    ];

    fn values(path: &str, text: &str) -> Vec<String> {
        scan_file(path, text, &PORTS)
            .iter()
            .map(|found| text[found.range.clone()].to_string())
            .collect()
    }

    fn fix_all(path: &str, text: &str) -> (String, Vec<FindingKind>) {
        let matches = scan_file(path, text, &PORTS);
        let ids: Vec<String> = matches.iter().map(|m| m.finding.id.clone()).collect();
        let kinds = matches.iter().map(|m| m.finding.kind).collect();
        let (fixed, applied) = apply_fixes(text, &matches, &ids);
        assert_eq!(applied, ids);

        (fixed, kinds)
    }

    #[test]
    fn server_properties_are_made_safe() {
        let (fixed, kinds) = fix_all(
            "server.properties",
            "#Minecraft\r\nserver-port=25565\r\nquery.port=25565\r\nonline-mode=false\r\nenable-rcon=true\r\nrcon.password=hunt#er 2\r\nrcon.port=25575\r\nmotd=password\r\n",
        );

        assert_eq!(
            fixed,
            "#Minecraft\r\nserver-port=25600\r\nquery.port=25600\r\nonline-mode=true\r\nenable-rcon=false\r\nrcon.password=\r\nrcon.port=25575\r\nmotd=password\r\n"
        );
        assert_eq!(
            kinds,
            [
                FindingKind::Port,
                FindingKind::Port,
                FindingKind::OfflineMode,
                FindingKind::Rcon,
                FindingKind::Secret
            ]
        );
    }

    #[test]
    fn luckperms_yaml_is_cleared_and_stays_valid() {
        let (fixed, kinds) = fix_all(
            "config/luckperms/luckperms.yml",
            "storage-method: mysql\ndata:\n  address: 172.18.0.1:3306\n  database: minecraft\n  username: lp\n  password: 'p4ss' # keep\nredis:\n  address: localhost\n  password: hunter2\n",
        );

        assert_eq!(
            fixed,
            "storage-method: mysql\ndata:\n  address: 127.0.0.1:3306\n  database: minecraft\n  username: lp\n  password: '' # keep\nredis:\n  address: localhost\n  password: \"\"\n"
        );
        assert_eq!(
            kinds,
            [
                FindingKind::Endpoint,
                FindingKind::Secret,
                FindingKind::Secret
            ]
        );
    }

    #[test]
    fn discord_credentials_are_found_anywhere() {
        // Assembled here so that no scanner mistakes the fixture for a real credential.
        let token = format!("{}.{}.{}", "M".repeat(24), "abc123", "x".repeat(38));
        let webhook = format!(
            "https://discord.com/api/{}/123456/{}",
            "webhooks",
            "a".repeat(20)
        );
        let text = format!("{{\"bot\": \"{token}\", \"hooks\": [\"{webhook}\", \"{webhook}\"]}}");
        let (fixed, kinds) = fix_all("config/discord.json", &text);

        assert_eq!(fixed, "{\"bot\": \"\", \"hooks\": [\"\", \"\"]}");
        assert_eq!(kinds.len(), 3);

        let matches = scan_file("config/discord.json", &text, &PORTS);
        let serialized =
            serde_json::to_string(&matches.iter().map(|m| &m.finding).collect::<Vec<_>>()).unwrap();
        assert!(!serialized.contains(&token) && !serialized.contains(&webhook));
    }

    #[test]
    fn ids_are_unique_within_a_line() {
        let text = "{\"token\": \"abcdefgh\", \"nested\": {\"password\": \"ijklmnop\"}}";
        let matches = scan_file("a.json", text, &PORTS);

        assert_eq!(matches.len(), 2);
        assert_ne!(matches[0].finding.id, matches[1].finding.id);

        let text = "[{\"password\": \"abcdefgh\"}, {\"password\": \"ijklmnop\"}]";
        let matches = scan_file("a.json", text, &PORTS);
        assert_eq!(matches.len(), 2);
        let (fixed, _) = apply_fixes(text, &matches, &[matches[1].finding.id.clone()]);
        assert_eq!(
            fixed,
            "[{\"password\": \"abcdefgh\"}, {\"password\": \"\"}]"
        );
    }

    #[test]
    fn database_urls_never_show_credentials() {
        let text = "url = \"mysql://root:hunter2@db.example.net:3306/lp?useSSL=false\"\n";
        let matches = scan_file("config/mod.toml", text, &PORTS);

        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].finding.kind, FindingKind::Database);
        assert_eq!(matches[0].finding.preview, "mysql://db.example.net:3306/lp");
        assert!(!database_preview("jdbc:mysql://h/db;password=x").contains("password"));
    }

    #[test]
    fn ordinary_settings_are_left_alone() {
        let text = "max-tokens: 500\nsecret-rooms: true\nmessage.password: Enter your password now\nsupport: 25565\ntransport: 25565\naddress: default\nhost: 0.0.0.0\nhost: localhost\ntoken: ''\npassword: ${DB_PASSWORD}\n# password: old\n";

        assert!(scan_file("config/a.yml", text, &PORTS).is_empty());
    }

    #[test]
    fn mapped_ports_are_rewritten_only_for_port_keys() {
        let (fixed, _) = fix_all(
            "config/voicechat/voicechat-server.properties",
            "port=24454\nmax_voice_distance=24454\nbind_address=\n",
        );
        assert_eq!(
            fixed,
            "port=25601\nmax_voice_distance=24454\nbind_address=\n"
        );

        let (fixed, _) = fix_all("bluemap.conf", "webserverPort: 25565\n");
        assert_eq!(fixed, "webserverPort: 25600\n");
    }

    #[test]
    fn velocity_secret_and_variables_are_found() {
        let (fixed, kinds) = fix_all("forwarding.secret", "AbCdEf123456");
        assert_eq!(kinds, [FindingKind::Secret]);
        assert!(is_new_secret(&fixed));
        assert!(values("forwarding.secret", &fixed).is_empty());
        assert_ne!(new_secret("a"), new_secret("b"));

        assert_eq!(
            scan_variable("DB_PASSWORD", "hunter2", &PORTS)
                .unwrap()
                .finding
                .kind,
            FindingKind::Secret
        );
        assert_eq!(
            scan_variable("QUERY_PORT", "25565", &PORTS)
                .unwrap()
                .replacement,
            "25600"
        );
        assert!(scan_variable("MINECRAFT_VERSION", "1.21.1", &PORTS).is_none());
    }

    #[test]
    fn velocity_is_cut_off_but_still_starts() {
        let text = "bind = \"0.0.0.0:25577\"\nforwarding-secret-file = \"forwarding.secret\"\n[servers]\nlobby = \"lobby.hunger:25565\"\nsurvival = \"10.0.0.5:25565\"\ncreative = \"creative.zone\"\ntest = \"127.0.0.1:30066\"\ntry = [\"lobby\"]\n[forced-hosts]\n\"play.example.net\" = [\"lobby\"]\n[advanced]\nname = \"creative.zone\"\n";
        let (fixed, kinds) = fix_all("velocity.toml", text);

        assert_eq!(kinds, [FindingKind::Endpoint; 3]);
        assert_eq!(
            fixed,
            text.replace("lobby.hunger:25565", "127.0.0.1:25565")
                .replace("10.0.0.5:25565", "127.0.0.1:25565")
                .replacen("creative.zone", "127.0.0.1", 1)
        );
    }

    #[test]
    fn addresses_are_found_in_every_format() {
        for (path, text, expected) in [
            (
                "a.yml",
                "redis:\n  nodes:\n  - 10.0.0.5:6379\n  - \"db.example.net\" # main\n  - 'x'\n  - 2001:db8::5\n",
                vec!["10.0.0.5:6379", "db.example.net", "2001:db8::5"],
            ),
            (
                "a.yml",
                "servers:\n  lobby:\n    address: lobby:25565\n    motd: a.zone\n  hub: hub.zone\nlist: [a.example.net, b.example.net:80]\n- db.example.net:3306\n",
                vec![
                    "lobby:25565",
                    "hub.zone",
                    "a.example.net",
                    "b.example.net:80",
                    "db.example.net:3306",
                ],
            ),
            (
                "a.json",
                "{\n  \"hosts\": [\n    \"node.zone\",\n    \"10.0.0.5\"\n  ],\n  \"a.example.net\": 1,\n  \"x\": [\"c.example.net\", \"d\"]\n}",
                vec!["node.zone", "10.0.0.5", "c.example.net"],
            ),
            (
                "a.toml",
                "redis = { host = \"db.zone\", password = \"abc\" }\nversion = \"1.2.3.4\"\nurl = \"https://api.example.net/x\"\n",
                vec!["db.zone", "abc", "https://api.example.net/x"],
            ),
            (
                "a.xml",
                "<remote host=\"db.zone\" port='1'/>",
                vec!["db.zone"],
            ),
            (
                "a.properties",
                "seeds=10.0.0.5,10.0.0.6\nserver.port:25570\n",
                vec!["10.0.0.5", "10.0.0.6"],
            ),
            ("banned-ips.json", "[{\"ip\": \"10.0.0.5\"}]", vec![]),
        ] {
            assert_eq!(values(path, text), expected, "{text}");
        }

        let list = scan_variable("NODES", "a.example.net:1,localhost:2", &PORTS).unwrap();
        assert_eq!(list.finding.preview, "a.example.net:1");
        assert_eq!(list.replacement, "127.0.0.1:1,localhost:2");
    }

    #[test]
    fn locations_of_secrets_are_no_secrets() {
        let text =
            "forwarding-secret-file: forwarding.secret\ntokenPath: a/b\npassword-filename: c\n";
        assert!(values("a.yml", text).is_empty());
        assert!(secret_ranges("a.yml", text).is_empty());
        assert_eq!(values("a.yml", "secret-profile: abc\n"), ["abc"]);
    }

    #[test]
    fn decisions_only_count_for_their_value() {
        set_fingerprint_key("test");
        let scan = |text: &str| -> Vec<Finding> {
            scan_file("a.yml", text, &PORTS)
                .into_iter()
                .map(|found| found.finding)
                .collect()
        };
        let restore = |text: &str, findings: &[Finding]| {
            reviewed_text(FindingLocation::File, "a.yml", text, &PORTS, findings)
        };
        let (old, new) = ("token: abcdefgh\n", "token: ijklmnop\n");
        let mut kept = scan(old);
        kept[0].state = FindingState::Kept;
        assert!(!serde_json::to_string(&kept).unwrap().contains("abcdefgh"));

        assert_eq!(
            merge_findings(&kept, scan(old))[0].state,
            FindingState::Kept
        );
        assert_eq!(
            merge_findings(&kept, scan(new))[0].state,
            FindingState::Open
        );
        assert_eq!(restore(old, &kept), old);
        assert_eq!(restore(new, &kept), "token: \"\"\n");

        // Older findings take over the current value.
        kept[0].fingerprint = None;
        let merged = merge_findings(&kept, scan(new));
        assert_eq!(merged[0].state, FindingState::Kept);
        assert_eq!(
            merge_findings(&merged, scan(old))[0].state,
            FindingState::Open
        );
    }

    #[test]
    fn rescans_keep_decisions() {
        let text = "password: hunter2\ntoken: abcdefgh\n";
        let mut previous: Vec<Finding> = scan_file("a.yml", text, &PORTS)
            .into_iter()
            .map(|m| m.finding)
            .collect();
        previous[0].state = FindingState::Fixed;
        previous[1].state = FindingState::Kept;

        let scanned = scan_file("a.yml", "password: \"\"\ntoken: abcdefgh\n", &PORTS)
            .into_iter()
            .map(|m| m.finding)
            .collect();
        let merged = merge_findings(&previous, scanned);

        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].state, FindingState::Fixed);
        assert_eq!(merged[1].state, FindingState::Kept);
    }

    #[test]
    fn swapped_ports_stay_fixed() {
        let swapped = [
            PortMapping {
                from: 1000,
                to: 2000,
            },
            PortMapping {
                from: 2000,
                to: 1000,
            },
        ];
        let text = "port=1000\nweb-port=2000\n";
        let matches = scan_file("a.properties", text, &swapped);
        let ids: Vec<String> = matches.iter().map(|m| m.finding.id.clone()).collect();
        let (fixed, _) = apply_fixes(text, &matches, &ids);
        assert_eq!(fixed, "port=2000\nweb-port=1000\n");

        let previous: Vec<Finding> = matches
            .into_iter()
            .map(|m| Finding {
                state: FindingState::Fixed,
                ..m.finding
            })
            .collect();
        let scanned = scan_file("a.properties", &fixed, &swapped)
            .into_iter()
            .map(|m| m.finding)
            .collect();
        assert!(
            merge_findings(&previous, scanned)
                .iter()
                .all(|finding| finding.state == FindingState::Fixed)
        );
    }

    #[test]
    fn hidden_values_cover_more_than_the_review() {
        for (path, text, secret) in [
            ("a.yml", "# token: abcdef123", "abcdef123"),
            (
                "a.yml",
                "password: 'correct horse battery'",
                "correct horse battery",
            ),
            (
                "a.txt",
                "see https://user:hunter2@git.example.com/x",
                "user:hunter2",
            ),
            ("startup", "java -Dbot.token=abc123 -jar a.jar", "abc123"),
            ("startup", "run --api-key abc123 --fast", "abc123"),
            ("a.json", r#"{"a": {"apiKey": "k-1"}}"#, "k-1"),
            (
                "k.txt",
                "-----BEGIN RSA PRIVATE KEY-----\nabc\n-----END RSA PRIVATE KEY-----",
                "abc",
            ),
        ] {
            assert!(
                secret_ranges(path, text)
                    .iter()
                    .any(|range| text[range.clone()].contains(secret)),
                "{text}"
            );
        }
        for text in [
            "max-tokens: 100",
            "the token is shown here",
            "view-distance: 10",
        ] {
            assert!(secret_ranges("a.yml", text).is_empty(), "{text}");
        }
    }

    #[test]
    fn reverting_never_restores_unreviewed_values() {
        let copied = "enable-rcon=true\nrcon.password=hunter2\nmotd=hi\n";
        let mut findings: Vec<Finding> = scan_file("server.properties", copied, &[])
            .into_iter()
            .map(|found| found.finding)
            .collect();
        let restore = |findings: &[Finding]| {
            reviewed_text(
                FindingLocation::File,
                "server.properties",
                copied,
                &[],
                findings,
            )
        };
        let safe = "enable-rcon=false\nrcon.password=\nmotd=hi\n";

        assert_eq!(restore(&[]), safe);
        for finding in &mut findings {
            finding.state = FindingState::Fixed;
        }
        assert_eq!(restore(&findings), safe);
        for finding in &mut findings {
            finding.state = FindingState::Kept;
        }
        assert_eq!(restore(&findings), copied);
    }
}
