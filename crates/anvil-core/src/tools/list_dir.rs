//! The `list_dir` tool: lists one folder of the project, or the folders
//! below it down to a depth.
//!
//! Security rule: the folder passes the file boundary, and an entry the
//! secret list or the policy's `[files] deny` closes is not named, under
//! any name that leads to it. The levels below the first come from the
//! same walk as `glob`, which follows no link.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use super::glob::walk_to;
use super::{
    Access, DEFAULT_OUTPUT_CAP, Tool, ToolContext, ToolFuture, ToolOutput, parse_args, schema_for,
};

/// The last line of a tree that hit the output cap.
pub const TREE_TRUNCATED_NOTE: &str = "[truncated, lower the depth or name a subfolder]";

/// Arguments of the `list_dir` tool.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct ListDirArgs {
    /// Directory to list, relative to the project root or absolute. Default: the project root.
    #[serde(default)]
    pub path: Option<String>,
    /// Levels of folders to show. Default 1: the entries of the directory. 2 or more also shows the subfolders below each folder, down to that level, with the number of files in each.
    #[serde(default)]
    pub depth: Option<usize>,
}

/// Lists one directory, and with a depth the folders below it.
pub struct ListDir;

impl Tool for ListDir {
    fn name(&self) -> &str {
        "list_dir"
    }

    fn description(&self) -> &str {
        "Lists the entries of one directory, sorted by name, with a trailing slash on \
         subdirectories. With `depth` 2 or more it also shows the subdirectories below each \
         one, indented, each with the number of files directly inside it; call it with \
         `depth` 3 to see the layout of a project. Subdirectories that .gitignore hides, \
         hidden ones and dependency and build output folders are marked `(not listed)`. Use glob to find files by pattern."
    }

    fn schema(&self) -> Value {
        schema_for::<ListDirArgs>()
    }

    fn access(&self) -> Access {
        Access::Read
    }

    fn parallel_safe(&self, _args: &Value) -> bool {
        true
    }

    fn run<'a>(&'a self, args: Value, ctx: &'a ToolContext) -> ToolFuture<'a> {
        Box::pin(async move {
            let args: ListDirArgs = match parse_args(args) {
                Ok(args) => args,
                Err(output) => return output,
            };
            let path = match ctx.checked_path(args.path.as_deref().unwrap_or("."), false) {
                Ok(path) => path,
                Err(reason) => return ToolOutput::error(reason),
            };
            let shown = ctx.display_path(&path);
            let entries = match std::fs::read_dir(&path) {
                Ok(entries) => entries,
                Err(error) => return ToolOutput::error(format!("cannot list {shown}: {error}")),
            };
            let mut names: Vec<String> = entries
                .filter_map(Result::ok)
                .filter(|entry| ctx.workspace.may_name(&ctx.cwd, &entry.path()))
                .map(|entry| {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                        format!("{name}/")
                    } else {
                        name
                    }
                })
                .collect();
            names.sort();
            if names.is_empty() {
                return ToolOutput::ok(format!("{shown}: (empty directory)"));
            }
            let depth = args.depth.unwrap_or(1);
            if depth <= 1 {
                return ToolOutput::ok(names.join("\n"));
            }
            ToolOutput::ok(capped(&tree(&path, &names, depth, ctx)))
        })
    }
}

/// What the walk found directly inside one folder.
#[derive(Default)]
struct Folder {
    /// Whether the walk gave the folder itself, so it may be shown.
    listed: bool,
    /// Its subfolders, in name order.
    subfolders: Vec<PathBuf>,
    /// The number of files directly inside it.
    files: usize,
}

/// The lines of a listing with the folders below the first level.
///
/// `names` is the first level as depth 1 shows it. Everything below comes
/// from the walk, so a folder the walk does not enter is never read here.
fn tree(root: &Path, names: &[String], depth: usize, ctx: &ToolContext) -> Vec<String> {
    let mut folders: BTreeMap<PathBuf, Folder> = BTreeMap::new();
    // One level more than is shown: the files of the deepest folders shown
    // are counted, not named.
    for entry in walk_to(root, ctx, Some(depth.saturating_add(1))) {
        let path = entry.path();
        let Some(parent) = path.parent() else {
            continue;
        };
        let kind = entry.file_type();
        if kind.is_some_and(|kind| kind.is_dir()) {
            folders.entry(path.to_path_buf()).or_default().listed = true;
            let inside = &mut folders.entry(parent.to_path_buf()).or_default().subfolders;
            inside.push(path.to_path_buf());
        } else if kind.is_some_and(|kind| kind.is_file()) {
            folders.entry(parent.to_path_buf()).or_default().files += 1;
        }
    }
    let mut lines = Vec::new();
    for name in names {
        let Some(folder) = name.strip_suffix('/') else {
            lines.push(name.clone());
            continue;
        };
        let path = root.join(folder);
        if folders.get(&path).is_some_and(|found| found.listed) {
            push_folder(&path, 1, depth, &folders, &mut lines);
        } else {
            lines.push(format!("{name} (not listed)"));
        }
    }
    lines
}

/// Adds the line of the folder at `level` and, down to `depth`, the lines
/// of the folders below it.
fn push_folder(
    path: &Path,
    level: usize,
    depth: usize,
    folders: &BTreeMap<PathBuf, Folder>,
    lines: &mut Vec<String>,
) {
    debug_assert!(level >= 1, "the first level is level 1");
    let Some(folder) = folders.get(path) else {
        return;
    };
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let indent = "  ".repeat(level - 1);
    let files = if folder.files == 1 { "file" } else { "files" };
    lines.push(format!("{indent}{name}/ ({} {files})", folder.files));
    if level < depth {
        for subfolder in &folder.subfolders {
            push_folder(subfolder, level + 1, depth, folders, lines);
        }
    }
}

/// Joins the lines, cut at a whole line with [`TREE_TRUNCATED_NOTE`] when
/// they pass the tool's output cap.
fn capped(lines: &[String]) -> String {
    let budget = DEFAULT_OUTPUT_CAP - TREE_TRUNCATED_NOTE.len();
    let mut text = String::new();
    for line in lines {
        if text.len() + line.len() + 1 > budget {
            text.push_str(TREE_TRUNCATED_NOTE);
            return text;
        }
        text.push_str(line);
        text.push('\n');
    }
    text.pop();
    text
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// A project folder with these files, each empty.
    fn project(files: &[String]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        for file in files {
            let path = dir.path().join(file);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(path, "").expect("write");
        }
        dir
    }

    /// `count` file paths inside `folder`.
    fn files_in(folder: &str, count: usize) -> Vec<String> {
        (0..count).map(|i| format!("{folder}/f{i}.ts")).collect()
    }

    #[test]
    fn schema_snapshot() {
        insta::assert_json_snapshot!(ListDir.schema());
    }

    #[tokio::test]
    async fn lists_sorted_with_dir_markers() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(dir.path().join("sub")).expect("mkdir");
        std::fs::write(dir.path().join("b.txt"), "").expect("write");
        std::fs::write(dir.path().join("a.txt"), "").expect("write");
        let ctx = ToolContext::new(dir.path());
        let output = ListDir.run(json!({}), &ctx).await;
        assert_eq!(output.content, "a.txt\nb.txt\nsub/");

        let output = ListDir.run(json!({"path": "sub"}), &ctx).await;
        assert_eq!(output.content, "sub: (empty directory)");

        let output = ListDir.run(json!({"path": "nope"}), &ctx).await;
        assert!(output.is_error);
    }

    #[tokio::test]
    async fn depth_zero_and_one_are_the_listing_without_a_depth() {
        let mut files = files_in("src/app", 2);
        files.extend(["a.txt".to_owned(), ".hidden/x".to_owned()]);
        let dir = project(&files);
        let ctx = ToolContext::new(dir.path());
        let plain = ListDir.run(json!({}), &ctx).await.content;
        assert_eq!(plain, ".hidden/\na.txt\nsrc/");
        for depth in [0, 1] {
            let output = ListDir.run(json!({"depth": depth}), &ctx).await;
            assert_eq!(output.content, plain, "depth {depth}");
        }
    }

    #[tokio::test]
    async fn a_depth_shows_the_folders_below_with_their_file_counts() {
        let mut files = vec![
            "README.md".to_owned(),
            "package.json".to_owned(),
            ".gitignore".to_owned(),
            "node_modules/react/index.js".to_owned(),
            "src/app/api/v2/deep.ts".to_owned(),
            "src/empty/.keep/x".to_owned(),
        ];
        files.extend(files_in("src", 3));
        files.extend(files_in("src/app", 12));
        files.extend(files_in("src/app/api", 4));
        files.extend(files_in("src/components", 31));
        files.extend(files_in("src/one", 1));
        let dir = project(&files);
        std::fs::write(dir.path().join(".gitignore"), "node_modules/\n").expect("write");
        let ctx = ToolContext::new(dir.path());

        let output = ListDir.run(json!({"depth": 3}), &ctx).await;
        assert_eq!(
            output.content,
            ".gitignore\n\
             README.md\n\
             node_modules/ (not listed)\n\
             package.json\n\
             src/ (3 files)\n\
             \x20 app/ (12 files)\n\
             \x20   api/ (4 files)\n\
             \x20 components/ (31 files)\n\
             \x20 empty/ (0 files)\n\
             \x20 one/ (1 file)"
        );

        let output = ListDir.run(json!({"depth": 2}), &ctx).await;
        assert!(!output.content.contains("api/"), "{}", output.content);
        assert!(output.content.contains("\n  app/ (12 files)\n"));

        let output = ListDir
            .run(json!({"path": "src/app", "depth": 2}), &ctx)
            .await;
        let mut first: Vec<String> = (0..12).map(|i| format!("f{i}.ts")).collect();
        first.sort();
        assert_eq!(
            output.content,
            format!("api/ (4 files)\n  v2/ (1 file)\n{}", first.join("\n"))
        );
    }

    #[tokio::test]
    async fn a_folder_the_walk_does_not_enter_is_one_line_and_is_not_entered() {
        let dir = project(&[
            ".cache/inner/x.txt".to_owned(),
            "ignored/inner/y.txt".to_owned(),
            "src/ignored/inner/z.txt".to_owned(),
            "src/.cache/w.txt".to_owned(),
            "src/a.rs".to_owned(),
        ]);
        std::fs::write(dir.path().join(".gitignore"), "ignored/\n").expect("write");
        let ctx = ToolContext::new(dir.path());
        let output = ListDir.run(json!({"depth": 4}), &ctx).await;
        assert_eq!(
            output.content,
            ".cache/ (not listed)\n.gitignore\nignored/ (not listed)\nsrc/ (1 file)"
        );
    }

    #[tokio::test]
    async fn a_tree_over_the_cap_is_cut_at_a_whole_line_with_a_note() {
        let long = "a-folder-with-a-long-name-so-that-few-of-them-fill-the-output-cap";
        let files: Vec<String> = (0..600)
            .map(|i| format!("src/{long}-{i:03}/x.rs"))
            .collect();
        let dir = project(&files);
        let ctx = ToolContext::new(dir.path());
        let output = ListDir.run(json!({"depth": 2}), &ctx).await;
        assert!(
            output.content.len() <= DEFAULT_OUTPUT_CAP,
            "{}",
            output.content.len()
        );
        let lines: Vec<&str> = output.content.lines().collect();
        assert_eq!(lines.last(), Some(&TREE_TRUNCATED_NOTE));
        assert_eq!(lines[0], "src/ (0 files)");
        for line in &lines[1..lines.len() - 1] {
            assert!(line.ends_with("/ (1 file)"), "a whole line: {line}");
        }
        assert!(lines.len() < 600, "{}", lines.len());
    }
}
