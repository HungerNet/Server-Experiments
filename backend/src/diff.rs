//! Readable differences between two texts, without the secrets in them.

use crate::review::secret_ranges;
use std::{
    collections::{HashMap, HashSet},
    fmt::Write,
    ops::Range,
};

const CONTEXT: usize = 3;
/// Largest table that is used to match lines, larger differences are shown as one replacement.
const MAX_CELLS: usize = 4_000_000;
/// Shorter secrets are only hidden where they were found, because they also appear inside words.
const MIN_REPEATED_SECRET: usize = 6;
/// New ranges that are collected before they are merged.
const MERGE_EVERY: usize = 10_000;

/// Hides the secrets of two versions of a file. Each distinct secret gets its own number, so a
/// changed secret still shows up as a change.
pub fn mask(path: &str, before: &str, after: &str) -> (String, String) {
    let ranges = [before, after].map(|text| secret_ranges(path, text));
    let secrets: HashSet<&str> = [before, after]
        .iter()
        .zip(&ranges)
        .flat_map(|(text, ranges)| ranges.iter().map(|range| &text[range.clone()]))
        .collect();
    let mut numbers = HashMap::new();

    let [first, second] = ranges;
    let before = hide(before, first, &secrets, &mut numbers);
    let after = hide(after, second, &secrets, &mut numbers);

    (before, after)
}

/// Joins ranges that overlap.
fn merge(mut ranges: Vec<Range<usize>>) -> Vec<Range<usize>> {
    ranges.sort_unstable_by_key(|range| (range.start, range.end));
    ranges.dedup_by(|next, last| {
        let overlaps = next.start < last.end;
        if overlaps {
            last.end = last.end.max(next.end);
        }
        overlaps
    });

    ranges
}

fn hide(
    text: &str,
    mut ranges: Vec<Range<usize>>,
    secrets: &HashSet<&str>,
    numbers: &mut HashMap<String, usize>,
) -> String {
    let mut limit = MERGE_EVERY;
    for secret in secrets {
        if secret.len() >= MIN_REPEATED_SECRET {
            ranges.extend(
                text.match_indices(secret)
                    .map(|(start, found)| start..start + found.len()),
            );
            // Merged ranges never overlap, so their number is limited by the text.
            if ranges.len() > limit {
                ranges = merge(ranges);
                limit = ranges.len() * 2 + MERGE_EVERY;
            }
        }
    }
    let merged = merge(ranges);

    let mut result = String::with_capacity(text.len());
    let mut position = 0;
    for range in merged {
        let next = numbers.len() + 1;
        let number = *numbers
            .entry(text[range.clone()].to_string())
            .or_insert(next);
        result.push_str(&text[position..range.start]);
        let _ = write!(result, "[secret {number}]");
        position = range.end;
    }
    result.push_str(&text[position..]);

    result
}

#[derive(Clone, Copy, PartialEq)]
enum Edit {
    Same,
    Removed,
    Added,
}

fn edits<'a>(before: &[&'a str], after: &[&'a str]) -> Vec<(Edit, &'a str)> {
    let prefix = before
        .iter()
        .zip(after)
        .take_while(|(old, new)| old == new)
        .count();
    let suffix = before[prefix..]
        .iter()
        .rev()
        .zip(after[prefix..].iter().rev())
        .take_while(|(old, new)| old == new)
        .count();
    let old = &before[prefix..before.len() - suffix];
    let new = &after[prefix..after.len() - suffix];

    let mut edits: Vec<_> = before[..prefix]
        .iter()
        .map(|line| (Edit::Same, *line))
        .collect();
    if old.len().saturating_mul(new.len()) > MAX_CELLS {
        edits.extend(old.iter().map(|line| (Edit::Removed, *line)));
        edits.extend(new.iter().map(|line| (Edit::Added, *line)));
    } else {
        // Lengths of the longest common sequence of lines from each position to the end.
        let width = new.len() + 1;
        let mut lengths = vec![0u32; (old.len() + 1) * width];
        for i in (0..old.len()).rev() {
            for j in (0..new.len()).rev() {
                lengths[i * width + j] = if old[i] == new[j] {
                    lengths[(i + 1) * width + j + 1] + 1
                } else {
                    lengths[(i + 1) * width + j].max(lengths[i * width + j + 1])
                };
            }
        }

        let (mut i, mut j) = (0, 0);
        while i < old.len() || j < new.len() {
            if i < old.len() && j < new.len() && old[i] == new[j] {
                edits.push((Edit::Same, old[i]));
                i += 1;
                j += 1;
            } else if j == new.len()
                || (i < old.len() && lengths[(i + 1) * width + j] >= lengths[i * width + j + 1])
            {
                edits.push((Edit::Removed, old[i]));
                i += 1;
            } else {
                edits.push((Edit::Added, new[j]));
                j += 1;
            }
        }
    }
    edits.extend(
        before[before.len() - suffix..]
            .iter()
            .map(|line| (Edit::Same, *line)),
    );

    edits
}

/// Lines of the first version that the second one replaced with others.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Hunk {
    pub range: Range<usize>,
    pub lines: Vec<String>,
}

pub fn hunks(before: &[&str], after: &[&str]) -> Vec<Hunk> {
    let mut hunks: Vec<Hunk> = Vec::new();
    let mut position = 0;
    let mut is_open = false;

    for (edit, line) in edits(before, after) {
        if edit == Edit::Same {
            position += 1;
            is_open = false;
            continue;
        }
        if !is_open {
            hunks.push(Hunk {
                range: position..position,
                lines: Vec::new(),
            });
            is_open = true;
        }
        if let Some(hunk) = hunks.last_mut() {
            match edit {
                Edit::Removed => {
                    position += 1;
                    hunk.range.end = position;
                }
                _ => hunk.lines.push(line.to_string()),
            }
        }
    }

    hunks
}

/// Hides the secrets of whole files in excerpts from them. An excerpt alone may not show that it
/// is part of a secret, for example in the middle of a private key.
pub struct Masker {
    path: String,
    secrets: HashSet<String>,
    numbers: HashMap<String, usize>,
}

impl Masker {
    pub fn new(path: &str, texts: &[&str]) -> Self {
        let secrets = texts
            .iter()
            .flat_map(|text| {
                secret_ranges(path, text)
                    .into_iter()
                    .flat_map(|range| text[range].lines().map(|line| line.trim().to_string()))
            })
            .collect();

        Self {
            path: path.into(),
            secrets,
            numbers: HashMap::new(),
        }
    }

    pub fn mask(&mut self, text: &str) -> String {
        let secrets: HashSet<&str> = self.secrets.iter().map(String::as_str).collect();

        hide(
            text,
            secret_ranges(&self.path, text),
            &secrets,
            &mut self.numbers,
        )
    }
}

/// A unified diff without file headers, empty when nothing differs.
pub fn unified(before: &str, after: &str) -> String {
    let edits = edits(
        &before.lines().collect::<Vec<_>>(),
        &after.lines().collect::<Vec<_>>(),
    );
    let changed: Vec<usize> = edits
        .iter()
        .enumerate()
        .filter(|(_, (edit, _))| *edit != Edit::Same)
        .map(|(index, _)| index)
        .collect();

    let mut hunks: Vec<Range<usize>> = Vec::new();
    for index in changed {
        let start = index.saturating_sub(CONTEXT);
        let end = (index + CONTEXT + 1).min(edits.len());
        match hunks.last_mut() {
            Some(last) if start <= last.end => last.end = end,
            _ => hunks.push(start..end),
        }
    }

    let mut result = String::new();
    let (mut position, mut old_line, mut new_line) = (0, 1, 1);
    for hunk in hunks {
        // Everything between two hunks is the same on both sides.
        old_line += hunk.start - position;
        new_line += hunk.start - position;
        let lines = &edits[hunk.clone()];
        let old_count = lines
            .iter()
            .filter(|(edit, _)| *edit != Edit::Added)
            .count();
        let new_count = lines
            .iter()
            .filter(|(edit, _)| *edit != Edit::Removed)
            .count();
        let _ = writeln!(
            result,
            "@@ -{},{old_count} +{},{new_count} @@",
            if old_count == 0 {
                old_line - 1
            } else {
                old_line
            },
            if new_count == 0 {
                new_line - 1
            } else {
                new_line
            },
        );
        for (edit, line) in lines {
            let sign = match edit {
                Edit::Same => ' ',
                Edit::Removed => '-',
                Edit::Added => '+',
            };
            let _ = writeln!(result, "{sign}{line}");
        }
        old_line += old_count;
        new_line += new_count;
        position = hunk.end;
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_secrets_stay_cheap() {
        // Collecting every occurrence once per occurrence would take over a gigabyte here.
        let text = "password=hunter2hunter2\n".repeat(10_000);
        let started = std::time::Instant::now();
        let (masked, _) = mask("a.log", &text, "");

        assert_eq!(masked, "password=[secret 1]\n".repeat(10_000));
        assert!(started.elapsed().as_secs() < 20);
    }

    #[test]
    fn overlapping_ranges_are_joined() {
        assert_eq!(
            merge(vec![5..9, 0..3, 2..4, 4..5, 6..7, 0..1]),
            [0..4, 4..5, 5..9]
        );
    }

    #[test]
    fn unified_diffs_have_correct_positions() {
        let before = "a\nb\nc\nd\ne\nf\ng\nh\ni\nj\nk\nl\n";
        let after = "a\nB\nc\nd\ne\nf\ng\nh\ni\nj\nk\nl\nm\n";

        assert_eq!(
            unified(before, after),
            "@@ -1,5 +1,5 @@\n a\n-b\n+B\n c\n d\n e\n@@ -10,3 +10,4 @@\n j\n k\n l\n+m\n"
        );
        assert_eq!(unified("a\n", "a\n"), "");
        assert_eq!(unified("", "a\nb\n"), "@@ -0,0 +1,2 @@\n+a\n+b\n");
        assert_eq!(unified("a\n", ""), "@@ -1,1 +0,0 @@\n-a\n");
    }

    #[test]
    fn secrets_are_hidden_but_changes_stay_visible() {
        let (before, after) = mask(
            "config/a.yml",
            "password: hunter2\nport: 1\n# old password: letmein99\nnote: uses hunter2 here\n",
            "password: hunter3\nport: 2\n# old password: letmein99\nnote: uses hunter2 here\n",
        );

        assert!(!format!("{before}{after}").contains("hunter"));
        assert!(!before.contains("letmein99"));
        assert!(before.contains("password: [secret 1]") && before.contains("uses [secret 1]"));
        assert!(after.contains("password: [secret 3]") && after.contains("uses [secret 1]"));
        assert!(before.contains("port: 1") && after.contains("port: 2"));
    }

    #[test]
    fn short_secrets_do_not_hide_other_text() {
        let (before, _) = mask("a.properties", "rcon.password=on\nmode=none\n", "");

        assert_eq!(before, "rcon.password=[secret 1]\nmode=none\n");
    }
}
