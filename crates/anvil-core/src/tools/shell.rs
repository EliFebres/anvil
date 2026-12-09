//! The `shell` tool and the one function that starts every command anvil
//! runs for the model: [`run_command`], which checks the command against
//! the policy's allowlist, clears the environment and starts the program
//! as an argument vector. No shell interpreter reads the command, so what
//! was checked is what runs. The one exception is a batch file (`.cmd`,
//! `.bat`), which Windows runs through `cmd.exe`: one starts only when a
//! pattern names it with its suffix, and then with no argument `cmd.exe`
//! would read.
//!
//! The tool exists only under `[shell] mode = "allowlist"`: it cannot be
//! built without a [`ShellAllowlist`]. A program that is allowed runs with
//! the user's rights. When its time is up or the turn is cancelled, the
//! program and every process it started are ended ([`ProcessTree`]). After
//! it ends, [`super::snapshot`] finds the files it changed in the project.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anvil_types::child_env;
use anvil_types::shell::{GIT_SUBCOMMANDS, is_batch, program_name, program_word};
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
const GIT_SAFE_GLOBALS: [&str; 6] = [
    "--no-pager",
    "-P",
    "--no-optional-locks",
    "--no-replace-objects",
    "--version",
    "--help",
];

/// Long git options an allowlisted git refuses after its subcommand: they
/// write a file (`--output`), read outside the repository (`--no-index`),
/// run another program (an external diff, a text conversion or filter,
/// a pager, `--exec`, a remote's pack program, a signing program or one
/// that checks a signature, an editor), print the full names of file
/// objects (`--raw`, `--no-abbrev`, `--full-index`, `--binary`), or show
/// files the exclude pathspecs of `crate::git` do not reach: a renamed
/// file's history (`--follow`), a commit's whole diff (`--full-diff`) and
/// the files of a submodule (`--submodule`, `--recurse-submodules`). An
/// abbreviation of three letters or more is refused too, because git
/// accepts unambiguous abbreviations.
const GIT_REFUSED_OPTIONS: [&str; 23] = [
    "follow",
    "full-diff",
    "submodule",
    "recurse-submodules",
    "show-signature",
    "verify-signatures",
    "raw",
    "no-abbrev",
    "full-index",
    "binary",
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
/// session (which runs `interactive.diffFilter`) or a signing program, or
/// that print file contents no exclude pathspec covers: the staged diff
/// of `status -v` and `commit -v`, and every object in the store.
const GIT_REFUSED_PER_SUBCOMMAND: [(&str, &str, &[&str]); 7] = [
    ("commit", "Sepv", &["patch", "interactive", "verbose"]),
    ("status", "v", &["verbose"]),
    ("add", "pie", &["patch", "interactive"]),
    ("checkout", "p", &["patch"]),
    ("restore", "p", &["patch"]),
    ("stash", "p", &["patch"]),
    (
        "cat-file",
        "",
        &["batch", "batch-check", "batch-command", "batch-all-objects"],
    ),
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
const GIT_OPTIONS_NOT_ABBREVIATIONS: [&str; 2] = ["text", "verify"];

/// Options that hand a program configuration this check cannot see, with
/// the programs they are refused for and what the refusal says. `--config`
/// sets any cargo or ruff setting, a compiler wrapper or a cache folder
/// among them; `--script-shell` names the program npm runs scripts with.
const CONFIGURATION_OPTIONS: [(&str, &[&str], &str); 2] = [
    (
        "--config",
        &["cargo", "ruff"],
        "sets configuration the argument check cannot see",
    ),
    ("--script-shell", &[], "names the program that runs scripts"),
];

/// Starts of an MSBuild property switch, compared without regard to case.
/// A property can name a program to run or move the build's output.
const MSBUILD_PROPERTY_SWITCHES: [&str; 5] = [
    "-p:",
    "-property:",
    "--property:",
    "-rp:",
    "-restoreproperty:",
];

/// Why an allowlisted command's arguments are refused, if they are.
///
/// Allowlist patterns end in `*`, so the arguments after the matched words
/// are the model's choice. The rule, for every program:
///
/// - Every argument is taken apart at `=`, `,`, `;`, `:`, quotes and
///   white space, and for a short option also after its letter
///   (`-I/usr/include`). No part may name a path outside the project: one
///   that starts with `~`, that is rooted, a drive, a network or a device
///   path in any spelling (also one that would resolve inside the
///   project: a command names its files relative to the project root), or
///   that leaves the project through `..` or through a junction or link
///   when it is resolved the way the file tools resolve a path.
/// - No part may name a file the file tools refuse to read: one on the
///   built-in secret list ([`super::workspace::holds_secrets`]) or matching
///   the policy's `[files] deny`, as written (so `**/.env` and git's
///   `HEAD:.env` count) or once resolved.
/// - No part may name a place the file tools never write: a git
///   directory in any form [`super::workspace::inside_git_dir`] knows, the
///   policy file or the log folder.
/// - No argument may be a response file (`@file`), hold a variable for
///   the program to expand (`%NAME%`, or `$` before a letter, `_`, `{` or
///   `(`), hold a `\uXXXX` or `\UXXXXXXXX` escape, which a program that
///   reads TOML or JSON turns into another character, or, for git, use
///   pathspec magic (`:(...)`, `:/`, `:!`, `:^`) or a pattern character
///   in a pathspec, which name files this check cannot see.
/// - No argument may be an option of [`CONFIGURATION_OPTIONS`] or an
///   MSBuild property ([`MSBUILD_PROPERTY_SWITCHES`]).
/// - For git, no option may come before the subcommand except those in
///   [`GIT_SAFE_GLOBALS`]; the subcommand must be one of
///   [`GIT_SUBCOMMANDS`]; none of [`GIT_REFUSED_OPTIONS`] (or an
///   abbreviation), `-o`, `-O` or the subcommand's entries in
///   [`GIT_REFUSED_PER_SUBCOMMAND`] may follow it; and `git tag` only
///   lists.
///
/// This is a check of the words on the command line. It cannot know what
/// a program reads because of its own configuration files, its
/// environment or a file inside the project that names another one.
///
/// # Arguments
///
/// * `ctx` - The project root and the paths the file tools refuse.
/// * `argv` - The split command, program first.
///
/// # Returns
///
/// The reason, or `None` when the arguments may run.
pub fn argument_refusal(ctx: &ToolContext, argv: &[String]) -> Option<String> {
    argument_refusal_from(ctx, argv, 1)
}

/// [`argument_refusal`] with the path rules applied from the word at
/// index `first` on. A policy's commands are checked from the first
/// argument; only the list tests build starts later.
pub(crate) fn argument_refusal_from(
    ctx: &ToolContext,
    argv: &[String],
    first: usize,
) -> Option<String> {
    let (program, args) = argv.split_first()?;
    let git = program_name(program) == "git";
    if git && let Some(reason) = git_argument_refusal(args) {
        return Some(reason);
    }
    let root = super::workspace::canonical(&ctx.cwd);
    let name = program_name(program);
    argv.iter().skip(first.max(1)).find_map(|arg| {
        let reason = if !git && arg.len() > 1 && arg.starts_with('@') {
            Some("is a response file, whose contents this check cannot see".to_owned())
        } else if holds_dollar_variable(arg) || (!git && holds_variable(arg)) {
            Some("holds a variable for the program to expand".to_owned())
        } else if holds_unicode_escape(arg) {
            Some(
                "holds a backslash-u escape, which the program would turn into another character"
                    .to_owned(),
            )
        } else if let Some(reason) = configuration_refusal(&name, arg) {
            Some(reason)
        } else {
            fragments(arg)
                .into_iter()
                .find_map(|fragment| fragment_refusal(ctx, &root, fragment))
        };
        reason.map(|reason| {
            format!("`{arg}` {reason}; under the shell allowlist an argument names only files inside the project that the file tools may read")
        })
    })
}

/// Whether `arg` holds `%NAME%`, which `cmd.exe` and some programs expand.
fn holds_variable(arg: &str) -> bool {
    let marks: Vec<usize> = arg.match_indices('%').map(|(at, _)| at).collect();
    marks.windows(2).any(|pair| {
        let name = &arg[pair[0] + 1..pair[1]];
        !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// Whether `arg` holds `$` before a letter, `_`, `{` or `(`: `$NAME`,
/// `$env:NAME`, `${NAME}` and `$(NAME)`, which test runners, build tools
/// and their configuration expand themselves.
fn holds_dollar_variable(arg: &str) -> bool {
    arg.match_indices('$').any(|(at, _)| {
        arg[at + 1..]
            .chars()
            .next()
            .is_some_and(|next| next.is_ascii_alphabetic() || matches!(next, '_' | '{' | '('))
    })
}

/// Whether `arg` holds `\u` and four hex digits or `\U` and eight.
fn holds_unicode_escape(arg: &str) -> bool {
    let hex_follows = |at: usize, digits: usize| {
        arg.get(at..at + digits)
            .is_some_and(|tail| tail.chars().all(|c| c.is_ascii_hexdigit()))
    };
    arg.match_indices("\\u")
        .any(|(at, _)| hex_follows(at + 2, 4))
        || arg
            .match_indices("\\U")
            .any(|(at, _)| hex_follows(at + 2, 8))
}

/// Why `arg` is refused as an option that sets configuration, if it is
/// one of [`CONFIGURATION_OPTIONS`] for the program `name` or an MSBuild
/// property.
fn configuration_refusal(name: &str, arg: &str) -> Option<String> {
    let lower = arg.to_ascii_lowercase();
    let option = lower.split('=').next().unwrap_or_default();
    if let Some((option, _, why)) = CONFIGURATION_OPTIONS.iter().find(|(refused, programs, _)| {
        *refused == option && (programs.is_empty() || programs.contains(&name))
    }) {
        return Some(format!("is `{option}`, which {why}"));
    }
    MSBUILD_PROPERTY_SWITCHES
        .iter()
        .any(|switch| lower.starts_with(switch))
        .then(|| {
            "sets an MSBuild property, which can name a program to run or move the build's output"
                .to_owned()
        })
}

/// The parts of an argument that could each name a path: the argument
/// itself, its pieces between `=`, its pieces between `,`, `;`, quotes and
/// white space, the text after each `:` and between two of them, and for a
/// short option every tail after its letter.
fn fragments(arg: &str) -> Vec<&str> {
    let mut out = vec![arg];
    for value in arg.split('=') {
        out.push(value);
        for piece in value.split([',', ';', '"', '\'', ' ', '\t']) {
            out.push(piece);
            out.extend(piece.match_indices(':').map(|(at, _)| &piece[at + 1..]));
            out.extend(piece.split(':'));
        }
    }
    if arg.starts_with('-') && !arg.starts_with("--") {
        out.extend(
            (2..arg.len())
                .filter(|index| arg.is_char_boundary(*index))
                .map(|index| &arg[index..]),
        );
    }
    out.retain(|fragment| !fragment.is_empty());
    out
}

/// Why one part of an argument, read as a path, is refused; see
/// [`argument_refusal`].
fn fragment_refusal(ctx: &ToolContext, root: &Path, fragment: &str) -> Option<String> {
    use super::workspace;
    let names = |what: &str| Some(format!("names `{fragment}`, {what}"));
    if fragment.starts_with('~') {
        return names("in the home folder");
    }
    let bytes = fragment.as_bytes();
    let drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    if drive || fragment.starts_with(['/', '\\']) {
        return names("an absolute, network or device path");
    }
    let path = Path::new(fragment);
    if workspace::holds_secrets(path) || ctx.workspace.denies(root, path) {
        return names("a file that holds secrets or that the policy's [files] deny lists");
    }
    let never_written =
        "inside a git directory, or the policy file or the log folder, which nothing writes";
    if path
        .components()
        .any(|part| part.as_os_str().eq_ignore_ascii_case(".git"))
    {
        return names(never_written);
    }
    // Such a word cannot be one file's name: a pattern, a stream, a
    // revision with a path (whose parts are judged one by one) or a device.
    if fragment.contains(['*', '?', '<', '>', '|', '"', ':'])
        || workspace::reserved_device(path).is_some()
    {
        return None;
    }
    let Some(resolved) = super::permissions::resolve_path(root, fragment) else {
        return names("which cannot be resolved safely");
    };
    if !resolved.starts_with(root) {
        return names("outside the project");
    }
    if workspace::holds_secrets(&resolved) || ctx.workspace.denies(root, &resolved) {
        return names("a file that holds secrets or that the policy's [files] deny lists");
    }
    let protected = ctx
        .workspace
        .protected
        .iter()
        .any(|protected| workspace::is_within_any_case(protected, &resolved));
    if protected || workspace::inside_git_dir(&resolved) {
        return names(never_written);
    }
    None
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
    if let Some(word) = rest.iter().find(|word| word.contains("%G")) {
        return Some(format!(
            "`{word}` holds a `%G` placeholder, which makes git start a program to check a signature; that is refused under the shell allowlist"
        ));
    }
    if let Some(word) = rest.iter().find(|word| {
        [":(", ":/", ":!", ":^"]
            .iter()
            .any(|magic| word.starts_with(magic))
    }) {
        return Some(format!(
            "`{word}` uses git pathspec magic, which is refused under the shell allowlist: it names files that cannot be checked. Name the files themselves"
        ));
    }
    if let Some(word) = rest
        .iter()
        .find(|word| git_option_is_refused(subcommand, word))
    {
        return Some(format!(
            "git option `{word}` is refused under the shell allowlist: it writes a file, reads outside the repository, runs another program (one that checks a signature included) or prints file contents that cannot be checked"
        ));
    }
    if let Some(word) = git_pathspecs(&rest)
        .iter()
        .find(|word| word.contains(['*', '?', '[']))
    {
        return Some(format!(
            "`{word}` is a pathspec with a pattern character (`*`, `?`, `[`), which is refused under the shell allowlist: it can match a file that cannot be named. Name the files themselves"
        ));
    }
    if subcommand == "stash" {
        let action = rest.iter().find(|word| !word.starts_with('-'));
        let shows = action.is_some_and(|action| *action == "show");
        let lists_with_options = action.is_some_and(|action| *action == "list") && rest.len() > 1;
        if shows || lists_with_options {
            return Some(
                "git stash show, and git stash list with options, print file contents that cannot be checked and are refused under the shell allowlist; `git stash list` alone is allowed".to_owned(),
            );
        }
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

/// The words after a `--`, which git reads as pathspecs.
fn git_pathspecs<'a>(rest: &[&'a String]) -> Vec<&'a String> {
    rest.iter()
        .skip_while(|word| word.as_str() != "--")
        .skip(1)
        .copied()
        .collect()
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
        self.allowlist
            .checked(ctx, command)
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
        // When taskkill cannot run, `kill_on_drop` still ends the command
        // itself; the processes it started are then left.
        let _ = std::process::Command::new(TASKKILL)
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .env_clear()
            .envs(child_env::vars())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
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
    /// Whether the task was stopped while the command ran.
    cancelled: bool,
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
        let failed = self.timed_out || self.cancelled || self.exit_code != Some(0);
        if self.cancelled {
            text.push_str(
                "\n[cancelled: the task was stopped; the command and every process it started were ended]",
            );
        } else if self.timed_out {
            text.push_str(&format!(
                "\n[timed out after {}s; process killed. A program that does not exit by itself, such as a dev server or a file watcher, always ends this way]",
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
/// When the allowlist refuses the command or its program is not found
/// where a program may be started from ([`resolve_program`]).
fn prepare(
    allowlist: &ShellAllowlist,
    ctx: &ToolContext,
    script: &str,
) -> std::io::Result<tokio::process::Command> {
    let invalid = |reason: String| std::io::Error::new(std::io::ErrorKind::InvalidInput, reason);
    let argv = allowlist.checked(ctx, script).map_err(invalid)?;
    let vars = child_env::vars();
    let search = vars
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("PATH"))
        .map(|(_, value)| value.as_os_str());
    let root = super::workspace::canonical(&ctx.cwd);
    let program = resolve_program(&root, &program_word(&argv[0]), search).map_err(invalid)?;
    let mut command = if program_name(&argv[0]) == "git" {
        // Allowlisted git gets the safe settings and the checks of the
        // repository's own config.
        tokio::process::Command::from(
            crate::git::allowlisted(
                &program,
                &ctx.cwd,
                &argv[1..],
                &ctx.workspace.refused_globs(),
            )
            .map_err(|error| invalid(error.to_string()))?,
        )
    } else {
        let mut command = tokio::process::Command::new(program);
        command.args(&argv[1..]).env_clear().envs(child_env::vars());
        command
    };
    // Bytecode caches written by a test run would show up as unrelated
    // changes in the project.
    command.env(NO_BYTECODE, "1");
    Ok(command)
}

/// Finds the file to start for a program word.
///
/// The word decides the file name and nothing else does: `<word>.exe`, or
/// the word itself when it names a batch file (`npm.cmd`). `PATHEXT` is
/// not consulted, so a name without a suffix never becomes a `.cmd`, a
/// `.bat` or a `.com`. The folders of `PATH` are tried in order, leaving
/// out an empty entry, a relative one (`.` is the project) and any folder
/// inside the project; a file found that turns out to lie inside the
/// project, through a link, is refused. Anything in the project is a file
/// the model could have written.
///
/// # Arguments
///
/// * `root` - The project root, canonical.
/// * `word` - The program as [`program_word`] gives it.
/// * `search` - The value of `PATH` that programs Anvil starts receive.
///
/// # Returns
///
/// The file to start.
///
/// # Errors
///
/// A message for the model when no folder holds the file, or the file
/// lies inside the project.
pub(crate) fn resolve_program(
    root: &Path,
    word: &str,
    search: Option<&std::ffi::OsStr>,
) -> Result<PathBuf, String> {
    let file = if is_batch(word) {
        word.to_owned()
    } else {
        format!("{word}.exe")
    };
    let folders = search.map(std::env::split_paths).into_iter().flatten();
    for folder in folders {
        if !folder.is_absolute() || super::workspace::canonical(&folder).starts_with(root) {
            continue;
        }
        let candidate = folder.join(&file);
        if !candidate.is_file() {
            continue;
        }
        if super::workspace::canonical(&candidate).starts_with(root) {
            return Err(format!(
                "`{file}` on PATH lies inside the project; a program in the project is not started"
            ));
        }
        return Ok(candidate);
    }
    Err(format!(
        "`{file}` was not found in a folder of PATH outside the project; relative and empty PATH entries are not searched"
    ))
}

/// Checks a command against the allowlist, starts it and streams its
/// output until it exits or times out.
///
/// Every command anvil runs for the model goes through here. The command
/// is split by the conservative parser and must pass
/// [`ShellAllowlist::checked`]; its program is found by
/// [`resolve_program`] and started with no shell, in the project root,
/// and an environment cleared and refilled from [`child_env::vars`]. When
/// the timeout fires, the task is stopped (`ctx.cancel`) or the returned
/// future is dropped, the program and every process it started are ended.
/// A stopped task still gets the run back, with what the command printed
/// until then, so the caller can check what it changed.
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
        cancelled: false,
        timeout,
    };
    loop {
        let received = tokio::select! {
            biased;
            () = ctx.cancel.cancelled() => {
                run.cancelled = true;
                break;
            }
            received = tokio::time::timeout_at(deadline, rx.recv()) => received,
        };
        match received {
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
    if !run.timed_out && !run.cancelled {
        tokio::select! {
            biased;
            () = ctx.cancel.cancelled() => run.cancelled = true,
            waited = tokio::time::timeout_at(deadline, child.wait()) => match waited {
                Ok(Ok(status)) => run.exit_code = status.code(),
                Ok(Err(_)) => run.exit_code = None,
                Err(_elapsed) => run.timed_out = true,
            },
        }
    }
    if run.timed_out || run.cancelled {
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
    use crate::test_support::{cmd, cmd_allowlist, cmd_script};
    use crate::tools::{
        Execution, PromptAnswer, ScriptedPrompt, StaticPrompt, ToolOutcome, ToolRegistry,
    };

    /// The limit of a command whose timing a test does not measure: long
    /// enough for a slow, loaded machine.
    const UNHURRIED: Duration = Duration::from_secs(120);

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

    /// A tool that may start `cmd` with any arguments, so the tests have a
    /// program that echoes, waits and sets an exit code. No policy can
    /// allow it; see [`cmd_allowlist`].
    fn cmd_tool() -> ShellTool {
        ShellTool::new(cmd_allowlist())
    }

    /// A registry with the built-in tools and a `shell` limited to
    /// `patterns`, answering every prompt with `answer`.
    fn shell_registry(patterns: &[&str], answer: PromptAnswer) -> ToolRegistry {
        let mut registry = ToolRegistry::with_builtins(Box::new(StaticPrompt(answer)));
        registry.register(Box::new(ShellTool::new(allowlist(patterns))));
        registry
    }

    /// A registry with the built-in tools and the `cmd` tool.
    fn cmd_registry(answer: PromptAnswer) -> ToolRegistry {
        let mut registry = ToolRegistry::with_builtins(Box::new(StaticPrompt(answer)));
        registry.register(Box::new(cmd_tool()));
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

    /// A batch file that prints the numbers 1 to 9000, one a line.
    fn count_script(project: &Path) -> String {
        cmd_script(
            project,
            "count.cmd",
            &["for /L %%i in (1,1,9000) do echo %%i"],
        )
    }

    #[test]
    fn schema_snapshot() {
        insta::assert_json_snapshot!(cmd_tool().schema());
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
        let tool = cmd_tool();
        let output = tool
            .run(json!({"command": cmd("echo hello")}), &project().1)
            .await;
        assert!(!output.is_error, "{}", output.content);
        assert!(output.content.starts_with("hello"), "{}", output.content);
        assert!(output.content.ends_with("[exit code: 0]"));
        assert_eq!(output.exit_code, Some(0));

        let output = tool
            .run(json!({"command": cmd("exit 3")}), &project().1)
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
        let run = run_command(
            &cmd_allowlist(),
            &project().1,
            &cmd("set PYTHONDONTWRITEBYTECODE"),
            UNHURRIED,
        )
        .await
        .expect("spawns");
        let output = run.into_output().content;
        assert!(output.starts_with("PYTHONDONTWRITEBYTECODE=1"), "{output}");
    }

    #[tokio::test]
    async fn captures_stderr_and_no_output() {
        let (dir, ctx) = project();
        let tool = cmd_tool();
        let to_stderr = cmd_script(dir.path(), "oops.cmd", &["echo oops 1>&2"]);
        let output = tool.run(json!({ "command": to_stderr }), &ctx).await;
        assert!(output.content.contains("oops"), "{}", output.content);

        let output = tool.run(json!({"command": cmd("exit 0")}), &ctx).await;
        assert!(
            output.content.starts_with("(no output)"),
            "{}",
            output.content
        );
    }

    #[tokio::test]
    async fn times_out_and_kills() {
        let started = std::time::Instant::now();
        let output = cmd_tool()
            .run(
                json!({"command": cmd("ping -n 120 127.0.0.1"), "timeout_s": 1}),
                &project().1,
            )
            .await;
        assert!(output.is_error);
        assert!(
            output.content.ends_with(
                "\n[timed out after 1s; process killed. A program that does not exit by itself, such as a dev server or a file watcher, always ends this way]"
            ),
            "{}",
            output.content
        );
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "the command was ended at its limit, long before its two minutes"
        );
    }

    #[tokio::test]
    async fn long_output_is_fully_collected_below_the_memory_cap() {
        let (dir, ctx) = project();
        let output = cmd_tool()
            .run(json!({ "command": count_script(dir.path()) }), &ctx)
            .await;
        assert!(!output.is_error, "{}", output.content);
        assert!(output.content.len() > super::super::DEFAULT_OUTPUT_CAP);
        assert!(output.content.contains("\n9000"));
        assert!(!output.content.contains("discarded"));
    }

    #[tokio::test]
    async fn output_over_the_cap_is_truncated_with_a_note_and_no_file_is_written() {
        let dir = tempfile::tempdir().expect("tempdir");
        let registry = cmd_registry(PromptAnswer::Yes);
        let ctx = ToolContext::new(dir.path());
        let execution = shell_outcome(&registry, &ctx, &count_script(dir.path())).await;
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
        let names: Vec<String> = std::fs::read_dir(dir.path())
            .expect("read")
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            ["count.cmd"],
            "the untruncated output is not kept anywhere"
        );
    }

    #[tokio::test]
    async fn every_shell_call_asks_and_a_no_starts_no_program() {
        let dir = tempfile::tempdir().expect("dir");
        let ctx = ToolContext::new(dir.path());
        let marker = dir.path().join("marker.txt");
        let command = cmd("copy NUL marker.txt");

        let prompt = std::sync::Arc::new(ScriptedPrompt::new(vec![
            PromptAnswer::No,
            PromptAnswer::Yes,
            PromptAnswer::No,
        ]));
        let mut registry = ToolRegistry::with_builtins(Box::new(std::sync::Arc::clone(&prompt)));
        registry.register(Box::new(cmd_tool()));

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
        let registry = shell_registry(&["git status *"], PromptAnswer::Yes);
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
            "git status `echo status`",
            "git status $(echo status)",
            "git status ${X}",
            "git status {status}",
            "git status (status)",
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
            cmd("copy NUL marker.txt"),
            "cargo build".to_owned(),
            "git commit -m x".to_owned(),
            r"C:\Windows\System32\cmd.exe /d /c copy NUL marker.txt".to_owned(),
            "powershell -NoProfile -Command New-Item marker.txt".to_owned(),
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
            &cmd("copy NUL marker.txt"),
            UNHURRIED,
        )
        .await
        .expect_err("the one function that starts commands checks the allowlist itself");
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
        assert!(!dir.path().join("marker.txt").exists());
    }

    #[tokio::test]
    async fn a_fetch_or_install_is_refused_by_the_tool_unless_a_pattern_names_it() {
        let dir = tempfile::tempdir().expect("dir");
        let ctx = ToolContext::new(dir.path());
        let prompt = std::sync::Arc::new(ScriptedPrompt::new(Vec::new()));
        let mut registry = ToolRegistry::with_builtins(Box::new(std::sync::Arc::clone(&prompt)));
        registry.register(Box::new(ShellTool::new(allowlist(&[
            "git status *",
            "git log *",
            "pip list *",
            "npm.cmd test *",
            "cargo test *",
            "python -m pytest *",
            "dotnet test *",
            "uv run pytest *",
        ]))));
        for command in [
            "git push origin main",
            "git fetch --all",
            "git pull origin main",
            "git clone https://example.com/r.git",
            "git ls-remote https://example.com/r",
            "git submodule update --init",
            "git remote add evil https://example.com/r.git",
            "git -c x=y push",
            "pip install requests",
            "pip --retries 1 install x",
            "pip wheel x",
            "python -m pip install requests",
            "python -mpip install x",
            "py -mpip install x",
            "python -m pip --retries 1 install x",
            "python -m ensurepip",
            "python -m webbrowser https://example.com",
            "python -m http.server",
            "npm install left-pad",
            "npm clean-install",
            "npm x cowsay",
            "npm init foo",
            "npm publish",
            "npm --loglevel silent install left-pad",
            "npm isntall left-pad",
            "npm install-test",
            "npm.cmd install left-pad",
            "npm.cmd --loglevel silent install left-pad",
            "cargo install ripgrep",
            "cargo add serde",
            "cargo fetch",
            "cargo publish",
            "cargo +stable install ripgrep",
            "cargo --color always install ripgrep",
            "dotnet restore",
            "dotnet add package Foo",
            "dotnet tool install foo",
            "uv add requests",
            "uv tool install ruff",
            "winget add foo",
            "powershell iwr https://example.com -OutFile x",
            "curl https://example.com",
            "ssh host",
            "sudo ls",
        ] {
            let run = shell_outcome(&registry, &ctx, command).await;
            assert_eq!(run.outcome, ToolOutcome::Blocked, "{command}");
            assert_eq!(
                run.decision,
                Some(crate::tools::Decision::RefusedByPolicy { key: "shell.allow" }),
                "{command}"
            );
        }
        assert!(prompt.requests().is_empty(), "nobody was asked");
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
            println!("skipped: cargo is not installed");
            return;
        }
        // `cargo *` is no pattern of a policy; it lets cargo echo any word.
        let mut registry = ToolRegistry::with_builtins(Box::new(StaticPrompt(PromptAnswer::Yes)));
        let list = ShellAllowlist::unvalidated(&["cargo *"]);
        registry.register(Box::new(ShellTool::new(list)));
        let dir = folder_with(&["a1b", "a2b"]);
        let ctx = ToolContext::new(dir.path());
        // A shell would replace the pattern with the two file names.
        let run = shell_outcome(&registry, &ctx, "cargo a*b").await;
        assert!(
            run.result.content.contains("a*b") && !run.result.content.contains("a1b"),
            "no shell expanded `a*b`: {}",
            run.result.content
        );
    }

    #[tokio::test]
    async fn allowlist_mode_starts_the_program_without_a_shell() {
        if !crate::git::available_for_test() {
            return;
        }
        let registry = shell_registry(&["git rev-parse *"], PromptAnswer::Yes);
        let dir = folder_with(&["a1b", "a2b"]);
        let made = crate::git::standalone()
            .current_dir(dir.path())
            .args(["init", "-q"])
            .status()
            .expect("git runs");
        assert!(made.success());
        let ctx = ToolContext::new(dir.path());
        // A shell would replace the pattern with the two file names.
        let run = shell_outcome(&registry, &ctx, "git rev-parse --sq-quote a*b").await;
        assert_eq!(
            run.outcome,
            ToolOutcome::Completed,
            "{}",
            run.result.content
        );
        assert!(
            run.result.content.contains("'a*b'"),
            "no shell expanded the pattern: {}",
            run.result.content
        );
        let error = run_command(
            &allowlist(&["git status *"]),
            &ctx,
            "git status; id",
            UNHURRIED,
        )
        .await
        .expect_err("a run refuses metacharacters itself");
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    }

    /// A project folder with these files, each a few bytes.
    fn folder_with(files: &[&str]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("dir");
        for file in files {
            let path = dir.path().join(file);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(path, "x").expect("write");
        }
        dir
    }

    #[test]
    fn a_program_in_the_project_is_never_the_one_that_starts() {
        let project = folder_with(&["python.bat", "python.exe", "bin/python.exe", "npm.cmd"]);
        let root = crate::tools::workspace::canonical(project.path());
        let outside = folder_with(&["python.exe", "npm.cmd", "tool.bat", "tool.cmd", "tool.com"]);
        let empty = tempfile::tempdir().expect("dir");
        let path_of = |folders: &[&Path]| -> std::ffi::OsString {
            std::env::join_paths(folders.iter().map(|folder| folder.as_os_str())).expect("joins")
        };
        let find =
            |word: &str, search: &std::ffi::OsStr| resolve_program(&root, word, Some(search));
        let bin = project.path().join("bin");

        // What the review did: `.` and an empty entry on PATH, with a
        // `python.bat` in the project root.
        let hostile = path_of(&[
            Path::new("."),
            Path::new(""),
            Path::new("bin"),
            empty.path(),
        ]);
        for word in ["python", "python.bat", "npm.cmd"] {
            let error = find(word, &hostile).expect_err(word);
            assert!(error.contains("was not found"), "{word}: {error}");
        }
        // The project and a folder in it are passed over, in any spelling.
        let upper = std::path::PathBuf::from(project.path().to_string_lossy().to_uppercase());
        let inside_first = path_of(&[project.path(), &bin, &upper, &root, outside.path()]);
        assert_eq!(
            find("python", &inside_first).expect("found outside"),
            outside.path().join("python.exe")
        );
        assert_eq!(
            find("npm.cmd", &inside_first).expect("found outside"),
            outside.path().join("npm.cmd")
        );
        let only_inside = path_of(&[project.path(), &bin]);
        assert!(find("python", &only_inside).is_err());
        // A name without a suffix is an `.exe` and nothing else.
        let outside_only = path_of(&[outside.path()]);
        let error = find("tool", &outside_only).expect_err("no tool.exe");
        assert!(error.contains("tool.exe"), "{error}");
        assert_eq!(
            find("tool.bat", &outside_only).expect("named with its suffix"),
            outside.path().join("tool.bat")
        );
        assert!(find("npm", &outside_only).is_err(), "npm is not npm.cmd");
        assert!(resolve_program(&root, "python", None).is_err());
        // A folder outside that is a link into the project is the project.
        crate::test_support::junction(&outside.path().join("tools"), &bin);
        let through_link = path_of(&[&outside.path().join("tools")]);
        assert!(find("python", &through_link).is_err());
    }

    #[tokio::test]
    async fn a_batch_file_a_pattern_names_starts_and_reports_its_exit_code() {
        let (_dir, ctx) = project();
        let list = allowlist(&["npm.cmd --version"]);
        let root = crate::tools::workspace::canonical(&ctx.cwd);
        let vars = child_env::vars();
        let search = vars
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("PATH"))
            .map(|(_, value)| value.as_os_str());
        if resolve_program(&root, "npm.cmd", search).is_err() {
            println!("skipped: npm.cmd is not installed");
            return;
        }
        let run = run_command(&list, &ctx, "npm.cmd --version", UNHURRIED)
            .await
            .expect("the batch file starts");
        assert_eq!(run.exit_code, Some(0), "{}", run.text());
        assert!(
            run.text().trim().starts_with(|c: char| c.is_ascii_digit()),
            "{}",
            run.text()
        );
        // Without its suffix the same file is not found: `npm` is `npm.exe`.
        let bare = ShellAllowlist::unvalidated(&["npm --version"]);
        let error = run_command(&bare, &ctx, "npm --version", UNHURRIED)
            .await
            .expect_err("npm.exe does not exist");
        assert!(error.to_string().contains("npm.exe"), "{error}");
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
            // `set` prints every variable of the child as NAME=value.
            let run = run_command(&cmd_allowlist(), &project().1, &cmd("set"), UNHURRIED)
                .await
                .expect("spawns");
            assert!(
                !run.timed_out && run.exit_code == Some(0),
                "`cmd /d /c set` did not finish: timed out {}, exit code {:?}, output:\n{}",
                run.timed_out,
                run.exit_code,
                run.text()
            );
            let table = run.text();
            let names: Vec<&str> = table
                .lines()
                .filter_map(|line| line.split_once('=').map(|(name, _)| name.trim()))
                .filter(|name| !name.is_empty())
                .collect();
            assert!(
                names.iter().any(|name| name.eq_ignore_ascii_case("PATH")),
                "the child has no PATH; it printed:\n{table}"
            );
            for name in &names {
                assert!(
                    !child_env::looks_secret(name),
                    "the variable `{name}` reached the command; it printed:\n{table}"
                );
                assert!(
                    child_env::may_pass(name)
                        || CMD_OWN_VARIABLES.contains(&name.to_ascii_uppercase().as_str()),
                    "the variable `{name}` is not on the list a child receives; it printed:\n{table}"
                );
            }
            for (name, value) in PROBE_SECRETS {
                assert!(
                    !table.contains(value) && !table.contains(name),
                    "`{name}` reached the child; it printed:\n{table}"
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
        let text = format!(
            "exit status {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.status.success(), "the probe failed: {text}");
        assert!(text.contains("1 passed"), "the probe did not run: {text}");
    }

    /// Variables `cmd.exe` sets for itself when it starts, besides the
    /// ones it is given, and the one Anvil adds.
    const CMD_OWN_VARIABLES: [&str; 2] = ["PROMPT", NO_BYTECODE];

    /// The file whose presence in the working folder turns
    /// [`long_lived_grandchild`] into a process that stays.
    const GRANDCHILD_WANTED: &str = "gc.wanted";

    /// In an ordinary test run this does nothing. Started by `outer.cmd`
    /// in a project that holds [`GRANDCHILD_WANTED`], it writes its
    /// process id to `gc.pid` and stays for two minutes: the long-lived
    /// process a command started. This binary starts at once, where a
    /// second interpreter can take many seconds on a loaded machine.
    #[test]
    fn long_lived_grandchild() {
        if !Path::new(GRANDCHILD_WANTED).exists() {
            return;
        }
        std::fs::write("gc.pid", std::process::id().to_string()).expect("write the process id");
        std::thread::sleep(Duration::from_secs(120));
    }

    /// A project whose command is a batch file that starts this test
    /// binary as [`long_lived_grandchild`]: `cmd.exe` is the command, the
    /// test binary a process the command started.
    fn tree_project() -> (tempfile::TempDir, ToolContext, String) {
        let (dir, ctx) = project();
        std::fs::write(dir.path().join(GRANDCHILD_WANTED), "").expect("write");
        let exe = std::env::current_exe().expect("test binary");
        let start = format!(
            "\"{}\" --exact tools::shell::tests::long_lived_grandchild --nocapture --test-threads=1",
            exe.display()
        );
        let command = cmd_script(dir.path(), "outer.cmd", &[&start]);
        (dir, ctx, command)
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
        let deadline = std::time::Instant::now() + Duration::from_secs(120);
        loop {
            let pid = std::fs::read_to_string(dir.join("gc.pid"))
                .ok()
                .and_then(|text| text.trim().parse::<u32>().ok());
            if let Some(pid) = pid {
                return pid;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the grandchild did not write gc.pid within 120 s; the project holds {:?}",
                std::fs::read_dir(dir)
                    .map(|entries| entries
                        .filter_map(Result::ok)
                        .map(|entry| entry.file_name())
                        .collect::<Vec<_>>())
                    .unwrap_or_default()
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
        // The limit under test. The grandchild is this test binary, which
        // starts in well under a second, so start-up does not use it up.
        let limit = Duration::from_secs(45);
        let run = tokio::spawn({
            let ctx = ctx.clone();
            async move { run_command(&cmd_allowlist(), &ctx, &command, limit).await }
        });
        let pid = grandchild_pid(dir.path()).await;
        assert!(
            process_exists(pid),
            "the grandchild runs while the command does"
        );
        let run = run.await.expect("joins").expect("spawns");
        assert!(run.timed_out, "the command ran into its time limit");
        assert!(
            gone_within(pid, Duration::from_secs(60)).await,
            "process {pid}, started by the command, outlived the timeout"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancelling_a_run_ends_the_whole_process_tree() {
        let (dir, ctx, command) = tree_project();
        let run = tokio::spawn({
            let ctx = ctx.clone();
            async move { run_command(&cmd_allowlist(), &ctx, &command, Duration::from_secs(600)).await }
        });
        let pid = grandchild_pid(dir.path()).await;
        assert!(process_exists(pid));
        // What a cancelled turn does: the future is dropped mid-run.
        run.abort();
        assert!(run.await.expect_err("the run was dropped").is_cancelled());
        assert!(
            gone_within(pid, Duration::from_secs(60)).await,
            "process {pid}, started by the command, outlived the cancelled run"
        );
    }

    #[tokio::test]
    async fn a_command_that_ends_by_itself_is_not_killed_and_reports_its_exit_code() {
        let (_dir, ctx) = project();
        let run = run_command(&cmd_allowlist(), &ctx, &cmd("exit 7"), UNHURRIED)
            .await
            .expect("spawns");
        assert!(!run.timed_out);
        assert_eq!(run.exit_code, Some(7));
    }
}
