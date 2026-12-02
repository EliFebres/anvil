//! Every git command anvil runs in the user's project, with the settings
//! that stop the repository from choosing a program for git to run.
//!
//! anvil runs git in the project only when the policy's shell allowlist
//! lets the model run a git command. Like every other program anvil
//! starts, git begins with a cleared environment: the variables of
//! [`anvil_types::child_env`] (search path, the user's folders, temp, what
//! Windows needs) and nothing else. The API key and other tokens never
//! reach it, nor does any `GIT_` variable: not `GIT_DIR` or
//! `GIT_SSH_COMMAND`, which would change what git does, and not the
//! identity and config-location variables either. git finds the user's
//! own config, and with it the commit identity, through the user's
//! profile folder. The repository's own config (`.git/config`, the files
//! it includes, and `config.worktree`) is not the user's, so every call
//! made through [`allowlisted`]:
//!
//! - runs no hooks (`core.hooksPath` points at a folder that cannot exist)
//!   and no file system monitor (`core.fsmonitor=false`);
//! - never starts a pager (`--no-pager`) or an editor (`core.editor=:` and
//!   `sequence.editor=:`, which git treats as "no editor");
//! - may not contact a remote (`protocol.allow=never`), so
//!   `core.sshCommand`, credential helpers and proxies never run;
//! - never starts a signing program: `log.showSignature` is off and every
//!   `gpg.*.program` names [`NO_SIGNING_PROGRAM`], which cannot exist, so
//!   a signature check git is asked for anyway fails without starting one;
//! - refuses to start when the repository's own config names a filter or
//!   a signing program, which no command-line setting can switch off.
//!
//! A setting given with `-c` beats every config file, so the repository
//! cannot undo these. Diffs also pass [`NO_DIFF_PROGRAMS`]. Aliases need
//! nothing: git never lets an alias replace a built-in command, and anvil
//! runs built-in commands only.
//!
//! An allowlisted git also does not print a file the file tools refuse to
//! read. The subcommands that print file contents ([`CONTENT_SUBCOMMANDS`])
//! get an exclude pathspec for every such name, and no argument may name a
//! file or folder object directly ([`GitError::FileObject`]), because an
//! object's name says nothing about the file it came from. A secret that
//! was committed under a name the secret list does not know is ordinary
//! content.

use std::io::Write as _;

use std::path::Path;
use std::process::Command;

use anvil_types::child_env;
use thiserror::Error;

/// Options given before every git command anvil runs in a project.
pub const SAFE_ARGS: &[&str] = &[
    "--no-pager",
    // A command that only reads, such as `git status` or `git diff`,
    // would otherwise rewrite `.git/index` to refresh it.
    "--no-optional-locks",
    "-c",
    "diff.autoRefreshIndex=false",
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "core.fsmonitor=false",
    "-c",
    "core.editor=:",
    "-c",
    "sequence.editor=:",
    "-c",
    "protocol.allow=never",
    // A repository's or a user's config may not make git print the files
    // of a submodule, which the exclude pathspecs do not reach.
    "-c",
    "diff.submodule=short",
    "-c",
    "submodule.recurse=false",
    "-c",
    "log.showSignature=false",
    "-c",
    "gpg.program=/dev/null/anvil-starts-no-signing-program",
    "-c",
    "gpg.ssh.program=/dev/null/anvil-starts-no-signing-program",
    "-c",
    "gpg.x509.program=/dev/null/anvil-starts-no-signing-program",
];

/// The program git is told to sign and check signatures with. Nothing can
/// lie below `/dev/null`, so git fails to start it and does not fall back
/// to another.
pub const NO_SIGNING_PROGRAM: &str = "/dev/null/anvil-starts-no-signing-program";

/// Subcommands that print the contents of files chosen by pathspec; an
/// allowlisted call gets an exclude pathspec for every file the file
/// tools refuse to read, after a `--`.
pub const CONTENT_SUBCOMMANDS: [&str; 4] = ["diff", "log", "show", "grep"];

/// The pathspec magic that takes matching files out, with `*` kept inside
/// one name, `**` for any number of folders, and letter case ignored.
const EXCLUDE: &str = ":(exclude,glob,icase)";

/// Diff options that stop git from running an external diff program or a
/// text conversion program.
pub const NO_DIFF_PROGRAMS: &[&str] = &["--no-ext-diff", "--no-textconv"];

/// Config keys an allowlisted git command refuses when the repository's
/// own config sets them: the keys whose value git runs as a program and
/// that [`SAFE_ARGS`] cannot turn off (clean and smudge filters, commit
/// signing programs), aliases, the diff, merge and credential programs,
/// and the settings that move git's work tree. The next allowlisted git
/// call would otherwise run the program or write outside the workspace.
/// git lowercases section and key names before matching.
const ALLOWLIST_KEYS: &str = r"^(filter\..+\.(clean|smudge|process)|gpg\.(.+\.)?program|alias\..+|diff\.external|diff\..+\.(textconv|command)|merge\..+\.driver|(diff|merge)tool\..+\.(cmd|path)|credential\..+|core\.(askpass|alternaterefscommand|worktree|gitproxy|sshcommand)|interactive\.difffilter|submodule\..+\.update)$";

/// Subcommands that show diffs; an allowlisted call gets
/// [`NO_DIFF_PROGRAMS`] right after the subcommand.
const DIFF_SUBCOMMANDS: [&str; 8] = [
    "diff",
    "log",
    "show",
    "whatchanged",
    "format-patch",
    "diff-tree",
    "diff-index",
    "diff-files",
];

/// Subcommands that convert text by default but take no external diff
/// option; an allowlisted call gets `--no-textconv`.
const TEXTCONV_SUBCOMMANDS: [&str; 2] = ["blame", "annotate"];

/// Why anvil did not run git.
#[derive(Debug, Error)]
pub enum GitError {
    /// git could not be started.
    #[error("cannot run git: {0}")]
    Spawn(#[from] std::io::Error),
    /// git could not report the repository's config.
    #[error("cannot read the repository's git config: {0}")]
    Config(String),
    /// The repository's own config names a program git would run.
    #[error(
        "this repository's own git config names programs anvil will not let git run ({}); remove them from .git/config to let anvil use git here",
        keys.join(", ")
    )]
    RepositoryProgram {
        /// The config keys, as git names them.
        keys: Vec<String>,
    },
    /// An allowlisted command names an alias, which can run any program.
    #[error(
        "`git {name}` runs an alias from git's config; under a shell allowlist git runs built-in commands only"
    )]
    Alias {
        /// The alias name, as git stores it.
        name: String,
    },
    /// git could not say what the arguments of a command name.
    #[error("cannot ask git what the arguments name, so the command does not run: {0}")]
    Objects(String),
    /// An argument names a file's or a folder's object by itself.
    #[error(
        "`{word}` names a file or folder object directly, which is refused under the shell allowlist: an object's name does not say which file it is. Name a commit, or a file by its path (`git show HEAD:src/lib.rs`)"
    )]
    FileObject {
        /// The argument as written.
        word: String,
    },
    /// A path was given where git now reads a revision.
    #[error(
        "`{word}` is not a revision. If it is a path, write it after `--`, as in `git {subcommand} -- {word}`: under the shell allowlist `git {subcommand}` reads paths only there"
    )]
    PathBeforeSeparator {
        /// The subcommand.
        subcommand: String,
        /// The argument as written.
        word: String,
    },
}

/// The git command a shell allowlist lets the model run: git with
/// [`SAFE_ARGS`] and a cleared environment, after these checks, because
/// the model chose the arguments: the repository's own config may not set
/// any key of [`ALLOWLIST_KEYS`], the subcommand may not be an alias from
/// any config file, and diff subcommands get [`NO_DIFF_PROGRAMS`].
///
/// No argument may name a blob or a tree by itself, and a subcommand of
/// [`CONTENT_SUBCOMMANDS`] gets `excluded` as exclude pathspecs after a
/// `--`, with `.` before them when the command names no path, so it reads
/// paths only after `--`.
///
/// The caller has already refused options before the subcommand and the
/// options that write files or run programs
/// (`crate::tools::shell::argument_refusal`).
///
/// # Arguments
///
/// * `program` - The git program to start, as
///   `crate::tools::shell::resolve_program` found it on `PATH`.
/// * `cwd` - The folder git runs in, the project root.
/// * `args` - The model's arguments after `git`.
/// * `excluded` - Globs from the project root for every file the file
///   tools refuse to read
///   (`crate::tools::workspace::Workspace::refused_globs`).
///
/// # Returns
///
/// The command, ready to run.
///
/// # Errors
///
/// [`GitError::RepositoryProgram`] when the repository's own config sets
/// a refused key, [`GitError::Alias`] when the subcommand is an alias,
/// [`GitError::FileObject`] when an argument names a blob or a tree,
/// [`GitError::PathBeforeSeparator`] for a path before `--`,
/// [`GitError::Spawn`], [`GitError::Config`] or [`GitError::Objects`]
/// when git cannot be asked.
pub fn allowlisted(
    program: &Path,
    cwd: &Path,
    args: &[String],
    excluded: &[String],
) -> Result<Command, GitError> {
    let keys = repository_keys_matching(program, cwd, ALLOWLIST_KEYS)?;
    if !keys.is_empty() {
        return Err(GitError::RepositoryProgram { keys });
    }
    if let Some(subcommand) = args.iter().find(|arg| !arg.starts_with('-')) {
        let output = safe_git(program, cwd)
            .args(["config", "--name-only", "--get-regexp", r"^alias\."])
            .output()?;
        if !matches!(output.status.code(), Some(0 | 1)) {
            return Err(GitError::Config(
                String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            ));
        }
        if let Some(name) = alias_named(&String::from_utf8_lossy(&output.stdout), subcommand) {
            return Err(GitError::Alias { name });
        }
    }
    refuse_file_objects(program, cwd, args)?;
    let mut git = safe_git(program, cwd);
    git.args(with_excludes(allowlisted_args(args), excluded));
    Ok(git)
}

/// The arguments with the exclude pathspecs appended, when the subcommand
/// prints file contents. A glob covers the name itself and, with `/**`,
/// everything below a folder of that name.
fn with_excludes(mut args: Vec<String>, excluded: &[String]) -> Vec<String> {
    let prints_contents = args
        .iter()
        .find(|arg| !arg.starts_with('-'))
        .is_some_and(|subcommand| CONTENT_SUBCOMMANDS.contains(&subcommand.as_str()));
    if !prints_contents {
        return args;
    }
    match args.iter().position(|arg| arg == "--") {
        None => args.extend(["--".to_owned(), ".".to_owned()]),
        // git needs a path to take the excluded ones out of.
        Some(index) if index + 1 == args.len() => args.push(".".to_owned()),
        Some(_) => {}
    }
    for glob in excluded {
        args.push(format!("{EXCLUDE}{glob}"));
        args.push(format!("{EXCLUDE}{glob}/**"));
    }
    args
}

/// The words of a git command that could each name an object: every word
/// after the subcommand and before `--` that is not an option, the value
/// of an option written with `=`, and both ends of a range. A word with a
/// `:` is a revision with a path, whose path the argument check judged.
fn revision_words(args: &[String]) -> Vec<&str> {
    let after_subcommand = args
        .iter()
        .skip_while(|arg| arg.starts_with('-'))
        .skip(1)
        .take_while(|arg| arg.as_str() != "--");
    after_subcommand
        .filter_map(|arg| match arg.strip_prefix('-') {
            Some(option) => option.split_once('=').map(|(_, value)| value),
            None => Some(arg.as_str()),
        })
        .flat_map(|word| word.split(".."))
        .map(|word| word.trim_start_matches('.'))
        .filter(|word| !word.is_empty() && !word.contains(':'))
        .collect()
}

/// Refuses a command whose argument names a blob or a tree by itself, and
/// one that gives a path where only a revision is read.
///
/// # Errors
///
/// [`GitError::FileObject`], [`GitError::PathBeforeSeparator`], or
/// [`GitError::Objects`] and [`GitError::Spawn`] when git cannot say what
/// the words name.
fn refuse_file_objects(program: &Path, cwd: &Path, args: &[String]) -> Result<(), GitError> {
    let words = revision_words(args);
    if words.is_empty() {
        return Ok(());
    }
    let types = object_types(program, cwd, &words)?;
    if let Some((word, _)) = words
        .iter()
        .zip(&types)
        .find(|(_, kind)| matches!(kind.as_str(), "blob" | "tree"))
    {
        return Err(GitError::FileObject {
            word: (*word).to_owned(),
        });
    }
    let subcommand = args.iter().find(|arg| !arg.starts_with('-'));
    let Some(subcommand) = subcommand.filter(|name| CONTENT_SUBCOMMANDS.contains(&name.as_str()))
    else {
        return Ok(());
    };
    // `git grep` reads its first word as the text to search for.
    if subcommand == "grep" || args.iter().any(|arg| arg == "--") {
        return Ok(());
    }
    let path = words.iter().zip(&types).find(|(word, kind)| {
        !matches!(kind.as_str(), "commit" | "tag")
            && args.iter().any(|arg| arg == *word)
            && std::fs::symlink_metadata(cwd.join(word)).is_ok()
    });
    match path {
        Some((word, _)) => Err(GitError::PathBeforeSeparator {
            subcommand: subcommand.clone(),
            word: (*word).to_owned(),
        }),
        None => Ok(()),
    }
}

/// What each word names in the repository: `commit`, `tag`, `blob` or
/// `tree`, with a tag followed to what it points at, or another text for
/// a word that names no object. One git call answers for all of them, and
/// the words reach it on standard input, where none can be read as an
/// option.
fn object_types(program: &Path, cwd: &Path, words: &[&str]) -> Result<Vec<String>, GitError> {
    let mut child = safe_git(program, cwd)
        .args(["cat-file", "--batch-check=%(objecttype)"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    if let Some(mut input) = child.stdin.take() {
        for word in words {
            // `^{}` follows a tag to the object it points at.
            writeln!(input, "{word}^{{}}")?;
        }
    }
    let output = child.wait_with_output()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let types: Vec<String> = text.lines().map(str::to_owned).collect();
    if !output.status.success() || types.len() != words.len() {
        return Err(GitError::Objects(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ));
    }
    Ok(types)
}

/// The model's git arguments with the diff programs turned off: after a
/// subcommand of [`DIFF_SUBCOMMANDS`] come [`NO_DIFF_PROGRAMS`], after one
/// of [`TEXTCONV_SUBCOMMANDS`] comes `--no-textconv`.
///
/// # Arguments
///
/// * `args` - The arguments after `git`.
///
/// # Returns
///
/// The arguments to pass after [`SAFE_ARGS`].
pub fn allowlisted_args(args: &[String]) -> Vec<String> {
    let mut out = args.to_vec();
    if let Some(index) = args.iter().position(|arg| !arg.starts_with('-')) {
        let subcommand = args[index].as_str();
        let extra: &[&str] = if DIFF_SUBCOMMANDS.contains(&subcommand) {
            NO_DIFF_PROGRAMS
        } else if TEXTCONV_SUBCOMMANDS.contains(&subcommand) {
            &["--no-textconv"]
        } else {
            &[]
        };
        for (offset, option) in extra.iter().enumerate() {
            out.insert(index + 1 + offset, (*option).to_owned());
        }
    }
    out
}

/// The repository-scope keys in `cwd`'s git config that match `regex`.
fn repository_keys_matching(
    program: &Path,
    cwd: &Path,
    regex: &str,
) -> Result<Vec<String>, GitError> {
    let output = safe_git(program, cwd)
        .args([
            "config",
            "--show-scope",
            "--name-only",
            "--get-regexp",
            regex,
        ])
        .output()?;
    // git config exits with 1 when no key matches.
    if !matches!(output.status.code(), Some(0 | 1)) {
        return Err(GitError::Config(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ));
    }
    Ok(repository_keys(&String::from_utf8_lossy(&output.stdout)))
}

/// The alias in a `git config --name-only` listing of `alias.*` keys that
/// `subcommand` would run; git compares alias names without regard to case.
fn alias_named(listing: &str, subcommand: &str) -> Option<String> {
    listing
        .lines()
        .filter_map(|line| line.trim().strip_prefix("alias."))
        .find(|name| name.eq_ignore_ascii_case(subcommand))
        .map(str::to_owned)
}

/// A git command for test fixtures, with [`SAFE_ARGS`] and the cleared
/// environment. It starts in the system temp folder; a test moves it.
#[cfg(test)]
pub(crate) fn standalone() -> Command {
    safe_git(Path::new(GIT), &std::env::temp_dir())
}

/// Whether git can be started, for a test that needs a real repository.
/// On CI (the `CI` variable is set) git must be there, so a missing git
/// fails the test; elsewhere the test is skipped and a line says so.
///
/// # Panics
///
/// On CI when git cannot be started.
#[cfg(test)]
pub(crate) fn available_for_test() -> bool {
    let found = standalone()
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success());
    assert!(
        found || !crate::test_support::links_must_work(),
        "git cannot be started; on CI every test that needs git must run"
    );
    if !found {
        println!("skipped: git is not installed");
    }
    found
}

/// The git on the search path, for tests.
#[cfg(test)]
pub(crate) const GIT: &str = "git";

/// The git program `program` with [`SAFE_ARGS`], run in `cwd` with a
/// cleared environment refilled from [`child_env::vars`] and nothing else.
fn safe_git(program: &Path, cwd: &Path) -> Command {
    let mut command = Command::new(program);
    command
        .args(SAFE_ARGS)
        .current_dir(cwd)
        .env_clear()
        .envs(child_env::vars());
    command
}

/// The keys in a `git config --show-scope --name-only` listing that come
/// from the repository's own config rather than the user's or the system's.
///
/// # Arguments
///
/// * `listing` - Lines of `<scope>\t<key>`.
///
/// # Returns
///
/// The keys whose scope is `local` or `worktree`. Files a repository config
/// includes report the scope of the file that includes them.
pub fn repository_keys(listing: &str) -> Vec<String> {
    listing
        .lines()
        .filter_map(|line| {
            let (scope, key) = line.split_once('\t')?;
            matches!(scope, "local" | "worktree").then(|| key.to_owned())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// The variable that makes a re-run of this test binary print what git
    /// passes on to a program it starts.
    const GIT_ENV_PROBE: &str = "ANVIL_TEST_GIT_ENV_PROBE";

    #[test]
    fn git_helpers_start_from_a_cleared_environment() {
        let dir = tempfile::tempdir().expect("dir");
        if std::env::var_os(GIT_ENV_PROBE).is_some() {
            let output = safe_git(Path::new(GIT), dir.path())
                .args(["-c", "alias.anvil-probe=!env", "anvil-probe"])
                .output()
                .expect("git runs");
            let text = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success(), "{text}");
            for value in [
                "probe-openai-value",
                "probe-github-value",
                "probe-ssh-value",
                "probe-author-value",
                "probe-committer-value",
                "probe-global-config-value",
                "probe-system-config-value",
                "probe-nosystem-value",
            ] {
                assert!(!text.contains(value), "{value} reached git:\n{text}");
            }
            return;
        }
        if !crate::git::available_for_test() {
            return;
        }
        let exe = std::env::current_exe().expect("test binary");
        let output = std::process::Command::new(exe)
            .args([
                "--exact",
                "git::tests::git_helpers_start_from_a_cleared_environment",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(GIT_ENV_PROBE, "1")
            .env("OPENAI_API_KEY", "probe-openai-value")
            .env("GITHUB_TOKEN", "probe-github-value")
            .env("GIT_SSH_COMMAND", "probe-ssh-value")
            .env("GIT_AUTHOR_NAME", "probe-author-value")
            .env("GIT_COMMITTER_EMAIL", "probe-committer-value")
            .env("GIT_CONFIG_GLOBAL", "probe-global-config-value")
            .env("GIT_CONFIG_SYSTEM", "probe-system-config-value")
            .env("GIT_CONFIG_NOSYSTEM", "probe-nosystem-value")
            .output()
            .expect("re-runs the test binary");
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{text}");
        assert!(text.contains("1 passed"), "the probe ran: {text}");
    }

    #[test]
    fn only_the_repository_scopes_count() {
        let listing = "system\tfilter.lfs.clean\nglobal\tgpg.program\nlocal\tfilter.x.clean\nworktree\tgpg.ssh.program\ncommand\tfilter.y.smudge\n";
        assert_eq!(
            repository_keys(listing),
            vec!["filter.x.clean".to_owned(), "gpg.ssh.program".to_owned()]
        );
        assert!(repository_keys("").is_empty());
    }

    /// Runs plain git for test setup; `false` when git is unavailable.
    fn setup(dir: &Path, args: &[&str]) -> bool {
        Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .current_dir(dir)
            .output()
            .is_ok_and(|output| output.status.success())
    }

    /// A repository with one commit and its own commit identity, or
    /// `None` without git, which fails the test on CI.
    fn repository() -> Option<tempfile::TempDir> {
        if !crate::git::available_for_test() {
            return None;
        }
        let dir = tempfile::tempdir().expect("tempdir");
        assert!(setup(dir.path(), &["init", "-q"]), "git init");
        set_local(dir.path(), "user.name", "t");
        set_local(dir.path(), "user.email", "t@example.com");
        std::fs::write(dir.path().join("a.txt"), "one\n").expect("write");
        assert!(setup(dir.path(), &["add", "a.txt"]));
        assert!(setup(dir.path(), &["commit", "-q", "-m", "init"]));
        Some(dir)
    }

    /// A shell command that creates `marker`, quoted for git's shell.
    fn touch(marker: &Path) -> String {
        format!("touch \"{}\"", marker.to_string_lossy().replace('\\', "/"))
    }

    /// Sets a key in the repository's own config.
    fn set_local(dir: &Path, key: &str, value: &str) {
        assert!(setup(dir, &["config", "--local", key, value]), "{key}");
    }

    /// Runs one git command with the safe settings alone, without the
    /// checks of the repository's config, and says whether it succeeded.
    fn run(dir: &Path, args: &[&str]) -> bool {
        safe_git(Path::new(GIT), dir)
            .args(args)
            .output()
            .is_ok_and(|output| output.status.success())
    }

    fn words(list: &[&str]) -> Vec<String> {
        list.iter().map(|word| (*word).to_owned()).collect()
    }

    /// Runs one git command the way the `shell` tool does, through
    /// [`allowlisted`], and says whether it succeeded.
    fn run_allowlisted(dir: &Path, args: &[&str]) -> bool {
        allowlisted(Path::new(GIT), dir, &words(args), &[])
            .expect("no repository programs")
            .output()
            .is_ok_and(|output| output.status.success())
    }

    #[test]
    fn a_content_subcommand_gets_the_exclude_pathspecs_after_a_separator() {
        let excluded = ["**/.env".to_owned()];
        let args = |list: &[&str]| with_excludes(words(list), &excluded);
        let tail = [
            ":(exclude,glob,icase)**/.env",
            ":(exclude,glob,icase)**/.env/**",
        ];
        assert_eq!(args(&["diff"]), [&["diff", "--", "."][..], &tail].concat());
        assert_eq!(
            args(&["log", "-p", "--"]),
            [&["log", "-p", "--", "."][..], &tail].concat()
        );
        assert_eq!(
            args(&["show", "HEAD", "--", "src"]),
            [&["show", "HEAD", "--", "src"][..], &tail].concat()
        );
        assert_eq!(
            args(&["--no-pager", "grep", "x"]),
            [&["--no-pager", "grep", "x", "--", "."][..], &tail].concat()
        );
        for other in [&["status"][..], &["add", "a.txt"], &["--version"]] {
            assert_eq!(args(other), words(other), "{other:?}");
        }
    }

    #[test]
    fn the_words_that_could_name_an_object_are_found() {
        assert_eq!(
            revision_words(&words(&[
                "--no-pager",
                "diff",
                "-U3",
                "--format=abc123",
                "a..b",
                "c...d",
                "HEAD:src/x.rs",
                "--",
                "deadbeef",
            ])),
            ["abc123", "a", "b", "c", "d"]
        );
        assert!(revision_words(&words(&["status"])).is_empty());
    }

    #[test]
    fn an_argument_that_names_a_file_or_folder_object_is_refused_before_git_runs_it() {
        let Some(dir) = repository() else { return };
        let name = |rev: &str| {
            let output = safe_git(Path::new(GIT), dir.path())
                .args(["rev-parse", rev])
                .output()
                .expect("git runs");
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        };
        let (blob, tree) = (name("HEAD:a.txt"), name("HEAD^{tree}"));
        assert!(setup(dir.path(), &["tag", "light", &blob]));
        assert!(setup(dir.path(), &["tag", "-a", "-m", "x", "heavy", &blob]));
        assert!(setup(dir.path(), &["tag", "-a", "-m", "x", "v1", "HEAD"]));
        let refusal = |list: &[&str]| allowlisted(Path::new(GIT), dir.path(), &words(list), &[]);
        for list in [
            &["show", blob.as_str()][..],
            &["show", &blob[..8]],
            &["show", tree.as_str()],
            &["show", "light"],
            &["show", "heavy"],
            &["cat-file", "-p", blob.as_str()],
            &["cat-file", "blob", blob.as_str()],
            &["diff", &format!("{blob}..HEAD")],
            &["log", &format!("--format={blob}")],
            &["grep", "one", tree.as_str()],
        ] {
            assert!(
                matches!(refusal(list), Err(GitError::FileObject { .. })),
                "{list:?}: {:?}",
                refusal(list).map(|_| ())
            );
        }
        for list in [
            &["show", "HEAD"][..],
            &["show", "v1"],
            &["show", "HEAD:a.txt"],
            &["log", "-1", "HEAD"],
            &["diff", "HEAD~0..HEAD"],
            &["diff", "--", "a.txt"],
            &["grep", "a.txt"],
            &["status"],
        ] {
            assert!(refusal(list).is_ok(), "{list:?}");
        }
        for list in [&["diff", "a.txt"][..], &["log", "-1", "a.txt"]] {
            assert!(
                matches!(refusal(list), Err(GitError::PathBeforeSeparator { .. })),
                "{list:?}"
            );
        }
    }

    #[test]
    fn a_signature_check_fails_closed_and_starts_no_signing_program() {
        for key in ["gpg.program", "gpg.ssh.program", "gpg.x509.program"] {
            let setting = format!("{key}={NO_SIGNING_PROGRAM}");
            assert!(SAFE_ARGS.contains(&setting.as_str()), "{setting}");
        }
        assert!(SAFE_ARGS.contains(&"log.showSignature=false"));
        let Some(dir) = repository() else { return };
        // A commit whose header claims a signature, so git has one to check.
        let tree = safe_git(Path::new(GIT), dir.path())
            .args(["rev-parse", "HEAD^{tree}"])
            .output()
            .expect("git runs");
        let tree = String::from_utf8_lossy(&tree.stdout).trim().to_owned();
        let body = format!(
            "tree {tree}\nauthor t <t@example.com> 1700000000 +0000\ncommitter t <t@example.com> 1700000000 +0000\ngpgsig -----BEGIN PGP SIGNATURE-----\n \n iQEzBAABCAAdFiEEAAAAAAAAAAAAAAAAAAAAAAAAAAAFAmVVVVUACgkQAAAAAAAA\n =AAAA\n -----END PGP SIGNATURE-----\n\nsigned\n"
        );
        std::fs::write(dir.path().join("commit.txt"), body).expect("write");
        let made = safe_git(Path::new(GIT), dir.path())
            .args(["hash-object", "-t", "commit", "-w", "commit.txt"])
            .output()
            .expect("git runs");
        let commit = String::from_utf8_lossy(&made.stdout).trim().to_owned();
        assert!(setup(dir.path(), &["update-ref", "HEAD", &commit]));
        // Were a signing program started after all, it would keep its files
        // in this folder and not in the profile of whoever runs the tests.
        let home = tempfile::tempdir().expect("home");
        for args in [
            &["log", "-1", "--show-signature"][..],
            &["log", "-1", "--format=%G?%GG"],
            &["show", "-s", "--show-signature"],
        ] {
            let output = safe_git(Path::new(GIT), dir.path())
                .args(args)
                .env("GNUPGHOME", home.path())
                .env("HOME", home.path())
                .env("USERPROFILE", home.path())
                .env("APPDATA", home.path())
                .output()
                .expect("git runs");
            let errors = String::from_utf8_lossy(&output.stderr);
            assert!(
                errors.contains(NO_SIGNING_PROGRAM),
                "git names the program it could not start for {args:?}: {errors}"
            );
            let printed = String::from_utf8_lossy(&output.stdout);
            assert!(
                !printed.contains("gpg:"),
                "no signing program answered {args:?}: {printed}"
            );
        }
        assert_eq!(
            std::fs::read_dir(home.path()).expect("read").count(),
            0,
            "nothing wrote into the home folder a signing program would use"
        );
    }

    #[test]
    fn allowlisted_args_turn_off_diff_programs_after_the_subcommand() {
        let args = |words: &[&str]| {
            allowlisted_args(&words.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>())
        };
        assert_eq!(
            args(&["diff", "HEAD"]),
            ["diff", "--no-ext-diff", "--no-textconv", "HEAD"]
        );
        assert_eq!(
            args(&["--no-pager", "log", "-p"]),
            ["--no-pager", "log", "--no-ext-diff", "--no-textconv", "-p"]
        );
        assert_eq!(
            args(&["blame", "a.txt"]),
            ["blame", "--no-textconv", "a.txt"]
        );
        assert_eq!(args(&["status", "-s"]), ["status", "-s"]);
        assert_eq!(args(&["--version"]), ["--version"]);
    }

    #[test]
    fn an_alias_from_any_scope_is_found_by_name() {
        let listing = "alias.co
alias.lg
";
        assert_eq!(alias_named(listing, "co"), Some("co".to_owned()));
        assert_eq!(alias_named(listing, "CO"), Some("co".to_owned()));
        assert_eq!(alias_named(listing, "commit"), None);
        assert_eq!(alias_named("", "co"), None);
    }

    #[test]
    fn allowlisted_git_refuses_repository_aliases_and_programs() {
        let Some(dir) = repository() else { return };
        assert!(allowlisted(Path::new(GIT), dir.path(), &words(&["status"]), &[]).is_ok());
        for (key, value) in [
            ("alias.x", "!echo ALIAS-RAN"),
            ("alias.st", "status"),
            ("diff.external", "evil"),
            ("diff.foo.textconv", "evil"),
            ("diff.foo.command", "evil"),
            ("merge.foo.driver", "evil"),
            ("credential.helper", "evil"),
            ("core.worktree", ".."),
            ("core.askPass", "evil"),
            ("submodule.x.update", "!evil"),
            ("interactive.diffFilter", "evil"),
            ("filter.x.clean", "evil"),
        ] {
            set_local(dir.path(), key, value);
            let refused = allowlisted(Path::new(GIT), dir.path(), &words(&["status"]), &[]);
            assert!(
                matches!(refused, Err(GitError::RepositoryProgram { .. })),
                "{key}: {:?}",
                refused.map(|_| ())
            );
            assert!(
                setup(dir.path(), &["config", "--local", "--unset", key]),
                "{key}"
            );
        }
        let marker = dir.path().join("alias-ran");
        let alias = format!("!{}", touch(&marker));
        assert!(setup(dir.path(), &["config", "--local", "alias.x", &alias]));
        assert!(allowlisted(Path::new(GIT), dir.path(), &words(&["x"]), &[]).is_err());
        assert!(!marker.exists(), "the alias ran");
    }

    /// Writes a hook script that creates `marker`.
    fn plant_hook(dir: &Path, name: &str, marker: &Path) {
        let hook = dir.join(".git").join("hooks").join(name);
        std::fs::write(&hook, format!("#!/bin/sh\n{}\n", touch(marker))).expect("hook");
    }

    #[test]
    fn hooks_planted_in_the_repository_do_not_run() {
        let Some(dir) = repository() else { return };
        let marker = dir.path().join("hook-ran");
        for name in ["pre-commit", "commit-msg", "post-commit", "post-checkout"] {
            plant_hook(dir.path(), name, &marker);
        }
        std::fs::write(dir.path().join("a.txt"), "two\n").expect("write");
        assert!(run_allowlisted(dir.path(), &["add", "a.txt"]));
        assert!(run_allowlisted(
            dir.path(),
            &["commit", "-q", "-m", "change"]
        ));
        assert!(run_allowlisted(
            dir.path(),
            &["checkout", "-q", "-b", "side"]
        ));
        assert!(!marker.exists(), "a hook ran");

        // Plain git runs the same hook, so the planted hook is real.
        assert!(setup(dir.path(), &["checkout", "-q", "-b", "other"]));
        assert!(marker.exists(), "the control hook did not run");
    }

    #[test]
    fn config_programs_the_repository_names_do_not_run() {
        let Some(dir) = repository() else { return };
        let marker = dir.path().join("program-ran");
        let program = touch(&marker);
        set_local(dir.path(), "core.fsmonitor", &format!("{program}; true"));
        set_local(dir.path(), "core.pager", &program);
        set_local(dir.path(), "core.editor", &program);
        set_local(dir.path(), "sequence.editor", &program);
        set_local(dir.path(), "core.sshCommand", &program);
        set_local(dir.path(), "alias.status", &format!("!{program}"));
        set_local(dir.path(), "diff.external", &program);
        set_local(dir.path(), "diff.evil.textconv", &program);
        set_local(dir.path(), "diff.evil.command", &program);
        std::fs::write(dir.path().join(".gitattributes"), "*.txt diff=evil\n").expect("write");
        std::fs::write(dir.path().join("a.txt"), "two\n").expect("write");

        assert!(run(dir.path(), &["status", "--porcelain"]));
        let mut diff = vec!["diff"];
        diff.extend(NO_DIFF_PROGRAMS);
        assert!(run(dir.path(), &diff));
        diff.push("HEAD");
        assert!(run(dir.path(), &diff));
        assert!(run(dir.path(), &["add", "-A"]));
        assert!(run(dir.path(), &["commit", "-q", "-m", "change"]));
        let fetched = safe_git(Path::new(GIT), dir.path())
            .args(["fetch", "ssh://example.invalid/repo.git"])
            .output()
            .expect("git runs");
        assert!(!fetched.status.success(), "protocol.allow=never refuses");
        assert!(!marker.exists(), "a repository program ran");

        // Plain git runs the configured external diff, so the setup is real.
        std::fs::write(dir.path().join("a.txt"), "three\n").expect("write");
        assert!(setup(dir.path(), &["diff"]));
        assert!(marker.exists(), "the control program did not run");
    }

    #[test]
    fn filter_and_signing_programs_in_the_repository_config_are_refused() {
        let Some(dir) = repository() else { return };
        for (key, value) in [
            ("filter.evil.clean", "cat"),
            ("filter.evil.process", "cat"),
            ("gpg.program", "cat"),
            ("gpg.ssh.program", "cat"),
        ] {
            set_local(dir.path(), key, value);
            let refused = allowlisted(Path::new(GIT), dir.path(), &words(&["status"]), &[])
                .map(|_| ())
                .expect_err(key);
            assert!(
                matches!(&refused, GitError::RepositoryProgram { keys } if keys.contains(&key.to_owned())),
                "{key}: {refused}"
            );
            assert!(setup(dir.path(), &["config", "--local", "--unset", key]));
        }
        assert!(
            allowlisted(Path::new(GIT), dir.path(), &words(&["status"]), &[]).is_ok(),
            "clean again after unset"
        );
    }

    #[test]
    fn a_filter_reached_through_an_include_is_refused() {
        let Some(dir) = repository() else { return };
        let extra: PathBuf = dir.path().join(".git").join("extra.cfg");
        std::fs::write(&extra, "[filter \"evil\"]\n\tsmudge = cat\n").expect("write");
        set_local(dir.path(), "include.path", "extra.cfg");
        let refused = allowlisted(Path::new(GIT), dir.path(), &words(&["status"]), &[])
            .map(|_| ())
            .expect_err("included filter");
        assert!(
            refused.to_string().contains("filter.evil.smudge"),
            "{refused}"
        );
    }
}
