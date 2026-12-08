//! The `replace_lines` tool: replaces a range of lines the model names by
//! number, and only when the lines hold exactly the text the model expects.
//!
//! Security rule: an edit changes what the model said it would change and
//! nothing else. The model sends the text it believes the lines hold. When
//! the file differs in a single character the call fails and no byte of
//! the file changes; there is no fuzzy or partial matching. Every byte
//! outside the range, the line endings and a byte order mark stay as they
//! were. The write goes through `ToolContext::apply_checked`, so the file
//! boundary is checked again and `/undo` can take the change back.

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use super::line_endings::{BOM, Ending, ending_for_span, to_lf, with_ending};
use super::{
    Access, Blocked, Tool, ToolContext, ToolFuture, ToolOutput, parse_args, path_blocked,
    schema_for,
};

/// The name of the tool.
pub const REPLACE_LINES_TOOL: &str = "replace_lines";

/// Arguments of the `replace_lines` tool. Every argument is required and
/// no other is accepted, so the schema can be enforced by a provider's
/// strict mode.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReplaceLinesArgs {
    /// Path of the file, relative to the project root or absolute.
    pub path: String,
    /// Number of the first line to replace, counting from 1.
    pub start_line: usize,
    /// Number of the last line to replace. Equal to `start_line` for one
    /// line.
    pub end_line: usize,
    /// The exact text those lines hold now, as `read_file` showed it,
    /// without the line numbers.
    pub expected_text: String,
    /// The text that replaces the lines. An empty string deletes them. To
    /// insert lines, repeat a line and add the new lines before or after
    /// it.
    pub new_text: String,
}

/// Replaces a range of lines after checking what they hold.
pub struct ReplaceLines;

/// Why a replacement was not made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// The range is not inside the file, which has this many lines.
    OutOfRange {
        /// Lines in the file.
        lines: usize,
    },
    /// The lines do not hold the expected text.
    NotExpected,
}

/// The lines of `body` with their line breaks.
fn lines_of(body: &str) -> Vec<&str> {
    body.split_inclusive('\n').collect()
}

/// A line without its line break.
fn content_of(line: &str) -> &str {
    let line = line.strip_suffix('\n').unwrap_or(line);
    line.strip_suffix('\r').unwrap_or(line)
}

/// The text of a file after lines `start..=end` are replaced, when they
/// hold `expected`.
///
/// `expected` is compared line by line with the file's lines, without the
/// line breaks, which `read_file` does not show. One line break at its end
/// is allowed. The new text takes the line ending of the lines it
/// replaces, and the last replaced line's break stays.
///
/// # Arguments
///
/// * `text` - The file's text.
/// * `start` - First line, from 1.
/// * `end` - Last line, inclusive.
/// * `expected` - What the lines must hold.
/// * `new` - What replaces them; empty deletes the lines.
///
/// # Returns
///
/// The file's new text.
///
/// # Errors
///
/// A [`Refusal`]; the caller changes nothing.
pub(crate) fn replace(
    text: &str,
    start: usize,
    end: usize,
    expected: &str,
    new: &str,
) -> Result<String, Refusal> {
    let (bom, body) = match text.strip_prefix(BOM) {
        Some(body) => (true, body),
        None => (false, text),
    };
    let lines = lines_of(body);
    if start == 0 || end < start || end > lines.len() {
        return Err(Refusal::OutOfRange { lines: lines.len() });
    }
    let range = &lines[start - 1..end];
    let expected = to_lf(expected);
    let mut wanted: Vec<&str> = expected.split('\n').collect();
    if wanted.len() == range.len() + 1 && wanted.last() == Some(&"") {
        wanted.pop();
    }
    let holds: Vec<&str> = range.iter().copied().map(content_of).collect();
    if wanted != holds {
        return Err(Refusal::NotExpected);
    }
    let before: usize = lines[..start - 1].iter().map(|line| line.len()).sum();
    let replaced: usize = range.iter().map(|line| line.len()).sum();
    let replacement = if new.is_empty() {
        String::new()
    } else {
        let ending = ending_for_span(body, before);
        let last = range[range.len() - 1];
        let line_break = &last[content_of(last).len()..];
        let new = to_lf(new);
        let new = new.strip_suffix('\n').unwrap_or(&new);
        debug_assert!(
            matches!(ending, Ending::Lf | Ending::CrLf),
            "an ending is LF or CRLF"
        );
        format!("{}{line_break}", with_ending(new, ending))
    };
    let mut out = String::with_capacity(text.len() + replacement.len());
    if bom {
        out.push(BOM);
    }
    out.push_str(&body[..before]);
    out.push_str(&replacement);
    out.push_str(&body[before + replaced..]);
    Ok(out)
}

/// Lines `start..=end` of `text` with their numbers, in the form
/// `read_file` uses. A range that reaches past the end is cut there.
fn numbered(text: &str, start: usize, end: usize) -> String {
    let body = text.strip_prefix(BOM).unwrap_or(text);
    lines_of(body)
        .iter()
        .enumerate()
        .skip(start.saturating_sub(1))
        .take(end.saturating_sub(start.saturating_sub(1)))
        .map(|(index, line)| format!("{:>6}\t{}\n", index + 1, content_of(line)))
        .collect()
}

impl Tool for ReplaceLines {
    fn name(&self) -> &str {
        REPLACE_LINES_TOOL
    }

    fn description(&self) -> &str {
        "Replaces lines start_line to end_line of a text file with new_text. expected_text must \
         be the exact text those lines hold now, copied from read_file without the line numbers; \
         when it differs in any character nothing is changed and the lines are returned as they \
         are now. An empty new_text deletes the lines. Line numbers change after an edit, so \
         read the file again before the next edit of the same file."
    }

    fn schema(&self) -> Value {
        let mut schema = schema_for::<ReplaceLinesArgs>();
        // A provider's strict mode accepts no numeric bounds or formats.
        for line in ["start_line", "end_line"] {
            if let Some(property) = schema
                .get_mut("properties")
                .and_then(|properties| properties.get_mut(line))
                .and_then(Value::as_object_mut)
            {
                property.remove("minimum");
                property.remove("format");
            }
        }
        schema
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
            let args: ReplaceLinesArgs = match parse_args(args) {
                Ok(args) => args,
                Err(output) => return output,
            };
            let path = match ctx.checked_path(&args.path, true) {
                Ok(path) => path,
                Err(reason) => return ToolOutput::error(reason),
            };
            let shown = ctx.display_path(&path);
            let text = match std::fs::read(&path) {
                Ok(bytes) => match String::from_utf8(bytes) {
                    Ok(text) => text,
                    Err(_) => {
                        return ToolOutput::error(format!(
                            "{shown} is not UTF-8 text; replace_lines changes text files only"
                        ));
                    }
                },
                Err(error) => return ToolOutput::error(format!("cannot read {shown}: {error}")),
            };
            let (start, end) = (args.start_line, args.end_line);
            let new = match replace(&text, start, end, &args.expected_text, &args.new_text) {
                Ok(new) => new,
                Err(Refusal::OutOfRange { lines }) => {
                    return ToolOutput::error(format!(
                        "nothing was changed: lines {start} to {end} are not a range of {shown}, which has {lines} lines; start_line accepts 1 to {lines} and end_line accepts start_line to {lines}"
                    ));
                }
                Err(Refusal::NotExpected) => {
                    // Redacted whole, as `read_file` does, so a key block
                    // is hidden whichever of its lines are shown.
                    let now = ctx.guard.redact_lines(&text);
                    return ToolOutput::error(format!(
                        "nothing was changed: lines {start} to {end} of {shown} do not hold expected_text. They hold now:\n{}Copy expected_text from these lines, without the line numbers, and send the call again. A line that shows a redacted secret cannot be matched; leave it out of the range.",
                        numbered(&now.text, start, end)
                    ))
                    .with_redactions(now.counts);
                }
            };
            let count = if args.new_text.is_empty() {
                0
            } else {
                to_lf(&args.new_text)
                    .trim_end_matches('\n')
                    .split('\n')
                    .count()
            };
            match ctx.apply_checked(&args.path, Some(new.as_bytes())) {
                Ok(change) => ToolOutput::ok(format!(
                    "replaced lines {start} to {end} of {shown} with {count} lines"
                ))
                .with_change(change),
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
        insta::assert_json_snapshot!(ReplaceLines.schema());
    }

    #[test]
    fn the_schema_is_closed_and_requires_every_argument() {
        let schema = ReplaceLines.schema();
        assert_eq!(schema["additionalProperties"], json!(false));
        let mut required: Vec<&str> = schema["required"]
            .as_array()
            .expect("required")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        required.sort_unstable();
        assert_eq!(
            required,
            [
                "end_line",
                "expected_text",
                "new_text",
                "path",
                "start_line"
            ]
        );
        assert!(crate::provider::is_strict_schema(&schema));
    }

    /// Runs the tool on a file holding `before` and returns the output and
    /// the bytes on disk afterwards.
    async fn run_on(before: &str, args: Value) -> (ToolOutput, Vec<u8>) {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("f.txt"), before).expect("write");
        let ctx = ToolContext::new(dir.path());
        let mut args = args;
        args["path"] = json!("f.txt");
        let output = ReplaceLines.run(args, &ctx).await;
        let bytes = std::fs::read(dir.path().join("f.txt")).expect("read");
        (output, bytes)
    }

    fn args(start: usize, end: usize, expected: &str, new: &str) -> Value {
        json!({"start_line": start, "end_line": end, "expected_text": expected, "new_text": new})
    }

    #[tokio::test]
    async fn the_named_lines_are_replaced_and_nothing_else() {
        let (output, bytes) = run_on("a\nb\nc\nd\n", args(2, 3, "b\nc", "B\nC\nC2")).await;
        assert!(!output.is_error, "{}", output.content);
        assert_eq!(
            output.content,
            "replaced lines 2 to 3 of f.txt with 3 lines"
        );
        assert_eq!(bytes, b"a\nB\nC\nC2\nd\n");
        assert_eq!(
            output.changes.len(),
            1,
            "the change is reported for the log"
        );
    }

    #[tokio::test]
    async fn a_mismatch_changes_no_byte_and_returns_the_lines_as_they_are() {
        let before = "alpha\nbeta\ngamma\n";
        for expected in [
            "Beta",        // another case
            "beta ",       // a trailing space
            " beta",       // a leading space
            "bet",         // a prefix
            "beta\ngamma", // more lines than the range
            "",            // nothing
            "alpha",       // the line before
        ] {
            let (output, bytes) = run_on(before, args(2, 2, expected, "X")).await;
            assert!(output.is_error, "{expected:?} must not match");
            assert_eq!(bytes, before.as_bytes(), "{expected:?} changed the file");
            assert!(
                output
                    .content
                    .starts_with("nothing was changed: lines 2 to 2 of f.txt"),
                "{}",
                output.content
            );
            assert!(
                output.content.contains("     2\tbeta\n"),
                "the current line is returned: {}",
                output.content
            );
            assert!(output.changes.is_empty());
        }
    }

    #[tokio::test]
    async fn a_range_outside_the_file_changes_nothing() {
        let before = "a\nb\n";
        for (start, end) in [(0, 1), (2, 1), (1, 3), (3, 3), (9, 9)] {
            let (output, bytes) = run_on(before, args(start, end, "a", "X")).await;
            assert!(output.is_error, "{start}-{end}");
            assert_eq!(bytes, before.as_bytes());
            assert!(
                output.content.contains("which has 2 lines"),
                "{}",
                output.content
            );
        }
        let (output, bytes) = run_on("", args(1, 1, "", "X")).await;
        assert!(output.is_error, "an empty file has no line to replace");
        assert!(bytes.is_empty());
    }

    #[tokio::test]
    async fn the_first_the_last_and_every_line_can_be_replaced() {
        let (_, bytes) = run_on("a\nb\nc\n", args(1, 1, "a", "A")).await;
        assert_eq!(bytes, b"A\nb\nc\n");
        let (_, bytes) = run_on("a\nb\nc\n", args(3, 3, "c", "C")).await;
        assert_eq!(bytes, b"a\nb\nC\n");
        let (_, bytes) = run_on("a\nb\nc", args(3, 3, "c", "C")).await;
        assert_eq!(bytes, b"a\nb\nC", "a last line without a break keeps none");
        let (_, bytes) = run_on("a\nb\nc\n", args(1, 3, "a\nb\nc\n", "only\n")).await;
        assert_eq!(bytes, b"only\n", "one line break at the end is allowed");
    }

    #[tokio::test]
    async fn an_empty_new_text_deletes_the_lines_and_blank_lines_match() {
        let (output, bytes) = run_on("a\nb\nc\n", args(2, 2, "b", "")).await;
        assert_eq!(
            output.content,
            "replaced lines 2 to 2 of f.txt with 0 lines"
        );
        assert_eq!(bytes, b"a\nc\n");
        let (_, bytes) = run_on("a\n\n\nb\n", args(2, 3, "\n", "x")).await;
        assert_eq!(
            bytes, b"a\nx\nb\n",
            "two blank lines are one line break apart"
        );
    }

    #[tokio::test]
    async fn crlf_files_and_a_byte_order_mark_keep_their_bytes() {
        let (output, bytes) = run_on("\u{feff}a\r\nb\r\nc\r\n", args(2, 2, "b", "B1\nB2")).await;
        assert!(!output.is_error, "{}", output.content);
        assert_eq!(bytes, "\u{feff}a\r\nB1\r\nB2\r\nc\r\n".as_bytes());
        let (_, bytes) = run_on("\u{feff}a\r\nb\r\n", args(1, 1, "a", "A")).await;
        assert_eq!(bytes, "\u{feff}A\r\nb\r\n".as_bytes());
        // A file with mixed endings: the replaced line's ending is used,
        // and the other lines keep theirs.
        let (_, bytes) = run_on("a\nb\r\nc\n", args(2, 2, "b", "B\nB2")).await;
        assert_eq!(bytes, b"a\nB\r\nB2\r\nc\n");
    }

    #[tokio::test]
    async fn an_unknown_or_missing_argument_is_refused_and_nothing_changes() {
        let before = "a\nb\n";
        let mut extra = args(1, 1, "a", "A");
        extra["replace_all"] = json!(true);
        let (output, bytes) = run_on(before, extra).await;
        assert!(output.is_error, "{}", output.content);
        assert_eq!(bytes, before.as_bytes());
        let (output, bytes) = run_on(
            before,
            json!({"start_line": 1, "end_line": 1, "new_text": "A"}),
        )
        .await;
        assert!(output.is_error, "{}", output.content);
        assert!(
            output.content.contains("expected_text"),
            "{}",
            output.content
        );
        assert_eq!(bytes, before.as_bytes());
    }

    #[tokio::test]
    async fn a_failed_edit_shows_secrets_redacted_and_binary_files_are_refused() {
        let key = format!("sk-{}", "a1B2c3D4e5F6g7H8i9J0".repeat(2));
        let before = format!("name = demo\nkey = {key}\n");
        let (output, bytes) = run_on(&before, args(1, 2, "wrong", "X")).await;
        assert!(output.is_error);
        assert_eq!(bytes, before.as_bytes());
        assert!(!output.content.contains(&key), "{}", output.content);
        assert!(output.content.contains("REDACTED"), "{}", output.content);

        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("b.bin"), [0xff, 0xfe, 0x00]).expect("write");
        let ctx = ToolContext::new(dir.path());
        let mut binary = args(1, 1, "", "X");
        binary["path"] = json!("b.bin");
        let output = ReplaceLines.run(binary, &ctx).await;
        assert!(
            output.content.contains("is not UTF-8 text"),
            "{}",
            output.content
        );
    }

    #[tokio::test]
    async fn a_mismatch_redacts_a_key_block_whichever_lines_it_shows() {
        let before = crate::tools::read_file::tests::key_file();
        // Lines of the key's body, without the line that begins the block.
        for (start, end) in [(3, 3), (4, 5), (5, 7), (1, 9)] {
            let (output, bytes) = run_on(&before, args(start, end, "wrong", "X")).await;
            assert!(output.is_error, "{start}-{end}");
            assert_eq!(bytes, before.as_bytes());
            assert!(
                output.content.starts_with("nothing was changed: lines"),
                "{}",
                output.content
            );
            assert!(!output.content.contains("TUlJ"), "{}", output.content);
            assert!(!output.content.contains("AQAB"), "{}", output.content);
        }
    }

    #[test]
    fn replace_is_exact_about_every_character() {
        assert_eq!(replace("a\nb\n", 2, 2, "b", "c"), Ok("a\nc\n".to_owned()));
        assert_eq!(replace("a\nb\n", 2, 2, "B", "c"), Err(Refusal::NotExpected));
        assert_eq!(
            replace("a\tb\n", 1, 1, "a    b", "c"),
            Err(Refusal::NotExpected)
        );
        assert_eq!(
            replace("a\n", 2, 2, "", "c"),
            Err(Refusal::OutOfRange { lines: 1 })
        );
    }
}
