//! What the executor starts from: the approved plan and the files it
//! names, and nothing of the conversation that led to the plan.
//!
//! Security rule: the executor receives the plan a person approved, word
//! for word as the planner wrote it, so what is built is what was
//! approved. File contents arrive the way every tool result does, read by
//! the `read_file` tool through the file boundary and the guard, so a
//! denied or secret file is not included and every secret shape is
//! redacted.

use crate::provider::ToolCall;
use crate::tools::read_file::READ_FILE_TOOL;

use super::plan::{FileAction, Plan};

/// The share of the executor's context window, in characters, that the
/// plan's files may fill at the start. A token is about four characters,
/// so this is about a quarter of the window.
pub const FILES_CHARS_PER_WINDOW_TOKEN: usize = 1;

/// The id prefix of the reads Anvil makes for the handover. No model made
/// these calls, and they are not reported as tool calls.
pub const HANDOVER_CALL_PREFIX: &str = "plan-file-";

/// One read for each file the plan changes or deletes. A file the plan
/// creates does not exist yet.
///
/// # Arguments
///
/// * `plan` - The approved plan.
///
/// # Returns
///
/// The calls, in the order the plan names the files.
pub fn file_reads(plan: &Plan) -> Vec<ToolCall> {
    plan.files
        .iter()
        .filter(|file| file.action != FileAction::Create)
        .enumerate()
        .map(|(index, file)| ToolCall {
            id: format!("{HANDOVER_CALL_PREFIX}{}", index + 1),
            name: READ_FILE_TOOL.to_owned(),
            arguments_json: serde_json::json!({ "path": file.path }).to_string(),
        })
        .collect()
}

/// The first message of the executor's conversation.
///
/// # Arguments
///
/// * `plan_text` - The approved plan, as the planner wrote it.
/// * `files` - Each file the plan names with what `read_file` returned
///   for it, in order.
/// * `max_file_chars` - How many characters of file content may be
///   included in all. A file that does not fit is named instead.
///
/// # Returns
///
/// The message text.
pub fn message(plan_text: &str, files: &[(String, String)], max_file_chars: usize) -> String {
    let mut out = String::from(
        "The user approved the plan below. Build it now, step by step. You have not seen the conversation that led to it: everything you need is in the plan, in the files and in what the tools show you.\n\n# The approved plan\n\n",
    );
    out.push_str(plan_text.trim_end());
    out.push('\n');
    if files.is_empty() {
        return out;
    }
    out.push_str("\n# The files the plan names, as they are now\n");
    let mut left = max_file_chars;
    for (path, content) in files {
        let size = content.chars().count();
        if size > left {
            out.push_str(&format!(
                "\n`{path}` is not included here because of its size. Read it with `read_file` before you change it.\n"
            ));
            continue;
        }
        left -= size;
        out.push_str(&format!("\n`{path}`:\n\n{content}\n"));
    }
    out
}

/// What the planner is told when the build is over, so its next plan
/// starts from what happened.
///
/// # Arguments
///
/// * `outcome` - How the task ended, in words.
/// * `changed` - The files the task changed.
///
/// # Returns
///
/// The note.
pub fn result_note(outcome: &str, changed: &[String]) -> String {
    let files = if changed.is_empty() {
        "No file was changed.".to_owned()
    } else {
        format!("Files changed: {}.", changed.join(", "))
    };
    format!(
        "The approved plan went to the build step, which worked in a conversation of its own. How it ended: {outcome}. {files}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::plan::PlannedFile;

    #[test]
    fn the_message_holds_the_plan_word_for_word_and_each_file() {
        let plan = "Some words first.\n\n## Plan\n1. [ ] change a\n\n## Files\n- change a.txt\n";
        let files = vec![("a.txt".to_owned(), "1\talpha".to_owned())];
        let text = message(plan, &files, 1000);
        assert!(text.contains(plan.trim_end()), "{text}");
        assert!(text.contains("`a.txt`:\n\n1\talpha\n"), "{text}");
    }

    #[test]
    fn a_file_that_does_not_fit_is_named_and_left_out() {
        let files = vec![
            ("big.txt".to_owned(), "x".repeat(50)),
            ("small.txt".to_owned(), "tiny".to_owned()),
        ];
        let text = message("## Plan\n1. [ ] x", &files, 10);
        assert!(!text.contains(&"x".repeat(50)), "{text}");
        assert!(
            text.contains("`big.txt` is not included here because of its size"),
            "{text}"
        );
        assert!(text.contains("`small.txt`:\n\ntiny\n"), "{text}");
    }

    #[test]
    fn a_file_the_plan_creates_is_not_read() {
        let file = |action, path: &str| PlannedFile {
            action,
            path: path.to_owned(),
        };
        let plan = Plan {
            steps: Vec::new(),
            files: vec![
                file(FileAction::Create, "new.txt"),
                file(FileAction::Change, "a.txt"),
                file(FileAction::Delete, "old.txt"),
            ],
            commands: Vec::new(),
        };
        let calls = file_reads(&plan);
        let seen: Vec<(&str, &str, &str)> = calls
            .iter()
            .map(|call| {
                (
                    call.id.as_str(),
                    call.name.as_str(),
                    call.arguments_json.as_str(),
                )
            })
            .collect();
        assert_eq!(
            seen,
            [
                ("plan-file-1", "read_file", r#"{"path":"a.txt"}"#),
                ("plan-file-2", "read_file", r#"{"path":"old.txt"}"#),
            ]
        );
    }

    #[test]
    fn the_result_note_names_the_outcome_and_the_files() {
        let note = result_note("done", &["a.txt".to_owned(), "b.txt".to_owned()]);
        assert!(note.contains("How it ended: done."), "{note}");
        assert!(note.contains("Files changed: a.txt, b.txt."), "{note}");
        assert!(result_note("cancelled", &[]).contains("No file was changed."));
    }
}
