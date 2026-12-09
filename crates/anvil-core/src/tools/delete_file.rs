//! The `delete_file` tool: deletes one file, never a folder.
//!
//! Security rule: the path passes the same file boundary as a write
//! ([`ToolContext::checked_path`](super::ToolContext)), a person is asked
//! first, and the deleted bytes are kept so `/undo` can write them back.

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use super::{
    Access, Blocked, Tool, ToolContext, ToolFuture, ToolOutput, parse_args, path_blocked,
    schema_for,
};

/// The name the model calls this tool by.
pub const DELETE_FILE_TOOL: &str = "delete_file";

/// Arguments of the `delete_file` tool.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteFileArgs {
    /// Path of the file, relative to the project root or absolute.
    pub path: String,
}

/// Deletes one file.
pub struct DeleteFile;

impl Tool for DeleteFile {
    fn name(&self) -> &str {
        DELETE_FILE_TOOL
    }

    fn description(&self) -> &str {
        "Deletes one file. It does not delete a directory. List the file under `## Files` in \
         the plan as `- delete: <path>`."
    }

    fn schema(&self) -> Value {
        schema_for::<DeleteFileArgs>()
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
            let args: DeleteFileArgs = match parse_args(args) {
                Ok(args) => args,
                Err(output) => return output,
            };
            let path = match ctx.checked_path(&args.path, true) {
                Ok(path) => path,
                Err(reason) => return ToolOutput::error(reason),
            };
            let shown = ctx.display_path(&path);
            match std::fs::symlink_metadata(&path) {
                Ok(meta) if meta.is_dir() => {
                    return ToolOutput::error(format!(
                        "{shown} is a directory; delete_file deletes one file"
                    ));
                }
                Ok(_) => {}
                Err(error) => {
                    return ToolOutput::error(format!("cannot delete {shown}: {error}"));
                }
            }
            match ctx.apply_checked(&args.path, None) {
                Ok(change) => ToolOutput::ok(format!("deleted {shown}")).with_change(change),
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
        insta::assert_json_snapshot!(DeleteFile.schema());
    }

    #[tokio::test]
    async fn deletes_one_file_and_reports_the_change() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("old.txt"), "bye\n").expect("write");
        let ctx = ToolContext::new(dir.path());
        let output = DeleteFile.run(json!({"path": "old.txt"}), &ctx).await;
        assert!(!output.is_error, "{}", output.content);
        assert_eq!(output.content, "deleted old.txt");
        assert!(!dir.path().join("old.txt").exists());
        assert_eq!(output.changes.len(), 1);
        assert_eq!(output.changes[0].path, "old.txt");
        assert!(output.changes[0].before.is_some());
        assert_eq!(output.changes[0].after, None);
    }

    #[tokio::test]
    async fn refuses_a_directory_and_a_missing_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(dir.path().join("sub")).expect("mkdir");
        std::fs::write(dir.path().join("sub").join("kept.txt"), "x").expect("write");
        let ctx = ToolContext::new(dir.path());
        let output = DeleteFile.run(json!({"path": "sub"}), &ctx).await;
        assert!(output.is_error);
        assert!(
            output.content.contains("is a directory"),
            "{}",
            output.content
        );
        assert!(dir.path().join("sub").join("kept.txt").exists());
        let output = DeleteFile.run(json!({"path": "."}), &ctx).await;
        assert!(output.is_error, "the project root is a directory");
        let output = DeleteFile.run(json!({"path": "absent.txt"}), &ctx).await;
        assert!(output.is_error);
        assert!(
            output.content.starts_with("cannot delete absent.txt"),
            "{}",
            output.content
        );
    }

    #[tokio::test]
    async fn stays_inside_the_file_boundary_with_the_write_rules() {
        let dir = tempfile::tempdir().expect("tempdir");
        let outside = tempfile::tempdir().expect("outside");
        std::fs::write(outside.path().join("out.txt"), "x").expect("write");
        std::fs::write(dir.path().join(".env"), "KEY=1").expect("write");
        std::fs::create_dir_all(dir.path().join(".git").join("hooks")).expect("mkdir");
        std::fs::write(dir.path().join(".git").join("HEAD"), "ref").expect("write");
        let ctx = ToolContext::new(dir.path());
        let out = outside.path().join("out.txt").display().to_string();
        for path in [
            out.as_str(),
            ".env",
            ".git/HEAD",
            "../x.txt",
            "a.txt::$DATA",
        ] {
            let output = DeleteFile.run(json!({"path": path}), &ctx).await;
            assert!(output.is_error, "{path}: {}", output.content);
            assert!(
                DeleteFile
                    .blocked_reason(&json!({"path": path}), &ctx)
                    .is_some(),
                "{path} is refused before anyone is asked"
            );
        }
        assert!(outside.path().join("out.txt").exists());
        assert!(dir.path().join(".env").exists());
        assert!(dir.path().join(".git").join("HEAD").exists());
    }
}
