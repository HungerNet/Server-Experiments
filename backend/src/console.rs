//! Reads the console of a Minecraft server: follows it while it grows, and sums it up afterwards.

use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
};

const MAX_LINE_CHARS: usize = 2000;
const MAX_LINES: usize = 60_000;
/// Lines that stay when a log gets too long. Startup explains the most, so it is kept too.
const KEPT_START: usize = 10_000;
const KEPT_END: usize = 30_000;
/// How many equal lines prove that two parts of a log belong together.
const MATCHED_LINES: usize = 20;
const MAX_ISSUES: usize = 300;
const MAX_DETAIL_LINES: usize = 25;
const MAX_TITLE_CHARS: usize = 300;

static ANSI: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b[=>]").unwrap());
/// `[12:00:00] [Server thread/ERROR] [mod/]: text`, and Paper's `[12:00:00 ERROR]: text`.
static HEADER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^\[[^\]]*\d\d:\d\d:\d\d[^\]]*?(?:\] \[[^\]]*/| )(TRACE|DEBUG|INFO|WARN|ERROR|FATAL)\](?: \[[^\]]*\])*:? ?(.*)$",
    )
    .unwrap()
});
static EXCEPTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|\s)((?:[a-z_][\w$]*\.)+[A-Z][\w$]*(?:Exception|Error|Throwable|Failure))\b")
        .unwrap()
});
static FRAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*at (?:[\w.\-]+@?[^/\s]*/+)*(?:([\w\-]+)@[^/]*/)?([\w.$]+)\.([\w$<>]+)\(")
        .unwrap()
});
/// The file or module a stack frame belongs to, such as `~[create-6.0.2.jar%23123!/:?]`.
static FRAME_JAR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"~?\[([\w.+\- ]+?)\.jar").unwrap());
static FRAME_MODULE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"at TRANSFORMER/([\w\-]+)@").unwrap());
static VARIABLE_PART: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[0-9a-fA-F]{8}-[0-9a-fA-F-]{27}|@[0-9a-f]{4,}|0x[0-9a-fA-F]+|-?\d+(?:[.,]\d+)*")
        .unwrap()
});
static DONE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"Done \((\d+)(?:[.,](\d+))?(m?s)\)!").unwrap());
static BEHIND: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"Can't keep up!.*Running (\d+)ms").unwrap());
static CRASH_REPORT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[Cc]rash report .*?(?:to|at):? .*?(crash-reports/[\w.\-]+\.txt)").unwrap()
});
static MINECRAFT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"Starting minecraft server version ([\w.\-]+)").unwrap());
static LOADERS: LazyLock<[(&str, Regex); 6]> = LazyLock::new(|| {
    [
        ("Fabric", r"with Fabric Loader ([\w.+\-]+)"),
        ("Quilt", r"with Quilt Loader ([\w.+\-]+)"),
        (
            "NeoForge",
            r"(?:NeoForge mod loading, version |fml\.neoForgeVersion, )([\w.+\-]+)",
        ),
        (
            "Forge",
            r"(?:Forge mod loading, version |fml\.forgeVersion, )([\w.+\-]+)",
        ),
        ("Paper", r"running Paper version ([\w.+\-]+)"),
        ("Purpur", r"running Purpur version ([\w.+\-]+)"),
    ]
    .map(|(name, pattern)| (name, Regex::new(pattern).unwrap()))
});
static MOD_COUNT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"Loading (\d+) mods\b|Found (\d+) mods? files?\b|ModList: (\d+) mods").unwrap()
});
static MEAN_TICK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:Average time per tick|Mean tick time): ([\d.,]+) ?ms").unwrap()
});
static PERCENTILES: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"P50: ([\d.,]+)ms P95: ([\d.,]+)ms P99: ([\d.,]+)ms").unwrap());
/// Messages of the mod loaders about mods that do not fit together.
static MOD_PROBLEM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)requires (?:any )?version|requires .* which is missing|is incompatible with|Incompatible mods? (?:set|found)|Missing or unsupported mandatory dependencies|Mod ID: '|Mixin apply .*failed|MixinApplyError|InvalidMixinException|InvalidInjectionException|duplicate mods?\b|Failed to load mod|has failed to load correctly|Could not load '.*plugins|Unknown/missing dependency",
    )
    .unwrap()
});

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Error,
    Warning,
}

/// One kind of problem in a log, however often it was logged.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Issue {
    /// Stays the same between runs, so that they can be compared.
    pub signature: String,
    pub severity: Severity,
    pub title: String,
    pub exception: Option<String>,
    /// The mod that the stack trace points at.
    pub origin: Option<String>,
    pub detail: String,
    pub count: u32,
    pub is_mod_problem: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Summary {
    pub minecraft: Option<String>,
    pub loader: Option<String>,
    pub mods: Option<u32>,
    /// The duration Minecraft reports, which leaves out the time mods need to load.
    pub reported_startup_ms: Option<u64>,
    pub behind_count: u32,
    pub behind_max_ms: u64,
    pub tick_mean_ms: Option<f64>,
    pub tick_p95_ms: Option<f64>,
    pub tick_p99_ms: Option<f64>,
    pub crash_report: Option<String>,
    pub issues: Vec<Issue>,
    pub issues_truncated: bool,
}

pub fn clean(line: &str) -> String {
    let line = ANSI.replace_all(line, "");
    // A console that draws over its prompt only leaves the last version visible.
    let line = line.trim_end_matches(['\r', '\n']);
    let line = line.rsplit('\r').next().unwrap_or(line);

    match line.char_indices().nth(MAX_LINE_CHARS) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line.to_string(),
    }
}

pub fn is_started(line: &str) -> bool {
    DONE.is_match(line)
}

/// A console that is only available as "the last lines" and still has to be read without gaps.
#[derive(Default)]
pub struct Console {
    lines: Vec<String>,
    /// Every line that was ever added, including those that were left out since.
    total: usize,
}

impl Console {
    /// Splits a response into lines. The last one is left out while it is still being written.
    pub fn split(text: &str) -> Vec<String> {
        text.split_inclusive('\n')
            .filter(|line| line.ends_with('\n'))
            .map(clean)
            .collect()
    }

    /// Returns `false` when the fetched lines do not continue the known ones, so that some are
    /// missing in between.
    pub fn append(&mut self, fetched: &[String], is_everything: bool) -> bool {
        if self.lines.is_empty() {
            self.push(fetched);
            return true;
        }

        let longest = fetched.len().min(self.lines.len());
        for overlap in (1..=longest).rev() {
            if self.lines[self.lines.len() - overlap..] == fetched[..overlap] {
                self.push(&fetched[overlap..]);
                return true;
            }
        }
        if fetched.is_empty() {
            return true;
        }
        if !is_everything {
            return false;
        }

        // The known lines may have been shortened, or start later than the fetched ones.
        let end = self.last(MATCHED_LINES);
        if let Some(start) = fetched.windows(end.len()).rposition(|lines| lines == end) {
            let rest = start + end.len();
            self.push(&fetched[rest..]);
            return true;
        }

        self.push(&["[some lines are missing here]".into()]);
        self.push(fetched);
        true
    }

    /// Adds lines from another source, leaving out what is known already.
    pub fn complete(&mut self, others: Vec<String>) {
        let known: HashSet<&String> = self.lines.iter().collect();
        let missing: Vec<String> = others
            .into_iter()
            .filter(|line| !known.contains(line))
            .collect();
        self.push(&missing);
    }

    fn push(&mut self, lines: &[String]) {
        self.total += lines.len();
        self.lines.extend_from_slice(lines);
        if self.lines.len() > MAX_LINES {
            let removed = self.lines.len() - KEPT_START - KEPT_END;
            self.lines.splice(
                KEPT_START..KEPT_START + removed,
                [format!("[{removed} lines were left out here]")],
            );
        }
    }

    pub fn last(&self, count: usize) -> &[String] {
        &self.lines[self.lines.len().saturating_sub(count)..]
    }

    pub fn position(&self) -> usize {
        self.total
    }

    pub fn since(&self, position: usize) -> &[String] {
        self.last(self.total.saturating_sub(position))
    }

    pub fn lines(&self) -> &[String] {
        &self.lines
    }

    pub fn into_lines(self) -> Vec<String> {
        self.lines
    }
}

/// What the server answered to a command about one chunk.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Reply {
    /// The chunk is marked. `false` means that it already was before.
    Marked(bool),
    Loaded,
    NotLoaded,
    Refused(String),
}

pub fn chunk_reply(line: &str) -> Option<Reply> {
    let message = HEADER
        .captures(line)
        .map_or(line, |captures| {
            captures.get(2).map_or("", |text| text.as_str())
        })
        .trim();

    if message.starts_with("Marked chunk ") {
        Some(Reply::Marked(true))
    } else if message == "No chunks were marked for force loading" {
        Some(Reply::Marked(false))
    } else if message == "That position is not loaded" {
        Some(Reply::NotLoaded)
    } else if matches!(message, "Test passed" | "Test failed")
        || message.starts_with("That position is out of this world")
    {
        Some(Reply::Loaded)
    } else if [
        "Unknown dimension '",
        "Unknown or incomplete command",
        "Incorrect argument for command",
        "That position is outside the allowed boundaries",
        "An unexpected error occurred trying to execute that command",
    ]
    .iter()
    .any(|start| message.starts_with(start))
    {
        Some(Reply::Refused(shorten(message)))
    } else {
        None
    }
}

/// Explains the usual reasons why a server does not start.
pub fn explain(lines: &[String]) -> Option<&'static str> {
    const REASONS: [(&[&str], &str); 5] = [
        (
            &["You need to agree to the EULA"],
            "Minecraft's EULA is not accepted in this experiment. Set eula=true in eula.txt if you agree to it.",
        ),
        (
            &[
                "UnsupportedClassVersionError",
                "has been compiled by a more recent version of the Java Runtime",
                "requires running the server with Java",
            ],
            "This version needs a different Java version. Choose another Docker image on the server's startup page.",
        ),
        (
            &[
                "java.lang.OutOfMemoryError",
                "insufficient memory for the Java Runtime",
            ],
            "Java ran out of memory.",
        ),
        (
            &["FAILED TO BIND TO PORT", "Address already in use"],
            "A port that the server needs is already in use.",
        ),
        (
            &[
                "Unable to access jarfile",
                "Could not find or load main class",
            ],
            "The server's program file is missing. Check the startup command.",
        ),
    ];

    REASONS
        .iter()
        .find(|(texts, _)| {
            lines
                .iter()
                .any(|line| texts.iter().any(|text| line.contains(text)))
        })
        .map(|(_, reason)| *reason)
}

/// The description of a crash report and the exception below it.
pub fn crash_reason(report: &str) -> Option<String> {
    let mut lines = report.lines().map(str::trim);
    let description = lines.find_map(|line| line.strip_prefix("Description: "))?;
    let exception = lines.find(|line| !line.is_empty()).unwrap_or_default();

    Some(shorten(&if exception.is_empty() {
        description.to_string()
    } else {
        format!("{description} ({exception})")
    }))
}

/// Replaces secrets. Lines are also looked at without their header, which would hide a key.
pub fn mask(lines: &[String]) -> Vec<String> {
    let text = crate::diff::mask("console.log", &lines.join("\n"), "").0;
    let masked: Vec<&str> = text.split('\n').collect();

    let (headers, messages): (Vec<&str>, Vec<&str>) = masked
        .iter()
        .map(|line| {
            let start = HEADER
                .captures(line)
                .and_then(|captures| captures.get(2))
                .map_or(0, |message| message.start());
            line.split_at(start)
        })
        .unzip();
    let messages = crate::diff::mask("console.log", &messages.join("\n"), "").0;
    let messages: Vec<&str> = messages.split('\n').collect();

    if messages.len() != headers.len() {
        return masked.into_iter().map(str::to_string).collect();
    }

    headers
        .iter()
        .zip(messages)
        .map(|(header, message)| format!("{header}{message}"))
        .collect()
}

fn milliseconds(captures: &regex::Captures) -> Option<u64> {
    let whole: u64 = captures[1].parse().ok()?;
    if &captures[3] == "ms" {
        return Some(whole);
    }
    let fraction = captures.get(2).map_or("", |fraction| fraction.as_str());

    Some(whole * 1000 + format!("{fraction:0<3}").get(..3)?.parse::<u64>().ok()?)
}

fn number(text: &str) -> Option<f64> {
    text.replace(',', ".").parse().ok()
}

fn shorten(text: &str) -> String {
    match text.char_indices().nth(MAX_TITLE_CHARS) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_string(),
    }
}

/// Everything in one message, including the lines that follow it without their own header.
struct Entry<'a> {
    level: &'a str,
    message: &'a str,
    rest: &'a [String],
}

fn origin(rest: &[String]) -> Option<String> {
    const PLATFORM: [&str; 16] = [
        "minecraft",
        "neoforge",
        "forge",
        "server",
        "fabric-loader",
        "fabric-server",
        "fmlcore",
        "fmlloader",
        "fml_loader",
        "modlauncher",
        "bootstraplauncher",
        "securejarhandler",
        "sponge-mixin",
        "paper",
        "authlib",
        "brigadier",
    ];

    rest.iter()
        .filter(|line| line.trim_start().starts_with("at "))
        .find_map(|line| {
            let name = FRAME_MODULE
                .captures(line)
                .or_else(|| FRAME_JAR.captures(line))?
                .get(1)?
                .as_str();
            let lower = name.to_ascii_lowercase();
            let is_platform = PLATFORM.iter().any(|platform| {
                lower == *platform
                    || lower
                        .strip_prefix(platform)
                        .and_then(|rest| rest.strip_prefix('-'))
                        .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
            }) || [
                "netty",
                "guava",
                "gson",
                "log4j",
                "datafixerupper",
                "fastutil",
                "intermediary",
                "client-",
                "server-",
            ]
            .iter()
            .any(|library| lower.starts_with(library));

            (!is_platform).then(|| name.to_string())
        })
}

fn issue(entry: &Entry) -> Option<Issue> {
    let has_trace = entry
        .rest
        .iter()
        .any(|line| line.trim_start().starts_with("at "));
    let is_mod_problem = MOD_PROBLEM.is_match(entry.message)
        || entry.rest.iter().any(|line| MOD_PROBLEM.is_match(line));
    let severity = match entry.level {
        "ERROR" | "FATAL" => Severity::Error,
        "WARN" if has_trace || is_mod_problem => Severity::Warning,
        // Some loaders print why they give up without a level.
        "INFO" | "" if has_trace && EXCEPTION.is_match(entry.message) => Severity::Error,
        _ => return None,
    };

    let exception = std::iter::once(entry.message)
        .chain(entry.rest.iter().map(String::as_str))
        .find_map(|line| Some(EXCEPTION.captures(line)?[1].to_string()));
    let first_frame = entry.rest.iter().find_map(|line| {
        let frame = FRAME.captures(line)?;
        Some(format!("{}.{}", &frame[2], &frame[3]))
    });
    let title = match entry.message.trim() {
        "" => entry.rest.first().map_or("", |line| line.trim()),
        message => message,
    };
    let normalized = VARIABLE_PART.replace_all(title, "#");
    let digest = Sha256::digest(format!(
        "{severity:?}\0{normalized}\0{}\0{}",
        exception.as_deref().unwrap_or_default(),
        first_frame.as_deref().unwrap_or_default(),
    ));

    let mut detail: Vec<String> = entry.rest.iter().take(MAX_DETAIL_LINES).cloned().collect();
    // The cause is usually what matters, and it stands below the first trace.
    detail.extend(
        entry
            .rest
            .iter()
            .skip(MAX_DETAIL_LINES)
            .filter(|line| line.starts_with("Caused by"))
            .take(5)
            .cloned(),
    );

    Some(Issue {
        signature: hex::encode(&digest[..12]),
        severity,
        title: shorten(title),
        exception,
        origin: origin(entry.rest),
        detail: detail.join("\n"),
        count: 1,
        is_mod_problem,
    })
}

pub fn summarize(lines: &[String]) -> Summary {
    let mut summary = Summary::default();
    let mut entries: Vec<Entry> = Vec::new();
    let mut starts = Vec::new();

    for (index, line) in lines.iter().enumerate() {
        if let Some(captures) = HEADER.captures(line) {
            let (_, [level, message]) = captures.extract();
            starts.push((index, level, message));
        } else if starts.is_empty() || EXCEPTION.is_match(line) && line.starts_with("Exception in")
        {
            starts.push((index, "", line.as_str()));
        }

        if let Some(captures) = MINECRAFT.captures(line) {
            summary.minecraft = Some(captures[1].into());
        }
        if summary.loader.is_none() {
            summary.loader = LOADERS
                .iter()
                .find_map(|(name, regex)| Some(format!("{name} {}", &regex.captures(line)?[1])));
        }
        if summary.mods.is_none()
            && let Some(captures) = MOD_COUNT.captures(line)
        {
            summary.mods = captures
                .iter()
                .skip(1)
                .flatten()
                .find_map(|count| count.as_str().parse().ok());
        }
        if summary.reported_startup_ms.is_none()
            && let Some(captures) = DONE.captures(line)
        {
            summary.reported_startup_ms = milliseconds(&captures);
        }
        if let Some(captures) = BEHIND.captures(line) {
            summary.behind_count += 1;
            summary.behind_max_ms = summary
                .behind_max_ms
                .max(captures[1].parse().unwrap_or_default());
        }
        // Forge lists every dimension and ends with the overall time.
        if let Some(captures) = MEAN_TICK.captures(line) {
            summary.tick_mean_ms = number(&captures[1]);
        }
        if let Some(captures) = PERCENTILES.captures(line) {
            summary.tick_p95_ms = number(&captures[2]);
            summary.tick_p99_ms = number(&captures[3]);
        }
        if let Some(captures) = CRASH_REPORT.captures(line) {
            summary.crash_report = Some(captures[1].into());
        }
    }

    for (position, (index, level, message)) in starts.iter().enumerate() {
        let end = starts
            .get(position + 1)
            .map_or(lines.len(), |(index, _, _)| *index);
        entries.push(Entry {
            level,
            message,
            rest: &lines[index + 1..end],
        });
    }

    let mut positions: HashMap<String, usize> = HashMap::new();
    for found in entries.iter().filter_map(issue) {
        match positions.get(&found.signature) {
            Some(position) => summary.issues[*position].count += 1,
            None if summary.issues.len() >= MAX_ISSUES => summary.issues_truncated = true,
            None => {
                positions.insert(found.signature.clone(), summary.issues.len());
                summary.issues.push(found);
            }
        }
    }
    summary
        .issues
        .sort_by_key(|issue| (!issue.is_mod_problem, issue.severity == Severity::Warning));

    summary
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &str) -> Vec<String> {
        text.lines().map(str::to_string).collect()
    }

    #[test]
    fn consoles_are_followed_without_gaps_or_repeats() {
        let mut console = Console::default();
        console.append(&lines("a\nb\nb"), true);
        console.append(&lines("b\nb\nb\nc"), false);
        assert_eq!(console.last(9), lines("a\nb\nb\nb\nc"));
        assert!(!console.append(&lines("x\ny"), false));
        console.append(&lines("x\ny"), true);
        assert_eq!(
            console.last(3),
            lines("[some lines are missing here]\nx\ny")
        );

        let everything = lines("before\n[some lines are missing here]\nx\ny\nnew");
        let mut short = Console::default();
        short.append(&lines("other\n[some lines are missing here]\nx\ny"), true);
        short.lines.remove(0);
        assert!(short.append(&everything, true));
        assert_eq!(
            short.last(9),
            lines("[some lines are missing here]\nx\ny\nnew")
        );

        console.complete(lines("y\nz"));
        assert_eq!(console.last(2), lines("y\nz"));
    }

    #[test]
    fn unfinished_and_colored_lines_are_handled() {
        assert_eq!(
            Console::split("\x1b[32mone\x1b[0m\r\n> \r[12:00:00] two\r\nthr"),
            lines("one\n[12:00:00] two")
        );
    }

    #[test]
    fn versions_and_performance_are_recognized() {
        let summary = summarize(&lines(
            "[12:00:00] [main/INFO]: Loading Minecraft 1.21.1 with Fabric Loader 0.16.5\n\
            [12:00:01] [main/INFO]: Loading 214 mods:\n\
            [12:00:02] [Server thread/INFO]: Starting minecraft server version 1.21.1\n\
            [12:00:09] [Server thread/INFO]: Done (12.345s)! For help, type \"help\"\n\
            [12:01:00] [Server thread/WARN]: Can't keep up! Is the server overloaded? Running 2500ms or 50 ticks behind\n\
            [12:01:01] [Server thread/INFO]: The game is running normally\n\
            Average time per tick: 7.4ms (Target: 50.0ms)\n\
            Percentiles: P50: 6.1ms P95: 14.2ms P99: 31.0ms, sample: 100",
        ));

        assert_eq!(summary.minecraft.as_deref(), Some("1.21.1"));
        assert_eq!(summary.loader.as_deref(), Some("Fabric 0.16.5"));
        assert_eq!(summary.mods, Some(214));
        assert_eq!(summary.reported_startup_ms, Some(12_345));
        assert_eq!((summary.behind_count, summary.behind_max_ms), (1, 2500));
        assert_eq!(summary.tick_mean_ms, Some(7.4));
        assert_eq!(
            (summary.tick_p95_ms, summary.tick_p99_ms),
            (Some(14.2), Some(31.0))
        );
        assert!(summary.issues.is_empty());

        let forge = summarize(&lines(
            "[22Dec2026 12:00:00.123] [main/INFO] [cpw.mods.modlauncher.Launcher/MODLAUNCHER]: ModLauncher running: args [--fml.neoForgeVersion, 21.1.90, --fml.mcVersion, 1.21.1]\n\
            [22Dec2026 12:00:05.000] [Server thread/INFO] [minecraft/DedicatedServer]: Done (4,2s)! For help, type \"help\"\n\
            [22Dec2026 12:00:06.000] [Server thread/INFO] [minecraft/DedicatedServer]: Overall: Mean tick time: 5.432 ms. Mean TPS: 20.000",
        ));
        assert_eq!(forge.loader.as_deref(), Some("NeoForge 21.1.90"));
        assert_eq!(forge.reported_startup_ms, Some(4200));
        assert_eq!(forge.tick_mean_ms, Some(5.432));
    }

    #[test]
    fn the_same_problem_is_grouped_and_comparable() {
        let first = summarize(&lines(
            "[12:00:00] [Worker-Main-3/ERROR]: Feature placement failed at 120, -14\n\
            java.lang.IllegalStateException: no biome at 12\n\
            \tat com.example.trees.TreeFeature.place(TreeFeature.java:41) ~[trees-1.2.jar:?]\n\
            \tat net.minecraft.world.Chunk.run(Chunk.java:10) ~[server-intermediary.jar:?]\n\
            [12:00:01] [Worker-Main-1/ERROR]: Feature placement failed at 7, 9\n\
            java.lang.IllegalStateException: no biome at 99\n\
            \tat com.example.trees.TreeFeature.place(TreeFeature.java:41) ~[trees-1.2.jar:?]",
        ));
        let later = summarize(&lines(
            "[18:30:00 ERROR]: Feature placement failed at 1, 1\n\
            java.lang.IllegalStateException: no biome at 5\n\
            \tat com.example.trees.TreeFeature.place(TreeFeature.java:44) ~[trees-1.3.jar:?]",
        ));

        assert_eq!(first.issues.len(), 1);
        assert_eq!(first.issues[0].count, 2);
        assert_eq!(first.issues[0].origin.as_deref(), Some("trees-1.2"));
        assert_eq!(
            first.issues[0].exception.as_deref(),
            Some("java.lang.IllegalStateException")
        );
        assert_eq!(first.issues[0].signature, later.issues[0].signature);
    }

    #[test]
    fn incompatible_mods_come_first() {
        let summary = summarize(&lines(
            "[12:00:00] [main/ERROR]: Something else\n\
            [12:00:01] [main/ERROR]: Incompatible mods found!\n\
            net.fabricmc.loader.impl.FormattedException: Some of your mods are incompatible with the game or each other!\n\
            \t - Mod 'Create' (create) 6.0.2 requires version 1.0 or later of flywheel, which is missing!",
        ));

        assert_eq!(summary.issues[0].title, "Incompatible mods found!");
        assert!(summary.issues[0].is_mod_problem);
        assert!(summary.issues[0].detail.contains("flywheel"));
        assert!(!summary.issues[1].is_mod_problem);
    }

    #[test]
    fn replies_about_chunks_are_understood() {
        let reply = |text: &str| chunk_reply(&format!("[12:00:00] [Server thread/INFO]: {text}"));

        assert_eq!(
            reply("Marked chunk [3, -4] in minecraft:overworld to be force loaded"),
            Some(Reply::Marked(true))
        );
        assert_eq!(reply("Test failed"), Some(Reply::Loaded));
        assert_eq!(reply("That position is not loaded"), Some(Reply::NotLoaded));
        assert!(matches!(
            chunk_reply("[12:00:00 INFO]: Unknown dimension 'a:b'"),
            Some(Reply::Refused(_))
        ));
        assert_eq!(reply("<Alex> Marked chunk"), None);
        assert_eq!(chunk_reply("> execute in a:b run forceload add 1 1"), None);
    }

    #[test]
    fn secrets_are_hidden_in_logs() {
        let masked = mask(&lines(
            "[12:00:00] [main/INFO]: bot-token = MTE4aaaaaaaaaaaaaaaaaaaa.GabcdE.bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\n\
            [12:00:01] [main/INFO] [sql/]: password: hunter2hunter2\n\
            [12:00:02] [main/INFO]: Done",
        ));

        assert_eq!(masked.len(), 3);
        assert!(!masked[0].contains("GabcdE") && !masked[1].contains("hunter2"));
        assert!(masked[1].starts_with("[12:00:01] [main/INFO] [sql/]: password: "));
        assert_eq!(masked[2], "[12:00:02] [main/INFO]: Done");
    }

    #[test]
    fn crashes_are_explained() {
        assert_eq!(
            crash_reason("---- Minecraft Crash Report ----\n// Oops\n\nDescription: Exception generating new chunk\n\njava.lang.NullPointerException: x\n\tat a.b(c)").as_deref(),
            Some("Exception generating new chunk (java.lang.NullPointerException: x)")
        );
        assert!(explain(&lines("[a] You need to agree to the EULA in order to run")).is_some());
        assert!(explain(&lines("all good")).is_none());
    }

    #[test]
    fn crash_reports_and_plain_warnings() {
        let summary = summarize(&lines(
            "[12:00:00] [main/WARN]: Reference map 'x.json' could not be read\n\
            [12:00:01] [Server thread/ERROR]: This crash report has been saved to: /home/container/./crash-reports/crash-2026-12-22_12.00.00-server.txt",
        ));

        assert_eq!(
            summary.crash_report.as_deref(),
            Some("crash-reports/crash-2026-12-22_12.00.00-server.txt")
        );
        assert_eq!(summary.issues.len(), 1);
    }
}
