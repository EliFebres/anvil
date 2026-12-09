//! The finish summary of one task.

use std::collections::BTreeMap;
use std::time::Duration;

use crate::tools::{FileStat, TestsStatus};

/// How a task ended, in one word. The session log writes the word
/// [`Outcome::as_str`] gives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// The model answered, or built the approved plan.
    Completed,
    /// The user rejected the plan or cancelled the turn.
    Cancelled,
    /// The task stopped for any other reason.
    Failed,
}

impl Outcome {
    /// The word the summary uses.
    ///
    /// # Returns
    ///
    /// `completed`, `cancelled` or `failed`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
        }
    }
}

/// What one task did, emitted when it ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskSummary {
    /// The task's number in the session, counting from 1.
    pub task: u32,
    /// How it ended.
    pub outcome: Outcome,
    /// Why it did not complete; `None` for a completed task.
    pub detail: Option<String>,
    /// The files the file tools changed, with lines added and removed.
    pub files: Vec<FileStat>,
    /// Whether the project's test command ran and how its last run ended.
    pub tests: TestsStatus,
    /// How often each tool was called.
    pub tools: BTreeMap<String, u32>,
    /// Weighted tokens the task used.
    pub tokens: u64,
    /// How long the task took.
    pub duration: Duration,
}

impl TaskSummary {
    /// The summary as plain lines, for a front end to show.
    ///
    /// # Returns
    ///
    /// The outcome, each changed file with its line counts, the tests,
    /// the tool counts, the tokens and the duration.
    pub fn render(&self) -> String {
        let mut text = format!("Task {} {}", self.task, self.outcome.as_str());
        if let Some(detail) = &self.detail {
            text.push_str(&format!(": {detail}"));
        }
        text.push('\n');
        if self.files.is_empty() {
            text.push_str("Files changed: none\n");
        } else {
            text.push_str("Files changed:\n");
            for file in &self.files {
                text.push_str(&format!(
                    "  {}  +{} -{}\n",
                    file.path, file.added, file.removed
                ));
            }
        }
        let tests = match self.tests {
            TestsStatus::NotRun => "not run",
            TestsStatus::Passed => "passed",
            TestsStatus::Failed => "FAILED",
        };
        text.push_str(&format!("Tests: {tests}\n"));
        let tools = if self.tools.is_empty() {
            "none".to_owned()
        } else {
            self.tools
                .iter()
                .map(|(name, count)| format!("{name} {count}"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        text.push_str(&format!("Tools: {tools}\n"));
        text.push_str(&format!(
            "Tokens: {} · Duration: {}s",
            self.tokens,
            self.duration.as_secs()
        ));
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_summary_renders_every_part_in_plain_lines() {
        let summary = TaskSummary {
            task: 2,
            outcome: Outcome::Failed,
            detail: Some("the build state used its turn budget".to_owned()),
            files: vec![FileStat {
                path: "src/lib.rs".to_owned(),
                added: 3,
                removed: 1,
            }],
            tests: TestsStatus::Failed,
            tools: BTreeMap::from([("replace_lines".to_owned(), 2), ("shell".to_owned(), 3)]),
            tokens: 1234,
            duration: Duration::from_secs(61),
        };
        assert_eq!(
            summary.render(),
            "Task 2 failed: the build state used its turn budget\nFiles changed:\n  src/lib.rs  +3 -1\nTests: FAILED\nTools: replace_lines 2, shell 3\nTokens: 1234 · Duration: 61s"
        );
        let quiet = TaskSummary {
            task: 1,
            outcome: Outcome::Completed,
            detail: None,
            files: Vec::new(),
            tests: TestsStatus::NotRun,
            tools: BTreeMap::new(),
            tokens: 0,
            duration: Duration::ZERO,
        };
        assert_eq!(
            quiet.render(),
            "Task 1 completed\nFiles changed: none\nTests: not run\nTools: none\nTokens: 0 · Duration: 0s"
        );
        assert_eq!(Outcome::Cancelled.as_str(), "cancelled");
    }
}
