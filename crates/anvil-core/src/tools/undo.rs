//! What a task changed through the file tools, kept in memory so the user
//! can take it back.
//!
//! [`ChangeJournal::apply`] is the one place `write_file`, `edit_file` and
//! `delete_file` change a file. The first time a task touches a file, the
//! journal keeps the bytes the file held (or the fact that it did not
//! exist); after every change it keeps the SHA-256 the file was left with.
//! When the task ends, the session moves the journal's [`TaskChanges`] onto
//! an [`UndoStack`], and `/undo` takes the newest one back.
//!
//! Nothing here is written to disk, and nothing here is a tool: the model
//! cannot reach it. The history is gone when the session ends.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use similar::{ChangeTag, TextDiff};

use super::snapshot::CommandChange;
use super::{FileChange, ToolContext, sha256_hex};
use crate::provider::lock_or_recover;

/// One file a task changed, with what `/undo` needs to put it back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRecord {
    /// The file, as the tool opened it.
    pub path: PathBuf,
    /// The file as the tool showed it: relative to the project root with
    /// forward slashes.
    pub shown: String,
    /// The bytes it held before the task first changed it, or `None` when
    /// it did not exist.
    pub before: Option<Vec<u8>>,
    /// SHA-256 (lowercase hex) after the task's last change, or `None`
    /// when the task deleted it.
    pub after: Option<String>,
}

/// Everything one task changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskChanges {
    /// The files the file tools changed, in the order they were first touched.
    pub files: Vec<FileRecord>,
    /// Folders a file tool created for a new file, outermost first.
    pub created_dirs: Vec<PathBuf>,
    /// Files commands changed. They were seen by the check after each
    /// command and are not restored.
    pub command_changes: Vec<CommandChange>,
}

impl TaskChanges {
    /// Whether the task changed nothing.
    ///
    /// # Returns
    ///
    /// `true` when there is nothing to undo and nothing to list.
    pub fn is_empty(&self) -> bool {
        self.files.is_empty() && self.created_dirs.is_empty() && self.command_changes.is_empty()
    }
}

/// Lines a task added to and removed from one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileStat {
    /// The file, as the tools showed it.
    pub path: String,
    /// Lines the file has now that it did not have before the task.
    pub added: usize,
    /// Lines the file had before the task that it no longer has.
    pub removed: usize,
}

/// The changes of the task that is running, shared by every clone of a
/// [`ToolContext`].
#[derive(Debug, Clone, Default)]
pub struct ChangeJournal {
    /// The running task's changes.
    task: Arc<Mutex<TaskChanges>>,
}

impl ChangeJournal {
    /// Writes or deletes one file and remembers what it replaced.
    ///
    /// # Arguments
    ///
    /// * `path` - The file, already checked against the file boundary.
    /// * `shown` - The file as the tool shows it.
    /// * `content` - The new contents, or `None` to delete the file.
    ///
    /// # Returns
    ///
    /// The change, by SHA-256 before and after.
    ///
    /// # Errors
    ///
    /// When the file cannot be read, its folder cannot be created, or the
    /// write or the removal fails. Nothing is remembered then.
    pub(crate) fn apply(
        &self,
        path: &Path,
        shown: &str,
        content: Option<&[u8]>,
    ) -> std::io::Result<FileChange> {
        let before = match std::fs::read(path) {
            Ok(bytes) => Some(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        let mut created_dirs = Vec::new();
        match content {
            Some(content) => {
                if let Some(parent) = path.parent() {
                    created_dirs = missing_dirs(parent);
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(path, content)?;
            }
            None => std::fs::remove_file(path)?,
        }
        let change = FileChange {
            path: shown.to_owned(),
            before: before.as_deref().map(sha256_hex),
            after: content.map(sha256_hex),
        };
        let mut task = lock_or_recover(&self.task);
        task.created_dirs.extend(created_dirs);
        match task.files.iter_mut().find(|record| record.path == path) {
            Some(record) => record.after = change.after.clone(),
            None => task.files.push(FileRecord {
                path: path.to_path_buf(),
                shown: shown.to_owned(),
                before,
                after: change.after.clone(),
            }),
        }
        Ok(change)
    }

    /// Remembers the files a command changed, so `/undo` can list them.
    ///
    /// # Arguments
    ///
    /// * `changes` - What the check after the command found.
    pub fn record_command_changes(&self, changes: &[CommandChange]) {
        lock_or_recover(&self.task)
            .command_changes
            .extend(changes.iter().cloned());
    }

    /// Takes the running task's changes, leaving the journal empty for the
    /// next task.
    ///
    /// # Returns
    ///
    /// The changes.
    pub fn take(&self) -> TaskChanges {
        std::mem::take(&mut *lock_or_recover(&self.task))
    }

    /// Lines added and removed in each file the running task changed,
    /// comparing what the file held before the task with what it holds now.
    ///
    /// # Returns
    ///
    /// One entry per file whose contents differ, in the order the task
    /// first touched them.
    pub fn file_stats(&self) -> Vec<FileStat> {
        let files = lock_or_recover(&self.task).files.clone();
        files
            .iter()
            .filter_map(|record| {
                let now = std::fs::read(&record.path).ok();
                if now == record.before {
                    return None;
                }
                let before = String::from_utf8_lossy(record.before.as_deref().unwrap_or_default());
                let now = String::from_utf8_lossy(now.as_deref().unwrap_or_default());
                let (added, removed) = line_counts(&before, &now);
                Some(FileStat {
                    path: record.shown.clone(),
                    added,
                    removed,
                })
            })
            .collect()
    }
}

/// How many lines a line diff of `old` and `new` adds and removes.
fn line_counts(old: &str, new: &str) -> (usize, usize) {
    let diff = TextDiff::from_lines(old, new);
    let count = |tag: ChangeTag| {
        diff.iter_all_changes()
            .filter(|change| change.tag() == tag)
            .count()
    };
    (count(ChangeTag::Insert), count(ChangeTag::Delete))
}

/// The ancestors of a new file that do not exist yet, outermost first.
fn missing_dirs(parent: &Path) -> Vec<PathBuf> {
    let mut missing: Vec<PathBuf> = parent
        .ancestors()
        .take_while(|dir| !dir.as_os_str().is_empty() && !dir.exists())
        .map(Path::to_path_buf)
        .collect();
    missing.reverse();
    missing
}

/// Why `/undo` asks before it touches a file: the file is not as the task
/// left it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    /// The file, as the tools showed it.
    pub path: String,
    /// What was found in its place.
    pub found: Found,
}

/// What `/undo` found where it expected the task's result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Found {
    /// The file's contents changed after the task ended.
    ChangedSince,
    /// The file the task changed is gone.
    Missing,
    /// A file exists where the task deleted one.
    Exists,
}

impl std::fmt::Display for Conflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let what = match self.found {
            Found::ChangedSince => "was changed after the task ended",
            Found::Missing => "is missing",
            Found::Exists => "exists again",
        };
        write!(f, "{} {what}", self.path)
    }
}

/// What one `/undo` did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UndoReport {
    /// Which task of the session was undone, counting from 1.
    pub task: u32,
    /// Files put back to the bytes they held before the task.
    pub restored: Vec<String>,
    /// Files the task created, now deleted.
    pub deleted: Vec<String>,
    /// Files the task deleted, now back.
    pub brought_back: Vec<String>,
    /// Files changed since the task ended that the user chose to keep.
    pub left_alone: Vec<String>,
    /// Files that could not be put back, each with the reason.
    pub failed: Vec<String>,
    /// Files a command changed during the task. They are not restored.
    pub not_restored: Vec<CommandChange>,
}

/// The tasks of this session that can still be undone, oldest first.
#[derive(Debug, Default)]
pub struct UndoStack {
    /// Each finished or cancelled task's number and changes.
    tasks: Vec<(u32, TaskChanges)>,
}

impl UndoStack {
    /// Adds a finished or cancelled task. A task that changed nothing is
    /// not kept.
    ///
    /// # Arguments
    ///
    /// * `task` - The task's number in the session, counting from 1.
    /// * `changes` - What it changed.
    pub fn push(&mut self, task: u32, changes: TaskChanges) {
        if !changes.is_empty() {
            self.tasks.push((task, changes));
        }
    }

    /// How many tasks can be undone.
    ///
    /// # Returns
    ///
    /// The count.
    pub fn len(&self) -> usize {
        self.tasks.len()
    }

    /// Whether nothing can be undone.
    ///
    /// # Returns
    ///
    /// `true` when no task that changed something is left.
    pub fn is_empty(&self) -> bool {
        self.tasks.is_empty()
    }

    /// Takes back what the newest remaining task changed through the file
    /// tools.
    ///
    /// A changed file gets its earlier bytes back, a created file is
    /// deleted along with the folders created for it that are left empty,
    /// and a deleted file is written again. Every path passes the file
    /// boundary check for writes first. A file that is not as the task left
    /// it is put to `overwrite`; a `false` leaves that file alone and the
    /// rest is still undone.
    ///
    /// # Arguments
    ///
    /// * `ctx` - The project and its file boundary.
    /// * `overwrite` - Asked once for each file changed since the task
    ///   ended; `true` overwrites it.
    ///
    /// # Returns
    ///
    /// What was done, or `None` when no task is left to undo.
    pub fn undo_last(
        &mut self,
        ctx: &ToolContext,
        overwrite: &mut dyn FnMut(&Conflict) -> bool,
    ) -> Option<UndoReport> {
        let (task, changes) = self.tasks.pop()?;
        let mut report = UndoReport {
            task,
            not_restored: changes.command_changes,
            ..UndoReport::default()
        };
        for record in changes.files.iter().rev() {
            undo_file(ctx, record, overwrite, &mut report);
        }
        for dir in changes.created_dirs.iter().rev() {
            // Fails when the folder holds something else, which then stays.
            let _ = std::fs::remove_dir(dir);
        }
        Some(report)
    }
}

/// Puts one file back and books it in the report.
fn undo_file(
    ctx: &ToolContext,
    record: &FileRecord,
    overwrite: &mut dyn FnMut(&Conflict) -> bool,
    report: &mut UndoReport,
) {
    let shown = &record.shown;
    let path = match ctx.checked_path(shown, true) {
        Ok(path) => path,
        Err(reason) => {
            report.failed.push(format!("{shown}: {reason}"));
            return;
        }
    };
    let current = std::fs::read(&path).ok();
    if current == record.before {
        // Already as it was before the task; nothing to do.
        return;
    }
    let found = match (&current, &record.after) {
        (Some(bytes), Some(after)) if sha256_hex(bytes) == *after => None,
        (Some(_), Some(_)) => Some(Found::ChangedSince),
        (None, Some(_)) => Some(Found::Missing),
        (Some(_), None) => Some(Found::Exists),
        (None, None) => None,
    };
    if let Some(found) = found {
        let conflict = Conflict {
            path: shown.clone(),
            found,
        };
        if !overwrite(&conflict) {
            report.left_alone.push(shown.clone());
            return;
        }
    }
    let result = match &record.before {
        Some(bytes) => {
            if let Some(parent) = path.parent()
                && let Err(error) = std::fs::create_dir_all(parent)
            {
                Err(error)
            } else {
                std::fs::write(&path, bytes)
            }
        }
        None => std::fs::remove_file(&path),
    };
    match (result, &record.before, &record.after) {
        (Err(error), _, _) => report.failed.push(format!("{shown}: {error}")),
        (Ok(()), None, _) => report.deleted.push(shown.clone()),
        (Ok(()), Some(_), None) => report.brought_back.push(shown.clone()),
        (Ok(()), Some(_), Some(_)) => report.restored.push(shown.clone()),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::tools::snapshot::{ChangeKind, Marker};
    use crate::tools::{Tool, delete_file::DeleteFile, edit_file::EditFile, write_file::WriteFile};

    /// Runs one file tool and asserts that it succeeded.
    async fn run(tool: &dyn Tool, ctx: &ToolContext, args: serde_json::Value) {
        let output = tool.run(args, ctx).await;
        assert!(!output.is_error, "{}", output.content);
    }

    /// Ends the running task and puts its changes on the stack.
    fn end_task(ctx: &ToolContext, stack: &mut UndoStack, task: u32) {
        stack.push(task, ctx.changes.take());
    }

    /// An `overwrite` answer that must not be needed.
    fn never(conflict: &Conflict) -> bool {
        panic!("unexpected conflict: {conflict}")
    }

    #[tokio::test]
    async fn undo_restores_a_changed_file_byte_for_byte_with_its_line_endings() {
        let dir = tempfile::tempdir().expect("dir");
        let ctx = ToolContext::new(dir.path());
        let original = b"\xEF\xBB\xBFfirst\r\nsecond\nthird\r\n\x00tail".to_vec();
        std::fs::write(dir.path().join("mixed.txt"), &original).expect("write");
        let mut stack = UndoStack::default();
        run(
            &EditFile,
            &ctx,
            json!({"path": "mixed.txt", "old": "second", "new": "2nd"}),
        )
        .await;
        run(
            &WriteFile,
            &ctx,
            json!({"path": "mixed.txt", "content": "all new\n"}),
        )
        .await;
        end_task(&ctx, &mut stack, 1);
        assert_eq!(
            std::fs::read(dir.path().join("mixed.txt")).expect("read"),
            b"all new\n"
        );
        let report = stack.undo_last(&ctx, &mut never).expect("a task");
        assert_eq!(report.task, 1);
        assert_eq!(report.restored, ["mixed.txt"]);
        assert_eq!(
            std::fs::read(dir.path().join("mixed.txt")).expect("read"),
            original,
            "the byte order mark, both line endings and the NUL byte are back"
        );
        assert!(stack.undo_last(&ctx, &mut never).is_none());
    }

    #[tokio::test]
    async fn undo_deletes_a_created_file_and_the_folders_made_for_it() {
        let dir = tempfile::tempdir().expect("dir");
        let ctx = ToolContext::new(dir.path());
        std::fs::create_dir(dir.path().join("src")).expect("mkdir");
        let mut stack = UndoStack::default();
        run(
            &WriteFile,
            &ctx,
            json!({"path": "src/new/deep/made.rs", "content": "fn f() {}\n"}),
        )
        .await;
        run(
            &WriteFile,
            &ctx,
            json!({"path": "src/new/kept.rs", "content": "x"}),
        )
        .await;
        end_task(&ctx, &mut stack, 1);
        // Someone else put a file into one of the created folders.
        std::fs::write(dir.path().join("src/new/theirs.txt"), "mine").expect("write");
        let report = stack.undo_last(&ctx, &mut never).expect("a task");
        assert_eq!(report.deleted, ["src/new/kept.rs", "src/new/deep/made.rs"]);
        assert!(!dir.path().join("src/new/deep").exists(), "empty: removed");
        assert!(
            dir.path().join("src/new/theirs.txt").exists(),
            "a folder that holds something else stays"
        );
        assert!(dir.path().join("src").is_dir());
    }

    #[tokio::test]
    async fn undo_brings_back_a_deleted_file() {
        let dir = tempfile::tempdir().expect("dir");
        let ctx = ToolContext::new(dir.path());
        std::fs::write(dir.path().join("old.txt"), "keep me\r\n").expect("write");
        let mut stack = UndoStack::default();
        run(&DeleteFile, &ctx, json!({"path": "old.txt"})).await;
        end_task(&ctx, &mut stack, 1);
        assert!(!dir.path().join("old.txt").exists());
        let report = stack.undo_last(&ctx, &mut never).expect("a task");
        assert_eq!(report.brought_back, ["old.txt"]);
        assert_eq!(
            std::fs::read(dir.path().join("old.txt")).expect("read"),
            b"keep me\r\n"
        );
    }

    #[tokio::test]
    async fn undo_steps_back_through_two_tasks() {
        let dir = tempfile::tempdir().expect("dir");
        let ctx = ToolContext::new(dir.path());
        std::fs::write(dir.path().join("a.txt"), "zero").expect("write");
        let mut stack = UndoStack::default();
        run(&WriteFile, &ctx, json!({"path": "a.txt", "content": "one"})).await;
        end_task(&ctx, &mut stack, 1);
        // A task that changes nothing is not a step.
        end_task(&ctx, &mut stack, 2);
        run(&WriteFile, &ctx, json!({"path": "a.txt", "content": "two"})).await;
        run(&WriteFile, &ctx, json!({"path": "b.txt", "content": "b"})).await;
        end_task(&ctx, &mut stack, 3);
        assert_eq!(stack.len(), 2);

        let report = stack.undo_last(&ctx, &mut never).expect("task 3");
        assert_eq!(report.task, 3);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).expect("read"),
            "one"
        );
        assert!(!dir.path().join("b.txt").exists());

        let report = stack.undo_last(&ctx, &mut never).expect("task 1");
        assert_eq!(report.task, 1);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).expect("read"),
            "zero"
        );
        assert!(stack.is_empty());
    }

    #[tokio::test]
    async fn undo_asks_before_overwriting_a_file_changed_since_and_a_no_leaves_it_alone() {
        let dir = tempfile::tempdir().expect("dir");
        let ctx = ToolContext::new(dir.path());
        for name in ["edited.txt", "removed.txt", "deleted.txt", "clean.txt"] {
            std::fs::write(dir.path().join(name), "before").expect("write");
        }
        let task = |ctx: &ToolContext| {
            let ctx = ctx.clone();
            async move {
                for name in ["edited.txt", "removed.txt", "clean.txt"] {
                    run(&WriteFile, &ctx, json!({"path": name, "content": "task"})).await;
                }
                run(&DeleteFile, &ctx, json!({"path": "deleted.txt"})).await;
            }
        };
        let disturb = || {
            std::fs::write(dir.path().join("edited.txt"), "someone else").expect("write");
            std::fs::remove_file(dir.path().join("removed.txt")).expect("remove");
            std::fs::write(dir.path().join("deleted.txt"), "someone else").expect("write");
        };

        let mut stack = UndoStack::default();
        task(&ctx).await;
        end_task(&ctx, &mut stack, 1);
        disturb();
        let mut asked = Vec::new();
        let report = stack
            .undo_last(&ctx, &mut |conflict| {
                asked.push((conflict.path.clone(), conflict.found));
                false
            })
            .expect("a task");
        asked.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            asked,
            [
                ("deleted.txt".to_owned(), Found::Exists),
                ("edited.txt".to_owned(), Found::ChangedSince),
                ("removed.txt".to_owned(), Found::Missing),
            ]
        );
        assert_eq!(report.restored, ["clean.txt"], "the rest is still undone");
        assert_eq!(report.left_alone.len(), 3);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("edited.txt")).expect("read"),
            "someone else"
        );
        assert!(!dir.path().join("removed.txt").exists());

        // The same again, answering yes.
        for name in ["edited.txt", "removed.txt", "deleted.txt", "clean.txt"] {
            std::fs::write(dir.path().join(name), "before").expect("write");
        }
        task(&ctx).await;
        end_task(&ctx, &mut stack, 2);
        disturb();
        let report = stack.undo_last(&ctx, &mut |_| true).expect("a task");
        assert!(report.left_alone.is_empty());
        for name in ["edited.txt", "removed.txt", "deleted.txt", "clean.txt"] {
            assert_eq!(
                std::fs::read_to_string(dir.path().join(name)).expect("read"),
                "before",
                "{name}"
            );
        }
    }

    #[tokio::test]
    async fn undo_lists_what_a_command_changed_and_does_not_restore_it() {
        let dir = tempfile::tempdir().expect("dir");
        let ctx = ToolContext::new(dir.path());
        std::fs::write(dir.path().join("by-command.txt"), "after the command").expect("write");
        let change = CommandChange {
            path: "by-command.txt".to_owned(),
            kind: ChangeKind::Changed,
            marker: Marker::Unplanned,
        };
        ctx.changes
            .record_command_changes(std::slice::from_ref(&change));
        let mut stack = UndoStack::default();
        end_task(&ctx, &mut stack, 1);
        let report = stack.undo_last(&ctx, &mut never).expect("a task");
        assert_eq!(report.not_restored, [change]);
        assert!(report.restored.is_empty() && report.deleted.is_empty());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("by-command.txt")).expect("read"),
            "after the command"
        );
    }

    #[tokio::test]
    async fn undo_goes_through_the_file_boundary_check() {
        let dir = tempfile::tempdir().expect("dir");
        let outside = tempfile::tempdir().expect("outside");
        let ctx = ToolContext::new(dir.path());
        std::fs::create_dir(dir.path().join("sub")).expect("mkdir");
        std::fs::write(dir.path().join("sub/a.txt"), "before").expect("write");
        let mut stack = UndoStack::default();
        run(
            &WriteFile,
            &ctx,
            json!({"path": "sub/a.txt", "content": "task"}),
        )
        .await;
        end_task(&ctx, &mut stack, 1);
        // The folder is swapped for a junction that leaves the project.
        std::fs::remove_dir_all(dir.path().join("sub")).expect("remove");
        std::fs::write(outside.path().join("a.txt"), "task").expect("write");
        crate::test_support::junction(&dir.path().join("sub"), outside.path());
        let report = stack.undo_last(&ctx, &mut |_| true).expect("a task");
        assert!(report.restored.is_empty());
        assert_eq!(report.failed.len(), 1, "{report:?}");
        assert!(report.failed[0].contains("outside the workspace"));
        assert_eq!(
            std::fs::read_to_string(outside.path().join("a.txt")).expect("read"),
            "task",
            "nothing outside the project was written"
        );
    }

    #[tokio::test]
    async fn line_counts_follow_a_known_edit() {
        let dir = tempfile::tempdir().expect("dir");
        let ctx = ToolContext::new(dir.path());
        std::fs::write(dir.path().join("a.txt"), "one\ntwo\nthree\nfour\n").expect("write");
        std::fs::write(dir.path().join("gone.txt"), "x\ny\n").expect("write");
        run(
            &EditFile,
            &ctx,
            json!({"path": "a.txt", "old": "two\nthree", "new": "2\n3\n3.5"}),
        )
        .await;
        run(
            &WriteFile,
            &ctx,
            json!({"path": "new.txt", "content": "a\nb\nc\n"}),
        )
        .await;
        run(&DeleteFile, &ctx, json!({"path": "gone.txt"})).await;
        let stat = |path: &str, added, removed| FileStat {
            path: path.to_owned(),
            added,
            removed,
        };
        assert_eq!(
            ctx.changes.file_stats(),
            [
                stat("a.txt", 3, 2),
                stat("new.txt", 3, 0),
                stat("gone.txt", 0, 2)
            ]
        );
        assert_eq!(line_counts("a\nb\n", "a\nb\n"), (0, 0));
    }
}
