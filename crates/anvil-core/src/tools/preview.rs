use serde::Deserialize;
use serde_json::Value;

use crate::agent::LoopEvent;
use crate::provider::ToolCall;
use crate::tools::ToolContext;
use crate::tools::delete_file::DELETE_FILE_TOOL;
use crate::tools::edit_file::{EditFileArgs, apply};
use crate::tools::write_file::{WriteFileArgs, content_to_write};

/// Files larger than this are not previewed, to keep the event small.
const MAX_PREVIEW_BYTES: u64 = 1024 * 1024;

/// The edit an `edit_file` or `write_file` call will make.
///
/// The replacement follows the tool exactly, through the same functions:
/// `write_file` replaces the whole file and keeps a CRLF file CRLF, and
/// `edit_file` replaces the one occurrence of `old`, or every one with
/// `replace_all`, whatever the line endings. A call the tool would reject (bad arguments, a
/// missing file, no match) gives nothing, as does any other tool.
///
/// # Arguments
///
/// * `call` - The call about to run.
/// * `ctx` - The tool context, for resolving the path.
///
/// # Returns
///
/// The event to emit, if the call edits a file.
pub fn proposed_edit(call: &ToolCall, ctx: &ToolContext) -> Option<LoopEvent> {
    let args: Value = serde_json::from_str(&call.arguments_json).ok()?;
    let path = ctx.checked_path(args.get("path")?.as_str()?, true).ok()?;
    match call.name.as_str() {
        "write_file" => {
            let args = WriteFileArgs::deserialize(&args).ok()?;
            let content = args.content.as_str();
            let (old, exists) = match std::fs::metadata(&path) {
                Ok(meta) if meta.len() > MAX_PREVIEW_BYTES => return None,
                Ok(_) => (std::fs::read_to_string(&path).ok()?, true),
                Err(_) => (String::new(), false),
            };
            let (new, _) = content_to_write(exists.then_some(old.as_str()), content);
            Some(LoopEvent::ProposedEdit { path, old, new })
        }
        "edit_file" => {
            let args = EditFileArgs::deserialize(&args).ok()?;
            if args.old.is_empty() || std::fs::metadata(&path).ok()?.len() > MAX_PREVIEW_BYTES {
                return None;
            }
            let old = std::fs::read_to_string(&path).ok()?;
            let new = apply(&old, &args.old, &args.new, args.replace_all)
                .ok()?
                .text;
            Some(LoopEvent::ProposedEdit { path, old, new })
        }
        DELETE_FILE_TOOL => {
            let meta = std::fs::metadata(&path).ok()?;
            if meta.is_dir() || meta.len() > MAX_PREVIEW_BYTES {
                return None;
            }
            let old = std::fs::read_to_string(&path).ok()?;
            Some(LoopEvent::ProposedEdit {
                path,
                old,
                new: String::new(),
            })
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
    fn edit_file_previews_the_replacement() {
        let dir = tempfile::tempdir().expect("dir");
        std::fs::write(dir.path().join("f.txt"), "a\nb\na\n").expect("write");
        let ctx = ToolContext::new(dir.path());
        let one = proposed_edit(
            &call("edit_file", r#"{"path":"f.txt","old":"a\nb","new":"z\nb"}"#),
            &ctx,
        );
        match one {
            Some(LoopEvent::ProposedEdit { path, old, new }) => {
                assert_eq!(path, dir.path().join("f.txt"));
                assert_eq!(old, "a\nb\na\n");
                assert_eq!(new, "z\nb\na\n");
            }
            other => panic!("unexpected: {other:?}"),
        }
        assert!(
            proposed_edit(
                &call("edit_file", r#"{"path":"f.txt","old":"a","new":"z"}"#),
                &ctx
            )
            .is_none(),
            "an ambiguous match the tool refuses has no preview"
        );
        let all = proposed_edit(
            &call(
                "edit_file",
                r#"{"path":"f.txt","old":"a","new":"z","replace_all":true}"#,
            ),
            &ctx,
        );
        assert!(matches!(all, Some(LoopEvent::ProposedEdit { new, .. }) if new == "z\nb\nz\n"));
        assert!(
            proposed_edit(
                &call("edit_file", r#"{"path":"f.txt","old":"q","new":"z"}"#),
                &ctx
            )
            .is_none(),
            "no match, no preview"
        );
        assert!(
            proposed_edit(
                &call("edit_file", r#"{"path":"missing.txt","old":"a","new":"z"}"#),
                &ctx
            )
            .is_none()
        );
        assert!(proposed_edit(&call("edit_file", "not json"), &ctx).is_none());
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
            &call("edit_file", r#"{"path":"f.txt","old":"a\nb","new":"x\ny"}"#),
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
                "edit_file",
                r#"{"path":"f.txt","old":"a","new":"z","replace_all":"yes"}"#,
            ),
            &ctx,
        );
        assert!(edit.is_none(), "{edit:?}");
        let write = proposed_edit(
            &call("write_file", r#"{"path":"f.txt","content":"x\n","mode":3}"#),
            &ctx,
        );
        assert!(
            write.is_some(),
            "an unknown field is ignored by the tool too"
        );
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
}
