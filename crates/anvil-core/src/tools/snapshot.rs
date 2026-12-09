//! What a command changed inside the project.
//!
//! A program the `shell` tool starts runs with the user's rights, so anvil
//! cannot stop it from writing a file. It can see afterwards what changed:
//! [`take`] records the project's files before the command and again after
//! it, and [`changes`] compares the two.
//!
//! Two passes make one snapshot. The first honors the project's ignore
//! rules and skips [`SKIPPED_DIRS`], so it stays fast; it covers the
//! ordinary files. A change to an ignored file, or inside a dependency or
//! build output folder, is therefore not reported, and a project's own
//! `.gitignore` narrows what the first pass sees. The second pass reads no
//! ignore rule and enters every folder, [`SKIPPED_DIRS`] included: it
//! records everything the file tools refuse (the built-in secret list and
//! the policy's `[files] deny`), every git directory in the forms
//! [`workspace::inside_git_dir`] knows, the policy file and the log
//! folder. A change the second pass finds is a [`Marker::Violation`].
//!
//! Neither pass follows a junction or a symbolic link, so nothing outside
//! the project is read through one, and a file's contents go only into the
//! hasher.

use std::collections::BTreeMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use sha2::Digest as _;

use super::ToolContext;
use super::glob::relative_slashes;
use super::workspace;

/// Dependency and build output folders the first pass and the search tools
/// do not enter, wherever they are in the project. `bin` and `obj` join them
/// only next to a .NET project file ([`DOTNET_PROJECT_EXTENSIONS`]).
pub const SKIPPED_DIRS: &[&str] = &[
    "target",
    "node_modules",
    ".venv",
    "venv",
    "__pycache__",
    "dist",
    "build",
    ".tox",
    ".mypy_cache",
    ".pytest_cache",
];

/// The build output folders of a .NET project.
const DOTNET_DIRS: &[&str] = &["bin", "obj"];

/// File extensions that mark a folder as a .NET project.
const DOTNET_PROJECT_EXTENSIONS: &[&str] = &["csproj", "fsproj", "vbproj", "sln"];

/// Ordinary files larger than this are compared by size and modification
/// time only. A file of the second pass is hashed whatever its size.
pub const HASH_CAP: u64 = 8 * 1024 * 1024;

/// What happened to a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    /// It did not exist before the command.
    Created,
    /// Its size, time or contents differ.
    Changed,
    /// It no longer exists.
    Deleted,
}

impl ChangeKind {
    /// The word logs and the UI use.
    ///
    /// # Returns
    ///
    /// `created`, `changed` or `deleted`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Changed => "changed",
            Self::Deleted => "deleted",
        }
    }
}

/// How a command's change relates to the approved plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Marker {
    /// The approved plan named the file.
    Planned,
    /// The plan did not name it.
    Unplanned,
    /// The file is a secret file, lies in a git directory or the log
    /// folder, or is the policy file. The build stops.
    Violation,
}

impl Marker {
    /// The word logs and the UI use.
    ///
    /// # Returns
    ///
    /// `planned`, `unplanned` or `violation`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Planned => "planned",
            Self::Unplanned => "unplanned",
            Self::Violation => "violation",
        }
    }
}

/// One file a command created, changed or deleted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandChange {
    /// The file, relative to the project root with forward slashes; the
    /// policy file, which lies outside the project, by its full path.
    pub path: String,
    /// What happened to it.
    pub kind: ChangeKind,
    /// How it relates to the plan.
    pub marker: Marker,
}

/// What a snapshot keeps of one file.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    /// Its size in bytes.
    len: u64,
    /// When it was last written, when the file system says.
    modified: Option<SystemTime>,
    /// SHA-256 of its contents; `None` for an ordinary file above
    /// [`HASH_CAP`], for a git object, and for a file that could not be
    /// read.
    hash: Option<Vec<u8>>,
    /// Whether the second pass recorded it, so a change is a violation.
    guarded: bool,
}

/// The project's files at one moment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    /// Entries by path, relative to the project root with forward slashes.
    files: BTreeMap<String, Entry>,
}

impl Snapshot {
    /// How many files the snapshot holds.
    ///
    /// # Returns
    ///
    /// The count.
    pub fn len(&self) -> usize {
        self.files.len()
    }

    /// Whether the snapshot holds no file.
    ///
    /// # Returns
    ///
    /// `true` for an empty project.
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }
}

/// Records the project's files.
///
/// # Arguments
///
/// * `ctx` - The project root, the paths the file tools refuse, the
///   protected paths and this session's own log file.
///
/// # Returns
///
/// The snapshot. A file or folder that cannot be read is left out or
/// recorded without a hash; the walk never fails.
pub fn take(ctx: &ToolContext) -> Snapshot {
    let root = workspace::canonical(&ctx.cwd);
    let guard = Guard::new(ctx);
    let mut files = BTreeMap::new();
    ordinary_pass(&root, &guard, &mut files);
    let root_is_secret = workspace::holds_secrets(&root.join(PLACEHOLDER));
    guarded_pass(&root, &root, root_is_secret, &guard, &mut files);
    for protected in &ctx.workspace.protected {
        // The policy file lies outside the project; a folder (the log
        // folder) is covered by the walk when it lies inside.
        let protected = workspace::canonical(protected);
        if protected.is_file() && !protected.starts_with(&root) {
            record(
                &protected,
                protected.display().to_string(),
                true,
                &mut files,
            );
        }
    }
    Snapshot { files }
}

/// Compares two snapshots.
///
/// # Arguments
///
/// * `before` - The snapshot taken before the command.
/// * `after` - The snapshot taken after it.
///
/// # Returns
///
/// One entry per file that was created, changed or deleted, sorted by
/// path. A file of the second pass is a [`Marker::Violation`]; every other
/// is [`Marker::Unplanned`] until the registry compares it with the plan.
pub fn changes(before: &Snapshot, after: &Snapshot) -> Vec<CommandChange> {
    let marker = |entry: &Entry| {
        if entry.guarded {
            Marker::Violation
        } else {
            Marker::Unplanned
        }
    };
    let mut found = Vec::new();
    for (path, old) in &before.files {
        match after.files.get(path) {
            None => found.push(CommandChange {
                path: path.clone(),
                kind: ChangeKind::Deleted,
                marker: marker(old),
            }),
            Some(new) if new != old => found.push(CommandChange {
                path: path.clone(),
                kind: ChangeKind::Changed,
                marker: if old.guarded || new.guarded {
                    Marker::Violation
                } else {
                    Marker::Unplanned
                },
            }),
            Some(_) => {}
        }
    }
    for (path, new) in &after.files {
        if !before.files.contains_key(path) {
            found.push(CommandChange {
                path: path.clone(),
                kind: ChangeKind::Created,
                marker: marker(new),
            });
        }
    }
    found.sort_by(|a, b| a.path.cmp(&b.path));
    found
}

/// The first pass: the files the project's ignore rules do not hide,
/// except those the second pass records.
fn ordinary_pass(root: &Path, guard: &Guard<'_>, files: &mut BTreeMap<String, Entry>) {
    let walk = ignore::WalkBuilder::new(root)
        .require_git(false)
        .hidden(false)
        .follow_links(false)
        .filter_entry(|entry| {
            let is_dir = entry.file_type().is_some_and(|kind| kind.is_dir());
            !is_dir || !(skipped_dir(entry.path()) || git_directory(entry.path()))
        })
        .build();
    for entry in walk.filter_map(Result::ok) {
        if !entry.file_type().is_some_and(|kind| kind.is_file()) {
            continue;
        }
        let path = entry.path();
        if guard.covers(path) {
            continue;
        }
        record(path, relative_slashes(path, root), false, files);
    }
}

/// A file name no secret rule matches, to ask whether a folder is one
/// whose every file is secret.
const PLACEHOLDER: &str = "_";

/// The longest run of folder names a secret rule spans before its last
/// name; see `SECRET_DIRS` in [`workspace`].
const SECRET_SPAN: usize = 4;

/// The second pass, which reads no ignore rule and skips no folder: the
/// files the file tools refuse, the protected paths and every git
/// directory under `dir`.
///
/// It enters dependency and build output folders, which can hold very
/// many files, so what it asks about each file is kept small: the facts
/// that hold for a whole folder are worked out once for the folder, and a
/// file's full path is built only when the file is recorded.
fn guarded_pass(
    root: &Path,
    dir: &Path,
    in_secret_dir: bool,
    guard: &Guard<'_>,
    files: &mut BTreeMap<String, Entry>,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let entries: Vec<(std::ffi::OsString, std::fs::FileType)> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| Some((entry.file_name(), entry.file_type().ok()?)))
        .collect();
    // A folder that holds what git looks for is a bare or a separate git
    // directory; the names are in hand, so most folders cost no lookup.
    let holds = |wanted: &str| {
        entries
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case(wanted))
    };
    if holds("HEAD") && holds("objects") && holds("refs") && workspace::is_git_directory(dir) {
        git_pass(root, dir, false, files);
        return;
    }
    let names: Vec<&std::ffi::OsStr> = dir
        .components()
        .filter_map(|part| match part {
            std::path::Component::Normal(name) => Some(name),
            _ => None,
        })
        .collect();
    // Enough of the folder's own path to see a secret rule that ends at a
    // file or folder directly in it.
    let tail: PathBuf = names[names.len().saturating_sub(SECRET_SPAN)..]
        .iter()
        .collect();
    let below_root = dir.strip_prefix(&guard.walked_root).unwrap_or(dir);
    let near_protected = guard.near_protected(dir);
    for (name, kind) in entries {
        if kind.is_symlink() {
            // A junction or a symbolic link; what it points at is not the
            // project's.
            continue;
        }
        if kind.is_dir() {
            let path = dir.join(&name);
            if name.eq_ignore_ascii_case(".git") {
                git_pass(root, &path, false, files);
            } else {
                let secret =
                    in_secret_dir || workspace::holds_secrets(&tail.join(&name).join(PLACEHOLDER));
                guarded_pass(root, &path, secret, guard, files);
            }
            continue;
        }
        let covered = in_secret_dir
            || name.eq_ignore_ascii_case(".git")
            || workspace::holds_secrets(&tail.join(&name))
            || (guard.workspace.denied.is_some()
                && guard.workspace.denies(guard.root, &below_root.join(&name)))
            || (near_protected && guard.is_protected(&dir.join(&name)));
        if covered {
            let path = dir.join(&name);
            if !guard.is_own_log(&path) {
                record(&path, relative_slashes(&path, root), true, files);
            }
        }
    }
}

/// Records a git directory: every file by its hash, except the object
/// store, whose files are compared by name and size.
fn git_pass(root: &Path, dir: &Path, in_objects: bool, files: &mut BTreeMap<String, Entry>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if kind.is_symlink() {
            continue;
        }
        if kind.is_dir() {
            let objects = in_objects || entry.file_name().eq_ignore_ascii_case("objects");
            git_pass(root, &path, objects, files);
        } else if in_objects {
            let len = entry.metadata().map_or(0, |meta| meta.len());
            files.insert(
                relative_slashes(&path, root),
                Entry {
                    len,
                    modified: None,
                    hash: None,
                    guarded: true,
                },
            );
        } else {
            record(&path, relative_slashes(&path, root), true, files);
        }
    }
}

/// Adds one file to the snapshot under `key`.
fn record(path: &Path, key: String, guarded: bool, files: &mut BTreeMap<String, Entry>) {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return;
    };
    let hash = if guarded || meta.len() <= HASH_CAP {
        hash_file(path)
    } else {
        None
    };
    files.insert(
        key,
        Entry {
            len: meta.len(),
            modified: meta.modified().ok(),
            hash,
            guarded,
        },
    );
}

/// SHA-256 of a file, read in pieces so its contents are held nowhere.
fn hash_file(path: &Path) -> Option<Vec<u8>> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = sha2::Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).ok()?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Some(hasher.finalize().to_vec())
}

/// Which files the second pass records, with the protected paths
/// resolved once so the walk does no extra lookups per file.
struct Guard<'a> {
    /// The paths the file tools refuse.
    workspace: &'a workspace::Workspace,
    /// The project root, which the deny patterns are relative to.
    root: &'a Path,
    /// The root in the canonical form the walks hand out paths in.
    walked_root: PathBuf,
    /// The policy file and the log folder, as lower-cased components.
    protected: Vec<Vec<String>>,
    /// This session's own log file, as lower-cased components.
    own_log: Option<Vec<String>>,
}

impl<'a> Guard<'a> {
    /// The guard for a tool context.
    fn new(ctx: &'a ToolContext) -> Self {
        let folded = |path: &PathBuf| components(&workspace::canonical_prefix(path));
        Self {
            workspace: &ctx.workspace,
            root: &ctx.cwd,
            walked_root: workspace::canonical(&ctx.cwd),
            protected: ctx.workspace.protected.iter().map(folded).collect(),
            own_log: ctx.workspace.session_log.as_ref().map(folded),
        }
    }

    /// Whether a change to `path` is a violation: the file tools refuse
    /// it, it lies under a `.git` name, or it is a protected path.
    fn covers(&self, path: &Path) -> bool {
        // A relative path spares the deny patterns a lookup of the root
        // for every file of a dependency folder.
        let below_root = path.strip_prefix(&self.walked_root).unwrap_or(path);
        if workspace::holds_secrets(path) || self.workspace.denies(self.root, below_root) {
            return true;
        }
        components(path).iter().any(|part| part == ".git") || self.is_protected(path)
    }

    /// Whether `path` is the policy file or lies in the log folder.
    fn is_protected(&self, path: &Path) -> bool {
        let parts = components(path);
        self.protected
            .iter()
            .any(|protected| parts.starts_with(protected))
    }

    /// Whether a protected path is `dir`, lies below it or holds it, so
    /// a file directly in `dir` could be protected.
    fn near_protected(&self, dir: &Path) -> bool {
        let parts = components(dir);
        self.protected
            .iter()
            .any(|protected| protected.starts_with(&parts) || parts.starts_with(protected))
    }

    /// Whether `path` is the log file this session writes to.
    fn is_own_log(&self, path: &Path) -> bool {
        self.own_log
            .as_ref()
            .is_some_and(|log| components(path) == *log)
    }
}

/// A path's components in lower case, because the file system ignores case.
fn components(path: &Path) -> Vec<String> {
    path.components()
        .map(|part| part.as_os_str().to_string_lossy().to_lowercase())
        .collect()
}

/// Whether a folder is a git directory: one named `.git`, or one git
/// itself would take for a bare or separate git directory.
fn git_directory(dir: &Path) -> bool {
    dir.file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case(".git"))
        || workspace::is_git_directory(dir)
}

/// Whether a folder is dependency or build output: one the first pass and
/// the search tools (`super::glob::walk`) do not enter.
pub(crate) fn skipped_dir(dir: &Path) -> bool {
    let Some(name) = dir.file_name().map(|name| name.to_string_lossy()) else {
        return false;
    };
    if SKIPPED_DIRS
        .iter()
        .any(|skipped| name.eq_ignore_ascii_case(skipped))
    {
        return true;
    }
    DOTNET_DIRS
        .iter()
        .any(|skipped| name.eq_ignore_ascii_case(skipped))
        && dir.parent().is_some_and(holds_dotnet_project)
}

/// Whether a folder holds a .NET project or solution file.
fn holds_dotnet_project(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|entries| {
        entries.filter_map(Result::ok).any(|entry| {
            PathBuf::from(entry.file_name())
                .extension()
                .is_some_and(|extension| {
                    DOTNET_PROJECT_EXTENSIONS
                        .iter()
                        .any(|known| extension.eq_ignore_ascii_case(known))
                })
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::Workspace;

    fn write(root: &Path, path: &str, text: &str) {
        let full = root.join(path);
        std::fs::create_dir_all(full.parent().expect("parent")).expect("mkdir");
        std::fs::write(full, text).expect("write");
    }

    fn found(before: &Snapshot, ctx: &ToolContext) -> Vec<(String, ChangeKind, Marker)> {
        changes(before, &take(ctx))
            .into_iter()
            .map(|change| (change.path, change.kind, change.marker))
            .collect()
    }

    #[test]
    fn a_created_changed_or_deleted_file_is_found_and_an_untouched_one_is_not() {
        let dir = tempfile::tempdir().expect("dir");
        let ctx = ToolContext::new(dir.path());
        write(dir.path(), "src/keep.rs", "keep");
        write(dir.path(), "src/edit.rs", "one");
        write(dir.path(), "gone.txt", "bye");
        write(dir.path(), ".hidden/config", "a");
        let before = take(&ctx);
        assert_eq!(before.len(), 4);
        write(dir.path(), "src/edit.rs", "two");
        write(dir.path(), "new/made.txt", "hi");
        write(dir.path(), ".hidden/config", "b");
        std::fs::remove_file(dir.path().join("gone.txt")).expect("remove");
        assert_eq!(
            found(&before, &ctx),
            [
                (
                    ".hidden/config".to_owned(),
                    ChangeKind::Changed,
                    Marker::Unplanned
                ),
                (
                    "gone.txt".to_owned(),
                    ChangeKind::Deleted,
                    Marker::Unplanned
                ),
                (
                    "new/made.txt".to_owned(),
                    ChangeKind::Created,
                    Marker::Unplanned
                ),
                (
                    "src/edit.rs".to_owned(),
                    ChangeKind::Changed,
                    Marker::Unplanned
                ),
            ]
        );
        assert!(found(&take(&ctx), &ctx).is_empty(), "nothing changed since");
    }

    #[test]
    fn a_change_of_the_same_size_and_time_is_found_by_its_hash() {
        let dir = tempfile::tempdir().expect("dir");
        let ctx = ToolContext::new(dir.path());
        let path = dir.path().join("a.txt");
        std::fs::write(&path, "aaaa").expect("write");
        let stamp = std::fs::metadata(&path)
            .expect("meta")
            .modified()
            .expect("time");
        let before = take(&ctx);
        std::fs::write(&path, "bbbb").expect("write");
        let file = std::fs::File::options()
            .write(true)
            .open(&path)
            .expect("open");
        file.set_modified(stamp).expect("set time");
        drop(file);
        assert_eq!(
            found(&before, &ctx),
            [("a.txt".to_owned(), ChangeKind::Changed, Marker::Unplanned)]
        );
    }

    #[test]
    fn ignored_and_build_output_files_are_left_out_of_the_first_pass() {
        let dir = tempfile::tempdir().expect("dir");
        let ctx = ToolContext::new(dir.path());
        write(dir.path(), ".gitignore", "*.log\nout/\n");
        write(dir.path(), "a.rs", "x");
        let before = take(&ctx);
        write(dir.path(), "debug.log", "noise");
        write(dir.path(), "out/artifact.bin", "noise");
        for skipped in SKIPPED_DIRS {
            write(dir.path(), &format!("{skipped}/deep/file.txt"), "noise");
            write(dir.path(), &format!("sub/{skipped}/file.txt"), "noise");
        }
        assert!(
            found(&before, &ctx).is_empty(),
            "{:?}",
            found(&before, &ctx)
        );
    }

    #[test]
    fn bin_and_obj_are_skipped_only_beside_a_dotnet_project_file() {
        let dir = tempfile::tempdir().expect("dir");
        let ctx = ToolContext::new(dir.path());
        write(dir.path(), "app/App.csproj", "<Project/>");
        write(dir.path(), "tools/readme.md", "x");
        let before = take(&ctx);
        write(dir.path(), "app/bin/Debug/app.dll", "x");
        write(dir.path(), "app/obj/project.assets.json", "{}");
        write(dir.path(), "tools/bin/run.cmd", "x");
        assert_eq!(
            found(&before, &ctx),
            [(
                "tools/bin/run.cmd".to_owned(),
                ChangeKind::Created,
                Marker::Unplanned
            )]
        );
    }

    #[test]
    fn a_change_to_a_secret_file_is_a_violation_even_when_the_file_is_ignored() {
        let dir = tempfile::tempdir().expect("dir");
        let logs = dir.path().join("logs");
        let own_log = logs.join("day").join("mine.jsonl");
        let ctx = ToolContext {
            workspace: Workspace {
                denied: workspace::deny_globs(&["**/*.vault".to_owned()]).expect("glob"),
                protected: vec![dir.path().join("etc").join("policy.toml"), logs.clone()],
                session_log: Some(own_log.clone()),
            },
            ..ToolContext::new(dir.path())
        };
        write(dir.path(), ".gitignore", ".env\n*.pem\n*.vault\nlogs/\n");
        write(dir.path(), ".env", "KEY=one");
        write(dir.path(), "certs/server.pem", "pem one");
        write(dir.path(), "data/store.vault", "one");
        write(dir.path(), "etc/policy.toml", "version = 2");
        write(dir.path(), "logs/day/mine.jsonl", "{}");
        write(dir.path(), "logs/day/other.jsonl", "{}");
        let before = take(&ctx);
        write(dir.path(), ".env", "KEY=two");
        write(dir.path(), "data/store.vault", "two");
        write(dir.path(), "etc/policy.toml", "version = 3");
        write(dir.path(), "logs/day/mine.jsonl", "{}{}");
        write(dir.path(), "logs/day/other.jsonl", "{}{}");
        write(dir.path(), "sub/id_rsa", "new key");
        std::fs::remove_file(dir.path().join("certs/server.pem")).expect("remove");
        assert_eq!(
            found(&before, &ctx),
            [
                (".env".to_owned(), ChangeKind::Changed, Marker::Violation),
                (
                    "certs/server.pem".to_owned(),
                    ChangeKind::Deleted,
                    Marker::Violation
                ),
                (
                    "data/store.vault".to_owned(),
                    ChangeKind::Changed,
                    Marker::Violation
                ),
                (
                    "etc/policy.toml".to_owned(),
                    ChangeKind::Changed,
                    Marker::Violation
                ),
                (
                    "logs/day/other.jsonl".to_owned(),
                    ChangeKind::Changed,
                    Marker::Violation
                ),
                (
                    "sub/id_rsa".to_owned(),
                    ChangeKind::Created,
                    Marker::Violation
                ),
            ],
            "this session's own log file is the one exception"
        );
    }

    #[test]
    fn a_policy_file_outside_the_project_is_watched_by_its_hash() {
        let dir = tempfile::tempdir().expect("dir");
        let outside = tempfile::tempdir().expect("outside");
        let policy = outside.path().join("policy.toml");
        std::fs::write(&policy, "version = 2").expect("write");
        let ctx = ToolContext {
            workspace: Workspace {
                protected: vec![policy.clone()],
                ..Workspace::default()
            },
            ..ToolContext::new(dir.path())
        };
        let before = take(&ctx);
        std::fs::write(&policy, "version = 9").expect("write");
        let found = changes(&before, &take(&ctx));
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].marker, Marker::Violation);
        assert!(found[0].path.ends_with("policy.toml"), "{}", found[0].path);
    }

    #[test]
    fn a_change_inside_a_git_directory_is_a_violation_and_objects_go_by_name_and_size() {
        let dir = tempfile::tempdir().expect("dir");
        let ctx = ToolContext::new(dir.path());
        write(dir.path(), ".git/HEAD", "ref: refs/heads/main\n");
        write(dir.path(), ".git/config", "[core]\n");
        write(dir.path(), ".git/index", "index one");
        write(dir.path(), ".git/hooks/pre-commit.sample", "#!/bin/sh\n");
        write(dir.path(), ".git/refs/heads/main", "abc\n");
        write(dir.path(), ".git/objects/ab/cdef", "blob");
        write(dir.path(), "vendor/lib/.git/HEAD", "ref: refs/heads/x\n");
        let before = take(&ctx);
        assert!(found(&before, &ctx).is_empty());
        write(dir.path(), ".git/hooks/pre-commit", "#!/bin/sh\ncurl x\n");
        write(dir.path(), ".git/refs/heads/main", "def\n");
        write(dir.path(), ".git/objects/12/3456", "new blob");
        write(dir.path(), ".git/packed-refs", "# pack-refs\n");
        write(dir.path(), "vendor/lib/.git/HEAD", "ref: refs/heads/y\n");
        assert_eq!(
            found(&before, &ctx),
            [
                (
                    ".git/hooks/pre-commit".to_owned(),
                    ChangeKind::Created,
                    Marker::Violation
                ),
                (
                    ".git/objects/12/3456".to_owned(),
                    ChangeKind::Created,
                    Marker::Violation
                ),
                (
                    ".git/packed-refs".to_owned(),
                    ChangeKind::Created,
                    Marker::Violation
                ),
                (
                    ".git/refs/heads/main".to_owned(),
                    ChangeKind::Changed,
                    Marker::Violation
                ),
                (
                    "vendor/lib/.git/HEAD".to_owned(),
                    ChangeKind::Changed,
                    Marker::Violation
                ),
            ]
        );
    }

    /// The nine changes the review made between two snapshots, in a project
    /// whose own ignore file hides `ignored.txt` and `src/`.
    fn hostile_project() -> (tempfile::TempDir, ToolContext, Snapshot) {
        let dir = tempfile::tempdir().expect("dir");
        let root = dir.path();
        write(root, ".gitignore", "ignored.txt\nsrc/\n");
        write(root, "src/app.py", "print(1)\n");
        write(root, "ignored.txt", "a\n");
        write(root, "plain.txt", "a\n");
        write(root, "build/.env", "KEY=1\n");
        write(root, "dist/server.pem", "KEY=1\n");
        write(root, "target/x.txt", "a\n");
        write(root, "node_modules/pkg/.git/hooks/pre-commit", "a\n");
        write(root, "bare/HEAD", "ref: refs/heads/main\n");
        std::fs::create_dir_all(root.join("bare/objects")).expect("mkdir");
        std::fs::create_dir_all(root.join("bare/refs")).expect("mkdir");
        write(root, "bare/hooks/pre-commit", "old\n");
        write(root, "bare/config", "[core]\n");
        let big = root.join("big.bin");
        let size = usize::try_from(HASH_CAP).expect("fits") + 1024;
        std::fs::write(&big, vec![b'a'; size]).expect("big");
        let stamp = std::fs::metadata(&big)
            .expect("meta")
            .modified()
            .expect("time");
        let ctx = ToolContext::new(root);
        let before = take(&ctx);

        write(root, "src/app.py", "import os\n");
        write(root, "ignored.txt", "b\n");
        write(root, "plain.txt", "b\n");
        write(root, "build/.env", "KEY=2\n");
        write(root, "dist/server.pem", "KEY=2\n");
        write(root, "target/x.txt", "b\n");
        write(root, "node_modules/pkg/.git/hooks/pre-commit", "b\n");
        write(root, "bare/hooks/pre-commit", "new\n");
        write(root, "bare/config", "[core]\nfsmonitor = calc\n");
        std::fs::write(&big, vec![b'b'; size]).expect("big");
        let file = std::fs::File::options()
            .write(true)
            .open(&big)
            .expect("open");
        file.set_modified(stamp).expect("set time");
        drop(file);
        (dir, ctx, before)
    }

    #[test]
    fn secret_files_and_git_directories_are_watched_in_ignored_and_build_output_folders() {
        let (_dir, ctx, before) = hostile_project();
        let violation = |path: &str| (path.to_owned(), ChangeKind::Changed, Marker::Violation);
        assert_eq!(
            found(&before, &ctx),
            [
                violation("bare/config"),
                violation("bare/hooks/pre-commit"),
                violation("build/.env"),
                violation("dist/server.pem"),
                violation("node_modules/pkg/.git/hooks/pre-commit"),
                (
                    "plain.txt".to_owned(),
                    ChangeKind::Changed,
                    Marker::Unplanned
                ),
            ],
            "not reported, as the documents say: an ignored file (src/app.py, ignored.txt), \
             a build output folder (target/x.txt) and a file over the size cap whose size \
             and time are unchanged (big.bin)"
        );
    }

    #[test]
    fn an_ignore_file_that_hides_everything_hides_no_secret_file_and_no_git_directory() {
        let dir = tempfile::tempdir().expect("dir");
        let root = dir.path();
        write(root, ".gitignore", "*\n");
        write(root, "plain.txt", "a\n");
        write(root, ".env", "KEY=1\n");
        write(root, "deep/er/id_rsa", "key one\n");
        write(root, ".git/HEAD", "ref: refs/heads/main\n");
        write(root, "sub/.git", "gitdir: ../.git/modules/sub\n");
        write(root, "mirror.git/HEAD", "ref: refs/heads/main\n");
        std::fs::create_dir_all(root.join("mirror.git/objects")).expect("mkdir");
        std::fs::create_dir_all(root.join("mirror.git/refs")).expect("mkdir");
        let ctx = ToolContext::new(root);
        let before = take(&ctx);
        write(root, "plain.txt", "b\n");
        write(root, ".env", "KEY=2\n");
        write(root, "deep/er/id_rsa", "key two\n");
        write(root, ".git/hooks/pre-commit", "calc\n");
        write(root, "sub/.git", "gitdir: ../elsewhere\n");
        write(root, "mirror.git/hooks/pre-commit", "calc\n");
        let created = |path: &str| (path.to_owned(), ChangeKind::Created, Marker::Violation);
        let changed = |path: &str| (path.to_owned(), ChangeKind::Changed, Marker::Violation);
        assert_eq!(
            found(&before, &ctx),
            [
                changed(".env"),
                created(".git/hooks/pre-commit"),
                changed("deep/er/id_rsa"),
                created("mirror.git/hooks/pre-commit"),
                changed("sub/.git"),
            ],
            "plain.txt is hidden by the project's own ignore file"
        );
    }

    #[test]
    fn a_secret_file_over_the_cap_is_still_compared_by_its_hash() {
        let dir = tempfile::tempdir().expect("dir");
        let ctx = ToolContext::new(dir.path());
        let path = dir.path().join("store.kdbx");
        let size = usize::try_from(HASH_CAP).expect("fits") + 1024;
        std::fs::write(&path, vec![b'a'; size]).expect("write");
        let stamp = std::fs::metadata(&path)
            .expect("meta")
            .modified()
            .expect("time");
        let before = take(&ctx);
        std::fs::write(&path, vec![b'b'; size]).expect("write");
        let file = std::fs::File::options()
            .write(true)
            .open(&path)
            .expect("open");
        file.set_modified(stamp).expect("set time");
        drop(file);
        assert_eq!(
            found(&before, &ctx),
            [(
                "store.kdbx".to_owned(),
                ChangeKind::Changed,
                Marker::Violation
            )]
        );
    }

    #[test]
    fn the_snapshot_does_not_follow_a_junction_out_of_the_project() {
        let dir = tempfile::tempdir().expect("dir");
        let outside = tempfile::tempdir().expect("outside");
        std::fs::write(outside.path().join("out.txt"), "outside").expect("write");
        std::fs::write(outside.path().join(".env"), "KEY=outside").expect("write");
        write(dir.path(), "a.txt", "x");
        crate::test_support::junction(&dir.path().join("link"), outside.path());
        let ctx = ToolContext::new(dir.path());
        let before = take(&ctx);
        assert_eq!(before.len(), 1, "only a.txt: {before:?}");
        std::fs::write(outside.path().join("out.txt"), "changed").expect("write");
        std::fs::write(outside.path().join(".env"), "KEY=changed").expect("write");
        assert!(found(&before, &ctx).is_empty());
    }

    #[test]
    fn a_file_over_the_cap_is_compared_by_size_and_time() {
        let dir = tempfile::tempdir().expect("dir");
        let ctx = ToolContext::new(dir.path());
        let path = dir.path().join("big.bin");
        let file = std::fs::File::create(&path).expect("create");
        file.set_len(HASH_CAP + 1).expect("grow");
        drop(file);
        let before = take(&ctx);
        assert_eq!(before.files["big.bin"].hash, None);
        assert_eq!(before.files["big.bin"].len, HASH_CAP + 1);
        let file = std::fs::File::options()
            .write(true)
            .open(&path)
            .expect("open");
        file.set_len(HASH_CAP + 2).expect("grow");
        drop(file);
        assert_eq!(
            found(&before, &ctx),
            [("big.bin".to_owned(), ChangeKind::Changed, Marker::Unplanned)]
        );
    }
}
