//! Tools the model can call, and the registry that offers, guards and runs them.
//!
//! [`ToolRegistry::execute`] is the single path from a model's tool call to a
//! result: it parses the arguments, asks a person when the tool writes or
//! runs a program, runs the tool and truncates the output to the tool's
//! byte cap. Nothing here prints; prompting goes through
//! [`PermissionPrompt`], which the CLI implements.

/// Explains tool arguments that do not fit the tool's schema.
mod arg_errors;
/// The `edit_file` tool: exact-string replacement that refuses ambiguity.
pub mod edit_file;
/// The message `edit_file` returns when its old text is not in the file.
mod edit_hint;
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
/// The `shell` tool and the one function that starts a command.
pub mod shell;
/// The workspace jail: which paths the file tools may open.
pub mod workspace;
/// The `write_file` tool.
pub mod write_file;

#[cfg(test)]
mod allowlist_tests;
#[cfg(test)]
mod boundary_tests;

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::guard::{self, DataGuard};
use crate::provider::lock_or_recover;
use crate::provider::types::{ToolCall, ToolResult, ToolSpec};

#[cfg(any(test, feature = "test-support"))]
pub use crate::test_support::{ScriptedPrompt, StaticPrompt};
pub use output::{OutputStats, sha256_hex};
pub use permissions::{
    DecisionScope, DecisionSource, PermissionDecision, PermissionError, PermissionObserver,
    PermissionPrompt, PermissionRequest, PromptAnswer, RefusePrompt, SessionApprovals,
    ShellAllowlist,
};
pub use shell::ShellTool;
pub use workspace::Workspace;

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
    /// Files the tool wrote, for `write_file` and `edit_file`.
    pub changes: Vec<FileChange>,
    /// Secrets the tool redacted itself, by kind, before it chose what to
    /// show; `read_file` and `grep` redact whole files this way.
    pub redactions: BTreeMap<String, usize>,
}

/// One file a tool wrote, by SHA-256 before and after. A command run by
/// `shell` can change files too; those changes are not observed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChange {
    /// The file, as the tool showed it to the model.
    pub path: String,
    /// SHA-256 (lowercase hex) of the file before the call, or `None` when
    /// it did not exist.
    pub before: Option<String>,
    /// SHA-256 (lowercase hex) of the file after the call.
    pub after: String,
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

    /// Whether a person is asked before this tool runs.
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
    /// does not cover, before anyone is asked.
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

    /// Whether this particular call may change anything.
    ///
    /// The loop refuses such calls while it is planning. The default follows
    /// [`Tool::access`].
    ///
    /// # Arguments
    ///
    /// * `args` - The call's arguments.
    ///
    /// # Returns
    ///
    /// `true` unless the tool only reads.
    fn may_write(&self, _args: &Value) -> bool {
        self.access() != Access::Read
    }

    /// Runs the tool.
    fn run<'a>(&'a self, args: Value, ctx: &'a ToolContext) -> ToolFuture<'a>;
}

/// A call a tool refuses to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blocked {
    /// The explanation for the model.
    pub reason: String,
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
        }
    }

    /// Resolves a path argument and checks that a file tool may open it.
    ///
    /// The path is resolved the way the file system will see it, symlinks
    /// and `..` included, so neither can lead out of the workspace. It must
    /// then lie inside `cwd`; it must not hold secrets (see
    /// [`workspace::holds_secrets`]) or match the policy's `[files] deny`;
    /// and a write must not land in a git directory (see
    /// [`workspace::inside_git_dir`]) or on a protected path (the policy
    /// file, the log folder). For reads and writes alike its spelling must
    /// be one Windows does not fold (see [`workspace::win32_fold`]), so the
    /// path checked is the path opened.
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
    /// A message for the model saying why the path is refused.
    pub fn checked_path(&self, path: &str, write: bool) -> Result<PathBuf, String> {
        // Windows strips trailing dots and spaces and reads `:` as a data
        // stream, so a name that folds differently could reach a file the
        // checks below never saw. Reads count too: `server.pem.` would
        // pass the `*.pem` check and open the key.
        if workspace::win32_fold(Path::new(path)).as_deref() != Some(Path::new(path)) {
            return Err(format!(
                "`{path}` has a name that ends in a dot or a space or names a data stream (`:`); Windows would open a different file, so anvil's file tools refuse it"
            ));
        }
        let root = workspace::canonical(&self.cwd);
        let resolved = permissions::resolve_path(&root, path).ok_or_else(|| {
            format!("`{path}` cannot be resolved safely (a dangling or looping link)")
        })?;
        if write && workspace::inside_git_dir(&resolved) {
            return Err(format!(
                "`{path}` is inside a git directory (its scripts, config and the rest of .git); anvil's file tools never write there"
            ));
        }
        if workspace::holds_secrets(&resolved) {
            return Err(format!(
                "`{path}` holds secrets or credentials; anvil's file tools never open it"
            ));
        }
        if self.workspace.refuses(&resolved) {
            return Err(format!(
                "`{path}` matches the policy's [files] deny; anvil's file tools never open it"
            ));
        }
        if write
            && self
                .workspace
                .protected
                .iter()
                .any(|protected| workspace::is_within_any_case(protected, &resolved))
        {
            return Err(format!(
                "`{path}` is the policy file or lies in the log folder; anvil's file tools never write there"
            ));
        }
        if workspace::is_within(&self.cwd, &resolved) {
            return Ok(self.resolve(path));
        }
        Err(format!(
            "`{path}` is outside the workspace {}; anvil's file tools stay inside it",
            self.cwd.display()
        ))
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
    /// The call was refused before anyone was asked: the shell allowlist
    /// does not cover the command, or the session's gate is closed.
    Blocked,
    /// No tool has that name.
    UnknownTool,
    /// The arguments were not valid JSON or did not match the schema.
    InvalidArguments,
}

impl ToolOutcome {
    /// Whether the call was stopped by the permission model.
    ///
    /// # Returns
    ///
    /// `true` for user declines and blocked commands.
    pub fn is_denial(self) -> bool {
        matches!(self, ToolOutcome::DeclinedByUser | ToolOutcome::Blocked)
    }
}

/// The result of [`ToolRegistry::execute`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Execution {
    /// What goes back to the model.
    pub result: ToolResult,
    /// How the call ended.
    pub outcome: ToolOutcome,
    /// Size and digest of the full output, for the session log.
    pub stats: OutputStats,
    /// How many secrets of each kind were redacted from the output. Never
    /// holds a value.
    pub redactions: BTreeMap<String, usize>,
    /// Files the call wrote.
    pub changes: Vec<FileChange>,
}

/// The tools on offer, with the permission model that guards them.
pub struct ToolRegistry {
    /// Tools by name.
    tools: BTreeMap<String, Box<dyn Tool>>,
    /// Who to ask before a tool that writes or runs a program.
    prompt: Box<dyn PermissionPrompt>,
    /// Session-scoped approvals; the lock is also held across a prompt, so
    /// two calls never prompt at once.
    approvals: Arc<Mutex<SessionApprovals>>,
    /// Hears every permission decision.
    observer: Option<Arc<dyn PermissionObserver>>,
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
    /// An empty registry.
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
            approvals: Arc::new(Mutex::new(SessionApprovals::default())),
            observer: None,
            gate: None,
        }
    }

    /// Installs the observer that hears every permission decision,
    /// replacing any previous one.
    ///
    /// # Arguments
    ///
    /// * `observer` - The observer; it receives only the tool name, the
    ///   scope and whether the call was decided without a prompt.
    pub fn set_observer(&mut self, observer: Arc<dyn PermissionObserver>) {
        self.observer = Some(observer);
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

    /// A registry with the built-in file tools: `read_file`, `write_file`,
    /// `edit_file`, `glob`, `grep`, `list_dir` and `outline`.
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
        registry.register(Box::new(edit_file::EditFile));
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

    /// Looks a tool up by name.
    ///
    /// # Arguments
    ///
    /// * `name` - The tool name.
    ///
    /// # Returns
    ///
    /// The tool, if registered.
    pub fn get(&self, name: &str) -> Option<&dyn Tool> {
        self.tools.get(name).map(Box::as_ref)
    }

    /// Registered tool names, sorted.
    ///
    /// # Returns
    ///
    /// The names.
    pub fn names(&self) -> Vec<&str> {
        self.tools.keys().map(String::as_str).collect()
    }

    /// The tool list to send to a provider.
    ///
    /// # Returns
    ///
    /// One spec per tool, sorted by name.
    pub fn specs(&self) -> Vec<ToolSpec> {
        self.tools
            .values()
            .map(|tool| ToolSpec {
                name: tool.name().to_owned(),
                description: tool.description().to_owned(),
                parameters: tool.schema(),
            })
            .collect()
    }

    /// Runs one tool call under the permission model.
    ///
    /// Never fails: every problem becomes an error result for the model and
    /// an [`Execution::outcome`] for the loop.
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
        if let Some(reason) = self.gate_refusal() {
            return Execution::finished(call, ToolOutput::error(reason), ToolOutcome::Blocked);
        }
        let Some(tool) = self.get(&call.name) else {
            tracing::warn!(tool = %call.name, "model called an unknown tool");
            return Execution::finished(
                call,
                ToolOutput::error(format!(
                    "unknown tool `{}`; available tools: {}",
                    call.name,
                    self.names().join(", ")
                )),
                ToolOutcome::UnknownTool,
            );
        };
        let args: Value = match serde_json::from_str(&call.arguments_json) {
            Ok(args) => args,
            Err(error) => {
                return Execution::finished(
                    call,
                    ToolOutput::error(format!("arguments are not valid JSON: {error}")),
                    ToolOutcome::InvalidArguments,
                );
            }
        };
        if let Some(outcome) = self.check_permission(tool, &args, ctx) {
            return Execution::finished(call, outcome.0, outcome.1);
        }
        // Recording the decision may itself have closed the gate.
        if let Some(reason) = self.gate_refusal() {
            return Execution::finished(call, ToolOutput::error(reason), ToolOutcome::Blocked);
        }
        let mut output = tool.run(args, ctx).await;
        let redacted_by_tool = std::mem::take(&mut output.redactions);
        let redacted = ctx.guard.redact(&call.name, &output.content);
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
                redactions: BTreeMap::new(),
                changes: output.changes,
            },
        };
        execution.redactions = redacted.counts;
        guard::add_counts(&mut execution.redactions, redacted_by_tool);
        execution.result.content = ctx.guard.wrap(&call.name, &execution.result.content);
        execution
    }

    /// Whether a call may run at the same time as its neighbours.
    ///
    /// # Arguments
    ///
    /// * `call` - The model's call.
    ///
    /// # Returns
    ///
    /// `true` when the tool exists, the arguments parse and
    /// [`Tool::parallel_safe`] says so.
    pub fn runs_in_parallel(&self, call: &ToolCall) -> bool {
        let Some(tool) = self.get(&call.name) else {
            return false;
        };
        serde_json::from_str::<Value>(&call.arguments_json)
            .is_ok_and(|args| tool.parallel_safe(&args))
    }

    /// Whether a call may change anything.
    ///
    /// # Arguments
    ///
    /// * `call` - The model's call.
    ///
    /// # Returns
    ///
    /// [`Tool::may_write`] for a known tool with parsable arguments; `false`
    /// otherwise, since such a call fails without running anything.
    pub fn may_write(&self, call: &ToolCall) -> bool {
        let Some(tool) = self.get(&call.name) else {
            return false;
        };
        serde_json::from_str::<Value>(&call.arguments_json).is_ok_and(|args| tool.may_write(&args))
    }

    /// Applies the tool's own refusal, then asks a person unless the tool
    /// only reads or a session approval covers the call; `None` means the
    /// call may run.
    fn check_permission(
        &self,
        tool: &dyn Tool,
        args: &Value,
        ctx: &ToolContext,
    ) -> Option<(ToolOutput, ToolOutcome)> {
        let name = tool.name();
        let target = tool.target(args);
        let target = target.as_deref();
        if let Some(blocked) = tool.blocked_reason(args, ctx) {
            tracing::info!(tool = name, reason = blocked.reason, "blocked tool call");
            self.observe(
                name,
                DecisionScope::Blocked,
                false,
                DecisionSource::BlockedList,
            );
            return Some((ToolOutput::error(blocked.reason), ToolOutcome::Blocked));
        }
        if !tool.asks() {
            return None;
        }
        let root = ctx.cwd.as_path();
        // Held across the prompt so a second call waits for this answer and
        // then rechecks, instead of prompting too.
        let mut approvals = lock_or_recover(&self.approvals);
        if approvals.covers(name, target, root, tool.target_is_path()) {
            self.observe(
                name,
                DecisionScope::Session,
                true,
                DecisionSource::SessionApproval,
            );
            return None;
        }
        let answered_by = self.prompt.answer_source();
        let request = PermissionRequest {
            tool: name.to_owned(),
            target: target.map(str::to_owned),
            arguments: args.clone(),
        };
        match self.prompt.ask(&request) {
            PromptAnswer::Yes => {
                self.observe(name, DecisionScope::Once, false, answered_by);
                None
            }
            PromptAnswer::No => {
                self.observe(name, DecisionScope::Deny, false, answered_by);
                tracing::info!(tool = name, "declined by user");
                Some((
                    ToolOutput::error("the user declined this call".to_owned()),
                    ToolOutcome::DeclinedByUser,
                ))
            }
            PromptAnswer::Session => {
                if let Err(error) = approvals.approve(name, root) {
                    tracing::warn!(%error, tool = name, "could not keep the session approval");
                }
                self.observe(name, DecisionScope::Session, false, answered_by);
                None
            }
        }
    }

    /// Tells the observer, if any, about one decision.
    fn observe(&self, tool: &str, scope: DecisionScope, covered: bool, source: DecisionSource) {
        if let Some(observer) = &self.observer {
            observer.decided(&PermissionDecision {
                tool: tool.to_owned(),
                scope,
                covered,
                source,
            });
        }
    }
}

impl Execution {
    /// A call the loop did not run, answered with `message`. Its outcome is
    /// [`ToolOutcome::Failed`], which is not a denial: nothing was refused by
    /// the permission model.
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
            result: ToolResult {
                call_id: call.id.clone(),
                content: output.content,
                is_error: output.is_error,
            },
            outcome,
            redactions: BTreeMap::new(),
        }
    }
}

#[cfg(test)]
mod tests;
