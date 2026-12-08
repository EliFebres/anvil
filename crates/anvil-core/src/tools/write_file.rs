//! The `write_file` tool: creates a file, or replaces a short one whole.
//!
//! Security rule: the path passes the file boundary for writes, a person
//! is asked first, the earlier bytes are kept for `/undo`, and an
//! existing file over [`WHOLE_FILE_MAX_LINES`] lines is refused so a long
//! file is changed only by exact line ranges (`replace_lines`).

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use super::line_endings::{Ending, is_all_crlf, is_lf_only, with_ending};
use super::{
    Access, Blocked, Tool, ToolContext, ToolFuture, ToolOutput, parse_args, path_blocked,
    schema_for,
};

/// The longest existing file, in lines, that `write_file` replaces whole.
/// A longer file is changed with `replace_lines`, a range at a time, so a
/// model cannot drop or garble the parts of a long file it did not mean
/// to touch. A new file may have any length.
pub const WHOLE_FILE_MAX_LINES: usize = 200;

/// Arguments of the `write_file` tool. Both are required and no other is
/// accepted.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WriteFileArgs {
    /// Path of the file, relative to the project root or absolute.
    pub path: String,
    /// The complete new contents.
    pub content: String,
}

/// Creates or overwrites a file.
pub struct WriteFile;

/// The text `write_file` writes for `content`, given what the file holds.
///
/// A file that uses CRLF throughout stays CRLF when the new content uses LF
/// only, so a rewrite does not turn every line into a change. A new file, a
/// file with mixed or LF endings, and content with any CRLF are written as
/// given.
///
/// # Arguments
///
/// * `existing` - The file's current text, or `None` when it does not exist
///   or is not UTF-8 text.
/// * `content` - The content the model asked for.
///
/// # Returns
///
/// The text to write, and whether its line endings were changed.
pub(crate) fn content_to_write(existing: Option<&str>, content: &str) -> (String, bool) {
    match existing {
        Some(existing) if is_all_crlf(existing) && is_lf_only(content) => {
            (with_ending(content, Ending::CrLf), true)
        }
        _ => (content.to_owned(), false),
    }
}

impl Tool for WriteFile {
    fn name(&self) -> &str {
        "write_file"
    }

    fn description(&self) -> &str {
        "Creates a file with the given content, creating parent directories, or replaces the \
         whole content of an existing file of at most 200 lines. A longer existing file is \
         refused: change it with replace_lines. An existing file that uses CRLF line endings \
         throughout keeps them."
    }

    fn schema(&self) -> Value {
        schema_for::<WriteFileArgs>()
    }

    fn access(&self) -> Access {
        Access::Write
    }

    fn target_is_path(&self) -> bool {
        true
    }

    fn blocked_reason(&self, args: &Value, ctx: &ToolContext) -> Option<Blocked> {
        path_blocked(args, ctx, true)
    }

    fn run<'a>(&'a self, args: Value, ctx: &'a ToolContext) -> ToolFuture<'a> {
        Box::pin(async move {
            let args: WriteFileArgs = match parse_args(args) {
                Ok(args) => args,
                Err(output) => return output,
            };
            let path = match ctx.checked_path(&args.path, true) {
                Ok(path) => path,
                Err(reason) => return ToolOutput::error(reason),
            };
            let shown = ctx.display_path(&path);
            let existing = std::fs::read(&path).ok();
            let existing_text = existing
                .as_deref()
                .and_then(|bytes| std::str::from_utf8(bytes).ok());
            // Counted as `read_file` numbers them: a line break at the
            // end of the file does not begin another line.
            let lines = existing.as_deref().map_or(0, |bytes| {
                let breaks = bytes.iter().filter(|byte| **byte == b'\n').count();
                let open_last_line = !bytes.is_empty() && !bytes.ends_with(b"\n");
                breaks + usize::from(open_last_line)
            });
            if lines > WHOLE_FILE_MAX_LINES {
                return ToolOutput::error(format!(
                    "nothing was changed: {shown} has more than {WHOLE_FILE_MAX_LINES} lines, and write_file replaces whole files of at most {WHOLE_FILE_MAX_LINES} lines. Change the lines you mean to change with replace_lines"
                ));
            }
            let (content, converted) = content_to_write(existing_text, &args.content);
            let note = if converted {
                " (as CRLF, the line ending the file already used)"
            } else {
                ""
            };
            match ctx.apply_checked(&args.path, Some(content.as_bytes())) {
                Ok(change) => {
                    ToolOutput::ok(format!("wrote {} bytes to {shown}{note}", content.len()))
                        .with_change(change)
                }
                Err(reason) => ToolOutput::error(reason),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn schema_snapshot() {
        insta::assert_json_snapshot!(WriteFile.schema());
    }

    #[tokio::test]
    async fn writes_and_creates_parents() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ctx = ToolContext::new(dir.path());
        let output = WriteFile
            .run(json!({"path": "a/b/c.txt", "content": "hey"}), &ctx)
            .await;
        assert_eq!(output.content, "wrote 3 bytes to a/b/c.txt");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a/b/c.txt")).expect("read"),
            "hey"
        );
        let output = WriteFile
            .run(json!({"path": "a/b/c.txt", "content": ""}), &ctx)
            .await;
        assert!(!output.is_error);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a/b/c.txt")).expect("read"),
            ""
        );
    }

    #[tokio::test]
    async fn reports_write_errors() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ctx = ToolContext::new(dir.path());
        let output = WriteFile
            .run(json!({"path": ".", "content": "x"}), &ctx)
            .await;
        assert!(output.is_error);
        assert!(
            output.content.starts_with("cannot write"),
            "{}",
            output.content
        );
    }

    #[tokio::test]
    async fn a_long_existing_file_is_not_replaced_whole_and_a_long_new_file_is_written() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ctx = ToolContext::new(dir.path());
        let at_limit = "line\n".repeat(WHOLE_FILE_MAX_LINES);
        let over = format!("{at_limit}one more");
        std::fs::write(dir.path().join("fits.txt"), &at_limit).expect("write");
        std::fs::write(dir.path().join("long.txt"), &over).expect("write");
        let output = WriteFile
            .run(json!({"path": "long.txt", "content": "gone"}), &ctx)
            .await;
        assert!(output.is_error, "{}", output.content);
        assert!(
            output.content.contains("replace_lines"),
            "{}",
            output.content
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("long.txt")).expect("read"),
            over,
            "the long file is untouched"
        );
        let output = WriteFile
            .run(json!({"path": "fits.txt", "content": "short"}), &ctx)
            .await;
        assert!(!output.is_error, "{}", output.content);
        let output = WriteFile
            .run(json!({"path": "new.txt", "content": over}), &ctx)
            .await;
        assert!(
            !output.is_error,
            "a new file may be long: {}",
            output.content
        );
    }

    #[tokio::test]
    async fn an_unknown_argument_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ctx = ToolContext::new(dir.path());
        let output = WriteFile
            .run(
                json!({"path": "a.txt", "content": "x", "mode": "append"}),
                &ctx,
            )
            .await;
        assert!(output.is_error, "{}", output.content);
        assert!(!dir.path().join("a.txt").exists());
    }

    /// Writes `content` over a file holding `existing` (or a new file when it
    /// is `None`) and returns the output and the bytes on disk.
    async fn write_over(existing: Option<&str>, content: &str) -> (ToolOutput, Vec<u8>) {
        let dir = tempfile::tempdir().expect("tempdir");
        if let Some(existing) = existing {
            std::fs::write(dir.path().join("f.txt"), existing).expect("write");
        }
        let ctx = ToolContext::new(dir.path());
        let output = WriteFile
            .run(json!({"path": "f.txt", "content": content}), &ctx)
            .await;
        let bytes = std::fs::read(dir.path().join("f.txt")).expect("read");
        (output, bytes)
    }

    #[tokio::test]
    async fn lf_content_over_a_crlf_file_is_written_as_crlf() {
        let (output, bytes) = write_over(Some("a\r\nb\r\n"), "a\nB\nc\n").await;
        assert!(!output.is_error, "{}", output.content);
        assert_eq!(bytes, b"a\r\nB\r\nc\r\n");
        assert!(output.content.contains("as CRLF"), "{}", output.content);
        assert_eq!(
            output.content.split(' ').nth(1),
            Some("9"),
            "{}",
            output.content
        );
    }

    #[tokio::test]
    async fn mixed_lf_and_new_files_are_written_as_given() {
        let (output, bytes) = write_over(Some("a\r\nb\n"), "x\ny\n").await;
        assert!(!output.is_error, "{}", output.content);
        assert_eq!(bytes, b"x\ny\n", "a mixed file is written as given");
        let (_, bytes) = write_over(Some("a\nb\n"), "x\ny\n").await;
        assert_eq!(bytes, b"x\ny\n", "an LF file is written as given");
        let (_, bytes) = write_over(Some("a\r\nb\r\n"), "x\r\ny\n").await;
        assert_eq!(
            bytes, b"x\r\ny\n",
            "content with a CRLF is written as given"
        );
        let (output, bytes) = write_over(None, "x\ny\n").await;
        assert!(!output.content.contains("CRLF"), "{}", output.content);
        assert_eq!(bytes, b"x\ny\n", "a new file is written as given");
    }
}
