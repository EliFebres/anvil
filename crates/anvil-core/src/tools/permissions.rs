//! How a tool call is decided, and what a command must look like under
//! the shell allowlist.
//!
//! Every call ends in exactly one [`Decision`]. A tool that only reads
//! runs. A tool that changes a file or starts a program (`write_file`,
//! `replace_lines`, `delete_file`, `shell`) asks a person, unless the policy's
//! `[approvals]` say `plan` and the approved plan named that file or that
//! command ([`ApprovedPlan`]). The only answer that is remembered is "for
//! the rest of this task", kept in memory ([`TaskApprovals`]) and cleared
//! when the task ends. Nothing here writes to disk.
//!
//! [`ShellAllowlist`] holds the policy's `[shell] allow` patterns. A
//! command is refused before anyone is asked unless it is one program
//! with plain arguments whose first words are exactly a pattern's.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use anvil_types::flags::{ShellRule, flag_refusal};
use anvil_types::shell::{CommandPattern, batch_argument_refusal, fetch_or_install, split_command};
use thiserror::Error;

use super::ToolContext;

/// Why an allowlist could not be used.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PermissionError {
    /// An allowlist pattern does not parse.
    #[error("invalid command pattern `{rule}`: {detail}")]
    InvalidRule {
        /// The pattern as written.
        rule: String,
        /// Why it is invalid.
        detail: String,
    },
}

/// The rule that refused a call, as [`Decision::RefusedByPolicy`] names
/// it: a key of the policy file, or `builtin.` and the name of a rule no
/// policy can turn off.
pub mod rule {
    /// The command is not on the policy's `[shell] allow` list, or its
    /// arguments are refused.
    pub const SHELL_ALLOW: &str = "shell.allow";
    /// `[shell] mode = "off"`: there is no `shell` tool.
    pub const SHELL_MODE: &str = "shell.mode";
    /// The path matches the policy's `[files] deny`.
    pub const FILES_DENY: &str = "files.deny";
    /// The tool exists only once a plan is approved.
    pub const PLAN_FIRST: &str = "builtin.plan_first";
    /// The path leaves the project folder or cannot be resolved safely.
    pub const PROJECT_BOUNDARY: &str = "builtin.project_boundary";
    /// The path is on the built-in list of secret files.
    pub const SECRET_FILES: &str = "builtin.secret_files";
    /// A write into a git directory.
    pub const GIT_DIRECTORY: &str = "builtin.git_directory";
    /// A write to the policy file or into the log folder.
    pub const PROTECTED_PATHS: &str = "builtin.protected_paths";
    /// A name Windows would open as another file or as a device.
    pub const WINDOWS_NAMES: &str = "builtin.windows_names";
    /// A path that holds a character a person would not see as written.
    pub const PLAIN_TEXT: &str = "builtin.plain_text";
    /// The project's test command failed too often in this task.
    pub const TEST_LIMIT: &str = "builtin.test_limit";
}

/// How one tool call was decided. Every call that reaches a tool, or is
/// refused on the way, ends in exactly one of these.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// The tool only reads, so nobody is asked.
    AllowedByPolicy,
    /// `[approvals]` says `plan` and the approved plan named this file or
    /// this command.
    CoveredByPlan,
    /// A person answered yes to this call.
    ApprovedByUser,
    /// A person answered "for the rest of this task", at this call or at
    /// an earlier one of the same tool in this task.
    ApprovedForTask,
    /// A person answered no.
    DeniedByUser,
    /// A rule refused the call before anyone was asked.
    RefusedByPolicy {
        /// The rule, one of [`rule`].
        key: &'static str,
    },
}

impl Decision {
    /// The name session logs use.
    ///
    /// # Returns
    ///
    /// `allowed_by_policy`, `covered_by_plan`, `approved_by_user`,
    /// `approved_for_task`, `denied_by_user` or `refused_by_policy`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AllowedByPolicy => "allowed_by_policy",
            Self::CoveredByPlan => "covered_by_plan",
            Self::ApprovedByUser => "approved_by_user",
            Self::ApprovedForTask => "approved_for_task",
            Self::DeniedByUser => "denied_by_user",
            Self::RefusedByPolicy { .. } => "refused_by_policy",
        }
    }

    /// Whether the call may run.
    ///
    /// # Returns
    ///
    /// `false` for a person's no and for a refusal.
    pub fn allows(self) -> bool {
        !matches!(self, Self::DeniedByUser | Self::RefusedByPolicy { .. })
    }

    /// The rule that refused the call.
    ///
    /// # Returns
    ///
    /// The key of [`Decision::RefusedByPolicy`], or `None`.
    pub fn key(self) -> Option<&'static str> {
        match self {
            Self::RefusedByPolicy { key } => Some(key),
            _ => None,
        }
    }
}

/// What the person approved with the plan: the files it named and the
/// commands it named. Under `[approvals]` = `plan` a call on one of them
/// runs without asking again.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ApprovedPlan {
    /// The planned files, resolved against the project root and lower-cased.
    files: BTreeSet<String>,
    /// The planned commands as argument lists, the program first.
    commands: Vec<Vec<String>>,
}

impl ApprovedPlan {
    /// The approved plan's files and commands.
    ///
    /// # Arguments
    ///
    /// * `root` - The project root, canonical.
    /// * `files` - The paths the plan named.
    /// * `commands` - The commands the plan named, split into arguments.
    ///
    /// # Returns
    ///
    /// The plan. A path that cannot be resolved covers nothing, and
    /// neither does one that passes through a junction or a symbolic
    /// link: the person approved a name, not the file the link leads to.
    pub fn new(root: &Path, files: &[String], commands: Vec<Vec<String>>) -> Self {
        Self {
            files: files
                .iter()
                .filter(|path| link_on_path(root, path).is_none())
                .filter_map(|path| plan_key(root, path))
                .collect(),
            commands,
        }
    }

    /// Whether the plan named the file a path resolves to.
    ///
    /// # Arguments
    ///
    /// * `root` - The project root, canonical.
    /// * `path` - The path as a tool call or a command's result gives it.
    ///
    /// # Returns
    ///
    /// `true` when the plan named that file, by any spelling.
    pub fn names_file(&self, root: &Path, path: &str) -> bool {
        plan_key(root, path).is_some_and(|key| self.files.contains(&key))
    }

    /// Whether the plan named a command with exactly these arguments.
    ///
    /// # Arguments
    ///
    /// * `argv` - The parsed command, the program first.
    ///
    /// # Returns
    ///
    /// `true` only when a planned command has the same words in the same
    /// order: no prefix, no extra argument.
    pub fn names_command(&self, argv: &[String]) -> bool {
        self.commands.iter().any(|planned| planned == argv)
    }
}

/// The form a path is compared in: resolved the way the file system will
/// see it, in lower case, because the file system ignores case.
fn plan_key(root: &Path, path: &str) -> Option<String> {
    resolve_path(root, path).map(|resolved| resolved.to_string_lossy().to_lowercase())
}

/// The commands the `shell` tool may start: the policy's `[shell] allow`.
#[derive(Debug, Clone)]
pub struct ShellAllowlist {
    /// The patterns; a command must match one of them.
    patterns: Vec<CommandPattern>,
    /// The policy's `[[shell.rules]]`: flag rules for single programs.
    rules: Vec<ShellRule>,
    /// Whether the words a pattern spells out are left out of the
    /// argument check. Always `false` for a policy's list; `true` only in
    /// the list tests build, whose pattern holds the switches of `cmd`.
    pattern_words_unchecked: bool,
}

impl ShellAllowlist {
    /// Parses the policy's patterns.
    ///
    /// # Arguments
    ///
    /// * `patterns` - Patterns such as `cargo test *`.
    ///
    /// # Returns
    ///
    /// The allowlist.
    ///
    /// # Errors
    ///
    /// [`PermissionError::InvalidRule`] for a pattern that does not parse,
    /// or when there is no pattern at all.
    pub fn new(patterns: &[String]) -> Result<Self, PermissionError> {
        if patterns.is_empty() {
            return Err(PermissionError::InvalidRule {
                rule: String::new(),
                detail: "an allowlist needs at least one pattern".to_owned(),
            });
        }
        let patterns = patterns
            .iter()
            .map(|text| {
                CommandPattern::parse(text).map_err(|detail| PermissionError::InvalidRule {
                    rule: text.clone(),
                    detail,
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            patterns,
            rules: Vec::new(),
            pattern_words_unchecked: false,
        })
    }

    /// The allowlist with the policy's flag rules.
    ///
    /// # Arguments
    ///
    /// * `rules` - The policy's `[[shell.rules]]`, already validated.
    ///
    /// # Returns
    ///
    /// The allowlist.
    #[must_use]
    pub fn with_rules(mut self, rules: &[ShellRule]) -> Self {
        self.rules = rules.to_vec();
        self
    }

    /// The patterns as text.
    ///
    /// # Returns
    ///
    /// One entry per pattern, such as `cargo test *`.
    pub fn patterns(&self) -> Vec<String> {
        self.patterns.iter().map(CommandPattern::text).collect()
    }

    /// An allowlist without the rules about which programs a policy may
    /// name, for tests that need a program which echoes, waits and
    /// starts another process (`cmd /d /c *`). The words a pattern spells
    /// out are not put through the argument check, which would refuse
    /// the switches of `cmd`; every word after them is. Compiled for
    /// tests only, so no policy reaches it.
    ///
    /// # Arguments
    ///
    /// * `patterns` - Patterns such as `cmd /d /c *`.
    ///
    /// # Returns
    ///
    /// The allowlist.
    ///
    /// # Panics
    ///
    /// When a pattern does not have the shape of one.
    #[cfg(any(test, feature = "test-support"))]
    pub fn unvalidated(patterns: &[&str]) -> Self {
        let patterns = patterns
            .iter()
            .map(|text| CommandPattern::unvalidated(text).expect("a pattern"))
            .collect();
        Self {
            patterns,
            rules: Vec::new(),
            pattern_words_unchecked: true,
        }
    }

    /// Splits a command and checks it against the allowlist.
    ///
    /// The command is split by the conservative parser
    /// ([`anvil_types::shell::split_command`]): anything that chains,
    /// redirects, substitutes or groups commands is refused, because it
    /// would run a second program. The program must be named as found on
    /// `PATH`, not by a path, and the command's first words must be
    /// exactly the words of a pattern ([`CommandPattern::matches`]), so
    /// an option placed before a subcommand does not let another
    /// subcommand through. A subcommand that downloads or installs
    /// ([`anvil_types::shell::fetch_or_install`]) runs only under a
    /// pattern that spells it out. A batch file takes no argument
    /// `cmd.exe` would read
    /// ([`anvil_types::shell::batch_argument_refusal`]). No flag makes
    /// an interpreter run code from the command line, and none is one the
    /// policy's `[[shell.rules]]` refuses
    /// ([`anvil_types::flags::flag_refusal`]). Last, the
    /// arguments are checked ([`super::shell::argument_refusal`]).
    ///
    /// # Arguments
    ///
    /// * `ctx` - The project and the paths the file tools refuse.
    /// * `command` - The command line.
    ///
    /// # Returns
    ///
    /// The argument vector to start, the program first.
    ///
    /// # Errors
    ///
    /// The reason the command is refused, for the model.
    pub fn checked(&self, ctx: &ToolContext, command: &str) -> Result<Vec<String>, String> {
        if let Some(operator) = SHELL_OPERATORS.iter().find(|op| command.contains(**op)) {
            return Err(format!(
                "`{}` is not allowed: a command is one program with plain arguments",
                operator.escape_debug()
            ));
        }
        let argv = split_command(command)?;
        let program = &argv[0];
        if program.contains(['/', '\\']) {
            return Err(format!(
                "`{program}` is a path; name a program found on PATH"
            ));
        }
        let matching: Vec<&CommandPattern> = self
            .patterns
            .iter()
            .filter(|pattern| pattern.matches(&argv))
            .collect();
        if matching.is_empty() {
            return Err(format!(
                "`{command}` is not one of the commands the policy's [shell] allow lists ({}); a command must start with exactly the words of one of them",
                self.patterns().join(", ")
            ));
        }
        if let Some(refusal) = fetch_or_install(&argv)
            && !matching
                .iter()
                .any(|pattern| pattern.literal_words() >= refusal.words.len())
        {
            return Err(format!(
                "`{}` downloads or installs software: it runs only when a pattern in the policy's [shell] allow names `{}`",
                refusal.phrase(),
                refusal.phrase()
            ));
        }
        if let Some(reason) = batch_argument_refusal(&argv) {
            return Err(reason);
        }
        if let Some(reason) = flag_refusal(&argv, &self.rules) {
            return Err(reason);
        }
        let first = if self.pattern_words_unchecked {
            matching
                .iter()
                .map(|pattern| pattern.literal_words())
                .max()
                .unwrap_or(1)
        } else {
            1
        };
        if let Some(reason) = super::shell::argument_refusal_from(ctx, &argv, first) {
            return Err(reason);
        }
        Ok(argv)
    }
}

/// Text that chains, redirects or substitutes commands in sh, PowerShell or
/// cmd: `&&`, `||`, `;`, `|`, `&`, `>`, `<`, the backtick, `$(`, `${`,
/// `@(` and `(`, and line breaks. Checked first so a refusal names the
/// operator; the parser then refuses every other metacharacter
/// ([`anvil_types::shell::METACHARACTERS`]).
pub const SHELL_OPERATORS: [&str; 14] = [
    "&&", "||", ";", "|", "&", ">", "<", "`", "$(", "${", "@(", "(", "\n", "\r",
];

/// What the user is asked about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionRequest {
    /// The id of the call, which ties the question to the change that was
    /// announced for this call and for no other.
    pub call_id: String,
    /// The tool name.
    pub tool: String,
    /// The path or command, if any.
    pub target: Option<String>,
    /// The full arguments, for display.
    pub arguments: serde_json::Value,
}

/// The user's answer at a prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptAnswer {
    /// Run this call.
    Yes,
    /// Refuse this call.
    No,
    /// Run it and stop asking about this tool for the rest of the task,
    /// within the workspace root for path tools.
    Task,
}

/// What one "for the rest of this task" answer covers: one file, or one
/// exact command. Nothing wider can be approved.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum ApprovalScope {
    /// One file, resolved the way the file system will see it and
    /// lower-cased. `write_file`, `replace_lines` and `delete_file` on that
    /// file are covered alike.
    File(String),
    /// One command: exactly these words in this order.
    Command(Vec<String>),
}

impl ApprovalScope {
    /// The scope of a file tool's call.
    ///
    /// # Arguments
    ///
    /// * `root` - The project root.
    /// * `path` - The path as the call gave it.
    ///
    /// # Returns
    ///
    /// The file, or `None` when the path cannot be resolved or resolves
    /// outside the root; such a call is never remembered.
    pub fn file(root: &Path, path: &str) -> Option<Self> {
        let root = std::fs::canonicalize(root).ok()?;
        let resolved = resolve_path(&root, path)?;
        resolved
            .starts_with(&root)
            .then(|| Self::File(resolved.to_string_lossy().to_lowercase()))
    }

    /// The scope of a command.
    ///
    /// # Arguments
    ///
    /// * `command` - The command line.
    ///
    /// # Returns
    ///
    /// The command's words, or `None` when the line does not split into
    /// plain words.
    pub fn command(command: &str) -> Option<Self> {
        split_command(command).ok().map(Self::Command)
    }
}

/// The files and exact commands the user approved for the rest of the
/// current task, held in memory only and dropped when the task ends.
///
/// The registry holds its lock while prompting, so two calls never ask at
/// once and the second sees the first one's answer.
#[derive(Debug, Clone, Default)]
pub struct TaskApprovals {
    /// What was approved.
    approved: BTreeSet<ApprovalScope>,
}

impl TaskApprovals {
    /// Records a "for the rest of this task" answer.
    ///
    /// # Arguments
    ///
    /// * `scope` - The one file or the one command the answer was given for.
    pub fn approve(&mut self, scope: ApprovalScope) {
        self.approved.insert(scope);
    }

    /// Whether an earlier answer covers a call, so no prompt is needed.
    ///
    /// # Arguments
    ///
    /// * `scope` - The call's file or command.
    ///
    /// # Returns
    ///
    /// `true` only for the same file or the same words.
    pub fn covers(&self, scope: &ApprovalScope) -> bool {
        self.approved.contains(scope)
    }
}

/// How many links one path may pass through before it counts as a loop.
const MAX_LINKS: u32 = 32;

/// Resolves `target` against `root` the way the file system will, so a
/// link cannot make an outside location look inside the root and a
/// different spelling of an existing directory (such as other letter case
/// or an 8.3 short name) cannot make an inside location look outside.
///
/// The spelling is judged first ([`super::workspace::shape_refusal`]): a
/// network, device or other-drive path is not resolved at all, because
/// resolving it would make Windows contact the place it names.
///
/// Components are then walked one at a time and every one is checked on
/// disk. An existing component that is not a link is replaced by its
/// canonical path (the file system's own spelling) before the next
/// component (including `..`) is applied. A junction or symbolic link is
/// never handed to the system to follow: its target is read, judged by
/// its spelling ([`super::workspace::link_target`]) and walked the same
/// way, so a link to a network share is refused without being opened. A
/// missing component is kept as written, which keeps new files
/// resolvable; a later `..` that walks back out of it lands on a checked
/// path again, so `new/../link` still follows `link`.
///
/// # Arguments
///
/// * `root` - Directory relative targets resolve against; should be canonical.
/// * `target` - The path as the model wrote it.
///
/// # Returns
///
/// The resolved path, or `None` when it cannot be resolved safely: a
/// spelling that is refused, a dangling or looping link, a link that
/// leaves the project's drive, or an unreadable component.
pub fn resolve_path(root: &Path, target: &str) -> Option<PathBuf> {
    if super::workspace::shape_refusal(root, target).is_some() {
        return None;
    }
    let mut resolved = PathBuf::new();
    let mut links = 0;
    walk_components(root, &root.join(target), &mut resolved, &mut links)?;
    Some(resolved)
}

/// The first junction or symbolic link a path passes through below the
/// project root, read from the names as written and without following
/// anything.
///
/// # Arguments
///
/// * `root` - The project root.
/// * `target` - The path as the model wrote it, relative to the root or
///   absolute below it.
///
/// # Returns
///
/// The link, or `None` when no name on the way is one. A path that is
/// not below the root as written gives `None`; the boundary check judges
/// it.
pub fn link_on_path(root: &Path, target: &str) -> Option<PathBuf> {
    let written = Path::new(target);
    let below_root = if written.is_absolute() {
        let plain_root = root.to_string_lossy();
        let plain_root = plain_root.strip_prefix(r"\\?\").unwrap_or(&plain_root);
        written
            .strip_prefix(root)
            .or_else(|_| written.strip_prefix(plain_root))
            .ok()?
    } else {
        written
    };
    let mut current = root.to_path_buf();
    for component in below_root.components() {
        match component {
            Component::Normal(name) => {
                current.push(name);
                let is_link = std::fs::symlink_metadata(&current)
                    .is_ok_and(|meta| meta.file_type().is_symlink());
                if is_link {
                    return Some(current);
                }
            }
            Component::ParentDir => {
                current.pop();
            }
            Component::CurDir | Component::Prefix(_) | Component::RootDir => {}
        }
    }
    None
}

/// Applies the components of `path` to `resolved`, following links by
/// hand; see [`resolve_path`].
fn walk_components(
    root: &Path,
    path: &Path,
    resolved: &mut PathBuf,
    links: &mut u32,
) -> Option<()> {
    for component in path.components() {
        match component {
            Component::Prefix(_) => *resolved = PathBuf::from(component.as_os_str()),
            Component::RootDir => {
                // A rooted link target keeps the drive it is on.
                while resolved.parent().is_some() {
                    resolved.pop();
                }
                resolved.push(component);
                // This turns `C:\` into the `\\?\C:\` form that a
                // canonical root uses, so prefixes compare equal.
                if let Ok(canonical) = std::fs::canonicalize(&*resolved) {
                    *resolved = canonical;
                }
            }
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            Component::Normal(name) => {
                resolved.push(name);
                match std::fs::symlink_metadata(&*resolved) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        *links += 1;
                        if *links > MAX_LINKS {
                            return None;
                        }
                        let stored = std::fs::read_link(&*resolved).ok()?;
                        let target = super::workspace::link_target(root, &stored)?;
                        resolved.pop();
                        walk_components(root, &target, resolved, links)?;
                        // A link to nothing cannot be opened or written through.
                        std::fs::symlink_metadata(&*resolved).ok()?;
                    }
                    Ok(_) => *resolved = std::fs::canonicalize(&*resolved).ok()?,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => return None,
                }
            }
        }
    }
    Some(())
}

/// Asks a person about one call. The CLI implements it with the terminal.
pub trait PermissionPrompt: Send + Sync {
    /// Asks about one call.
    ///
    /// # Arguments
    ///
    /// * `request` - What is about to run.
    ///
    /// # Returns
    ///
    /// The answer.
    fn ask(&self, request: &PermissionRequest) -> PromptAnswer;
}

impl<P: PermissionPrompt + ?Sized> PermissionPrompt for std::sync::Arc<P> {
    fn ask(&self, request: &PermissionRequest) -> PromptAnswer {
        (**self).ask(request)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{ScriptedPrompt, StaticPrompt};

    fn allowlist(patterns: &[&str]) -> ShellAllowlist {
        let patterns: Vec<String> = patterns.iter().map(|p| (*p).to_owned()).collect();
        ShellAllowlist::new(&patterns).expect("patterns")
    }

    /// An absolute path as a person writes it: with a drive letter and
    /// without the `\\?\` prefix a canonical path has, which is refused.
    fn written(path: &Path) -> String {
        let shown = path.to_str().expect("utf-8");
        shown.strip_prefix(r"\\?\").unwrap_or(shown).to_owned()
    }

    #[test]
    fn a_flag_that_runs_inline_code_is_refused_under_a_pattern_that_ends_in_a_star() {
        let dir = tempfile::tempdir().expect("dir");
        let ctx = ToolContext::new(dir.path());
        let list = allowlist(&[
            "python scripts/build.py *",
            "python -m pytest *",
            "node build.js *",
            "make check *",
            "deno test *",
        ]);
        // No policy can hold a pattern with an option right after an
        // interpreter; the flag rule holds even where one could.
        let loose = ShellAllowlist::unvalidated(&["node *", "perl *", "python *", "deno *"]);
        for (list, refused) in [
            (&list, "make check --eval=include_evil.mk"),
            (&loose, "node --test -e 1"),
            (&loose, "node --eval=1"),
            (&loose, "node -pe 1"),
            (&loose, "perl -w -e print"),
            (&loose, "python -c 1"),
            (&loose, "python -Bc 1"),
            (&loose, "deno eval 1"),
        ] {
            let error = list.checked(&ctx, refused).expect_err(refused);
            assert!(
                error.contains("run code written on the command line"),
                "{refused}: {error}"
            );
        }
        // No pattern can be written for the bare interpreter, so `-c`
        // right after it matches nothing.
        let error = list.checked(&ctx, "python -c 1").expect_err("no pattern");
        assert!(error.contains("[shell] allow"), "{error}");
        for ok in [
            "python -m pytest -c pytest.ini -x",
            "node build.js -p 8080",
            "make check -j4",
        ] {
            assert!(list.checked(&ctx, ok).is_ok(), "{ok}");
        }
    }

    #[test]
    fn the_policy_s_rules_adjust_the_flags_of_one_program() {
        use anvil_types::flags::ShellRule;
        let dir = tempfile::tempdir().expect("dir");
        let ctx = ToolContext::new(dir.path());
        let rules = [ShellRule {
            program: "node".to_owned(),
            refuse_flags: vec!["--inspect".to_owned()],
            allow_flags: vec!["-p".to_owned()],
        }];
        let list = allowlist(&["node build.js *", "cargo test *"]).with_rules(&rules);
        let error = list
            .checked(&ctx, "node build.js --inspect=0.0.0.0:9229")
            .expect_err("refused by the rule");
        assert!(error.contains("[[shell.rules]] refuses"), "{error}");
        assert!(list.checked(&ctx, "node build.js --verbose").is_ok());
        assert!(
            list.checked(&ctx, "cargo test --inspect").is_ok(),
            "the rule is node's only"
        );
        let loose = ShellAllowlist::unvalidated(&["node *"]).with_rules(&rules);
        assert!(loose.checked(&ctx, "node -p 1").is_ok(), "lifted for node");
        assert!(loose.checked(&ctx, "node -e 1").is_err());
        // A lifted flag lifts nothing else: a path outside the project
        // is still refused.
        let error = loose
            .checked(&ctx, "node -p ../outside.js")
            .expect_err("the path rule stays");
        assert!(error.contains("outside the project"), "{error}");
    }

    #[test]
    fn a_flag_that_points_a_program_outside_the_project_is_refused() {
        let dir = tempfile::tempdir().expect("dir");
        let ctx = ToolContext::new(dir.path());
        let list = allowlist(&["git status *", "git log *", "cargo test *", "npm test *"]);
        for refused in [
            "git -C .. status",
            "git --git-dir=../other/.git status",
            "git --work-tree=.. status",
            "git --work-tree .. status",
            "cargo test --manifest-path ../other/Cargo.toml",
            "cargo test --manifest-path=C:/other/Cargo.toml",
            "cargo test --target-dir ../out",
            "npm test --prefix ../other",
        ] {
            assert!(list.checked(&ctx, refused).is_err(), "{refused}");
        }
        std::fs::create_dir_all(dir.path().join("sub")).expect("mkdir");
        std::fs::write(dir.path().join("sub/Cargo.toml"), "").expect("write");
        assert!(
            list.checked(&ctx, "cargo test --manifest-path sub/Cargo.toml")
                .is_ok(),
            "a value inside the project passes"
        );
    }

    #[test]
    fn the_allowlist_lets_through_one_listed_command_with_plain_arguments() {
        let dir = tempfile::tempdir().expect("dir");
        let ctx = ToolContext::new(dir.path());
        let list = allowlist(&["cargo test *", "cargo build *", "git status *", "git log *"]);
        for ok in [
            "cargo test -p anvil-core",
            "git status",
            "CARGO.EXE build",
            "\"git\" log -1",
        ] {
            assert!(list.checked(&ctx, ok).is_ok(), "{ok}");
        }
        for (bad, why) in [
            ("cargo test && curl x", "&&"),
            ("cargo test; del x", ";"),
            ("git log | sh", "|"),
            ("git log > out.txt", ">"),
            ("cargo run < input", "<"),
            ("cargo $(curl x)", "$("),
            ("cargo `curl x`", "`"),
            ("cargo (Remove-Item x)", "("),
            ("git log & calc", "&"),
            ("git log\ncurl x", "\\n"),
            ("./cargo build", "path"),
            ("C:\\tools\\git.exe status", "path"),
            ("npm test", "not one of"),
            ("powershell -c x", "not one of"),
            ("git diff", "not one of"),
            ("cargo run", "not one of"),
            ("cargo --offline test", "not one of"),
            ("cargo +nightly test", "not one of"),
            ("cargo.cmd test", "not one of"),
            ("cargo.bat test", "not one of"),
        ] {
            let reason = list
                .checked(&ctx, bad)
                .expect_err(&format!("{bad} allowed"));
            assert!(reason.contains(why), "{bad}: {reason}");
        }
        assert!(
            ShellAllowlist::new(&[]).is_err(),
            "an empty list is no list"
        );
        assert!(
            ShellAllowlist::new(&["git status *;".to_owned()]).is_err(),
            "a pattern with a metacharacter is invalid"
        );
        assert_eq!(list.patterns()[2], "git status *");
    }

    #[test]
    fn a_broad_pattern_is_no_allowlist_and_an_install_runs_only_when_named() {
        let dir = tempfile::tempdir().expect("dir");
        let ctx = ToolContext::new(dir.path());
        for broad in [
            "git *",
            "pip *",
            "npm *",
            "cargo *",
            "python *",
            "py *",
            "dotnet *",
            "uv *",
            "powershell *",
            "winget *",
            "curl *",
            "cmd /c *",
            "git push *",
        ] {
            let error = ShellAllowlist::new(&[broad.to_owned()]).expect_err(broad);
            assert!(error.to_string().contains(broad), "{error}");
        }
        let narrow = allowlist(&[
            "git status *",
            "git log *",
            "pip list *",
            "npm.cmd test *",
            "cargo test *",
            "python -m pytest *",
        ]);
        for command in [
            "git push origin main",
            "git fetch",
            "git clone x",
            "git remote add evil x",
            "git -c x=y push",
            "git -c x=y status",
            "pip install requests",
            "pip --retries 1 install x",
            "pip wheel x",
            "python -m pip install requests",
            "python -mpip install x",
            "python -m pip --retries 1 install x",
            "python -m ensurepip",
            "python -m http.server",
            "python -m webbrowser https://example.com",
            "npm install left-pad",
            "npm.cmd install left-pad",
            "npm.cmd --loglevel silent install left-pad",
            "npm.cmd isntall left-pad",
            "npm test",
            "cargo install ripgrep",
            "cargo +stable install ripgrep",
            "cargo --color always install ripgrep",
            "cargo add serde",
            "cargo fetch",
            "cargo publish",
        ] {
            let reason = narrow
                .checked(&ctx, command)
                .expect_err(&format!("{command} allowed"));
            assert!(reason.contains("not one of"), "{command}: {reason}");
        }
        for ok in ["pip list", "npm.cmd test", "cargo test", "python -m pytest"] {
            assert!(narrow.checked(&ctx, ok).is_ok(), "{ok}");
        }
        let named = allowlist(&["pip install *", "python -m pip *", "pip list *"]);
        assert!(named.checked(&ctx, "pip install requests").is_ok());
        assert!(named.checked(&ctx, "python -m pip install x").is_ok());
        // Past validation, the check at run time still asks for the words.
        let unvalidated = ShellAllowlist::unvalidated(&["pip *", "python *", "cargo *"]);
        for command in [
            "pip install requests",
            "python -m pip install x",
            "cargo install ripgrep",
        ] {
            let reason = unvalidated
                .checked(&ctx, command)
                .expect_err(&format!("{command} allowed"));
            assert!(
                reason.contains("downloads or installs"),
                "{command}: {reason}"
            );
        }
    }

    #[test]
    fn a_batch_file_runs_only_under_its_own_name_and_with_plain_arguments() {
        let dir = tempfile::tempdir().expect("dir");
        let ctx = ToolContext::new(dir.path());
        let list = allowlist(&["npm.cmd test *", "python -m pytest *"]);
        assert!(list.checked(&ctx, "npm.cmd test -- --watch=false").is_ok());
        assert!(list.checked(&ctx, "NPM.CMD test").is_ok());
        for refused in [
            "npm test",
            "npm.bat test",
            "npm.exe test",
            "python.bat -m pytest",
            "python.cmd -m pytest",
            "python.bat x",
        ] {
            let reason = list.checked(&ctx, refused).expect_err(refused);
            assert!(reason.contains("not one of"), "{refused}: {reason}");
        }
        for argument in ["%PATH%", "a^b", "'a\"b'", "a!b", "%USERPROFILE%"] {
            let command = format!("npm.cmd test -- {argument}");
            let reason = list.checked(&ctx, &command).expect_err(&command);
            assert!(reason.contains("cmd.exe"), "{command}: {reason}");
        }
    }

    #[test]
    fn scripted_prompt_replays_then_declines() {
        let prompt = ScriptedPrompt::new(vec![PromptAnswer::Task]);
        let request = PermissionRequest {
            call_id: "c1".to_owned(),
            tool: "shell".to_owned(),
            target: Some("ls".to_owned()),
            arguments: serde_json::json!({"command": "ls"}),
        };
        assert_eq!(prompt.ask(&request), PromptAnswer::Task);
        assert_eq!(prompt.ask(&request), PromptAnswer::No);
        assert_eq!(prompt.requests().len(), 2);
        assert_eq!(
            StaticPrompt(PromptAnswer::Yes).ask(&request),
            PromptAnswer::Yes
        );
    }

    #[test]
    fn resolve_path_folds_spellings_of_one_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(dir.path()).expect("canonical");
        std::fs::create_dir(root.join("src")).expect("mkdir");
        std::fs::write(root.join("src").join("a.txt"), "x").expect("write");
        let expected = root.join("src").join("a.txt");
        let absolute = written(&expected);
        assert_eq!(
            resolve_path(&root, expected.to_str().expect("utf-8")),
            None,
            "the verbatim spelling is a device path and is refused"
        );
        for spelling in ["src/a.txt", "./src/./a.txt", "src/../src/a.txt", &absolute] {
            assert_eq!(
                resolve_path(&root, spelling),
                Some(expected.clone()),
                "{spelling}"
            );
        }
        assert_eq!(
            resolve_path(&root, "new/dir/b.txt"),
            Some(root.join("new").join("dir").join("b.txt")),
            "a write target that does not exist yet still resolves"
        );
        assert_eq!(
            resolve_path(&root, "src/new.txt"),
            Some(root.join("src").join("new.txt")),
            "a new file under an existing directory resolves under the canonical root"
        );
        let outside = resolve_path(&root, "../other.txt").expect("resolves");
        assert!(!outside.starts_with(&root), "{}", outside.display());
    }

    #[test]
    fn differently_capitalized_paths_are_one_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let base = std::fs::canonicalize(dir.path()).expect("canonical");
        let root = base.join("Repo");
        std::fs::create_dir(&root).expect("mkdir");
        let root = std::fs::canonicalize(&root).expect("canonical root");
        std::fs::write(root.join("file.txt"), "x").expect("write");
        let lowered = base.join("repo").join("FILE.TXT");
        let lowered = &written(&lowered);
        assert_eq!(
            resolve_path(&root, lowered),
            Some(root.join("file.txt")),
            "takes the file system's spelling"
        );
        assert_eq!(
            ApprovalScope::file(&root, lowered),
            ApprovalScope::file(&root, "file.txt")
        );
        assert_eq!(
            ApprovalScope::file(&root, "New.txt"),
            ApprovalScope::file(&root, "./new.TXT"),
            "a file that does not exist yet is one file in any letter case"
        );
    }

    /// A workspace with `a.txt`, plus a directory outside it.
    fn workspace() -> (tempfile::TempDir, PathBuf, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(dir.path()).expect("canonical");
        std::fs::write(root.join("a.txt"), "x").expect("write");
        let outside = tempfile::tempdir().expect("outside");
        (dir, root, outside)
    }

    #[test]
    fn a_task_answer_covers_one_file_or_one_exact_command() {
        let (_dir, root, _outside) = workspace();
        let mut approvals = TaskApprovals::default();
        let file = |path: &str| ApprovalScope::file(&root, path).expect("inside");
        let command = |line: &str| ApprovalScope::command(line).expect("splits");
        assert!(!approvals.covers(&file("a.txt")));
        approvals.approve(file("a.txt"));
        approvals.approve(command("git status"));
        let absolute = root.join("a.txt");
        for same in ["a.txt", "./a.txt", "sub/../a.txt", "A.TXT"] {
            assert!(approvals.covers(&file(same)), "{same}");
        }
        assert!(approvals.covers(&file(&written(&absolute))));
        for other in ["b.txt", "a.txt.bak", "sub/a.txt"] {
            assert!(!approvals.covers(&file(other)), "{other}");
        }
        assert!(approvals.covers(&command("git  status")));
        assert!(approvals.covers(&command("\"git\" status")));
        for other in [
            "git status -s",
            "git",
            "git diff",
            "cargo test",
            "GIT status",
        ] {
            assert!(!approvals.covers(&command(other)), "{other}");
        }
        assert_eq!(ApprovalScope::command("git status; id"), None);
        assert_eq!(ApprovalScope::file(&root, "../x.txt"), None);
        assert_eq!(ApprovalScope::file(Path::new("/no/such/root"), "a"), None);
    }

    #[test]
    fn links_that_escape_the_root_are_not_covered() {
        use crate::test_support::{file_symlink, junction};
        let (_dir, root, outside) = workspace();
        let outside_dir = std::fs::canonicalize(outside.path()).expect("canonical");
        std::fs::create_dir(outside_dir.join("deep")).expect("mkdir");
        std::fs::create_dir(outside_dir.join("gone")).expect("mkdir");
        std::fs::create_dir(root.join("src")).expect("mkdir");
        junction(&root.join("escape"), &outside_dir);
        junction(&root.join("deep_link"), &outside_dir.join("deep"));
        junction(&root.join("dangling"), &outside_dir.join("gone"));
        std::fs::remove_dir(outside_dir.join("gone")).expect("rmdir");
        junction(&root.join("inner"), &root.join("src"));
        for escaping in [
            "escape/x.txt",
            "escape/new/dir/x.txt",
            "./escape/../escape/x.txt",
            "deep_link/x.txt",
            "deep_link/../escape/x.txt",
            "new/../escape/file.txt",
            "new/deeper/../../escape/file.txt",
            "escape\\x.txt",
            "dangling",
            "dangling/x.txt",
        ] {
            assert_eq!(ApprovalScope::file(&root, escaping), None, "{escaping}");
        }
        // Windows applies `..` to the text of a path before it follows a
        // link, so this names `a.txt` in the root and nothing outside.
        assert_eq!(
            resolve_path(&root, "deep_link/../a.txt"),
            Some(root.join("a.txt"))
        );
        assert_eq!(
            ApprovalScope::file(&root, "inner/b.txt"),
            ApprovalScope::file(&root, "src/b.txt"),
            "a link inside the project names the file it points at"
        );
        let made = file_symlink(&root.join("out_file"), &outside_dir.join("gone.txt"))
            && file_symlink(&root.join("in_file"), &root.join("a.txt"));
        if crate::test_support::links_must_work() {
            assert!(made, "this machine must be able to create symbolic links");
        }
        if made {
            assert_eq!(ApprovalScope::file(&root, "out_file"), None);
            assert_eq!(
                ApprovalScope::file(&root, "in_file"),
                ApprovalScope::file(&root, "a.txt")
            );
        } else {
            println!("skipped: this user may not create symbolic links; the junctions ran");
        }
    }
}
