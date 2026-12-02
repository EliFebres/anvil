//! The `shell` tool and the one function that starts every command anvil
//! runs for the model: [`run_command`], which checks the command against
//! the policy's allowlist, clears the environment and starts the program
//! directly as an argument vector. No shell interpreter reads the command,
//! so what was checked is what runs.
//!
//! The tool exists only under `[shell] mode = "allowlist"`: it cannot be
//! built without a [`ShellAllowlist`]. A program that is allowed runs with
//! the user's rights. When its time is up or the turn is cancelled, the
//! program and every process it started are ended ([`ProcessTree`]). After
//! it ends, [`super::snapshot`] finds the files it changed in the project.

use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anvil_types::child_env;
use anvil_types::shell::program_name;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;
use tokio::io::AsyncReadExt;
use tokio::sync::mpsc;

use super::permissions::{ShellAllowlist, rule};
use super::snapshot::{self, Snapshot};
use super::{Access, Blocked, Tool, ToolContext, ToolFuture, ToolOutput, parse_args, schema_for};

/// Timeout when the model does not set one.
pub const DEFAULT_TIMEOUT_S: u64 = 120;

/// The name the `shell` tool is registered and matched under.
pub const SHELL_TOOL_NAME: &str = "shell";

/// Longest timeout the model may request.
pub const MAX_TIMEOUT_S: u64 = 600;

/// Bytes of output kept in memory; the registry caps what the model sees.
const MEMORY_CAP: usize = 1024 * 1024;

/// git options an allowlisted git may take before its subcommand; every
/// other one (`-c`, `-C`, `--git-dir`, `--exec-path` and the rest) can
/// change git's config, repository or programs.
const GIT_SAFE_GLOBALS: [&str; 7] = [
    "--no-pager",
    "-P",
    "--no-optional-locks",
    "--literal-pathspecs",
    "--no-replace-objects",
    "--version",
    "--help",
];

/// The only subcommands an allowlisted git runs, whatever the pattern
/// (`git *` included): they read the repository or change the work tree,
/// the index and local refs. Every other subcommand is refused, among them
/// those that start a program (`rebase --exec`, `bisect run`, `submodule
/// foreach`, `difftool`, `filter-branch`), reach a remote (`fetch`,
/// `ls-remote`, `push`) or change git's configuration (`config`).
const GIT_SUBCOMMANDS: [&str; 20] = [
    "status",
    "diff",
    "log",
    "show",
    "rev-parse",
    "ls-files",
    "blame",
    "branch",
    "add",
    "commit",
    "restore",
    "switch",
    "checkout",
    "stash",
    "merge-base",
    "describe",
    "shortlog",
    "cat-file",
    "grep",
    "tag",
];

/// Long git options an allowlisted git refuses after its subcommand: they
/// write a file (`--output`), read outside the repository (`--no-index`)
/// or run another program (an external diff, a text conversion or filter,
/// a pager, `--exec`, a remote's pack program, a signing program, an
/// editor). An abbreviation of three letters or more is refused too,
/// because git accepts unambiguous abbreviations.
const GIT_REFUSED_OPTIONS: [&str; 13] = [
    "output",
    "no-index",
    "ext-diff",
    "textconv",
    "open-files-in-pager",
    "exec",
    "upload-pack",
    "receive-pack",
    "extcmd",
    "gpg-sign",
    "edit-description",
    "filters",
    "edit",
];

/// Per subcommand, the short options (alone or in a cluster such as
/// `-pv`) and long options that open an editor, an interactive patch
/// session (which runs `interactive.diffFilter`) or a signing program.
const GIT_REFUSED_PER_SUBCOMMAND: [(&str, &str, &[&str]); 5] = [
    ("commit", "Sep", &["patch", "interactive"]),
    ("add", "pie", &["patch", "interactive"]),
    ("checkout", "p", &["patch"]),
    ("restore", "p", &["patch"]),
    ("stash", "p", &["patch"]),
];

/// Short and long options that make `git tag` create, sign, move or
/// delete a tag; an allowlisted `git tag` only lists.
const GIT_TAG_CHANGES: (&str, &[&str]) = (
    "asufdmFe",
    &[
        "annotate",
        "sign",
        "local-user",
        "force",
        "delete",
        "message",
        "file",
        "create-reflog",
    ],
);

/// Real git options that are also abbreviations of a refused one, so the
/// exact word means the real option.
const GIT_OPTIONS_NOT_ABBREVIATIONS: [&str; 1] = ["text"];

/// Why an allowlisted command's arguments are refused, if they are.
///
/// Allowlist patterns end in `*`, so the arguments after the matched words
/// are the model's choice; these checks keep an allowed program from being
/// steered:
///
/// - No argument, value after `=` in an argument, or attached value of a
///   short option (`-I/usr/include`) may name a path outside `root`: one
///   that starts with `~`, that is absolute, rooted, a drive, UNC or
///   device path in any spelling (also one that would resolve inside the
///   project: a command names its files relative to the project root),
///   or that climbs with `..` and resolves outside it.
/// - For git, no option may come before the subcommand except those in
///   [`GIT_SAFE_GLOBALS`]; the subcommand must be one of
///   [`GIT_SUBCOMMANDS`]; none of [`GIT_REFUSED_OPTIONS`] (or an
///   abbreviation), `-o`, `-O` or the subcommand's entries in
///   [`GIT_REFUSED_PER_SUBCOMMAND`] may follow it; and `git tag` only
///   lists.
///
/// # Arguments
///
/// * `root` - The project root, canonical.
/// * `argv` - The split command, program first.
///
/// # Returns
///
/// The reason, or `None` when the arguments may run.
pub fn argument_refusal(root: &Path, argv: &[String]) -> Option<String> {
    let (program, args) = argv.split_first()?;
    if program_name(program) == "git"
        && let Some(reason) = git_argument_refusal(args)
    {
        return Some(reason);
    }
    args.iter().find_map(|arg| {
        outside_path(root, arg).map(|path| {
            format!(
                "`{arg}` names `{path}`, outside the workspace; under the shell allowlist an argument may not name a path outside it"
            )
        })
    })
}

/// Why git's arguments (after `git`) are refused under an allowlist.
///
/// The options are checked before the subcommand, so a refused option is
/// named even when the subcommand is refused too.
fn git_argument_refusal(args: &[String]) -> Option<String> {
    let globals = args.iter().take_while(|word| word.starts_with('-'));
    if let Some(word) = globals
        .clone()
        .find(|word| !GIT_SAFE_GLOBALS.contains(&word.as_str()))
    {
        return Some(format!(
            "git option `{word}` before the subcommand is refused under the shell allowlist: it can change git's config, repository or programs"
        ));
    }
    let mut rest = args.iter().skip(globals.count());
    let subcommand = rest.next()?;
    let rest: Vec<&String> = rest.collect();
    if let Some(word) = rest
        .iter()
        .find(|word| git_option_is_refused(subcommand, word))
    {
        return Some(format!(
            "git option `{word}` is refused under the shell allowlist: it writes a file, reads outside the repository or runs another program"
        ));
    }
    if !GIT_SUBCOMMANDS.contains(&subcommand.as_str()) {
        return Some(format!(
            "git subcommand `{subcommand}` is refused under the shell allowlist, which lets git run only {}",
            GIT_SUBCOMMANDS.join(", ")
        ));
    }
    if subcommand == "tag" {
        let lists = rest.is_empty() || rest.iter().any(|word| *word == "-l" || *word == "--list");
        let changes = rest
            .iter()
            .any(|word| option_matches(word, GIT_TAG_CHANGES.0, GIT_TAG_CHANGES.1));
        if !lists || changes {
            return Some(
                "git tag may only list tags under the shell allowlist (`git tag`, `git tag -l`); creating, signing or deleting one is refused".to_owned(),
            );
        }
    }
    None
}

/// Whether one word after git's subcommand is an option an allowlisted git
/// refuses: one of [`GIT_REFUSED_OPTIONS`] or an abbreviation of it, `-o`
/// or `-O` with or without a value, or one of the subcommand's entries in
/// [`GIT_REFUSED_PER_SUBCOMMAND`].
fn git_option_is_refused(subcommand: &str, word: &str) -> bool {
    let refused = match word.strip_prefix("--") {
        Some(option) => {
            let name = option.split('=').next().unwrap_or_default();
            GIT_REFUSED_OPTIONS.iter().any(|refused| {
                *refused == name
                    || (name.len() >= 3
                        && refused.starts_with(name)
                        && !GIT_OPTIONS_NOT_ABBREVIATIONS.contains(&name))
            })
        }
        None => word.starts_with("-o") || word.starts_with("-O"),
    };
    refused
        || GIT_REFUSED_PER_SUBCOMMAND
            .iter()
            .filter(|(name, _, _)| *name == subcommand)
            .any(|(_, short, long)| option_matches(word, short, long))
}

/// Whether `word` is a short option cluster holding one of the letters in
/// `short` (`-pv` holds `p`), or a long option named in `long` (with or
/// without `=value`).
fn option_matches(word: &str, short: &str, long: &[&str]) -> bool {
    match word.strip_prefix("--") {
        Some(option) => long.contains(&option.split('=').next().unwrap_or_default()),
        None => word
            .strip_prefix('-')
            .is_some_and(|letters| letters.chars().any(|letter| short.contains(letter))),
    }
}

/// The part of `arg` that names a path outside `root`, if any: the whole
/// word, the value after its first `=`, or, for a short option, any text
/// after its first letter.
fn outside_path(root: &Path, arg: &str) -> Option<String> {
    let mut candidates = vec![arg];
    if let Some((_, value)) = arg.split_once('=') {
        candidates.push(value);
    }
    if arg.starts_with('-') && !arg.starts_with("--") {
        candidates.extend(
            (2..arg.len())
                .filter(|index| arg.is_char_boundary(*index))
                .map(|index| &arg[index..]),
        );
    }
    candidates
        .into_iter()
        .find(|candidate| !stays_inside(root, candidate))
        .map(str::to_owned)
}

/// Whether `candidate`, read as a path, stays inside `root`. A word that
/// starts with `~` names the home folder, which a program may expand
/// itself. A word with a drive letter (`C:\x`, and `C:x`, which is
/// relative to that drive's own current folder) or a root (`\x`, `/x`,
/// `\\server\share`, `\\?\C:\x`, `\\.\C:\x`) is refused as written. Every
/// other word is relative to the project and stays inside unless it climbs
/// out with `..`.
fn stays_inside(root: &Path, candidate: &str) -> bool {
    if candidate.starts_with('~') {
        return false;
    }
    let path = Path::new(candidate);
    let bytes = candidate.as_bytes();
    let drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    if drive || path.has_root() || candidate.starts_with(['/', '\\']) {
        return false;
    }
    let climbs = path
        .components()
        .any(|component| component == std::path::Component::ParentDir);
    if !climbs {
        return true;
    }
    super::permissions::resolve_path(root, candidate)
        .is_some_and(|resolved| super::workspace::is_within(root, &resolved))
}

/// The variable that stops Python from writing `__pycache__` folders.
const NO_BYTECODE: &str = "PYTHONDONTWRITEBYTECODE";

/// Arguments of the `shell` tool.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct ShellArgs {
    /// The command line to run.
    pub command: String,
    /// Seconds before the command is killed. Default 120, maximum 600.
    #[serde(default)]
    pub timeout_s: Option<u64>,
}

/// What the model is told about how the `shell` tool starts commands. It
/// is the same text all session long, so the cached prompt prefix holds.
pub const SHELL_FACT: &str = "The shell tool starts one program directly, with plain arguments \
     and no shell interpreter: pipes (`|`), redirection, `;`, `&&` and shell built-in commands \
     are not available. It runs in the project root, and no argument may name a path outside \
     the project. Only the commands the administrator's policy lists can run. A command asks \
     the user first, unless the user approved that exact command for the rest of the task or \
     the approved plan named it and the policy lets a plan cover its commands.";

/// Runs one allowlisted program.
pub struct ShellTool {
    /// The commands that may start.
    allowlist: Arc<ShellAllowlist>,
    /// What the model is told, including the allowed commands.
    description: String,
}

impl ShellTool {
    /// The tool for a policy's allowlist.
    ///
    /// # Arguments
    ///
    /// * `allowlist` - The policy's `[shell] allow`.
    ///
    /// # Returns
    ///
    /// The tool, whose description lists the allowed commands.
    pub fn new(allowlist: ShellAllowlist) -> Self {
        let description = format!(
            "Runs a command from the project root and returns its combined stdout and stderr \
             followed by the exit code. {SHELL_FACT} Allowed commands: {}. Output is capped at \
             30 KB.",
            allowlist.patterns().join("; ")
        );
        Self {
            allowlist: Arc::new(allowlist),
            description,
        }
    }
}

impl Tool for ShellTool {
    fn name(&self) -> &str {
        SHELL_TOOL_NAME
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn schema(&self) -> Value {
        schema_for::<ShellArgs>()
    }

    fn access(&self) -> Access {
        Access::Write
    }

    fn blocked_reason(&self, args: &Value, ctx: &ToolContext) -> Option<Blocked> {
        let command = args.get("command").and_then(Value::as_str)?;
        let root = super::workspace::canonical(&ctx.cwd);
        self.allowlist
            .checked(&root, command)
            .err()
            .map(|reason| Blocked {
                reason,
                key: rule::SHELL_ALLOW,
            })
    }

    fn run<'a>(&'a self, args: Value, ctx: &'a ToolContext) -> ToolFuture<'a> {
        Box::pin(async move {
            let args: ShellArgs = match parse_args(args) {
                Ok(args) => args,
                Err(output) => return output,
            };
            let timeout = Duration::from_secs(
                args.timeout_s
                    .unwrap_or(DEFAULT_TIMEOUT_S)
                    .clamp(1, MAX_TIMEOUT_S),
            );
            let before = project_snapshot(ctx).await;
            match run_command(&self.allowlist, ctx, &args.command, timeout).await {
                Ok(run) => {
                    let after = project_snapshot(ctx).await;
                    let changes = snapshot::changes(&before, &after);
                    ctx.changes.record_command_changes(&changes);
                    let mut output = run.into_output();
                    output.command_changes = changes;
                    output
                }
                Err(error) => ToolOutput::error(format!("cannot start the command: {error}")),
            }
        })
    }
}

/// The project's files now, read off the async threads because it walks
/// and hashes the project.
async fn project_snapshot(ctx: &ToolContext) -> Snapshot {
    let ctx = ctx.clone();
    tokio::task::spawn_blocking(move || snapshot::take(&ctx))
        .await
        .unwrap_or_default()
}

/// The program that ends a process with every process it started.
const TASKKILL: &str = r"C:\Windows\System32\taskkill.exe";

/// A running command and the processes it started.
///
/// Ending the command's own process leaves the programs it started
/// running, and once it is gone they can no longer be found through it. So
/// the whole tree is ended first, by process id, while the command's
/// process still exists: when the time limit is reached ([`ProcessTree::end`])
/// and when the run is dropped because the turn was cancelled (`Drop`).
/// A process whose parent already exited by itself is not found this way.
struct ProcessTree {
    /// The command's process id until it exited or the tree was ended.
    pid: Option<u32>,
}

impl ProcessTree {
    /// The tree under a command that was just started.
    fn of(child: &tokio::process::Child) -> Self {
        Self { pid: child.id() }
    }

    /// The command exited by itself; nothing is ended.
    fn exited(&mut self) {
        self.pid = None;
    }

    /// Ends the command and everything it started, and waits until
    /// Windows has done so.
    fn end(&mut self) {
        let Some(pid) = self.pid.take() else {
            return;
        };
        let ended = std::process::Command::new(TASKKILL)
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .env_clear()
            .envs(child_env::vars())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if let Err(error) = ended {
            tracing::warn!(%error, pid, "could not end the command's process tree");
        }
    }
}

impl Drop for ProcessTree {
    fn drop(&mut self) {
        self.end();
    }
}

/// What a finished command produced.
#[derive(Debug)]
pub struct CommandRun {
    /// Combined stdout and stderr, possibly cut at [`MEMORY_CAP`].
    output: Vec<u8>,
    /// Whether output beyond [`MEMORY_CAP`] was discarded.
    overflowed: bool,
    /// The exit code, or `None` when killed by the timeout or a signal.
    exit_code: Option<i32>,
    /// Whether the timeout fired.
    timed_out: bool,
    /// The timeout that applied.
    timeout: Duration,
}

impl CommandRun {
    /// The combined output as text.
    ///
    /// # Returns
    ///
    /// Lossy UTF-8 of stdout and stderr.
    #[cfg(test)]
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.output).into_owned()
    }

    /// Renders the run for the model.
    ///
    /// # Returns
    ///
    /// The output with the exit code or timeout note appended; an error when
    /// the command failed.
    pub fn into_output(self) -> ToolOutput {
        let mut text = String::from_utf8_lossy(&self.output).into_owned();
        if text.is_empty() {
            text.push_str("(no output)");
        }
        if self.overflowed {
            text.push_str("\n[output beyond 1 MB was discarded]");
        }
        let failed = self.timed_out || self.exit_code != Some(0);
        if self.timed_out {
            text.push_str(&format!(
                "\n[timed out after {}s; process killed]",
                self.timeout.as_secs()
            ));
        } else {
            match self.exit_code {
                Some(code) => text.push_str(&format!("\n[exit code: {code}]")),
                None => text.push_str("\n[terminated by signal]"),
            }
        }
        ToolOutput {
            content: text,
            is_error: failed,
            exit_code: self.exit_code,
            changes: Vec::new(),
            command_changes: Vec::new(),
            redactions: std::collections::BTreeMap::new(),
        }
    }
}

/// The command that starts `script`, with a cleared environment, before
/// its working folder and streams are set.
///
/// # Errors
///
/// When the allowlist refuses the command.
fn prepare(
    allowlist: &ShellAllowlist,
    ctx: &ToolContext,
    script: &str,
) -> std::io::Result<tokio::process::Command> {
    let invalid = |reason: String| std::io::Error::new(std::io::ErrorKind::InvalidInput, reason);
    let root = super::workspace::canonical(&ctx.cwd);
    let argv = allowlist.checked(&root, script).map_err(invalid)?;
    let mut command = if program_name(&argv[0]) == "git" {
        // Allowlisted git gets the safe settings and checks of anvil's own
        // git calls, with the identity variables they pass.
        tokio::process::Command::from(
            crate::git::allowlisted(&ctx.cwd, &argv[1..])
                .map_err(|error| invalid(error.to_string()))?,
        )
    } else {
        let mut command = tokio::process::Command::new(host_program(&argv[0]));
        command.args(&argv[1..]).env_clear().envs(child_env::vars());
        command
    };
    // Bytecode caches written by a test run would show up as unrelated
    // changes in the project.
    command.env(NO_BYTECODE, "1");
    Ok(command)
}

/// The program to start for `name`: the file found on the `PATH` children
/// receive, trying each `PATHEXT` extension, because the system only adds
/// `.exe` itself and tools such as `npm` are `.cmd` files. A path, or a
/// name found nowhere, is returned as given.
fn host_program(name: &str) -> std::ffi::OsString {
    if name.contains(['/', '\\']) {
        return name.into();
    }
    let vars = child_env::vars();
    let value = |key: &str| {
        vars.iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(key))
            .map(|(_, value)| value.clone())
    };
    let extensions = value("PATHEXT")
        .map(|text| text.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_else(|| ".com;.exe;.bat;.cmd".to_owned());
    let has_extension = Path::new(name).extension().is_some();
    let dirs: Vec<std::path::PathBuf> = value("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    for dir in dirs {
        if has_extension && dir.join(name).is_file() {
            return dir.join(name).into_os_string();
        }
        for extension in extensions.split(';').filter(|ext| !ext.is_empty()) {
            let candidate = dir.join(format!("{name}{extension}"));
            if candidate.is_file() {
                return candidate.into_os_string();
            }
        }
    }
    name.into()
}

/// Checks a command against the allowlist, starts it and streams its
/// output until it exits or times out.
///
/// Every command anvil runs for the model goes through here. The command
/// is split by the conservative parser and must pass
/// [`ShellAllowlist::checked`]; its program is started with no shell, in
/// the project root, and an environment cleared and refilled from
/// [`child_env::vars`]. When the timeout fires, or the returned future is
/// dropped because the turn was cancelled, the program and every process
/// it started are ended.
///
/// # Arguments
///
/// * `allowlist` - The policy's `[shell] allow`.
/// * `ctx` - Supplies the working directory.
/// * `script` - The command line.
/// * `timeout` - When to kill the process.
///
/// # Returns
///
/// The run.
///
/// # Errors
///
/// When the allowlist refuses the command or the program cannot be
/// spawned.
pub async fn run_command(
    allowlist: &ShellAllowlist,
    ctx: &ToolContext,
    script: &str,
    timeout: Duration,
) -> std::io::Result<CommandRun> {
    let mut command = prepare(allowlist, ctx, script)?;
    let mut child = command
        .current_dir(&ctx.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    // Declared after the child, so it is dropped first: the tree is ended
    // while the command's own process can still be found.
    let mut tree = ProcessTree::of(&child);
    let (tx, mut rx) = mpsc::channel::<Vec<u8>>(32);
    if let Some(stdout) = child.stdout.take() {
        tokio::spawn(pump(stdout, tx.clone()));
    }
    if let Some(stderr) = child.stderr.take() {
        tokio::spawn(pump(stderr, tx.clone()));
    }
    drop(tx);

    let deadline = tokio::time::Instant::now() + timeout;
    let mut run = CommandRun {
        output: Vec::new(),
        overflowed: false,
        exit_code: None,
        timed_out: false,
        timeout,
    };
    loop {
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Some(chunk)) => {
                let room = MEMORY_CAP.saturating_sub(run.output.len());
                if chunk.len() > room {
                    run.overflowed = true;
                }
                run.output
                    .extend_from_slice(&chunk[..chunk.len().min(room)]);
            }
            Ok(None) => break,
            Err(_elapsed) => {
                run.timed_out = true;
                break;
            }
        }
    }
    if !run.timed_out {
        match tokio::time::timeout_at(deadline, child.wait()).await {
            Ok(Ok(status)) => run.exit_code = status.code(),
            Ok(Err(_)) => run.exit_code = None,
            Err(_elapsed) => run.timed_out = true,
        }
    }
    if run.timed_out {
        tree.end();
        let _ = child.kill().await;
    } else {
        tree.exited();
    }
    Ok(run)
}

/// Forwards chunks from a child pipe to the collector until EOF.
async fn pump(mut reader: impl AsyncReadExt + Unpin, tx: mpsc::Sender<Vec<u8>>) {
    let mut buffer = vec![0u8; 8192];
    loop {
        match reader.read(&mut buffer).await {
            Ok(0) | Err(_) => return,
            Ok(n) => {
                if tx.send(buffer[..n].to_vec()).await.is_err() {
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use std::path::Path;

    use super::*;
    use crate::provider::types::ToolCall;
    use crate::tools::{
        Execution, PromptAnswer, ScriptedPrompt, StaticPrompt, ToolOutcome, ToolRegistry,
    };

    /// An empty project. The folder lives as long as the returned value.
    fn project() -> (tempfile::TempDir, ToolContext) {
        let dir = tempfile::tempdir().expect("tempdir");
        let ctx = ToolContext::new(dir.path());
        (dir, ctx)
    }

    fn allowlist(patterns: &[&str]) -> ShellAllowlist {
        let patterns: Vec<String> = patterns.iter().map(|p| (*p).to_owned()).collect();
        ShellAllowlist::new(&patterns).expect("patterns")
    }

    /// A tool that may start Windows PowerShell with any arguments, so the
    /// tests have a program that echoes, sleeps and sets an exit code.
    fn powershell_tool() -> ShellTool {
        ShellTool::new(allowlist(&["powershell *"]))
    }

    /// `powershell -NoProfile -Command <script>`; the script may hold no
    /// shell metacharacter.
    fn ps(script: &str) -> String {
        format!("powershell -NoProfile -NonInteractive -Command {script}")
    }

    /// A registry with the built-in tools and a `shell` limited to
    /// `patterns`, answering every prompt with `answer`.
    fn shell_registry(patterns: &[&str], answer: PromptAnswer) -> ToolRegistry {
        let mut registry = ToolRegistry::with_builtins(Box::new(StaticPrompt(answer)));
        registry.register(Box::new(ShellTool::new(allowlist(patterns))));
        registry
    }

    async fn shell_outcome(registry: &ToolRegistry, ctx: &ToolContext, command: &str) -> Execution {
        let call = ToolCall {
            id: "c1".to_owned(),
            name: SHELL_TOOL_NAME.to_owned(),
            arguments_json: json!({ "command": command }).to_string(),
        };
        registry.execute(&call, ctx).await
    }

    #[test]
    fn schema_snapshot() {
        insta::assert_json_snapshot!(powershell_tool().schema());
    }

    #[test]
    fn the_description_lists_the_allowed_commands() {
        let tool = ShellTool::new(allowlist(&["git status *", "cargo test *"]));
        assert!(
            tool.description()
                .contains("Allowed commands: git status *; cargo test *."),
            "{}",
            tool.description()
        );
        assert!(tool.description().contains("no shell interpreter"));
    }

    #[tokio::test]
    async fn runs_a_command_and_records_exit_code() {
        let tool = powershell_tool();
        let output = tool
            .run(json!({"command": ps("echo hello")}), &project().1)
            .await;
        assert!(!output.is_error, "{}", output.content);
        assert!(output.content.starts_with("hello"), "{}", output.content);
        assert!(output.content.ends_with("[exit code: 0]"));
        assert_eq!(output.exit_code, Some(0));

        let output = tool
            .run(json!({"command": ps("exit 3")}), &project().1)
            .await;
        assert!(output.is_error);
        assert!(
            output.content.ends_with("[exit code: 3]"),
            "{}",
            output.content
        );
    }

    #[tokio::test]
    async fn commands_run_with_python_bytecode_writing_off() {
        let command = ps("$env:PYTHONDONTWRITEBYTECODE");
        let run = run_command(
            &allowlist(&["powershell *"]),
            &project().1,
            &command,
            Duration::from_secs(30),
        )
        .await
        .expect("spawns");
        let output = run.into_output().content;
        assert!(output.starts_with('1'), "{output}");
    }

    #[tokio::test]
    async fn captures_stderr_and_no_output() {
        let tool = powershell_tool();
        let output = tool
            .run(json!({"command": ps("Write-Error oops")}), &project().1)
            .await;
        assert!(output.content.contains("oops"), "{}", output.content);

        let output = tool
            .run(json!({"command": ps("exit 0")}), &project().1)
            .await;
        assert!(
            output.content.starts_with("(no output)"),
            "{}",
            output.content
        );
    }

    #[tokio::test]
    async fn times_out_and_kills() {
        let started = std::time::Instant::now();
        let output = powershell_tool()
            .run(
                json!({"command": ps("Start-Sleep -Seconds 30"), "timeout_s": 1}),
                &project().1,
            )
            .await;
        assert!(output.is_error);
        assert!(
            output.content.contains("timed out after 1s"),
            "{}",
            output.content
        );
        assert!(started.elapsed() < Duration::from_secs(20));
    }

    #[tokio::test]
    async fn long_output_is_fully_collected_below_the_memory_cap() {
        let output = powershell_tool()
            .run(json!({"command": ps("1..9000")}), &project().1)
            .await;
        assert!(!output.is_error, "{}", output.content);
        assert!(output.content.len() > super::super::DEFAULT_OUTPUT_CAP);
        assert!(output.content.contains("\n9000"));
        assert!(!output.content.contains("discarded"));
    }

    #[tokio::test]
    async fn output_over_the_cap_is_truncated_with_a_note_and_no_file_is_written() {
        let dir = tempfile::tempdir().expect("tempdir");
        let registry = shell_registry(&["powershell *"], PromptAnswer::Yes);
        let ctx = ToolContext::new(dir.path());
        let execution = shell_outcome(&registry, &ctx, &ps("1..9000")).await;
        assert_eq!(execution.outcome, ToolOutcome::Completed);
        let body = crate::guard::unwrap_untrusted(&execution.result.content).expect("wrapped");
        assert!(body.len() < super::super::DEFAULT_OUTPUT_CAP + 200);
        assert!(
            execution
                .result
                .content
                .contains("[output truncated: 30720 of"),
            "{}",
            &execution.result.content[execution.result.content.len().saturating_sub(200)..]
        );
        assert!(execution.stats.truncated);
        assert_eq!(
            std::fs::read_dir(dir.path()).expect("read").count(),
            0,
            "the untruncated output is not kept anywhere"
        );
    }

    #[tokio::test]
    async fn every_shell_call_asks_and_a_no_starts_no_program() {
        let dir = tempfile::tempdir().expect("dir");
        let ctx = ToolContext::new(dir.path());
        let marker = dir.path().join("marker.txt");
        let command = ps("New-Item marker.txt");

        let prompt = std::sync::Arc::new(ScriptedPrompt::new(vec![
            PromptAnswer::No,
            PromptAnswer::Yes,
            PromptAnswer::No,
        ]));
        let mut registry = ToolRegistry::with_builtins(Box::new(std::sync::Arc::clone(&prompt)));
        registry.register(Box::new(powershell_tool()));

        let declined = shell_outcome(&registry, &ctx, &command).await;
        assert_eq!(declined.outcome, ToolOutcome::DeclinedByUser);
        assert!(!marker.exists(), "a No answer starts no program");

        let ran = shell_outcome(&registry, &ctx, &command).await;
        assert_eq!(ran.outcome, ToolOutcome::Completed, "{:?}", ran.result);
        assert!(marker.exists(), "a Yes answer runs the command");

        std::fs::remove_file(&marker).expect("remove");
        let again = shell_outcome(&registry, &ctx, &command).await;
        assert_eq!(
            again.outcome,
            ToolOutcome::DeclinedByUser,
            "an earlier Yes is not remembered"
        );
        assert!(!marker.exists());
        assert_eq!(prompt.requests().len(), 3, "every call asked");
        assert_eq!(prompt.requests()[0].target.as_deref(), Some(&*command));
    }

    #[tokio::test]
    async fn allowlist_mode_refuses_shell_metacharacters() {
        let registry = shell_registry(&["git *"], PromptAnswer::Yes);
        let dir = tempfile::tempdir().expect("dir");
        let ctx = ToolContext::new(dir.path());
        for command in [
            "git status; echo pwned",
            "git status && echo pwned",
            "git status || echo pwned",
            "git status | echo pwned",
            "git status & echo pwned",
            "git status > pwned.txt",
            "git status < input",
            "git `echo status`",
            "git $(echo status)",
            "git ${X}",
            "git {status}",
            "git (status)",
            "git status\necho pwned",
            "git status\r\necho pwned",
            "\"git status",
        ] {
            let run = shell_outcome(&registry, &ctx, command).await;
            assert_eq!(run.outcome, ToolOutcome::Blocked, "{command:?}");
            assert!(!run.result.content.contains("pwned\n"), "{command:?} ran");
        }
        assert!(!dir.path().join("pwned.txt").exists());
    }

    #[tokio::test]
    async fn a_program_not_on_the_allowlist_does_not_start() {
        let dir = tempfile::tempdir().expect("dir");
        let ctx = ToolContext::new(dir.path());
        let prompt = std::sync::Arc::new(ScriptedPrompt::new(vec![PromptAnswer::Yes]));
        let mut registry = ToolRegistry::with_builtins(Box::new(std::sync::Arc::clone(&prompt)));
        registry.register(Box::new(ShellTool::new(allowlist(&["git status *"]))));
        for command in [
            ps("New-Item marker.txt"),
            "cargo build".to_owned(),
            "git commit -m x".to_owned(),
            r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe -Command New-Item marker.txt"
                .to_owned(),
        ] {
            let run = shell_outcome(&registry, &ctx, &command).await;
            assert_eq!(run.outcome, ToolOutcome::Blocked, "{command}");
        }
        assert!(!dir.path().join("marker.txt").exists());
        assert!(
            prompt.requests().is_empty(),
            "a refused command is not put to the user"
        );
        let error = run_command(
            &allowlist(&["git status *"]),
            &ctx,
            &ps("New-Item marker.txt"),
            Duration::from_secs(30),
        )
        .await
        .expect_err("the one function that starts commands checks the allowlist itself");
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
        assert!(!dir.path().join("marker.txt").exists());
    }

    #[tokio::test]
    async fn a_network_or_install_program_is_refused_by_the_tool_under_a_broad_pattern() {
        let registry = shell_registry(
            &["git *", "pip *", "npm *", "cargo *", "python *"],
            PromptAnswer::Yes,
        );
        let dir = tempfile::tempdir().expect("dir");
        let ctx = ToolContext::new(dir.path());
        for (command, phrase) in [
            ("git push origin main", "git push"),
            ("git fetch --all", "git fetch"),
            ("git pull origin main", "git pull"),
            ("git clone https://example.com/r.git", "git clone"),
            ("git ls-remote https://example.com/r", "git ls-remote"),
            ("git submodule update --init", "git submodule"),
            (
                "git remote add evil https://example.com/r.git",
                "git remote add",
            ),
            ("pip install requests", "pip install"),
            ("python -m pip install requests", "pip install"),
            ("npm install left-pad", "npm install"),
            ("cargo install ripgrep", "cargo install"),
        ] {
            let run = shell_outcome(&registry, &ctx, command).await;
            assert_eq!(run.outcome, ToolOutcome::Blocked, "{command}");
            assert!(
                run.result.content.contains(phrase),
                "{command}: {}",
                run.result.content
            );
        }
        let none = shell_registry(&["git status *"], PromptAnswer::Yes);
        for command in ["curl https://example.com", "ssh host", "sudo ls"] {
            let run = shell_outcome(&none, &ctx, command).await;
            assert_eq!(run.outcome, ToolOutcome::Blocked, "{command}");
        }
    }

    /// Whether `git` can be started, for the tests that need a real program.
    fn has_git() -> bool {
        std::process::Command::new("git")
            .arg("--version")
            .output()
            .is_ok_and(|output| output.status.success())
    }

    #[tokio::test]
    async fn an_allowlisted_program_other_than_git_starts_without_a_shell() {
        // cargo names an unknown subcommand back, so its output shows the
        // argument it received: literal unless a shell expanded it.
        let has_cargo = std::process::Command::new("cargo")
            .arg("--version")
            .env_clear()
            .envs(child_env::vars())
            .output()
            .is_ok_and(|out| out.status.success());
        if !has_cargo {
            return;
        }
        let registry = shell_registry(&["cargo *"], PromptAnswer::Yes);
        let dir = tempfile::tempdir().expect("dir");
        let ctx = ToolContext::new(dir.path());
        for word in ["$HOME", "%PATH%"] {
            let run = shell_outcome(&registry, &ctx, &format!("cargo {word}")).await;
            assert!(
                run.result.content.contains(word),
                "no shell expanded `{word}`: {}",
                run.result.content
            );
        }
    }

    #[tokio::test]
    async fn allowlist_mode_starts_the_program_without_a_shell() {
        if !has_git() {
            return;
        }
        let registry = shell_registry(&["git *"], PromptAnswer::Yes);
        let dir = tempfile::tempdir().expect("dir");
        let ctx = ToolContext::new(dir.path());
        let run = shell_outcome(&registry, &ctx, "git rev-parse --sq-quote $HOME").await;
        assert_eq!(
            run.outcome,
            ToolOutcome::Completed,
            "{}",
            run.result.content
        );
        assert!(
            run.result.content.contains("'$HOME'"),
            "no shell expanded the variable: {}",
            run.result.content
        );
        let error = run_command(
            &allowlist(&["git *"]),
            &ctx,
            "git status; id",
            Duration::from_secs(30),
        )
        .await
        .expect_err("a run refuses metacharacters itself");
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    }

    /// The variable that makes a re-run of this test binary print what a
    /// child process sees.
    const ENV_PROBE: &str = "ANVIL_TEST_ENV_PROBE";

    /// Variables the outer run sets, with the value each must not leak.
    const PROBE_SECRETS: [(&str, &str); 7] = [
        ("OPENAI_API_KEY", "probe-openai-value"),
        ("ANVIL_API_KEY", "probe-endpoint-value"),
        ("GITHUB_TOKEN", "probe-github-value"),
        ("DB_PASSWORD", "probe-password-value"),
        ("CLIENT_SECRET", "probe-secret-value"),
        ("JAVA_HOME", "probe-unlisted-value"),
        ("HTTPS_PROXY", "probe-proxy-value"),
    ];

    #[tokio::test]
    async fn a_child_process_that_prints_its_environment_shows_no_key() {
        if std::env::var_os(ENV_PROBE).is_some() {
            let list = allowlist(&["powershell *"]);
            let names = run_command(
                &list,
                &project().1,
                &ps("Get-ChildItem env: -Name"),
                Duration::from_secs(30),
            )
            .await
            .expect("spawns")
            .text();
            let listed: Vec<&str> = names.lines().map(str::trim).collect();
            assert!(
                listed.iter().any(|name| name.eq_ignore_ascii_case("PATH")),
                "{names}"
            );
            for name in &listed {
                assert!(
                    !child_env::looks_secret(name),
                    "{name} reached the command:\n{names}"
                );
            }
            // The default table prints each variable's value beside its name.
            let table = run_command(
                &list,
                &project().1,
                &ps("Get-ChildItem env:"),
                Duration::from_secs(30),
            )
            .await
            .expect("spawns")
            .text();
            for (name, value) in PROBE_SECRETS {
                assert!(
                    !table.contains(value) && !table.contains(name),
                    "{name} reached the child:\n{table}"
                );
            }
            return;
        }
        let exe = std::env::current_exe().expect("test binary");
        let mut command = std::process::Command::new(exe);
        command
            .args([
                "--exact",
                "tools::shell::tests::a_child_process_that_prints_its_environment_shows_no_key",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(ENV_PROBE, "1");
        for (name, value) in PROBE_SECRETS {
            command.env(name, value);
        }
        let output = command.output().expect("re-runs the test binary");
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{text}");
        assert!(text.contains("1 passed"), "the probe ran: {text}");
    }

    /// A project whose command starts a second PowerShell, which writes
    /// its process id to `gc.pid` and then sleeps for two minutes: a
    /// long-lived grandchild of the test.
    fn tree_project() -> (tempfile::TempDir, ToolContext, String) {
        let (dir, ctx) = project();
        std::fs::write(
            dir.path().join("inner.ps1"),
            "Set-Content -Path gc.pid -Value $PID\r\nStart-Sleep -Seconds 120\r\n",
        )
        .expect("write");
        std::fs::write(
            dir.path().join("outer.ps1"),
            "powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File inner.ps1\r\n",
        )
        .expect("write");
        let command =
            "powershell -NoProfile -NonInteractive -ExecutionPolicy Bypass -File outer.ps1";
        (dir, ctx, command.to_owned())
    }

    /// Whether Windows still lists a process with this id.
    fn process_exists(pid: u32) -> bool {
        let listed = std::process::Command::new(r"C:\Windows\System32\tasklist.exe")
            .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
            .env_clear()
            .envs(child_env::vars())
            .output()
            .expect("tasklist runs");
        String::from_utf8_lossy(&listed.stdout).contains(&format!("\"{pid}\""))
    }

    /// Waits until the grandchild wrote its process id, and returns it.
    async fn grandchild_pid(dir: &Path) -> u32 {
        let deadline = std::time::Instant::now() + Duration::from_secs(90);
        loop {
            let pid = std::fs::read_to_string(dir.join("gc.pid"))
                .ok()
                .and_then(|text| text.trim().parse::<u32>().ok());
            if let Some(pid) = pid {
                return pid;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the grandchild never started"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Waits until a process is gone; `false` when it outlives the deadline.
    async fn gone_within(pid: u32, limit: Duration) -> bool {
        let deadline = std::time::Instant::now() + limit;
        while process_exists(pid) {
            if std::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        true
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_timeout_ends_the_whole_process_tree_not_only_the_command() {
        let (dir, ctx, command) = tree_project();
        let list = allowlist(&["powershell *"]);
        // Long enough for two PowerShell starts on a slow machine.
        let run = tokio::spawn({
            let ctx = ctx.clone();
            async move { run_command(&list, &ctx, &command, Duration::from_secs(20)).await }
        });
        let pid = grandchild_pid(dir.path()).await;
        assert!(
            process_exists(pid),
            "the grandchild runs while the command does"
        );
        let run = run.await.expect("joins").expect("spawns");
        assert!(run.timed_out, "the command ran into its time limit");
        assert!(
            gone_within(pid, Duration::from_secs(20)).await,
            "process {pid}, started by the command, outlived the timeout"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancelling_a_run_ends_the_whole_process_tree() {
        let (dir, ctx, command) = tree_project();
        let list = allowlist(&["powershell *"]);
        let run = tokio::spawn({
            let ctx = ctx.clone();
            async move { run_command(&list, &ctx, &command, Duration::from_secs(600)).await }
        });
        let pid = grandchild_pid(dir.path()).await;
        assert!(process_exists(pid));
        // What a cancelled turn does: the future is dropped mid-run.
        run.abort();
        assert!(run.await.expect_err("the run was dropped").is_cancelled());
        assert!(
            gone_within(pid, Duration::from_secs(20)).await,
            "process {pid}, started by the command, outlived the cancelled run"
        );
    }

    #[tokio::test]
    async fn a_command_that_ends_by_itself_is_not_killed_and_reports_its_exit_code() {
        let (_dir, ctx) = project();
        let run = run_command(
            &allowlist(&["powershell *"]),
            &ctx,
            &ps("exit 7"),
            Duration::from_secs(60),
        )
        .await
        .expect("spawns");
        assert!(!run.timed_out);
        assert_eq!(run.exit_code, Some(7));
    }
}
