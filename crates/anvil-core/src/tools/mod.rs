//! Tools the model can call, and the registry that offers, guards and runs them.
//!
//! [`PhaseTools::execute`] is the single path from a model's tool call to a
//! result: it looks the tool up among those the phase has, parses the
//! arguments, decides the call ([`Decision`]), runs the tool and truncates
//! the output to the tool's byte cap. While a plan is being written the
//! phase has the read tools only ([`ToolRegistry::phase`]); the tools that
//! change a file or start a program exist once a person approved the plan.
//! Nothing here prints; prompting goes through [`PermissionPrompt`], which
//! the CLI implements.

/// Explains tool arguments that do not fit the tool's schema.
mod arg_errors;
/// The `delete_file` tool.
pub mod delete_file;
/// The `glob` tool: finds files by pattern, honoring `.gitignore`.
pub mod glob;
/// The `grep` tool: regex search over files, honoring `.gitignore`.
pub mod grep;
/// Line endings for the file tools that write.
mod line_endings;
/// The `list_dir` tool.
pub mod list_dir;
/// The `outline` tool: a file's or directory's structure without the bodies.
pub mod outline;
mod output;
/// The permission model: who is asked, the session approvals, the shell
/// allowlist and the prompt the CLI implements.
pub mod permissions;
/// What a file-writing tool call will do, computed before it runs so the
/// change can be shown and judged.
pub mod preview;
/// The `read_file` tool.
pub mod read_file;
/// The `replace_lines` tool: replaces a line range that holds the expected
/// text.
pub mod replace_lines;
/// The `shell` tool and the one function that starts a command.
pub mod shell;
/// What a command changed inside the project, found by comparing the
/// project's files before and after it.
pub mod snapshot;
/// What a task changed through the file tools, and taking it back.
pub mod undo;
/// The workspace jail: which paths the file tools may open.
pub mod workspace;
/// The `write_file` tool.
pub mod write_file;

#[cfg(test)]
mod allowlist_tests;
#[cfg(test)]
mod boundary_tests;
#[cfg(test)]
mod network_path_tests;

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use anvil_types::policy::{ApprovalMode, ApprovalsPolicy};
use anvil_types::shell::{program_name, split_command};
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde_json::Value;

use futures_util::FutureExt as _;

use crate::guard::{self, DataGuard};
use crate::provider::lock_or_recover;
use crate::provider::types::{ToolCall, ToolResult, ToolSpec};

#[cfg(any(test, feature = "test-support"))]
pub use crate::test_support::{ScriptedPrompt, StaticPrompt};
pub use output::{OutputStats, sha256_hex};
pub use permissions::{
    ApprovalScope, ApprovedPlan, Decision, PermissionError, PermissionPrompt, PermissionRequest,
    PromptAnswer, ShellAllowlist, TaskApprovals, rule,
};
pub use shell::ShellTool;
pub use snapshot::{ChangeKind, CommandChange, Marker};
pub use undo::{ChangeJournal, Conflict, FileStat, TaskChanges, UndoReport, UndoStack};
pub use workspace::Workspace;

/// How many failed runs of the project's test command a task may have.
/// The run that reaches the limit tells the model to stop, and a further
/// run is refused.
pub const TEST_FAILURE_LIMIT: u32 = 3;

/// The largest file `read_file` reads as a whole and `grep` searches. A
/// larger file is read by `read_file` only as a range of lines, and `grep`
/// skips it and says so.
pub const MAX_WHOLE_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// Byte cap applied to a tool's output unless the tool overrides it.
pub const DEFAULT_OUTPUT_CAP: usize = 30 * 1024;

/// The future a tool's `run` returns.
pub type ToolFuture<'a> = Pin<Box<dyn Future<Output = ToolOutput> + Send + 'a>>;

/// What a tool produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolOutput {
    /// Text for the model.
    pub content: String,
    /// Whether the tool failed.
    pub is_error: bool,
    /// The exit code of the program the tool ran, for `shell`.
    pub exit_code: Option<i32>,
    /// Files the tool wrote or deleted, for `write_file`, `replace_lines` and
    /// `delete_file`.
    pub changes: Vec<FileChange>,
    /// Files the command the tool ran created, changed or deleted, for
    /// `shell`.
    pub command_changes: Vec<CommandChange>,
    /// Secrets the tool redacted itself, by kind, before it chose what to
    /// show; `read_file` and `grep` redact whole files this way.
    pub redactions: BTreeMap<String, usize>,
}

/// One file a file tool wrote or deleted, by SHA-256 before and after.
/// What a command run by `shell` changed is a [`CommandChange`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChange {
    /// The file, as the tool showed it to the model.
    pub path: String,
    /// SHA-256 (lowercase hex) of the file before the call, or `None` when
    /// it did not exist.
    pub before: Option<String>,
    /// SHA-256 (lowercase hex) of the file after the call, or `None` when
    /// the call deleted it.
    pub after: Option<String>,
    /// Lines the call added.
    pub added: usize,
    /// Lines the call removed.
    pub removed: usize,
    /// The changed line ranges in the new file's numbering from 1, such
    /// as `12-18` or `40`; for a deletion, the old file's whole range.
    pub ranges: Vec<String>,
}

impl ToolOutput {
    /// A successful output.
    ///
    /// # Arguments
    ///
    /// * `content` - Text for the model.
    ///
    /// # Returns
    ///
    /// The output.
    pub fn ok(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: false,
            exit_code: None,
            changes: Vec::new(),
            command_changes: Vec::new(),
            redactions: BTreeMap::new(),
        }
    }

    /// The output with the counts of what the tool redacted itself.
    ///
    /// # Arguments
    ///
    /// * `redactions` - Kinds and counts.
    ///
    /// # Returns
    ///
    /// The output.
    pub fn with_redactions(mut self, redactions: BTreeMap<String, usize>) -> Self {
        self.redactions = redactions;
        self
    }

    /// The output with one written file added.
    ///
    /// # Arguments
    ///
    /// * `change` - The file and its digests.
    ///
    /// # Returns
    ///
    /// The output.
    pub fn with_change(mut self, change: FileChange) -> Self {
        self.changes.push(change);
        self
    }

    /// A failed output.
    ///
    /// # Arguments
    ///
    /// * `message` - What went wrong, for the model.
    ///
    /// # Returns
    ///
    /// The output.
    pub fn error(message: impl Into<String>) -> Self {
        Self {
            content: message.into(),
            is_error: true,
            exit_code: None,
            changes: Vec::new(),
            command_changes: Vec::new(),
            redactions: BTreeMap::new(),
        }
    }
}

/// Whether a tool only reads or may change the project.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// Reads files or metadata only.
    Read,
    /// Writes files or runs commands.
    Write,
}

/// A tool the model can call.
pub trait Tool: Send + Sync {
    /// The name the model uses to call it.
    fn name(&self) -> &str;

    /// What it does, for the model.
    fn description(&self) -> &str;

    /// JSON Schema of its arguments object.
    fn schema(&self) -> Value;

    /// Whether it reads or writes.
    fn access(&self) -> Access;

    /// Byte cap for its output before truncation.
    fn output_cap(&self) -> usize {
        DEFAULT_OUTPUT_CAP
    }

    /// The path or command a person is asked about.
    ///
    /// The default reads `path`, then `command`, from the arguments.
    fn target(&self, args: &Value) -> Option<String> {
        args.get("path")
            .or_else(|| args.get("command"))
            .and_then(Value::as_str)
            .map(str::to_owned)
    }

    /// Whether [`Tool::target`] is a file path, so a session approval for
    /// this tool only covers targets that resolve inside the workspace root.
    ///
    /// # Returns
    ///
    /// `false` by default; `true` for tools that write files.
    fn target_is_path(&self) -> bool {
        false
    }

    /// Whether a person is asked before this tool runs, unless the approved
    /// plan or an answer for the rest of the task covers the call.
    ///
    /// # Returns
    ///
    /// `true` unless the tool only reads. The loop's own `complete_step`,
    /// which changes nothing on disk, answers `false`.
    fn asks(&self) -> bool {
        self.access() != Access::Read
    }

    /// Why this call must not run, whatever a person would answer.
    ///
    /// The `shell` tool refuses here every command the policy's allowlist
    /// does not cover, and the file tools every path the file boundary
    /// refuses, before anyone is asked.
    ///
    /// # Arguments
    ///
    /// * `args` - The call's arguments.
    /// * `ctx` - Where the tool would run.
    ///
    /// # Returns
    ///
    /// The refusal, or `None` when the call may be put to the user.
    fn blocked_reason(&self, _args: &Value, _ctx: &ToolContext) -> Option<Blocked> {
        None
    }

    /// Whether this call may run at the same time as other calls that
    /// answer `true` in the same model turn.
    ///
    /// A call that may write must answer `false`: those run one after
    /// another, in the order the model gave them.
    ///
    /// # Arguments
    ///
    /// * `args` - The call's arguments.
    ///
    /// # Returns
    ///
    /// `false` by default.
    fn parallel_safe(&self, _args: &Value) -> bool {
        false
    }

    /// Runs the tool.
    fn run<'a>(&'a self, args: Value, ctx: &'a ToolContext) -> ToolFuture<'a>;
}

/// A call a tool refuses to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blocked {
    /// The explanation for the model.
    pub reason: String,
    /// The rule that refuses it, one of [`rule`].
    pub key: &'static str,
}

/// The refusal of a file tool's `path` argument, for [`Tool::blocked_reason`].
///
/// # Arguments
///
/// * `args` - The call's arguments.
/// * `ctx` - Where the tool would run.
/// * `write` - Whether the tool writes to the path. A tool that reads
///   searches the project root when it is given no path.
///
/// # Returns
///
/// The refusal, or `None` when the path may be opened or the arguments
/// name none (the tool then explains its arguments itself).
pub(crate) fn path_blocked(args: &Value, ctx: &ToolContext, write: bool) -> Option<Blocked> {
    match args.get("path") {
        Some(path) => ctx.path_refusal(path.as_str()?, write),
        None if write => None,
        None => ctx.path_refusal(".", false),
    }
}

/// Tells a running tool that the task is being stopped.
///
/// The loop raises it when the person cancels the turn or the session
/// cannot go on. A tool that waits on something long, such as the `shell`
/// tool on its command, ends that work and returns what it has, so the
/// call still gets its result, its check and its line in the log. Clones
/// share one signal.
#[derive(Debug, Clone)]
pub struct CancelSignal {
    /// `true` once the task is being stopped.
    raised: Arc<tokio::sync::watch::Sender<bool>>,
}

impl Default for CancelSignal {
    fn default() -> Self {
        Self {
            raised: Arc::new(tokio::sync::watch::Sender::new(false)),
        }
    }
}

impl CancelSignal {
    /// Raises the signal. It stays raised.
    pub fn cancel(&self) {
        self.raised.send_replace(true);
    }

    /// Whether the signal was raised.
    ///
    /// # Returns
    ///
    /// `true` once [`CancelSignal::cancel`] was called on any clone.
    pub fn is_cancelled(&self) -> bool {
        *self.raised.borrow()
    }

    /// Resolves once the signal is raised, at once when it already is.
    pub async fn cancelled(&self) {
        let mut raised = self.raised.subscribe();
        // The sender lives in `self`, so the wait cannot fail.
        let _ = raised.wait_for(|raised| *raised).await;
    }
}

/// Where and how tools run.
#[derive(Debug, Clone)]
pub struct ToolContext {
    /// The project root: the directory relative paths resolve against and
    /// the only folder the file tools open.
    pub cwd: PathBuf,
    /// Paths the file tools refuse and paths they never write.
    pub workspace: Workspace,
    /// Redaction and the untrusted-data delimiters every tool result gets
    /// before it goes back to the model.
    pub guard: DataGuard,
    /// What the running task changed through the file tools, kept in
    /// memory for `/undo`. Clones of a context share it.
    pub changes: ChangeJournal,
    /// Raised when the running task is being stopped.
    pub cancel: CancelSignal,
}

impl ToolContext {
    /// A context rooted at `cwd` with the built-in redactor and no extra
    /// refused or protected paths.
    ///
    /// # Arguments
    ///
    /// * `cwd` - Directory relative paths resolve against.
    ///
    /// # Returns
    ///
    /// The context.
    pub fn new(cwd: impl Into<PathBuf>) -> Self {
        Self {
            cwd: cwd.into(),
            workspace: Workspace::default(),
            guard: DataGuard::default(),
            changes: ChangeJournal::default(),
            cancel: CancelSignal::default(),
        }
    }

    /// A path of a plan as the person is shown it: resolved the way the
    /// file system will see it and written from the project root with `/`
    /// between its parts.
    ///
    /// # Arguments
    ///
    /// * `path` - The path as the plan wrote it.
    ///
    /// # Returns
    ///
    /// The resolved path, relative to the project root.
    ///
    /// # Errors
    ///
    /// A reason for the model when the path passes through a junction or
    /// a symbolic link: the person would approve a name that is not the
    /// file that changes. The reason names the real path.
    pub fn plan_path(&self, path: &str) -> Result<String, String> {
        let root = workspace::canonical(&self.cwd);
        let shown = |resolved: &Path| {
            resolved
                .strip_prefix(&root)
                .unwrap_or(resolved)
                .to_string_lossy()
                .replace('\\', "/")
        };
        let resolved = permissions::resolve_path(&root, path)
            .ok_or_else(|| format!("`{path}` cannot be resolved safely"))?;
        match permissions::link_on_path(&root, path) {
            Some(link) => Err(format!(
                "`{path}` passes through the link `{}`; name the file by its real path, `{}`",
                shown(&link),
                shown(&resolved)
            )),
            None => Ok(shown(&resolved)),
        }
    }

    /// Writes or deletes one file for a file tool, and remembers what the
    /// file held before the running task first changed it. `write_file`,
    /// `replace_lines` and `delete_file` change files through here and nowhere
    /// else.
    ///
    /// # Arguments
    ///
    /// * `path` - The file, as [`ToolContext::checked_path`] returned it.
    /// * `content` - The new contents, or `None` to delete the file.
    ///
    /// # Returns
    ///
    /// The change, by SHA-256 before and after.
    ///
    /// # Errors
    ///
    /// When the file cannot be read, its folder cannot be created, or the
    /// write or the removal fails.
    pub fn apply_change(&self, path: &Path, content: Option<&[u8]>) -> std::io::Result<FileChange> {
        self.changes.apply(path, &self.display_path(path), content)
    }

    /// Checks a path, opens the file, and checks the path again before
    /// the handle is given out.
    ///
    /// Between a check and an open, another program running as the user
    /// can swap a folder on the path for a link. The second look catches
    /// a swap that is still there when the file has been opened: the path
    /// must pass every check again and must still resolve to the same
    /// place. A swap that is undone again inside that moment is not seen.
    ///
    /// # Arguments
    ///
    /// * `path` - Relative or absolute path as the model wrote it.
    /// * `write` - Whether the write rules apply to the path too.
    ///
    /// # Returns
    ///
    /// The path joined to `cwd`, and the open file.
    ///
    /// # Errors
    ///
    /// A message for the model: why the path is refused, that the file
    /// cannot be opened, or that the path changed while it was opened.
    pub fn open_checked(
        &self,
        path: &str,
        write: bool,
    ) -> Result<(PathBuf, std::fs::File), String> {
        self.open_checked_after(path, write, || {})
    }

    /// [`ToolContext::open_checked`], with `before_open` run between the
    /// first check and the open. Tests swap a folder there.
    pub(crate) fn open_checked_after(
        &self,
        path: &str,
        write: bool,
        before_open: impl FnOnce(),
    ) -> Result<(PathBuf, std::fs::File), String> {
        let joined = self.checked_path(path, write)?;
        let root = workspace::canonical(&self.cwd);
        let first = permissions::resolve_path(&root, path);
        before_open();
        let file = std::fs::File::open(&joined)
            .map_err(|error| format!("cannot read {}: {error}", self.display_path(&joined)))?;
        if let Some(blocked) = self.path_refusal(path, write) {
            return Err(blocked.reason);
        }
        if permissions::resolve_path(&root, path) != first {
            return Err(format!(
                "`{path}` changed where it leads while it was being opened; nothing was read"
            ));
        }
        Ok((joined, file))
    }

    /// Writes or deletes one file for a file tool, resolving and checking
    /// the path once more immediately before the change; see
    /// [`ToolContext::apply_change`] and [`ToolContext::open_checked`].
    ///
    /// # Arguments
    ///
    /// * `path` - Relative or absolute path as the model wrote it.
    /// * `content` - The new contents, or `None` to delete the file.
    ///
    /// # Returns
    ///
    /// The change, by SHA-256 before and after.
    ///
    /// # Errors
    ///
    /// A message for the model: why the path is refused now, or why the
    /// file could not be changed.
    pub fn apply_checked(&self, path: &str, content: Option<&[u8]>) -> Result<FileChange, String> {
        self.apply_checked_after(path, content, || {})
    }

    /// [`ToolContext::apply_checked`], with `before_write` run first.
    /// Tests swap a folder there, after the tool's own check.
    pub(crate) fn apply_checked_after(
        &self,
        path: &str,
        content: Option<&[u8]>,
        before_write: impl FnOnce(),
    ) -> Result<FileChange, String> {
        before_write();
        let joined = self.checked_path(path, true)?;
        self.apply_change(&joined, content).map_err(|error| {
            let action = if content.is_some() { "write" } else { "delete" };
            format!("cannot {action} {}: {error}", self.display_path(&joined))
        })
    }

    /// Resolves a path argument and checks that a file tool may open it.
    ///
    /// # Arguments
    ///
    /// * `path` - Relative or absolute path as the model wrote it.
    /// * `write` - Whether the tool will write to it.
    ///
    /// # Returns
    ///
    /// The path joined to `cwd`, for opening and display.
    ///
    /// # Errors
    ///
    /// A message for the model saying why the path is refused; see
    /// [`ToolContext::path_refusal`].
    pub fn checked_path(&self, path: &str, write: bool) -> Result<PathBuf, String> {
        match self.path_refusal(path, write) {
            Some(blocked) => Err(blocked.reason),
            None => Ok(self.resolve(path)),
        }
    }

    /// Why a file tool may not open a path, if it may not.
    ///
    /// The text must hold no character a person would not see as written
    /// (see [`anvil_types::shell::hidden_character`]): a path is shown
    /// before it is approved. The spelling must not name a network share,
    /// a device or another
    /// drive (see [`workspace::shape_refusal`]); that is decided from the
    /// text, before the file system is asked anything. It must be one
    /// Windows does not fold onto another name
    /// (see [`workspace::win32_fold`]) and no component may name a device
    /// (see [`workspace::reserved_device`]), for reads and writes alike, so
    /// the path checked is the path opened. The path is then resolved the
    /// way the file system will see it, links, `..` and 8.3 short names
    /// included, so none of them can lead out of the workspace. The
    /// resolved path must lie inside `cwd`; it must not hold secrets (see
    /// [`workspace::holds_secrets`]) or match the policy's `[files] deny`;
    /// and a write must not land in a git directory (see
    /// [`workspace::inside_git_dir`]), on a protected path (the policy
    /// file, the log folder) or on a new name of short-name shape (see
    /// [`workspace::unresolved_short_name`]).
    ///
    /// # Arguments
    ///
    /// * `path` - Relative or absolute path as the model wrote it.
    /// * `write` - Whether the tool will write to it.
    ///
    /// # Returns
    ///
    /// The refusal with the rule that made it, or `None` when the path
    /// may be opened.
    pub fn path_refusal(&self, path: &str, write: bool) -> Option<Blocked> {
        let refuse = |reason: String, key: &'static str| Some(Blocked { reason, key });
        if let Some(what) = anvil_types::shell::hidden_character(path) {
            return refuse(
                format!(
                    "the path `{}` holds {what}; a path is plain, visible text",
                    path.escape_debug()
                ),
                rule::PLAIN_TEXT,
            );
        }
        // Before anything asks the file system: resolving a network path
        // would make Windows contact the host it names.
        if let Some(reason) = workspace::shape_refusal(&self.cwd, path) {
            return refuse(reason, rule::PROJECT_BOUNDARY);
        }
        // Windows strips trailing dots and spaces and reads `:` as a data
        // stream, so a name that folds differently could reach a file the
        // checks below never saw. Reads count too: `server.pem.` would
        // pass the `*.pem` check and open the key.
        if workspace::win32_fold(Path::new(path)).as_deref() != Some(Path::new(path)) {
            return refuse(
                format!(
                    "`{path}` has a name that ends in a dot or a space or names a data stream (`:`); Windows would open a different file, so anvil's file tools refuse it"
                ),
                rule::WINDOWS_NAMES,
            );
        }
        if let Some(device) = workspace::reserved_device(Path::new(path)) {
            return refuse(
                format!(
                    "`{path}` names the Windows device `{device}`, not a file; anvil's file tools refuse it"
                ),
                rule::WINDOWS_NAMES,
            );
        }
        let root = workspace::canonical(&self.cwd);
        let Some(resolved) = permissions::resolve_path(&root, path) else {
            return refuse(
                format!(
                    "`{path}` cannot be resolved safely (a dangling or looping link, or a link that leaves the project's drive)"
                ),
                rule::PROJECT_BOUNDARY,
            );
        };
        if write && workspace::inside_git_dir(&resolved) {
            return refuse(
                format!(
                    "`{path}` is inside a git directory (its scripts, config and the rest of .git); anvil's file tools never write there"
                ),
                rule::GIT_DIRECTORY,
            );
        }
        if workspace::holds_secrets(&resolved) {
            return refuse(
                format!("`{path}` holds secrets or credentials; anvil's file tools never open it"),
                rule::SECRET_FILES,
            );
        }
        if self.workspace.denies(&self.cwd, &resolved) {
            return refuse(
                format!(
                    "`{path}` matches the policy's [files] deny; anvil's file tools never open it"
                ),
                rule::FILES_DENY,
            );
        }
        if write
            && self
                .workspace
                .protected
                .iter()
                .any(|protected| workspace::is_within_any_case(protected, &resolved))
        {
            return refuse(
                format!(
                    "`{path}` is the policy file or lies in the log folder; anvil's file tools never write there"
                ),
                rule::PROTECTED_PATHS,
            );
        }
        if !workspace::is_within(&self.cwd, &resolved) {
            return refuse(
                format!(
                    "`{path}` is outside the workspace {}; anvil's file tools stay inside it",
                    self.cwd.display()
                ),
                rule::PROJECT_BOUNDARY,
            );
        }
        if write && let Some(name) = workspace::unresolved_short_name(&resolved) {
            return refuse(
                format!(
                    "`{name}` in `{path}` has the shape of a Windows short name (`~` and a digit) and does not exist; the file it would stand for cannot be known, so anvil's file tools do not write it. Use the full name"
                ),
                rule::WINDOWS_NAMES,
            );
        }
        None
    }

    /// Resolves a path argument against `cwd`.
    ///
    /// # Arguments
    ///
    /// * `path` - Relative or absolute path as the model wrote it.
    ///
    /// # Returns
    ///
    /// An absolute path when `cwd` is absolute.
    pub fn resolve(&self, path: &str) -> PathBuf {
        let path = Path::new(path);
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.cwd.join(path)
        }
    }

    /// Renders a path for the model: relative to `cwd` with forward slashes
    /// when inside it, absolute otherwise.
    ///
    /// # Arguments
    ///
    /// * `path` - The path to render.
    ///
    /// # Returns
    ///
    /// The rendered path.
    pub fn display_path(&self, path: &Path) -> String {
        match path.strip_prefix(&self.cwd) {
            Ok(relative) if !relative.as_os_str().is_empty() => {
                relative.to_string_lossy().replace('\\', "/")
            }
            Ok(_) => ".".to_owned(),
            Err(_) => path.to_string_lossy().into_owned(),
        }
    }
}

/// Builds the argument schema for a tool from its arguments type.
///
/// The `$schema` and `title` keys are dropped: providers want a bare object
/// schema.
///
/// # Returns
///
/// The schema as JSON.
pub fn schema_for<T: JsonSchema>() -> Value {
    let mut schema = serde_json::to_value(schemars::schema_for!(T)).unwrap_or(Value::Null);
    if let Some(object) = schema.as_object_mut() {
        object.remove("$schema");
        object.remove("title");
    }
    schema
}

/// Parses tool arguments, turning a mismatch into an error output.
///
/// # Arguments
///
/// * `args` - The arguments object from the model.
///
/// # Returns
///
/// The typed arguments.
///
/// # Errors
///
/// A [`ToolOutput::error`] to be returned to the model that names each
/// argument at fault, what was wrong with it and what it accepts, read from
/// the same schema the model was given.
pub fn parse_args<T: DeserializeOwned + JsonSchema>(args: Value) -> Result<T, ToolOutput> {
    T::deserialize(&args).map_err(|error| {
        ToolOutput::error(arg_errors::explain(
            &args,
            &schema_for::<T>(),
            &error.to_string(),
        ))
    })
}

/// How a tool call ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolOutcome {
    /// The tool ran and succeeded.
    Completed,
    /// The tool ran and reported an error.
    Failed,
    /// The user answered `n` at the prompt.
    DeclinedByUser,
    /// The call was refused before anyone was asked: a rule refuses the
    /// path or the command, or the session's gate is closed.
    Blocked,
    /// The phase has no tool of that name.
    UnknownTool,
    /// The arguments were not valid JSON or did not match the schema.
    InvalidArguments,
}

/// Whether the project's test command ran in a task, and how its last run
/// ended. The session log writes the word [`TestsStatus::as_str`] gives.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TestsStatus {
    /// The test command did not run, or the project has none the policy
    /// allows.
    #[default]
    NotRun,
    /// Its last run exited with 0.
    Passed,
    /// Its last run failed.
    Failed,
}

impl TestsStatus {
    /// The word the finish summary uses.
    ///
    /// # Returns
    ///
    /// `not_run`, `passed` or `failed`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotRun => "not_run",
            Self::Passed => "passed",
            Self::Failed => "failed",
        }
    }
}

/// The result of [`PhaseTools::execute`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Execution {
    /// What goes back to the model.
    pub result: ToolResult,
    /// How the call ended.
    pub outcome: ToolOutcome,
    /// How the call was decided; `None` when it reached no decision: no
    /// tool of that name exists at all, the arguments were not JSON, or
    /// the session's gate was closed.
    pub decision: Option<Decision>,
    /// The size of the full output, whether the model saw all of it, and
    /// the exit code of a command.
    pub stats: OutputStats,
    /// How many secrets of each kind were redacted from the output. Never
    /// holds a value.
    pub redactions: BTreeMap<String, usize>,
    /// Files the call wrote or deleted.
    pub changes: Vec<FileChange>,
    /// Files the command the call ran created, changed or deleted, each
    /// marked against the approved plan.
    pub command_changes: Vec<CommandChange>,
    /// What anvil itself tells the model after the tool's output, outside
    /// the untrusted-data delimiters: that the test limit is reached.
    pub note: Option<String>,
    /// For a run of the project's test command, whether the tests passed.
    /// `None` for every other call.
    pub test_run: Option<bool>,
    /// Wall-clock milliseconds the tool ran; 0 for a call that did not run.
    pub duration_ms: u64,
}

impl Execution {
    /// Whether a command the call ran changed a file it must not touch.
    ///
    /// # Returns
    ///
    /// `true` when any command change is a [`Marker::Violation`].
    pub fn has_violation(&self) -> bool {
        self.command_changes
            .iter()
            .any(|change| change.marker == Marker::Violation)
    }
}

/// Which tools the model has: the read tools while it writes a plan,
/// every tool once a person approved the plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// A plan is being written. Nothing may change.
    Plan,
    /// An approved plan is being built.
    Build,
}

/// What the registry keeps for the task that is running. All of it is
/// dropped when the next task begins.
#[derive(Debug, Default)]
struct TaskState {
    /// "For the rest of this task" answers.
    approvals: TaskApprovals,
    /// The files and commands of the approved plan.
    plan: Option<ApprovedPlan>,
    /// The project's test command as words, when the policy allows one.
    test_command: Option<Vec<String>>,
    /// How many runs of the test command failed.
    test_failures: u32,
    /// How the last run of the test command ended.
    tests: TestsStatus,
}

/// A call that was decided against: a person said no, or a rule refused it.
struct Refused {
    /// What the model is told.
    message: String,
    /// How the call ended.
    outcome: ToolOutcome,
    /// The decision.
    decision: Decision,
}

/// The tools on offer, with the rules that decide each call.
pub struct ToolRegistry {
    /// Tools by name.
    tools: BTreeMap<String, Box<dyn Tool>>,
    /// Who to ask before a tool that writes or runs a program.
    prompt: Box<dyn PermissionPrompt>,
    /// The policy's `[approvals]`: whether an approved plan covers the
    /// files and commands it named.
    approvals: ApprovalsPolicy,
    /// The running task's approvals, plan and test runs; the lock is also
    /// held across a prompt, so two calls never prompt at once.
    task: Mutex<TaskState>,
    /// Refuses every call once it says so.
    gate: Option<Arc<dyn CallGate>>,
}

/// Refuses every tool call and command once it gives a reason, such as
/// when the session's log can no longer be written.
pub trait CallGate: Send + Sync {
    /// Why nothing may run any more.
    ///
    /// # Returns
    ///
    /// The reason, or `None` while calls may run.
    fn refusal(&self) -> Option<String>;
}

impl ToolRegistry {
    /// An empty registry that asks before every file change and command.
    ///
    /// # Arguments
    ///
    /// * `prompt` - Asks a person before a tool that writes or runs a
    ///   program.
    ///
    /// # Returns
    ///
    /// The registry.
    pub fn new(prompt: Box<dyn PermissionPrompt>) -> Self {
        Self {
            tools: BTreeMap::new(),
            prompt,
            approvals: ApprovalsPolicy::default(),
            task: Mutex::new(TaskState::default()),
            gate: None,
        }
    }

    /// Sets when a person is asked: the policy's `[approvals]`.
    ///
    /// # Arguments
    ///
    /// * `approvals` - `each` asks before every file change or command;
    ///   `plan` does not ask about one the approved plan named.
    pub fn set_approvals(&mut self, approvals: ApprovalsPolicy) {
        self.approvals = approvals;
    }

    /// Installs a gate that refuses every call once it gives a reason.
    ///
    /// # Arguments
    ///
    /// * `gate` - The gate.
    pub fn set_gate(&mut self, gate: Arc<dyn CallGate>) {
        self.gate = Some(gate);
    }

    /// The gate's reason to refuse everything, if it has one.
    ///
    /// # Returns
    ///
    /// The reason, or `None` while calls may run.
    pub fn gate_refusal(&self) -> Option<String> {
        self.gate.as_ref().and_then(|gate| gate.refusal())
    }

    /// A registry with the built-in file tools: `read_file`, `glob`,
    /// `grep`, `list_dir` and `outline`, which read, and `write_file`,
    /// `replace_lines` and `delete_file`, which exist only in [`Phase::Build`].
    ///
    /// The `shell` tool is not among them: it exists only when a policy
    /// allowlist is given to [`ShellTool::new`] and the tool registered.
    ///
    /// # Arguments
    ///
    /// * `prompt` - Asks a person before a tool that writes or runs a
    ///   program.
    ///
    /// # Returns
    ///
    /// The registry.
    pub fn with_builtins(prompt: Box<dyn PermissionPrompt>) -> Self {
        let mut registry = Self::new(prompt);
        registry.register(Box::new(read_file::ReadFile));
        registry.register(Box::new(write_file::WriteFile));
        registry.register(Box::new(replace_lines::ReplaceLines));
        registry.register(Box::new(delete_file::DeleteFile));
        registry.register(Box::new(glob::Glob));
        registry.register(Box::new(grep::Grep));
        registry.register(Box::new(list_dir::ListDir));
        registry.register(Box::new(outline::Outline));
        registry
    }

    /// Adds or replaces a tool.
    ///
    /// # Arguments
    ///
    /// * `tool` - The tool.
    pub fn register(&mut self, tool: Box<dyn Tool>) {
        self.tools.insert(tool.name().to_owned(), tool);
    }

    /// The tools of one phase. This is the one place that says which
    /// tools a phase has: a tool that may change anything
    /// ([`Access::Write`]) exists only in [`Phase::Build`]. In
    /// [`Phase::Plan`] such a tool is not in the specs sent to the model,
    /// and a call that names it finds no tool, however the call was made.
    ///
    /// # Arguments
    ///
    /// * `phase` - The phase.
    ///
    /// # Returns
    ///
    /// The view to list and run that phase's tools through.
    pub fn phase(&self, phase: Phase) -> PhaseTools<'_> {
        PhaseTools {
            registry: self,
            phase,
        }
    }

    /// Looks a tool up by name among the tools of [`Phase::Build`], which
    /// has every registered tool.
    ///
    /// # Arguments
    ///
    /// * `name` - The tool name.
    ///
    /// # Returns
    ///
    /// The tool, if registered.
    pub fn get(&self, name: &str) -> Option<&dyn Tool> {
        self.phase(Phase::Build).get(name)
    }

    /// Registered tool names, sorted.
    ///
    /// # Returns
    ///
    /// The names of [`Phase::Build`].
    pub fn names(&self) -> Vec<&str> {
        self.phase(Phase::Build).names()
    }

    /// The tool list of [`Phase::Build`].
    ///
    /// # Returns
    ///
    /// One spec per registered tool, sorted by name.
    pub fn specs(&self) -> Vec<ToolSpec> {
        self.phase(Phase::Build).specs()
    }

    /// Runs one tool call in [`Phase::Build`]; see [`PhaseTools::execute`].
    ///
    /// # Arguments
    ///
    /// * `call` - The model's call.
    /// * `ctx` - Where to run it.
    ///
    /// # Returns
    ///
    /// The execution record.
    pub async fn execute(&self, call: &ToolCall, ctx: &ToolContext) -> Execution {
        self.phase(Phase::Build).execute(call, ctx).await
    }

    /// Starts a task: drops the previous task's "for the rest of this
    /// task" answers, its approved plan and its test runs.
    pub fn begin_task(&self) {
        *lock_or_recover(&self.task) = TaskState::default();
    }

    /// Records the plan a person approved. Under `[approvals]` = `plan`
    /// the files and commands it names no longer ask in this task.
    ///
    /// # Arguments
    ///
    /// * `plan` - The approved plan's files and commands.
    pub fn approve_plan(&self, plan: ApprovedPlan) {
        lock_or_recover(&self.task).plan = Some(plan);
    }

    /// Names the project's test command for this task. A `shell` call
    /// that starts with these words is a test run: its failures are
    /// counted, and after [`TEST_FAILURE_LIMIT`] of them it is refused.
    ///
    /// # Arguments
    ///
    /// * `command` - The command's words, the program first, or `None`
    ///   when the project has no test command the policy allows.
    pub fn set_test_command(&self, command: Option<Vec<String>>) {
        lock_or_recover(&self.task).test_command = command;
    }

    /// How the task's test runs stand.
    ///
    /// # Returns
    ///
    /// Whether the test command ran and how its last run ended.
    pub fn tests_status(&self) -> TestsStatus {
        lock_or_recover(&self.task).tests
    }

    /// Why a command could not run under this registry, if it could not.
    ///
    /// # Arguments
    ///
    /// * `ctx` - The project the command would run in.
    /// * `command` - The command line.
    ///
    /// # Returns
    ///
    /// The reason: there is no `shell` tool because the policy turns
    /// commands off, or the allowlist refuses the command. `None` when
    /// the command could be put to the user.
    pub fn command_refusal(&self, ctx: &ToolContext, command: &str) -> Option<String> {
        match self.tools.get(shell::SHELL_TOOL_NAME) {
            None => Some(format!(
                "`{command}` cannot run: the policy turns commands off ([shell] mode = \"off\")"
            )),
            Some(tool) => tool
                .blocked_reason(&serde_json::json!({ "command": command }), ctx)
                .map(|blocked| blocked.reason),
        }
    }

    /// Whether a call runs the task's test command: a `shell` call whose
    /// words start with the test command's.
    fn is_test_run(&self, tool: &dyn Tool, args: &Value) -> bool {
        if tool.name() != shell::SHELL_TOOL_NAME {
            return false;
        }
        let Some(argv) = args
            .get("command")
            .and_then(Value::as_str)
            .and_then(|command| split_command(command).ok())
        else {
            return false;
        };
        let task = lock_or_recover(&self.task);
        task.test_command.as_ref().is_some_and(|test| {
            argv.len() >= test.len()
                && program_name(&argv[0]) == program_name(&test[0])
                && argv[1..test.len()] == test[1..]
        })
    }

    /// Books one finished run of the test command.
    ///
    /// # Returns
    ///
    /// What to tell the model when this failure reached the limit.
    fn book_test_run(&self, passed: bool) -> Option<String> {
        let mut task = lock_or_recover(&self.task);
        if passed {
            task.tests = TestsStatus::Passed;
            return None;
        }
        task.tests = TestsStatus::Failed;
        task.test_failures += 1;
        (task.test_failures >= TEST_FAILURE_LIMIT).then(|| {
            format!(
                "[anvil] The test command has now failed {TEST_FAILURE_LIMIT} times in this task, which is the limit. Do not run it again. Stop, and tell the user plainly that the tests still fail and what you tried."
            )
        })
    }

    /// Marks each ordinary change a command made as planned when the
    /// approved plan named the file.
    fn mark_planned(&self, ctx: &ToolContext, changes: &mut [CommandChange]) {
        if changes.is_empty() {
            return;
        }
        let root = workspace::canonical(&ctx.cwd);
        let task = lock_or_recover(&self.task);
        let Some(plan) = &task.plan else {
            return;
        };
        for change in changes {
            if change.marker == Marker::Unplanned && plan.names_file(&root, &change.path) {
                change.marker = Marker::Planned;
            }
        }
    }

    /// Decides one call: the tool's own refusal first, then the test
    /// limit, then the approved plan, an answer for the rest of the task,
    /// and last a person.
    ///
    /// # Errors
    ///
    /// What the model is told, the outcome and the decision of a call
    /// that must not run.
    fn decide(
        &self,
        call: &ToolCall,
        tool: &dyn Tool,
        args: &Value,
        ctx: &ToolContext,
    ) -> Result<Decision, Refused> {
        let refused = |reason: String, key: &'static str| {
            let decision = Decision::RefusedByPolicy { key };
            Err(Refused {
                message: reason,
                outcome: ToolOutcome::Blocked,
                decision,
            })
        };
        if let Some(blocked) = tool.blocked_reason(args, ctx) {
            return refused(blocked.reason, blocked.key);
        }
        if !tool.asks() {
            return Ok(Decision::AllowedByPolicy);
        }
        let test_run = self.is_test_run(tool, args);
        let target = tool.target(args);
        let target = target.as_deref();
        let root = ctx.cwd.as_path();
        // Held across the prompt so a second call waits for this answer and
        // then rechecks, instead of prompting too.
        let mut task = lock_or_recover(&self.task);
        if test_run && task.test_failures >= TEST_FAILURE_LIMIT {
            return refused(
                format!(
                    "the test command failed {TEST_FAILURE_LIMIT} times in this task, which is the limit, so it is not run again. Stop, and tell the user plainly that the tests still fail"
                ),
                rule::TEST_LIMIT,
            );
        }
        if self.plan_covers(&task, tool, target, root) {
            return Ok(Decision::CoveredByPlan);
        }
        // The one file or the one exact command an answer for the rest
        // of the task covers.
        let scope = match target {
            Some(target) if tool.target_is_path() => ApprovalScope::file(root, target),
            Some(target) => ApprovalScope::command(target),
            None => None,
        };
        if scope
            .as_ref()
            .is_some_and(|scope| task.approvals.covers(scope))
        {
            return Ok(Decision::ApprovedForTask);
        }
        let request = PermissionRequest {
            call_id: call.id.clone(),
            tool: tool.name().to_owned(),
            target: target.map(str::to_owned),
            arguments: args.clone(),
        };
        let decision = match self.prompt.ask(&request) {
            PromptAnswer::Yes => Decision::ApprovedByUser,
            PromptAnswer::No => Decision::DeniedByUser,
            PromptAnswer::Task => {
                // A call with no file or command to remember runs this once.
                if let Some(scope) = scope {
                    task.approvals.approve(scope);
                }
                Decision::ApprovedForTask
            }
        };
        if decision == Decision::DeniedByUser {
            return Err(Refused {
                message: "the user declined this call".to_owned(),
                outcome: ToolOutcome::DeclinedByUser,
                decision,
            });
        }
        Ok(decision)
    }

    /// Whether the approved plan covers a call, so nobody is asked: under
    /// `edits = "plan"` a file tool's path the plan named, under
    /// `commands = "plan"` a command whose words equal a planned command's.
    fn plan_covers(
        &self,
        task: &TaskState,
        tool: &dyn Tool,
        target: Option<&str>,
        root: &Path,
    ) -> bool {
        let (Some(plan), Some(target)) = (&task.plan, target) else {
            return false;
        };
        if tool.target_is_path() {
            self.approvals.edits == ApprovalMode::Plan
                && plan.names_file(&workspace::canonical(root), target)
        } else {
            self.approvals.commands == ApprovalMode::Plan
                && split_command(target).is_ok_and(|argv| plan.names_command(&argv))
        }
    }
}

/// The tools of one phase; see [`ToolRegistry::phase`].
#[derive(Clone, Copy)]
pub struct PhaseTools<'a> {
    /// The registry the tools are in.
    registry: &'a ToolRegistry,
    /// The phase.
    phase: Phase,
}

impl<'a> PhaseTools<'a> {
    /// Whether the phase has a tool.
    fn has(&self, tool: &dyn Tool) -> bool {
        self.phase == Phase::Build || tool.access() == Access::Read
    }

    /// Looks a tool up by name.
    ///
    /// # Arguments
    ///
    /// * `name` - The tool name.
    ///
    /// # Returns
    ///
    /// The tool, if the phase has it.
    pub fn get(&self, name: &str) -> Option<&'a dyn Tool> {
        self.registry
            .tools
            .get(name)
            .map(Box::as_ref)
            .filter(|tool| self.has(*tool))
    }

    /// The phase's tool names, sorted.
    ///
    /// # Returns
    ///
    /// The names.
    pub fn names(&self) -> Vec<&'a str> {
        self.registry
            .tools
            .values()
            .filter(|tool| self.has(tool.as_ref()))
            .map(|tool| tool.name())
            .collect()
    }

    /// The tool list to send to a provider in this phase.
    ///
    /// # Returns
    ///
    /// One spec per tool the phase has, sorted by name.
    pub fn specs(&self) -> Vec<ToolSpec> {
        self.registry
            .tools
            .values()
            .filter(|tool| self.has(tool.as_ref()))
            .map(|tool| ToolSpec {
                name: tool.name().to_owned(),
                description: tool.description().to_owned(),
                parameters: tool.schema(),
            })
            .collect()
    }

    /// Whether a call may run at the same time as its neighbours.
    ///
    /// # Arguments
    ///
    /// * `call` - The model's call.
    ///
    /// # Returns
    ///
    /// `true` when the phase has the tool, the arguments parse and
    /// [`Tool::parallel_safe`] says so.
    pub fn runs_in_parallel(&self, call: &ToolCall) -> bool {
        let Some(tool) = self.get(&call.name) else {
            return false;
        };
        serde_json::from_str::<Value>(&call.arguments_json)
            .is_ok_and(|args| tool.parallel_safe(&args))
    }

    /// Runs one tool call under the phase's tools and the approval rules.
    ///
    /// Never fails: every problem becomes an error result for the model,
    /// an [`Execution::outcome`] and an [`Execution::decision`] for the
    /// loop. A name the phase does not have is an unknown tool, whatever
    /// the registry holds for another phase.
    ///
    /// # Arguments
    ///
    /// * `call` - The model's call.
    /// * `ctx` - Where to run it.
    ///
    /// # Returns
    ///
    /// The execution record.
    pub async fn execute(&self, call: &ToolCall, ctx: &ToolContext) -> Execution {
        let registry = self.registry;
        // An answer that never reached a tool still echoes what the model
        // wrote: a tool name, a path, a command.
        let redact = |text: String| ctx.guard.redact(&text).text;
        if let Some(reason) = registry.gate_refusal() {
            return Execution::finished(call, ToolOutput::error(reason), ToolOutcome::Blocked);
        }
        let Some(tool) = self.get(&call.name) else {
            let mut execution = Execution::finished(
                call,
                ToolOutput::error(redact(format!(
                    "unknown tool `{}`; available tools: {}",
                    call.name,
                    self.names().join(", ")
                ))),
                ToolOutcome::UnknownTool,
            );
            execution.decision = self
                .absent_tool_rule(&call.name)
                .map(|key| Decision::RefusedByPolicy { key });
            return execution;
        };
        let args: Value = match serde_json::from_str(&call.arguments_json) {
            Ok(args) => args,
            Err(error) => {
                return Execution::finished(
                    call,
                    ToolOutput::error(redact(format!("arguments are not valid JSON: {error}"))),
                    ToolOutcome::InvalidArguments,
                );
            }
        };
        let decision = match registry.decide(call, tool, &args, ctx) {
            Ok(decision) => decision,
            Err(refused) => {
                let mut execution = Execution::finished(
                    call,
                    ToolOutput::error(redact(refused.message)),
                    refused.outcome,
                );
                execution.decision = Some(refused.decision);
                return execution;
            }
        };
        // A person may have taken a while to answer; the session may have
        // had to stop in the meantime.
        if let Some(reason) = registry.gate_refusal() {
            return Execution::finished(call, ToolOutput::error(reason), ToolOutcome::Blocked);
        }
        let test_run = registry.is_test_run(tool, &args);
        let started = std::time::Instant::now();
        // A tool that panics must not take the session with it: the call
        // still ends, with a result and a line in the log.
        let mut output = std::panic::AssertUnwindSafe(tool.run(args, ctx))
            .catch_unwind()
            .await
            .unwrap_or_else(|_| {
                ToolOutput::error(format!(
                    "the tool `{}` stopped with an internal error; nothing is known about what it did",
                    call.name
                ))
            });
        let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let tests_passed = test_run.then(|| !output.is_error && output.exit_code == Some(0));
        let note = tests_passed.and_then(|passed| registry.book_test_run(passed));
        registry.mark_planned(ctx, &mut output.command_changes);
        let redacted_by_tool = std::mem::take(&mut output.redactions);
        let redacted = ctx.guard.redact(&output.content);
        output.content = redacted.text;
        let outcome = if output.is_error {
            ToolOutcome::Failed
        } else {
            ToolOutcome::Completed
        };
        let mut execution = match output::truncate(&output.content, tool.output_cap()) {
            None => Execution::finished(call, output, outcome),
            Some(truncated) => Execution {
                result: ToolResult {
                    call_id: call.id.clone(),
                    content: output::with_note(truncated, output.content.len()),
                    is_error: output.is_error,
                },
                outcome,
                stats: OutputStats::of(&output.content, true).exited(output.exit_code),
                ..Execution::finished(call, output, outcome)
            },
        };
        execution.decision = Some(decision);
        execution.duration_ms = duration_ms;
        execution.test_run = tests_passed;
        execution.redactions = redacted.counts;
        guard::add_counts(&mut execution.redactions, redacted_by_tool);
        execution.result.content = ctx.guard.wrap(&call.name, &execution.result.content);
        if let Some(note) = note {
            // Anvil's own words go after the element, not inside it, where
            // the model is told to follow nothing.
            execution.result.content.push_str("\n\n");
            execution.result.content.push_str(&note);
            execution.note = Some(note);
        }
        execution
    }

    /// The rule that keeps a named tool out of this phase, when a rule
    /// does: the tool exists once a plan is approved, or it is `shell`
    /// and the policy turns commands off. `None` for a name no phase has.
    fn absent_tool_rule(&self, name: &str) -> Option<&'static str> {
        if self.registry.tools.contains_key(name) {
            Some(rule::PLAN_FIRST)
        } else if name == shell::SHELL_TOOL_NAME {
            Some(rule::SHELL_MODE)
        } else {
            None
        }
    }
}

impl Execution {
    /// A call the loop did not run, answered with `message`. Its outcome is
    /// [`ToolOutcome::Failed`] and it has no decision: nothing was asked
    /// and nothing was refused by a rule.
    ///
    /// # Arguments
    ///
    /// * `call` - The call.
    /// * `message` - What the model is told.
    ///
    /// # Returns
    ///
    /// The execution.
    pub fn not_run(call: &ToolCall, message: impl Into<String>) -> Self {
        Self::finished(call, ToolOutput::error(message), ToolOutcome::Failed)
    }

    /// Wraps an untruncated output.
    fn finished(call: &ToolCall, output: ToolOutput, outcome: ToolOutcome) -> Self {
        Self {
            stats: OutputStats::of(&output.content, false).exited(output.exit_code),
            changes: output.changes,
            command_changes: output.command_changes,
            result: ToolResult {
                call_id: call.id.clone(),
                content: output.content,
                is_error: output.is_error,
            },
            outcome,
            decision: None,
            redactions: BTreeMap::new(),
            note: None,
            test_run: None,
            duration_ms: 0,
        }
    }
}

#[cfg(test)]
mod tests;
