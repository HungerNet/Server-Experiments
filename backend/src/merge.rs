//! Carries the changes of an experiment over to its original, line by line.
//!
//! The experiment's files cannot simply be copied back: the review replaced tokens, ports, and
//! addresses in them, and the original may have changed in the meantime. So this works out what
//! was changed since the review, and only offers to repeat that on the original's current text.

use crate::diff::{Hunk, Masker, hunks};
use serde::Serialize;
use std::{collections::BTreeMap, ops::Range};

const CONTEXT: usize = 3;
/// More separate changes than this come from a program that rewrote the file, not from a person.
const MAX_PARTS: usize = 500;

/// The versions of one file. A missing one means that the file does not exist there.
pub struct Versions<'a> {
    pub path: &'a str,
    /// The original at the time it was copied.
    pub copied: Option<&'a str>,
    /// The same after the review replaced what could reach production.
    pub reviewed: Option<&'a str>,
    /// The same with everything replaced that the review recognizes, whatever was decided there.
    /// A test token that was entered by hand belongs on the original just as little.
    pub isolated: Option<&'a str>,
    pub experiment: Option<&'a str>,
    pub original: Option<&'a str>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PartState {
    Ready,
    /// The original has the same change already.
    Done,
    Blocked,
}

/// One change that can be applied by itself.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Part {
    pub state: PartState,
    pub reason: Option<&'static str>,
    /// What it replaces in the lines of the original.
    range: Range<usize>,
    before: Vec<String>,
    after: Vec<String>,
}

/// A part as it is shown, without secrets.
#[derive(Clone, Debug, Serialize)]
pub struct PartView {
    pub state: PartState,
    pub reason: Option<&'static str>,
    /// The first line in the original, counted from 1.
    pub line: usize,
    pub context_before: String,
    /// Missing when nothing is replaced, which is not the same as an empty line.
    pub before: Option<String>,
    pub after: Option<String>,
    /// Whether it brings a secret along that was entered in the experiment.
    pub has_secret: bool,
    pub context_after: String,
}

const REVIEWED: &str = "This is a secret, port, or address that the review checks. Change it by hand if the original needs it.";
const PORT: &str = "This contains a port that only the experiment uses.";
const BOTH: &str = "The original was changed here too since it was copied.";

fn lines(text: &str) -> Vec<&str> {
    // Joining these again gives exactly the same text, whether or not it ends with a line break.
    text.split('\n').collect()
}

fn owned(lines: &[&str]) -> Vec<String> {
    lines.iter().map(|line| line.to_string()).collect()
}

fn has_port(lines: &[String], ports: &[u16]) -> bool {
    lines
        .iter()
        .flat_map(|line| line.split(|character: char| !character.is_ascii_digit()))
        .filter_map(|number| number.parse::<u16>().ok())
        .any(|number| ports.contains(&number))
}

fn touches(a: &Range<usize>, b: &Range<usize>) -> bool {
    a.start <= b.end && b.start <= a.end
}

/// Lists the changes to one file. `ports` are the ones that only the experiment uses.
pub fn parts(versions: &Versions, ports: &[u16]) -> Result<Vec<Part>, &'static str> {
    let Some(experiment) = versions.experiment else {
        return Err("Deleted files are not deleted on the original.");
    };

    let (Some(copied), Some(reviewed), Some(isolated)) =
        (versions.copied, versions.reviewed, versions.isolated)
    else {
        return new_file(experiment, versions.original, ports);
    };
    let Some(original) = versions.original else {
        return Err("The original no longer has this file.");
    };

    let parts = if versions.path.ends_with(".properties") {
        properties(copied, reviewed, isolated, experiment, original, ports)?
    } else {
        text(copied, reviewed, isolated, experiment, original, ports)?
    };
    if parts.len() > MAX_PARTS {
        return Err("The whole file was rewritten, so its changes cannot be told apart.");
    }

    Ok(parts)
}

fn new_file(
    experiment: &str,
    original: Option<&str>,
    ports: &[u16],
) -> Result<Vec<Part>, &'static str> {
    let after = owned(&lines(experiment));
    let (state, reason) = match original {
        Some(original) if original == experiment => (PartState::Done, None),
        Some(_) => return Err("The original has a different file with this name by now."),
        None if has_port(&after, ports) => (PartState::Blocked, Some(PORT)),
        None => (PartState::Ready, None),
    };

    Ok(vec![Part {
        state,
        reason,
        range: 0..0,
        before: Vec::new(),
        after,
    }])
}

fn text(
    copied: &str,
    reviewed: &str,
    isolated: &str,
    experiment: &str,
    original: &str,
    ports: &[u16],
) -> Result<Vec<Part>, &'static str> {
    let (copied, reviewed, isolated) = (lines(copied), lines(reviewed), lines(isolated));
    let (experiment, original) = (lines(experiment), lines(original));
    if copied.len() != reviewed.len() || copied.len() != isolated.len() {
        return Err(
            "The review replaced several lines in this file, so it has to be changed by hand.",
        );
    }

    let is_replaced =
        |index: usize| copied[index] != reviewed[index] || copied[index] != isolated[index];
    // A replaced line that only moved would arrive on the original as a new line.
    let replacements: Vec<&str> = (0..copied.len())
        .filter(|index| is_replaced(*index))
        .flat_map(|index| [reviewed[index].trim(), copied[index].trim()])
        .filter(|line| !line.is_empty())
        .collect();
    let original_hunks = hunks(&copied, &original);

    Ok(hunks(&reviewed, &experiment)
        .into_iter()
        .map(|Hunk { range, lines }| {
            let part = |state, reason, position: usize, length: usize| Part {
                state,
                reason,
                range: position..position + length,
                before: owned(&original[position..position + length]),
                after: lines.clone(),
            };
            // Lines that the original added or removed further up move everything below them.
            let position = |index: usize| {
                original_hunks
                    .iter()
                    .filter(|hunk| hunk.range.end <= index && hunk.range.start < index)
                    .fold(index, |position, hunk| {
                        position + hunk.lines.len() - hunk.range.len()
                    })
            };

            let same = original_hunks
                .iter()
                .find(|hunk| hunk.range == range && hunk.lines == lines);
            if same.is_some() {
                return part(PartState::Done, None, position(range.start), lines.len());
            }
            let blocked = |reason| Part {
                state: PartState::Blocked,
                reason: Some(reason),
                range: 0..0,
                before: owned(&reviewed[range.clone()]),
                after: lines.clone(),
            };
            if range.clone().any(is_replaced)
                || lines.iter().any(|line| replacements.contains(&line.trim()))
            {
                return blocked(REVIEWED);
            }
            if has_port(&lines, ports) {
                return blocked(PORT);
            }
            if original_hunks
                .iter()
                .any(|hunk| touches(&hunk.range, &range))
            {
                return blocked(BOTH);
            }

            let start = position(range.start);
            // This always holds, but a wrong place would damage a production config.
            if original.get(start..start + range.len()) != Some(&copied[range.clone()]) {
                return blocked(BOTH);
            }

            part(PartState::Ready, None, start, range.len())
        })
        .collect())
}

/// The line and position of every key. Java does not keep the order, so only keys can be compared.
fn entries<'a>(lines: &[&'a str]) -> Result<BTreeMap<&'a str, (usize, &'a str)>, &'static str> {
    let mut entries = BTreeMap::new();
    for (index, line) in lines.iter().enumerate() {
        let content = line.trim();
        if content.is_empty() || content.starts_with(['#', '!']) {
            continue;
        }
        let trailing = content.len() - content.trim_end_matches('\\').len();
        let key = content.split(['=', ':']).next().unwrap_or(content).trim();
        if trailing % 2 == 1
            || key.ends_with('\\')
            || entries.insert(key, (index, content)).is_some()
        {
            return Err("This file has an unusual format, so it has to be changed by hand.");
        }
    }

    Ok(entries)
}

fn properties(
    copied: &str,
    reviewed: &str,
    isolated: &str,
    experiment: &str,
    original: &str,
    ports: &[u16],
) -> Result<Vec<Part>, &'static str> {
    let original_lines = lines(original);
    let copied = entries(&lines(copied))?;
    let reviewed = entries(&lines(reviewed))?;
    let isolated = entries(&lines(isolated))?;
    let experiment = entries(&lines(experiment))?;
    let original = entries(&original_lines)?;
    // Before the empty line that a final line break leaves.
    let end = original_lines.len() - usize::from(original_lines.last() == Some(&""));

    let mut keys: Vec<&str> = reviewed.keys().chain(experiment.keys()).copied().collect();
    keys.sort_unstable();
    keys.dedup();

    let value = |entries: &BTreeMap<&str, (usize, &str)>, key: &str| {
        entries.get(key).map(|(_, line)| line.to_string())
    };
    let mut parts = Vec::new();
    for key in keys {
        let (old, new) = (value(&reviewed, key), value(&experiment, key));
        if old == new {
            continue;
        }
        let (source, now) = (value(&copied, key), value(&original, key));
        let after: Vec<String> = new.clone().into_iter().collect();

        let (state, reason) = if source != old || source != value(&isolated, key) {
            (PartState::Blocked, Some(REVIEWED))
        } else if now == new {
            (PartState::Done, None)
        } else if has_port(&after, ports) {
            (PartState::Blocked, Some(PORT))
        } else if now != source {
            (PartState::Blocked, Some(BOTH))
        } else {
            (PartState::Ready, None)
        };
        let range = match original.get(key) {
            Some((index, _)) => *index..index + 1,
            None => end..end,
        };
        parts.push(Part {
            state,
            reason,
            before: match state {
                PartState::Blocked => old.into_iter().collect(),
                _ => owned(&original_lines[range.clone()]),
            },
            range,
            after,
        });
    }
    // New keys are all added at the end, everything else has its own line.
    parts.sort_by_key(|part| part.range.start);

    Ok(parts)
}

/// The original's text with the chosen parts. Fails instead of applying only some of them.
pub fn apply(
    path: &str,
    original: Option<&str>,
    parts: &[Part],
    chosen: &[usize],
) -> Result<String, String> {
    let mut chosen: Vec<&Part> = chosen
        .iter()
        .map(|index| {
            parts
                .get(*index)
                .filter(|part| part.state == PartState::Ready)
                .ok_or_else(|| format!("A selected change to {path} cannot be applied."))
        })
        .collect::<Result<_, _>>()?;
    chosen.sort_by_key(|part| part.range.start);
    if chosen
        .windows(2)
        .any(|pair| std::ptr::eq(pair[0], pair[1]) || pair[0].range.end > pair[1].range.start)
    {
        return Err(format!("The selected changes to {path} overlap."));
    }

    let Some(original) = original else {
        return Ok(chosen
            .iter()
            .flat_map(|part| part.after.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join("\n"));
    };

    let lines = lines(original);
    let mut result: Vec<&str> = Vec::with_capacity(lines.len());
    let mut position = 0;
    for part in chosen {
        result.extend(&lines[position..part.range.start]);
        result.extend(part.after.iter().map(String::as_str));
        position = part.range.end;
    }
    result.extend(&lines[position..]);

    Ok(result.join("\n"))
}

/// Whether the result is broken although the file it comes from is not. Mods read more than the
/// standards allow, so a file that is invalid to begin with says nothing.
pub fn breaks_syntax(path: &str, source: &str, result: &str) -> bool {
    let path = path.to_ascii_lowercase();
    let is_valid = |text: &str| {
        if path.ends_with(".json") {
            serde_json::from_str::<serde::de::IgnoredAny>(text).is_ok()
        } else if path.ends_with(".toml") {
            toml::from_str::<toml::Table>(text).is_ok()
        } else {
            true
        }
    };

    is_valid(source) && !is_valid(result)
}

pub fn view(versions: &Versions, parts: &[Part]) -> Vec<PartView> {
    let texts: Vec<&str> = [
        versions.copied,
        versions.reviewed,
        versions.experiment,
        versions.original,
    ]
    .into_iter()
    .flatten()
    .collect();
    let mut masker = Masker::new(versions.path, &texts);
    let original = lines(versions.original.unwrap_or_default());

    parts
        .iter()
        .map(|part| {
            // Blocked parts have no place in the original.
            let range = match part.state {
                PartState::Blocked => 0..0,
                _ => part.range.clone(),
            };
            let before: Vec<String> = part.before.iter().map(|line| masker.mask(line)).collect();
            let after = (!part.after.is_empty()).then(|| masker.mask(&part.after.join("\n")));
            let has_secret = part.after.iter().any(|line| {
                let masked = masker.mask(line);
                masked != *line && !before.contains(&masked)
            });
            PartView {
                state: part.state,
                reason: part.reason,
                line: range.start + 1,
                context_before: masker
                    .mask(&original[range.start.saturating_sub(CONTEXT)..range.start].join("\n")),
                before: (!before.is_empty()).then(|| before.join("\n")),
                after,
                has_secret,
                context_after: match part.state {
                    PartState::Blocked => String::new(),
                    _ => masker.mask(
                        &original[range.end..(range.end + CONTEXT).min(original.len())].join("\n"),
                    ),
                },
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use PartState::{Blocked, Done, Ready};

    fn versions<'a>(
        path: &'a str,
        copied: &'a str,
        reviewed: &'a str,
        experiment: &'a str,
        original: &'a str,
    ) -> Versions<'a> {
        Versions {
            path,
            copied: Some(copied),
            reviewed: Some(reviewed),
            isolated: Some(reviewed),
            experiment: Some(experiment),
            original: Some(original),
        }
    }

    fn states(parts: &[Part]) -> Vec<PartState> {
        parts.iter().map(|part| part.state).collect()
    }

    fn everything(versions: &Versions) -> String {
        let parts = parts(versions, &[25600]).unwrap();
        let ready: Vec<usize> = (0..parts.len())
            .filter(|index| parts[*index].state == Ready)
            .collect();

        apply(versions.path, versions.original, &parts, &ready).unwrap()
    }

    #[test]
    fn only_the_change_reaches_the_original() {
        let copied = "a = 1\nx\ny\ntoken = \"real\"\nz\nb = 2\n";
        let reviewed = "a = 1\nx\ny\ntoken = \"\"\nz\nb = 2\n";
        let experiment = "a = 5\nx\ny\ntoken = \"\"\nz\nb = 2\nc = 3\n";
        // The original got two new lines at its start and a new token.
        let original = "# note\n# note\na = 1\nx\ny\ntoken = \"newer\"\nz\nb = 2\n";
        let versions = versions("a.toml", copied, reviewed, experiment, original);

        // The new lines touch the change of `a`, so a person has to look at that one.
        assert_eq!(states(&parts(&versions, &[]).unwrap()), [Blocked, Ready]);
        assert_eq!(
            everything(&versions),
            "# note\n# note\na = 1\nx\ny\ntoken = \"newer\"\nz\nb = 2\nc = 3\n"
        );
    }

    #[test]
    fn places_move_with_the_original() {
        let copied = "1\n2\n3\n4\n5\n6\n7\n8";
        let versions = versions(
            "a.yml",
            copied,
            copied,
            "1\n2\n3\nfour\n5\n6\n7\n8\n9",
            "1\n2\n5\n6\nnew\nlines\n7\n8",
        );

        // Line 4 is gone on the original.
        assert_eq!(states(&parts(&versions, &[]).unwrap()), [Blocked, Ready]);
        assert_eq!(everything(&versions), "1\n2\n5\n6\nnew\nlines\n7\n8\n9");

        let versions = Versions {
            experiment: Some("1\n2\n3\n4\n5\n6\n7\neight"),
            ..versions
        };
        assert_eq!(everything(&versions), "1\n2\n5\n6\nnew\nlines\n7\neight");
    }

    #[test]
    fn replaced_values_never_reach_the_original() {
        let copied = "[bot]\ntoken = \"real\"\nurl = \"db.example\"\non = false\n";
        let reviewed = "[bot]\ntoken = \"\"\nurl = \"127.0.0.1\"\non = false\n";
        for experiment in [
            "[bot]\ntoken = \"test\"\nurl = \"127.0.0.1\"\non = false\n",
            "[bot]\nurl = \"127.0.0.1\"\non = false\ntoken = \"\"\n",
            "[bot]\n\ton = true\n",
            "",
        ] {
            let result = everything(&versions("a.toml", copied, reviewed, experiment, copied));
            assert!(
                result.contains("token = \"real\"\nurl = \"db.example\""),
                "{result}"
            );
            assert_eq!(result.matches("token").count(), 1, "{result}");
        }
    }

    #[test]
    fn values_that_were_kept_in_the_review_are_not_applied_either() {
        for (path, copied, isolated, experiment) in [
            (
                "a.toml",
                "a = 1\ntoken = \"real\"\nb = 1\n",
                "a = 1\ntoken = \"\"\nb = 1\n",
                [
                    "a = 1\ntoken = \"test\"\nb = 1\n",
                    "a = 1\nb = 1\ntoken = \"real\"\n",
                ],
            ),
            (
                "server.properties",
                "a=1\nrcon.password=real\n",
                "a=1\nrcon.password=\n",
                ["a=1\nrcon.password=test\n", "a=1\n"],
            ),
        ] {
            for experiment in experiment {
                let versions = Versions {
                    isolated: Some(isolated),
                    ..versions(path, copied, copied, experiment, copied)
                };
                let states = states(&parts(&versions, &[]).unwrap());
                assert!(states.iter().all(|state| *state == Blocked), "{experiment}");
            }
        }
    }

    #[test]
    fn ports_of_the_experiment_stay_there() {
        let versions = versions(
            "a.toml",
            "a = 1\nb = 1\nc = 1",
            "a = 1\nb = 1\nc = 1",
            "a = 1\nport = 25600\nb = 1\nc = 125600",
            "a = 1\nb = 1\nc = 1",
        );

        assert_eq!(
            states(&parts(&versions, &[25600]).unwrap()),
            [Blocked, Ready]
        );
    }

    #[test]
    fn repeating_a_change_does_nothing() {
        let versions = versions(
            "a.toml",
            "a = 1\nb = 1\n",
            "a = 1\nb = 1\n",
            "a = 2\nb = 1\n",
            "a = 2\nb = 1\n",
        );

        assert_eq!(states(&parts(&versions, &[]).unwrap()), [Done]);
        assert_eq!(everything(&versions), "a = 2\nb = 1\n");
    }

    #[test]
    fn properties_are_merged_by_key() {
        let copied =
            "#Mon\nserver-port=25565\nview-distance=10\nmotd=Hi\nrcon.password=real\nold=1\n";
        let reviewed =
            "#Mon\nserver-port=25600\nview-distance=10\nmotd=Hi\nrcon.password=\nold=1\n";
        let experiment =
            "#Tue\nmotd=Hello\nnew-key=1\nrcon.password=x\nserver-port=25600\nview-distance=6\n";
        let original =
            "#Wed\nmotd=Changed\nold=1\nrcon.password=real\nview-distance=10\nserver-port=25565\n";
        let versions = versions("server.properties", copied, reviewed, experiment, original);

        assert_eq!(
            everything(&versions),
            "#Wed\nmotd=Changed\nrcon.password=real\nview-distance=6\nserver-port=25565\nnew-key=1\n"
        );
        assert!(entries(&lines("a=1\\\n2")).is_err());
    }

    #[test]
    fn new_files_need_a_free_name() {
        let file = |original| Versions {
            path: "config/new.json",
            copied: None,
            reviewed: None,
            isolated: None,
            experiment: Some("{\n}\n"),
            original,
        };

        assert_eq!(everything(&file(None)), "{\n}\n");
        assert_eq!(states(&parts(&file(Some("{\n}\n")), &[]).unwrap()), [Done]);
        assert!(parts(&file(Some("{}")), &[]).is_err());
    }

    #[test]
    fn only_ready_parts_can_be_chosen() {
        let versions = versions(
            "a.toml",
            "a\nb\nc\nd",
            "a\nb\nc\nd",
            "A\nb\nC\nd",
            "x\nb\nc\nd",
        );
        let parts = parts(&versions, &[]).unwrap();

        assert_eq!(states(&parts), [Blocked, Ready]);
        assert!(apply("a", versions.original, &parts, &[0]).is_err());
        assert!(apply("a", versions.original, &parts, &[1, 1]).is_err());
        assert!(apply("a", versions.original, &parts, &[7]).is_err());
        assert_eq!(
            apply("a", versions.original, &parts, &[1]).unwrap(),
            "x\nb\nC\nd"
        );
    }

    #[test]
    fn valid_files_stay_valid() {
        assert!(breaks_syntax("a.json", "{\"a\": 1}", "{\"a\": 1,}"));
        assert!(!breaks_syntax(
            "a.json",
            "{\"a\": 1, // x\n}",
            "{\"a\": 1,}"
        ));
        assert!(breaks_syntax("a.toml", "a = 1", "a = 1\na = 1"));
        assert!(!breaks_syntax("a.yml", "a: 1", "a: 1\na: 1"));
    }

    #[test]
    fn shown_parts_hide_secrets() {
        let copied = "a = 1\npassword = \"hunter2-production\"\nb = 1";
        let versions = versions(
            "a.toml",
            copied,
            "a = 1\npassword = \"\"\nb = 1",
            "a = 1\npassword = \"\"\nb = 2",
            copied,
        );
        let parts = parts(&versions, &[]).unwrap();
        let shown = view(&versions, &parts);

        assert_eq!(shown[0].before.as_deref(), Some("b = 1"));
        assert_eq!(shown[0].after.as_deref(), Some("b = 2"));
        assert!(!shown[0].has_secret);
        assert_eq!(shown[0].line, 3);
        assert_eq!(shown[0].context_before, "a = 1\npassword = \"[secret 1]\"");

        let versions = Versions {
            experiment: Some("a = 1\npassword = \"\"\nb = 1\napi_token = \"another-secret-value\""),
            ..versions
        };
        let shown = view(&versions, &super::parts(&versions, &[]).unwrap());
        assert!(shown[0].has_secret && !shown[0].after.as_deref().unwrap().contains("another"));
    }
}
