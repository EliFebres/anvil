//! Who is asked before a tool call runs, and what a command must look
//! like under the shell allowlist.
//!
//! The rules are fixed, not configured: a tool that only reads runs; a
//! tool that writes a file or starts a program (`write_file`, `edit_file`,
//! `shell`) asks a person every time. The only answer that is remembered
//! is "for the rest of this session", kept in memory
//! ([`SessionApprovals`]). Nothing here writes to disk.
//!
//! [`ShellAllowlist`] holds the policy's `[shell] allow` patterns. A
//! command is refused before anyone is asked unless it is one program
//! with plain arguments that matches a pattern.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use anvil_types::shell::{CommandPattern, network_or_install, split_command};
use thiserror::Error;

/// Why an allowlist or an approval could not be used.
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
    /// A tool name given to approve a tool is unusable.
    #[error("invalid tool name `{name}`: {reason}")]
    InvalidToolName {
        /// The name as given.
        name: String,
        /// Why it is invalid.
        reason: &'static str,
    },
    /// The workspace root of an approval cannot be resolved on disk.
    #[error("cannot resolve the workspace root {path}: {detail}")]
    UnresolvableRoot {
        /// The root as given.
        path: PathBuf,
        /// The I/O error text.
        detail: String,
    },
}

/// Where a permission decision came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionSource {
    /// The shell allowlist and its argument checks refused the command.
    BlockedList,
    /// An approval given earlier in the session.
    SessionApproval,
    /// A person answered a prompt.
    Prompt,
    /// Nobody could be asked, so the prompt answered `no`.
    Unattended,
}

impl DecisionSource {
    /// The name session logs use.
    ///
    /// # Returns
    ///
    /// `blocked_list`, `session_approval`, `prompt` or `unattended`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::BlockedList => "blocked_list",
            Self::SessionApproval => "session_approval",
            Self::Prompt => "prompt",
            Self::Unattended => "unattended",
        }
    }
}

/// The commands the `shell` tool may start: the policy's `[shell] allow`.
#[derive(Debug, Clone)]
pub struct ShellAllowlist {
    /// The patterns; a command must match one of them.
    patterns: Vec<CommandPattern>,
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
        Ok(Self { patterns })
    }

    /// The patterns as text.
    ///
    /// # Returns
    ///
    /// One entry per pattern, such as `cargo test *`.
    pub fn patterns(&self) -> Vec<String> {
        self.patterns.iter().map(CommandPattern::text).collect()
    }

    /// Splits a command and checks it against the allowlist.
    ///
    /// The command is split by the conservative parser
    /// ([`anvil_types::shell::split_command`]): anything that chains,
    /// redirects, substitutes or groups commands is refused, because it
    /// would run a second program. The program must be named as found on
    /// `PATH`, not by a path, and the words must match a pattern. A
    /// program that fetches from the network, installs software or raises
    /// privileges ([`anvil_types::shell::network_or_install`]) is refused
    /// unless a matching pattern names it, so `git *` does not allow `git
    /// push` and `pip *` does not allow `pip install`. Last, the arguments
    /// are checked ([`super::shell::argument_refusal`]).
    ///
    /// # Arguments
    ///
    /// * `root` - The project root, canonical.
    /// * `command` - The command line.
    ///
    /// # Returns
    ///
    /// The argument vector to start, the program first.
    ///
    /// # Errors
    ///
    /// The reason the command is refused, for the model.
    pub fn checked(&self, root: &Path, command: &str) -> Result<Vec<String>, String> {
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
                "`{command}` is not one of the commands the policy's [shell] allow lists ({})",
                self.patterns().join(", ")
            ));
        }
        if let Some(refusal) = network_or_install(&argv)
            && !matching.iter().any(|pattern| pattern.names(&refusal.words))
        {
            return Err(format!(
                "`{}` is refused ({}): it runs only when a pattern in the policy's [shell] allow names `{}`",
                refusal.phrase(),
                refusal.category,
                refusal.phrase()
            ));
        }
        if let Some(reason) = super::shell::argument_refusal(root, &argv) {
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
    /// Run it and stop asking about this tool for the rest of the session,
    /// within the workspace root for path tools.
    Session,
}

/// Tools the user approved for this session, held in memory only.
///
/// The registry holds its lock while prompting, so two calls never ask at
/// once and the second sees the first one's `session` answer. An approval
/// given at a prompt is bound to the workspace root it was given in.
#[derive(Debug, Clone, Default)]
pub struct SessionApprovals {
    /// Approved at a prompt, with the canonical workspace roots each tool
    /// was approved in.
    session: BTreeMap<String, BTreeSet<PathBuf>>,
}

impl SessionApprovals {
    /// Records a `session` answer for a tool in one workspace root.
    ///
    /// # Arguments
    ///
    /// * `tool` - The tool name.
    /// * `root` - The workspace root the call ran in.
    ///
    /// # Errors
    ///
    /// [`PermissionError::InvalidToolName`] for an invalid name, or
    /// [`PermissionError::UnresolvableRoot`] when the root cannot be
    /// resolved on disk. Nothing is recorded in either case.
    pub fn approve(&mut self, tool: &str, root: &Path) -> Result<(), PermissionError> {
        validate_tool_name(tool)?;
        let root =
            std::fs::canonicalize(root).map_err(|error| PermissionError::UnresolvableRoot {
                path: root.to_path_buf(),
                detail: error.to_string(),
            })?;
        self.session
            .entry(tool.to_owned())
            .or_default()
            .insert(root);
        Ok(())
    }

    /// Whether an existing approval covers the call, so no prompt is needed.
    ///
    /// An approval covers only calls in the root it was given in;
    /// for path tools the target must also resolve, following symlinks,
    /// to a location inside that root.
    ///
    /// # Arguments
    ///
    /// * `tool` - The tool name.
    /// * `target` - The call's path or command, if any.
    /// * `root` - The workspace root of this call.
    /// * `target_is_path` - Whether `target` is a file path to keep inside `root`.
    ///
    /// # Returns
    ///
    /// `true` when the call may run without asking.
    pub fn covers(
        &self,
        tool: &str,
        target: Option<&str>,
        root: &Path,
        target_is_path: bool,
    ) -> bool {
        let Some(roots) = self.session.get(tool) else {
            return false;
        };
        let Ok(root) = std::fs::canonicalize(root) else {
            return false;
        };
        if !roots.contains(&root) {
            return false;
        }
        if !target_is_path {
            return true;
        }
        target
            .and_then(|target| resolve_path(&root, target))
            .is_some_and(|resolved| resolved.starts_with(&root))
    }
}

/// Checks a tool name given to [`SessionApprovals`].
fn validate_tool_name(tool: &str) -> Result<(), PermissionError> {
    let reason = if tool.is_empty() {
        "it is empty"
    } else if tool.chars().any(char::is_whitespace) {
        "it contains whitespace"
    } else if tool.contains(':') {
        "it contains `:`"
    } else {
        return Ok(());
    };
    Err(PermissionError::InvalidToolName {
        name: tool.to_owned(),
        reason,
    })
}

/// Resolves `target` against `root` the way the file system will, so a
/// symlink cannot make an outside location look inside the root and a
/// different spelling of an existing directory (such as other letter case
/// on Windows) cannot make an inside location look outside.
///
/// Components are walked one at a time and every one is checked on disk:
/// an existing component is replaced by its canonical path (following
/// symlinks and taking the file system's own spelling) before the next
/// component (including `..`) is applied. A missing component is kept as
/// written, which keeps new files resolvable; a later `..` that walks back
/// out of it lands on a checked path again, so `new/../link` still follows
/// `link`.
///
/// # Arguments
///
/// * `root` - Directory relative targets resolve against; should be canonical.
/// * `target` - The path as the model wrote it.
///
/// # Returns
///
/// The resolved path, or `None` when it cannot be resolved safely (a
/// dangling or looping symlink, or an unreadable component).
pub fn resolve_path(root: &Path, target: &str) -> Option<PathBuf> {
    let mut resolved = PathBuf::new();
    for component in root.join(target).components() {
        match component {
            Component::Prefix(_) => resolved.push(component),
            Component::RootDir => {
                resolved.push(component);
                // On Windows this turns `C:\` into the `\\?\C:\` form that
                // a canonical root uses, so prefixes compare equal.
                resolved = std::fs::canonicalize(&resolved).unwrap_or(resolved);
            }
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            Component::Normal(name) => {
                resolved.push(name);
                match std::fs::symlink_metadata(&resolved) {
                    Ok(_) => {
                        resolved = std::fs::canonicalize(&resolved).ok()?;
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => return None,
                }
            }
        }
    }
    Some(resolved)
}

/// The scope a permission decision ended with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionScope {
    /// Allowed for this call only, at a prompt.
    Once,
    /// Allowed for the rest of the session: a `session` answer, or a
    /// session approval given earlier.
    Session,
    /// Refused by the user at a prompt.
    Deny,
    /// Refused by the shell allowlist before anyone was asked.
    Blocked,
}

/// One permission decision, without paths, commands or arguments.
///
/// | how it was decided              | `scope`   | `covered` |
/// |---------------------------------|-----------|-----------|
/// | prompt: yes                     | `Once`    | `false`   |
/// | prompt: session                 | `Session` | `false`   |
/// | prompt: no                      | `Deny`    | `false`   |
/// | session approval                | `Session` | `true`    |
/// | shell allowlist                 | `Blocked` | `false`   |
///
/// `covered` means a session approval let the call run without a prompt.
/// A tool that only reads is never asked about and is not reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionDecision {
    /// The tool name.
    pub tool: String,
    /// The scope the decision ended with.
    pub scope: DecisionScope,
    /// Whether an existing approval covered the call.
    pub covered: bool,
    /// Where the decision came from.
    pub source: DecisionSource,
}

/// Hears every permission decision. The CLI records them in the session log.
pub trait PermissionObserver: Send + Sync {
    /// Called once per decision.
    ///
    /// # Arguments
    ///
    /// * `decision` - What was decided.
    fn decided(&self, decision: &PermissionDecision);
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

    /// Who answers, for the log record of each answer. A wrapper
    /// forwards the inner prompt's source.
    ///
    /// # Returns
    ///
    /// [`DecisionSource::Prompt`] unless a prompt answers by itself.
    fn answer_source(&self) -> DecisionSource {
        DecisionSource::Prompt
    }
}

impl<P: PermissionPrompt + ?Sized> PermissionPrompt for std::sync::Arc<P> {
    fn ask(&self, request: &PermissionRequest) -> PromptAnswer {
        (**self).ask(request)
    }

    fn answer_source(&self) -> DecisionSource {
        (**self).answer_source()
    }
}

/// The prompt of a registry nobody can be asked through: it refuses every
/// call.
#[derive(Debug, Clone, Copy, Default)]
pub struct RefusePrompt;

impl PermissionPrompt for RefusePrompt {
    fn ask(&self, _request: &PermissionRequest) -> PromptAnswer {
        PromptAnswer::No
    }

    fn answer_source(&self) -> DecisionSource {
        DecisionSource::Unattended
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

    #[test]
    fn the_allowlist_lets_through_one_listed_command_with_plain_arguments() {
        let dir = tempfile::tempdir().expect("dir");
        let root = std::fs::canonicalize(dir.path()).expect("canonical");
        let list = allowlist(&["cargo *", "git status *", "git log *"]);
        for ok in [
            "cargo test -p anvil-core",
            "git status",
            "CARGO.EXE build",
            "\"git\" log -1",
        ] {
            assert!(list.checked(&root, ok).is_ok(), "{ok}");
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
        ] {
            let reason = list
                .checked(&root, bad)
                .expect_err(&format!("{bad} allowed"));
            assert!(reason.contains(why), "{bad}: {reason}");
        }
        assert!(
            ShellAllowlist::new(&[]).is_err(),
            "an empty list is no list"
        );
        assert!(
            ShellAllowlist::new(&["git *;".to_owned()]).is_err(),
            "a pattern with a metacharacter is invalid"
        );
        assert_eq!(list.patterns()[1], "git status *");
    }

    #[test]
    fn a_network_or_install_program_is_refused_under_a_broad_pattern() {
        let dir = tempfile::tempdir().expect("dir");
        let root = std::fs::canonicalize(dir.path()).expect("canonical");
        let broad = allowlist(&["git *", "pip *", "npm *", "cargo *", "python *"]);
        for (command, phrase) in [
            ("git push origin main", "git push"),
            ("git fetch", "git fetch"),
            ("git clone x", "git clone"),
            ("git remote add evil x", "git remote add"),
            ("pip install requests", "pip install"),
            ("python -m pip install requests", "pip install"),
            ("npm install left-pad", "npm install"),
            ("cargo install ripgrep", "cargo install"),
        ] {
            let reason = broad
                .checked(&root, command)
                .expect_err(&format!("{command} allowed"));
            assert!(reason.contains(phrase), "{command}: {reason}");
            assert!(reason.contains("names"), "{command}: {reason}");
        }
        for ok in ["pip list", "npm test", "cargo test", "python -m pytest"] {
            assert!(broad.checked(&root, ok).is_ok(), "{ok}");
        }
        let named = allowlist(&["pip install *", "curl *", "npm *"]);
        assert!(named.checked(&root, "pip install requests").is_ok());
        assert!(named.checked(&root, "curl https_example").is_ok());
        assert!(
            named.checked(&root, "npm install x").is_err(),
            "`npm *` does not name `npm install`"
        );
        assert!(
            allowlist(&["wget *"]).checked(&root, "curl x").is_err(),
            "curl is not on the list at all"
        );
        // git's own rules still refuse a remote subcommand a pattern names.
        let push = allowlist(&["git push *"]);
        let reason = push
            .checked(&root, "git push origin main")
            .expect_err("git never reaches a remote");
        assert!(reason.contains("git subcommand `push`"), "{reason}");
    }

    #[test]
    fn scripted_prompt_replays_then_declines() {
        let prompt = ScriptedPrompt::new(vec![PromptAnswer::Session]);
        let request = PermissionRequest {
            tool: "shell".to_owned(),
            target: Some("ls".to_owned()),
            arguments: serde_json::json!({"command": "ls"}),
        };
        assert_eq!(prompt.ask(&request), PromptAnswer::Session);
        assert_eq!(prompt.ask(&request), PromptAnswer::No);
        assert_eq!(prompt.requests().len(), 2);
        assert_eq!(
            StaticPrompt(PromptAnswer::Yes).ask(&request),
            PromptAnswer::Yes
        );
        assert_eq!(RefusePrompt.ask(&request), PromptAnswer::No);
        assert_eq!(RefusePrompt.answer_source(), DecisionSource::Unattended);
    }

    #[test]
    fn resolve_path_folds_spellings_of_one_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(dir.path()).expect("canonical");
        std::fs::create_dir(root.join("src")).expect("mkdir");
        std::fs::write(root.join("src").join("a.txt"), "x").expect("write");
        let expected = root.join("src").join("a.txt");
        let absolute = expected.to_str().expect("utf-8").to_owned();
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
    fn differently_capitalized_workspace_path_is_inside_the_root() {
        let dir = tempfile::tempdir().expect("tempdir");
        let base = std::fs::canonicalize(dir.path()).expect("canonical");
        let root = base.join("Repo");
        std::fs::create_dir(&root).expect("mkdir");
        let root = std::fs::canonicalize(&root).expect("canonical root");
        std::fs::write(root.join("file.txt"), "x").expect("write");
        let mut approvals = SessionApprovals::default();
        approvals.approve("edit_file", &root).expect("approve");
        let lowered = base.join("repo");
        let existing = lowered.join("file.txt");
        let existing = existing.to_str().expect("utf-8");
        let missing = lowered.join("new.txt");
        let missing = missing.to_str().expect("utf-8");
        assert_eq!(
            resolve_path(&root, existing),
            Some(root.join("file.txt")),
            "takes the file system's spelling"
        );
        assert!(approvals.covers("edit_file", Some(existing), &root, true));
        assert!(approvals.covers("edit_file", Some(missing), &root, true));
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
    fn session_approval_covers_only_targets_inside_the_root() {
        let (_dir, root, _outside) = workspace();
        let mut approvals = SessionApprovals::default();
        assert!(!approvals.covers("edit_file", Some("a.txt"), &root, true));
        approvals.approve("edit_file", &root).expect("approve");
        let absolute = root.join("c.txt");
        assert!(approvals.covers("edit_file", Some("a.txt"), &root, true));
        assert!(approvals.covers("edit_file", Some("./src/b.txt"), &root, true));
        assert!(approvals.covers("edit_file", absolute.to_str(), &root, true));
        assert!(!approvals.covers("edit_file", Some("../x.txt"), &root, true));
        assert!(!approvals.covers("edit_file", Some("/etc/hosts"), &root, true));
        let sibling = format!("{}-sibling/a", root.display());
        assert!(!approvals.covers("edit_file", Some(&sibling), &root, true));
        assert!(!approvals.covers("edit_file", None, &root, true));
        assert!(!approvals.covers("write_file", Some("a.txt"), &root, true));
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
        // A file link needs a privilege a junction does not; where it cannot
        // be made, the junctions carry the guarantee.
        let file_links = file_symlink(&root.join("out_file"), &outside_dir.join("gone.txt"))
            && file_symlink(&root.join("in_file"), &root.join("a.txt"));
        let mut approvals = SessionApprovals::default();
        approvals.approve("edit_file", &root).expect("approve");
        for escaping in [
            "escape/x.txt",
            "escape/new/dir/x.txt",
            "./escape/../escape/x.txt",
            "deep_link/x.txt",
            "deep_link/../escape/x.txt",
            "new/../escape/file.txt",
            "new/deeper/../../escape/file.txt",
            r"escape\x.txt",
            "dangling",
            "dangling/x.txt",
        ] {
            assert!(
                !approvals.covers("edit_file", Some(escaping), &root, true),
                "{escaping}"
            );
        }
        // Windows applies `..` to the text of a path before it follows a
        // link, so this names `a.txt` in the root and nothing outside.
        assert_eq!(
            resolve_path(&root, "deep_link/../a.txt"),
            Some(root.join("a.txt"))
        );
        assert!(approvals.covers("edit_file", Some("inner/b.txt"), &root, true));
        assert!(approvals.covers("edit_file", Some("./inner/b.txt"), &root, true));
        if file_links {
            assert!(!approvals.covers("edit_file", Some("out_file"), &root, true));
            assert!(approvals.covers("edit_file", Some("in_file"), &root, true));
        }
    }

    #[test]
    fn session_approval_is_bound_to_the_root_it_was_given_in() {
        let (_dir, root, other) = workspace();
        let mut approvals = SessionApprovals::default();
        approvals.approve("shell", &root).expect("approve");
        assert!(approvals.covers("shell", Some("ls"), &root, false));
        assert!(!approvals.covers("shell", Some("ls"), other.path(), false));
        assert!(!approvals.covers("shell", Some("ls"), Path::new("/no/such/root"), false));
    }

    #[test]
    fn invalid_tool_names_are_rejected_at_both_boundaries() {
        let (_dir, root, _outside) = workspace();
        for bad in ["", " ", "edit file", " edit_file", "shell:cargo *"] {
            let mut approvals = SessionApprovals::default();
            assert!(
                matches!(
                    approvals.approve(bad, &root),
                    Err(PermissionError::InvalidToolName { .. })
                ),
                "{bad:?}"
            );
            assert!(!approvals.covers(bad, None, &root, false));
        }
        let mut approvals = SessionApprovals::default();
        let error = approvals.approve("", &root).expect_err("empty");
        assert_eq!(error.to_string(), "invalid tool name ``: it is empty");
        let mut approvals = SessionApprovals::default();
        assert!(matches!(
            approvals.approve("edit_file", Path::new("/no/such/root")),
            Err(PermissionError::UnresolvableRoot { .. })
        ));
    }
}
