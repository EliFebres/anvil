//! What a file-changing call will do, worked out before a person is
//! asked, so the prompt shows the change of the call it asks about.
//!
//! Security rule: the preview follows the tool through the same
//! functions and the same file boundary, so a person approves what will
//! be written and nothing else.

use serde::Deserialize;
use serde_json::Value;

use crate::agent::LoopEvent;
use crate::provider::ToolCall;
use crate::tools::ToolContext;
use crate::tools::delete_file::{DELETE_FILE_TOOL, DeleteFileArgs};
use crate::tools::replace_lines::{REPLACE_LINES_TOOL, ReplaceLinesArgs, replace};
use crate::tools::write_file::{WriteFileArgs, content_to_write};

/// Files larger than this are not previewed, to keep the event small.
const MAX_PREVIEW_BYTES: u64 = 1024 * 1024;

/// Why no diff is shown for a file over [`MAX_PREVIEW_BYTES`].
const TOO_LARGE: &str = "the file is larger than 1 MiB";

/// Why no diff is shown for a file that is not text.
const NOT_TEXT: &str = "the file is not UTF-8 text";

/// What a `replace_lines`, `write_file` or `delete_file` call will do, as
/// the event that announces it: the change as old and new text
/// ([`LoopEvent::ProposedEdit`]), or, when no diff can be computed
/// because the file is too large or not text, why and what the call does
/// to the file as a whole ([`LoopEvent::EditNotShown`]). Either carries
/// the call's id, so a prompt shows the change of the call it asks about
/// and of no other.
///
/// The replacement follows the tool exactly, through the same functions:
/// `write_file` replaces the whole file and keeps a CRLF file CRLF, and
/// `replace_lines` replaces the lines it names when they hold the expected
/// text, whatever the line endings. A call the tool would reject (bad
/// arguments, a missing file, lines that hold other text) gives nothing,
/// as does any other tool.
///
/// # Arguments
///
/// * `call` - The call about to run.
/// * `ctx` - The tool context, for resolving the path.
///
/// # Returns
///
/// The event to emit, if the call changes a file.
pub fn proposed_edit(call: &ToolCall, ctx: &ToolContext) -> Option<LoopEvent> {
    let args: Value = serde_json::from_str(&call.arguments_json).ok()?;
    let path = ctx.checked_path(args.get("path")?.as_str()?, true).ok()?;
    let call_id = call.id.clone();
    let not_shown = |reason: &str, effect: String| {
        Some(LoopEvent::EditNotShown {
            call_id: call.id.clone(),
            path: path.clone(),
            reason: reason.to_owned(),
            effect,
        })
    };
    let size = std::fs::metadata(&path).ok().map(|meta| meta.len());
    match call.name.as_str() {
        "write_file" => {
            let args = WriteFileArgs::deserialize(&args).ok()?;
            let content = args.content.as_str();
            let replaces = |size: u64| {
                format!(
                    "replaces the whole file of {size} bytes with {} bytes of new content",
                    content.len()
                )
            };
            let (old, exists) = match size {
                Some(size) if size > MAX_PREVIEW_BYTES => {
                    return not_shown(TOO_LARGE, replaces(size));
                }
                Some(size) => match std::fs::read_to_string(&path) {
                    Ok(old) => (old, true),
                    Err(_) => return not_shown(NOT_TEXT, replaces(size)),
                },
                None => (String::new(), false),
            };
            let (new, _) = content_to_write(exists.then_some(old.as_str()), content);
            Some(LoopEvent::ProposedEdit {
                call_id,
                path,
                old,
                new,
            })
        }
        REPLACE_LINES_TOOL => {
            let args = ReplaceLinesArgs::deserialize(&args).ok()?;
            let size = size?;
            if size > MAX_PREVIEW_BYTES {
                return not_shown(
                    TOO_LARGE,
                    format!(
                        "replaces lines {} to {} of a file of {size} bytes",
                        args.start_line, args.end_line
                    ),
                );
            }
            let old = std::fs::read_to_string(&path).ok()?;
            let new = replace(
                &old,
                args.start_line,
                args.end_line,
                &args.expected_text,
                &args.new_text,
            )
            .ok()?;
            Some(LoopEvent::ProposedEdit {
                call_id,
                path,
                old,
                new,
            })
        }
        DELETE_FILE_TOOL => {
            // A call the tool will refuse for its arguments shows nothing.
            DeleteFileArgs::deserialize(&args).ok()?;
            let size = size?;
            if path.is_dir() {
                return None;
            }
            let deletes = format!("deletes the whole file of {size} bytes");
            if size > MAX_PREVIEW_BYTES {
                return not_shown(TOO_LARGE, deletes);
            }
            match std::fs::read_to_string(&path) {
                Ok(old) => Some(LoopEvent::ProposedEdit {
                    call_id,
                    path,
                    old,
                    new: String::new(),
                }),
                Err(_) => not_shown(NOT_TEXT, deletes),
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(name: &str, args: &str) -> ToolCall {
        ToolCall {
            id: "c".to_owned(),
            name: name.to_owned(),
            arguments_json: args.to_owned(),
        }
    }

    #[test]
    fn replace_lines_previews_the_replacement() {
        let dir = tempfile::tempdir().expect("dir");
        std::fs::write(dir.path().join("f.txt"), "a\nb\na\n").expect("write");
        let ctx = ToolContext::new(dir.path());
        let lines = |path: &str, start: usize, end: usize, expected: &str, new: &str| {
            let args = serde_json::json!({
                "path": path, "start_line": start, "end_line": end,
                "expected_text": expected, "new_text": new
            });
            proposed_edit(&call("replace_lines", &args.to_string()), &ctx)
        };
        match lines("f.txt", 1, 2, "a\nb", "z\nb") {
            Some(LoopEvent::ProposedEdit { path, old, new, .. }) => {
                assert_eq!(path, dir.path().join("f.txt"));
                assert_eq!(old, "a\nb\na\n");
                assert_eq!(new, "z\nb\na\n");
            }
            other => panic!("unexpected: {other:?}"),
        }
        let last = lines("f.txt", 3, 3, "a", "z");
        assert!(
            matches!(&last, Some(LoopEvent::ProposedEdit { new, .. }) if new == "a\nb\nz\n"),
            "only the line named changes: {last:?}"
        );
        assert!(
            lines("f.txt", 2, 2, "a", "z").is_none(),
            "lines that hold other text, no preview"
        );
        assert!(
            lines("f.txt", 4, 4, "a", "z").is_none(),
            "a range outside the file, no preview"
        );
        assert!(lines("missing.txt", 1, 1, "a", "z").is_none());
        assert!(proposed_edit(&call("replace_lines", "not json"), &ctx).is_none());
        assert!(
            proposed_edit(&call("shell", r#"{"command":"ls"}"#), &ctx).is_none(),
            "other tools never preview"
        );
    }

    #[test]
    fn write_file_previews_against_the_current_or_empty_file() {
        let dir = tempfile::tempdir().expect("dir");
        let ctx = ToolContext::new(dir.path());
        let fresh = proposed_edit(
            &call("write_file", r#"{"path":"new.txt","content":"hi\n"}"#),
            &ctx,
        );
        assert!(
            matches!(fresh, Some(LoopEvent::ProposedEdit { old, new, .. }) if old.is_empty() && new == "hi\n")
        );
        std::fs::write(dir.path().join("new.txt"), "old\n").expect("write");
        let over = proposed_edit(
            &call("write_file", r#"{"path":"new.txt","content":"hi\n"}"#),
            &ctx,
        );
        assert!(matches!(over, Some(LoopEvent::ProposedEdit { old, .. }) if old == "old\n"));
    }

    #[test]
    fn delete_file_previews_a_diff_that_removes_every_line() {
        let dir = tempfile::tempdir().expect("dir");
        std::fs::write(dir.path().join("old.txt"), "one\ntwo\n").expect("write");
        std::fs::create_dir(dir.path().join("sub")).expect("mkdir");
        let ctx = ToolContext::new(dir.path());
        let preview = proposed_edit(&call("delete_file", r#"{"path":"old.txt"}"#), &ctx);
        assert!(
            matches!(&preview, Some(LoopEvent::ProposedEdit { old, new, .. }) if old == "one\ntwo\n" && new.is_empty()),
            "{preview:?}"
        );
        assert!(proposed_edit(&call("delete_file", r#"{"path":"sub"}"#), &ctx).is_none());
        assert!(proposed_edit(&call("delete_file", r#"{"path":"absent"}"#), &ctx).is_none());
    }

    #[test]
    fn previews_follow_the_tools_on_crlf_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("f.txt"), "a\r\nb\r\n").expect("write");
        let ctx = ToolContext::new(dir.path());
        let edit = proposed_edit(
            &call(
                "replace_lines",
                r#"{"path":"f.txt","start_line":1,"end_line":2,"expected_text":"a\nb","new_text":"x\ny"}"#,
            ),
            &ctx,
        );
        assert!(
            matches!(&edit, Some(LoopEvent::ProposedEdit { new, .. }) if new == "x\r\ny\r\n"),
            "{edit:?}"
        );
        let write = proposed_edit(
            &call("write_file", r#"{"path":"f.txt","content":"x\ny\n"}"#),
            &ctx,
        );
        assert!(
            matches!(&write, Some(LoopEvent::ProposedEdit { new, .. }) if new == "x\r\ny\r\n"),
            "{write:?}"
        );
    }

    #[test]
    fn no_preview_for_arguments_the_tool_rejects() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("f.txt"), "a\r\nb\r\n").expect("write");
        let ctx = ToolContext::new(dir.path());
        let edit = proposed_edit(
            &call(
                "replace_lines",
                r#"{"path":"f.txt","start_line":1,"end_line":1,"expected_text":"a","new_text":"z","replace_all":true}"#,
            ),
            &ctx,
        );
        assert!(edit.is_none(), "{edit:?}");
        let write = proposed_edit(
            &call("write_file", r#"{"path":"f.txt","content":"x\n","mode":3}"#),
            &ctx,
        );
        assert!(write.is_none(), "{write:?}");
    }

    #[test]
    fn write_file_and_its_preview_agree_on_line_endings() {
        let cases: &[(Option<&str>, &str, &str)] = &[
            (Some("a\r\nb\r\n"), "x\r\ny\r\n", "x\r\ny\r\n"),
            (Some("a\r\nb\r\n"), "", ""),
            (Some("a\r\nb\r\n"), "x\ny", "x\r\ny"),
            (Some("a\r\nb\n"), "x\ny\n", "x\ny\n"),
            (Some("a\r\r\nb\r\n"), "x\ny\n", "x\r\ny\r\n"),
            (Some("\u{feff}a\r\n"), "x\n", "x\r\n"),
            (Some("a\r\nb\r\n"), "x\ry", "x\ry"),
            (Some("a\r\nb\r\n"), "x\r\ny\n", "x\r\ny\n"),
            (Some("no break"), "x\n", "x\n"),
            (None, "x\n", "x\n"),
            (Some("\r\n\r\n"), "\n\n", "\r\n\r\n"),
        ];
        for (existing, content, want) in cases {
            let dir = tempfile::tempdir().expect("tempdir");
            if let Some(existing) = existing {
                std::fs::write(dir.path().join("f.txt"), existing).expect("write");
            }
            let ctx = ToolContext::new(dir.path());
            let args = serde_json::json!({"path": "f.txt", "content": content}).to_string();
            let preview = proposed_edit(&call("write_file", &args), &ctx);
            let rt = tokio::runtime::Builder::new_current_thread()
                .build()
                .expect("rt");
            let output = rt.block_on(crate::tools::Tool::run(
                &crate::tools::write_file::WriteFile,
                serde_json::from_str(&args).expect("json"),
                &ctx,
            ));
            assert!(!output.is_error, "{}", output.content);
            let written = std::fs::read_to_string(dir.path().join("f.txt")).expect("read");
            assert_eq!(&written, want, "{existing:?} {content:?}");
            assert!(
                matches!(&preview, Some(LoopEvent::ProposedEdit { new, .. }) if new == want),
                "{preview:?}"
            );
        }
    }
    #[test]
    fn a_change_no_diff_can_show_is_announced_with_the_reason_and_what_it_does() {
        let dir = tempfile::tempdir().expect("dir");
        let root = dir.path();
        std::fs::write(root.join("big.txt"), "benign line\n".repeat(100_000)).expect("write");
        std::fs::write(root.join("utf16.txt"), [0xff, 0xfe, 0x41, 0x00, 0x0a, 0x00])
            .expect("write");
        let ctx = ToolContext::new(root);
        let not_shown = |name: &str, args: &str| match proposed_edit(&call(name, args), &ctx) {
            Some(LoopEvent::EditNotShown {
                call_id,
                reason,
                effect,
                ..
            }) => {
                assert_eq!(call_id, "c");
                (reason, effect)
            }
            other => panic!("{name} {args}: {other:?}"),
        };
        assert_eq!(
            not_shown("write_file", r#"{"path":"big.txt","content":"NEW"}"#),
            (
                "the file is larger than 1 MiB".to_owned(),
                "replaces the whole file of 1200000 bytes with 3 bytes of new content".to_owned()
            )
        );
        assert_eq!(
            not_shown("write_file", r#"{"path":"utf16.txt","content":"x"}"#),
            (
                "the file is not UTF-8 text".to_owned(),
                "replaces the whole file of 6 bytes with 1 bytes of new content".to_owned()
            )
        );
        assert_eq!(
            not_shown("delete_file", r#"{"path":"utf16.txt"}"#),
            (
                "the file is not UTF-8 text".to_owned(),
                "deletes the whole file of 6 bytes".to_owned()
            )
        );
        assert_eq!(
            not_shown("delete_file", r#"{"path":"big.txt"}"#).1,
            "deletes the whole file of 1200000 bytes"
        );
        assert_eq!(
            not_shown(
                "replace_lines",
                r#"{"path":"big.txt","start_line":2,"end_line":3,"expected_text":"benign line\nbenign line","new_text":"x"}"#
            )
            .1,
            "replaces lines 2 to 3 of a file of 1200000 bytes"
        );
        // A diff carries the id of its own call.
        let shown = proposed_edit(
            &ToolCall {
                id: "w7".to_owned(),
                ..call("write_file", r#"{"path":"new.txt","content":"x"}"#)
            },
            &ctx,
        );
        assert!(
            matches!(&shown, Some(LoopEvent::ProposedEdit { call_id, .. }) if call_id == "w7"),
            "{shown:?}"
        );
    }
}
