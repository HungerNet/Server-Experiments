//! What was tested in an experiment, and the report that sums it up.

use crate::{
    compare::{Change, Comparison, Location, Row},
    experiment::{Experiment, now},
    review::FindingState,
};
use serde::{Deserialize, Serialize};
use shared::database::Database;
use std::{collections::HashMap, fmt::Write};

const MAX_DIFF_LINES: usize = 400;
const MAX_REPORT_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum Outcome {
    Pending,
    Passed,
    Failed,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum Verdict {
    Success,
    Failure,
    Inconclusive,
}

#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
pub struct TestResult {
    pub uuid: uuid::Uuid,
    pub title: String,
    pub outcome: Outcome,
    pub details: String,
    pub created_by_name: String,
    #[serde(serialize_with = "as_utc")]
    pub created: chrono::NaiveDateTime,
}

fn as_utc<S: serde::Serializer>(
    date: &chrono::NaiveDateTime,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    date.and_utc().serialize(serializer)
}

impl TestResult {
    pub async fn all(
        database: &Database,
        experiment_uuid: uuid::Uuid,
    ) -> Result<Vec<Self>, sqlx::Error> {
        sqlx::query_as(
            "SELECT * FROM server_experiment_results WHERE experiment_uuid = $1
            ORDER BY created, uuid",
        )
        .bind(experiment_uuid)
        .fetch_all(database.write())
        .await
    }

    pub async fn create(
        database: &Database,
        experiment_uuid: uuid::Uuid,
        title: &str,
        outcome: Outcome,
        details: &str,
        created_by_name: &str,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO server_experiment_results
                (experiment_uuid, title, outcome, details, created_by_name, created)
            VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(experiment_uuid)
        .bind(title)
        .bind(outcome)
        .bind(details)
        .bind(created_by_name)
        .bind(now())
        .execute(database.write())
        .await?;

        Ok(())
    }
}

/// Keeps text from being read as Markdown or HTML.
fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '|' | '#' | '~' => {
                escaped.push('\\');
                escaped.push(character);
            }
            '\n' | '\r' => escaped.push(' '),
            _ => escaped.push(character),
        }
    }

    escaped
}

fn quote(text: &str) -> String {
    text.trim()
        .lines()
        .map(|line| format!("> {}\n", escape(line)))
        .collect()
}

fn describe(change: Change) -> &'static str {
    match change {
        Change::Added => "Added",
        Change::Changed => "Changed",
        Change::Removed => "Removed",
    }
}

fn code_block(diff: &str) -> String {
    let longest = diff
        .split(|character| character != '`')
        .map(str::len)
        .max()
        .unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    let mut lines = diff.lines();
    let mut block = format!("{fence}diff\n");
    for line in lines.by_ref().take(MAX_DIFF_LINES) {
        let _ = writeln!(block, "{line}");
    }
    let _ = writeln!(block, "{fence}");
    let hidden = lines.count();
    if hidden > 0 {
        let _ = writeln!(block, "\n{hidden} more lines are not shown.");
    }

    block
}

/// Writes the report as Markdown. The diffs must not contain secrets.
pub fn report(
    experiment: &Experiment,
    results: &[TestResult],
    comparison: Option<&Comparison>,
    diffs: &HashMap<(Location, String), String>,
) -> String {
    let date = |date: chrono::NaiveDateTime| date.format("%Y-%m-%d %H:%M UTC").to_string();
    let mut text = format!("# {}\n\n", escape(&experiment.name));

    let _ = writeln!(
        text,
        "- Original server: {}\n- Node: {}\n- Created: {} by {}",
        escape(&experiment.source_name),
        escape(&experiment.node_name),
        date(experiment.created),
        escape(&experiment.created_by_name),
    );
    if let Some(ended) = experiment.ended {
        let _ = writeln!(text, "- Deleted: {}", date(ended));
    }
    let _ = writeln!(
        text,
        "- Verdict: {}\n",
        match experiment.verdict {
            Some(Verdict::Success) => "It works",
            Some(Verdict::Failure) => "It does not work",
            Some(Verdict::Inconclusive) => "Inconclusive",
            None => "None yet",
        }
    );
    for (title, content) in [
        ("Conclusion", &experiment.conclusion),
        ("Notes", &experiment.notes),
    ] {
        if !content.trim().is_empty() {
            let _ = writeln!(text, "## {title}\n\n{}", quote(content));
        }
    }

    text.push_str("## Tests\n\n");
    if results.is_empty() {
        text.push_str("No tests were recorded.\n");
    }
    for result in results {
        let _ = writeln!(
            text,
            "- **{}**: {}{}",
            match result.outcome {
                Outcome::Pending => "Not tested",
                Outcome::Passed => "Passed",
                Outcome::Failed => "Failed",
            },
            escape(&result.title),
            match result.details.trim() {
                "" => String::new(),
                details => format!(". {}", escape(details)),
            }
        );
    }

    text.push_str("\n## Changes\n\n");
    let Some(comparison) = comparison else {
        text.push_str("The changes were not compared.\n");
        return text;
    };
    let _ = writeln!(
        text,
        "Compared on {}. Secrets are replaced with numbers.\n",
        date(comparison.compared.naive_utc())
    );
    for warning in &comparison.warnings {
        let _ = writeln!(text, "{}\n", escape(warning));
    }
    let rows: Vec<&Row> = comparison
        .rows
        .iter()
        .filter(|row| row.change.is_some())
        .collect();
    if rows.is_empty() {
        text.push_str("Nothing was changed.\n");
    }
    for row in &rows {
        let _ = writeln!(
            text,
            "- {}: {}{}",
            row.change.map_or("", describe),
            escape(&row.path),
            match row.original_change {
                Some(_) => " (the original changed too)",
                None => "",
            }
        );
    }

    let fixed = experiment
        .findings
        .iter()
        .filter(|finding| finding.state == FindingState::Fixed)
        .count();
    if fixed > 0 {
        let _ = writeln!(
            text,
            "\n{fixed} value(s) that the review replaced to isolate the experiment are not listed."
        );
    }

    if !diffs.is_empty() {
        text.push_str("\n## Details\n");
    }
    for row in rows {
        let Some(diff) = diffs
            .get(&(row.location, row.path.clone()))
            .filter(|diff| !diff.is_empty())
        else {
            continue;
        };
        let block = code_block(diff);
        if text.len() + block.len() > MAX_REPORT_BYTES {
            text.push_str("\nThe report is too long to show the remaining details.\n");
            break;
        }
        let _ = write!(text, "\n### {}\n\n{block}", escape(&row.path));
    }

    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_cannot_break_out_of_the_report() {
        assert_eq!(escape("<b>*x*</b>\n# y"), "\\<b\\>\\*x\\*\\</b\\> \\# y");
        assert_eq!(quote("a\n# b"), "> a\n> \\# b\n");
        assert!(code_block("+```\n+text\n").starts_with("````diff\n"));
    }

    #[test]
    fn long_diffs_are_cut() {
        let block = code_block(&"+a\n".repeat(MAX_DIFF_LINES + 5));

        assert!(block.ends_with("\n5 more lines are not shown.\n"));
    }
}
