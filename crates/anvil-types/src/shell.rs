//! The `[shell]` table of the policy: whether the `shell` tool exists, and
//! the conservative command parser its `allowlist` mode depends on.
//!
//! Two modes:
//!
//! - `off`: the `shell` tool is not registered.
//! - `allowlist`: a command is split into an argument vector by
//!   [`split_command`] and started directly, without a shell interpreter.
//!   Any shell metacharacter is refused, and the vector must match one of
//!   the [`CommandPattern`]s, such as `cargo test *`. A program that
//!   fetches from the network, installs software or raises privileges
//!   ([`network_or_install`]) runs only when a pattern names it.
//!
//! A program that is allowed runs on the developer's machine with the
//! user's rights: there is no isolation beneath it.

use serde::{Deserialize, Serialize};

/// How the `shell` tool may run commands.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ShellMode {
    /// The tool is not registered.
    #[default]
    Off,
    /// Only commands that match an allowlist pattern, started without a shell.
    Allowlist,
}

impl ShellMode {
    /// The mode as written in the policy file.
    ///
    /// # Returns
    ///
    /// `off` or `allowlist`.
    pub fn as_str(self) -> &'static str {
        match self {
            ShellMode::Off => "off",
            ShellMode::Allowlist => "allowlist",
        }
    }
}

/// Checks that the `[shell]` keys fit together.
///
/// # Arguments
///
/// * `mode` - The mode in force.
/// * `allow` - The allowlist patterns.
///
/// # Errors
///
/// A message naming the key that is wrong: allowlist mode without
/// patterns, patterns while the mode is `off`, or an invalid pattern.
pub fn validate_shell(mode: ShellMode, allow: &[String]) -> Result<(), String> {
    match mode {
        ShellMode::Allowlist if allow.is_empty() => {
            return Err(
                "[shell] mode = \"allowlist\" needs at least one pattern in allow".to_owned(),
            );
        }
        ShellMode::Off if !allow.is_empty() => {
            return Err("[shell] allow is only used with mode = \"allowlist\"".to_owned());
        }
        _ => {}
    }
    for pattern in allow {
        CommandPattern::parse(pattern)
            .map_err(|error| format!("`{pattern}` in [shell] allow: {error}"))?;
    }
    Ok(())
}

/// Characters a command may not contain in `allowlist` mode, because some
/// shell would read them as chaining, redirection, substitution, grouping
/// or a second line: `;`, `&`, `|`, `<`, `>`, the backtick, `$(` (through
/// `(`), parentheses, braces, line breaks and NUL.
pub const METACHARACTERS: &[char] = &[
    ';', '&', '|', '<', '>', '`', '(', ')', '{', '}', '\n', '\r', '\0',
];

/// Splits a command line into an argument vector, refusing anything a shell
/// would treat specially.
///
/// Words are separated by spaces and tabs. A word may be quoted with `"` or
/// `'` to keep spaces; the quotes are removed and nothing inside is
/// interpreted. A backslash is an ordinary character, so Windows paths
/// work.
///
/// # Arguments
///
/// * `command` - The command line.
///
/// # Returns
///
/// The words, the program first.
///
/// # Errors
///
/// A message when the line is empty, holds a character from
/// [`METACHARACTERS`], or has an unterminated quote.
pub fn split_command(command: &str) -> Result<Vec<String>, String> {
    if let Some(found) = command.chars().find(|c| METACHARACTERS.contains(c)) {
        return Err(format!(
            "`{}` is a shell metacharacter; in allowlist mode a command is one program with plain arguments",
            found.escape_debug()
        ));
    }
    let mut words = Vec::new();
    let mut current = String::new();
    let mut in_word = false;
    let mut quote: Option<char> = None;
    for c in command.chars() {
        match quote {
            Some(open) if c == open => quote = None,
            Some(_) => current.push(c),
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                in_word = true;
            }
            None if c == ' ' || c == '\t' => {
                if in_word {
                    words.push(std::mem::take(&mut current));
                    in_word = false;
                }
            }
            None => {
                current.push(c);
                in_word = true;
            }
        }
    }
    if quote.is_some() {
        return Err("the command has an unterminated quote".to_owned());
    }
    if in_word {
        words.push(current);
    }
    if words.is_empty() {
        return Err("the command is empty".to_owned());
    }
    Ok(words)
}

/// A program's name without its folder and without the extension Windows
/// adds, in lower case.
///
/// # Arguments
///
/// * `program` - The program as written.
///
/// # Returns
///
/// The name, such as `cargo` for `cargo.exe`.
pub fn program_name(program: &str) -> String {
    let base = program
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(program)
        .to_ascii_lowercase();
    for extension in [".exe", ".cmd", ".bat", ".com", ".ps1"] {
        if let Some(stem) = base.strip_suffix(extension) {
            return stem.to_owned();
        }
    }
    base
}

/// One allowlist pattern: literal words that must start the argument
/// vector, optionally followed by `*` for any further arguments.
///
/// `cargo test *` allows `cargo test` and `cargo test -p anvil-core`;
/// `git status` allows exactly `git status`. The program is compared by
/// [`program_name`] (so `cargo.exe` matches `cargo`), the other words
/// exactly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandPattern {
    /// The literal words, the program first.
    words: Vec<String>,
    /// Whether further arguments are allowed.
    any_rest: bool,
}

impl CommandPattern {
    /// Parses a pattern.
    ///
    /// # Arguments
    ///
    /// * `text` - The pattern, such as `cargo test *`.
    ///
    /// # Returns
    ///
    /// The pattern.
    ///
    /// # Errors
    ///
    /// A message when the text does not split ([`split_command`]), has no
    /// program, names the program by a path, or uses `*` anywhere but as
    /// the last word.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut words = split_command(text)?;
        let any_rest = words.last().is_some_and(|word| word == "*");
        if any_rest {
            words.pop();
        }
        let Some(program) = words.first() else {
            return Err("a pattern names a program first".to_owned());
        };
        if program.contains(['/', '\\']) {
            return Err(format!(
                "`{program}` is a path; name a program found on PATH"
            ));
        }
        if words.iter().any(|word| word.contains('*')) {
            return Err("`*` may only be the last word".to_owned());
        }
        words[0] = program_name(program);
        Ok(Self { words, any_rest })
    }

    /// Whether an argument vector fits the pattern.
    ///
    /// # Arguments
    ///
    /// * `argv` - The words of a command, the program first.
    ///
    /// # Returns
    ///
    /// `true` when the program and the following literal words match and
    /// there are no further arguments, or the pattern ends in `*`.
    pub fn matches(&self, argv: &[String]) -> bool {
        let Some((program, args)) = argv.split_first() else {
            return false;
        };
        if program_name(program) != self.words[0] {
            return false;
        }
        let literal = &self.words[1..];
        if args.len() < literal.len() || (!self.any_rest && args.len() != literal.len()) {
            return false;
        }
        literal.iter().zip(args).all(|(want, got)| want == got)
    }

    /// Whether the pattern's literal words hold `words` in order, so the
    /// pattern names a refused command instead of covering it with `*`.
    ///
    /// `pip install *` names `["pip", "install"]`; `pip *` does not, and
    /// neither does `python *` for `python -m pip install`.
    ///
    /// # Arguments
    ///
    /// * `words` - The words of a [`Refusal`], lower case.
    ///
    /// # Returns
    ///
    /// `true` when every word appears among the literal words, in order.
    pub fn names(&self, words: &[String]) -> bool {
        let mut literal = self.words.iter().map(|word| program_name(word));
        words.iter().all(|want| literal.any(|have| have == *want))
    }

    /// The pattern as text, for messages.
    ///
    /// # Returns
    ///
    /// The words joined by spaces, with ` *` when further arguments are allowed.
    pub fn text(&self) -> String {
        let mut text = self.words.join(" ");
        if self.any_rest {
            text.push_str(" *");
        }
        text
    }
}

/// Programs that reach the network.
pub const NETWORK_CLIENTS: &[&str] = &[
    "curl",
    "wget",
    "nc",
    "ncat",
    "netcat",
    "ssh",
    "scp",
    "sftp",
    "ftp",
    "telnet",
    "rsync",
    "bitsadmin",
    "certutil",
];

/// Programs that raise privileges.
pub const PRIVILEGE_TOOLS: &[&str] = &["sudo", "runas", "doas", "gsudo"];

/// Package managers and the subcommands that fetch or install packages,
/// which runs code from the network.
pub const PACKAGE_INSTALLS: &[(&str, &[&str])] = &[
    ("pip", &["install", "download"]),
    ("pip3", &["install", "download"]),
    ("pipx", &["install", "run"]),
    ("npm", &["install", "i", "add", "ci", "update", "exec"]),
    ("pnpm", &["install", "i", "add", "update", "dlx"]),
    ("yarn", &["install", "add", "upgrade", "dlx"]),
    ("cargo", &["install"]),
    ("gem", &["install"]),
    ("go", &["install", "get"]),
    ("conda", &["install"]),
    ("winget", &["install", "upgrade"]),
    ("choco", &["install", "upgrade"]),
    ("scoop", &["install", "update"]),
];

/// git subcommands that contact or configure a remote.
pub const GIT_REMOTE_SUBCOMMANDS: &[&str] =
    &["push", "clone", "fetch", "pull", "ls-remote", "submodule"];

/// git options before the subcommand that take the next word as their value.
const GIT_OPTIONS_WITH_VALUE: &[&str] = &[
    "-c",
    "-C",
    "--config-env",
    "--git-dir",
    "--work-tree",
    "--namespace",
    "--super-prefix",
    "--attr-source",
    "--exec-path",
];

/// A command that fetches from the network, installs software or raises
/// privileges.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// The words that must appear in an allowlist pattern, in this order,
    /// for the command to run: the program, then the subcommand if the
    /// refusal is about one (`["pip", "install"]`, `["curl"]`).
    pub words: Vec<String>,
    /// The kind of command, for the message.
    pub category: &'static str,
}

impl Refusal {
    /// The refused words as text.
    ///
    /// # Returns
    ///
    /// Such as `pip install` or `curl`.
    pub fn phrase(&self) -> String {
        self.words.join(" ")
    }
}

/// Whether a parsed command fetches from the network, installs software or
/// raises privileges.
///
/// The program (the first word, by [`program_name`]) is compared with
/// [`NETWORK_CLIENTS`] and [`PRIVILEGE_TOOLS`]. Every word is compared with
/// [`PACKAGE_INSTALLS`], so `python -m pip install x` is found; the
/// subcommand is the first later word that is not an option. For git the
/// subcommand is compared with [`GIT_REMOTE_SUBCOMMANDS`], and `git remote
/// add` and `set-url` count too.
///
/// # Arguments
///
/// * `argv` - The words of a command, the program first.
///
/// # Returns
///
/// What was found, or `None`.
pub fn network_or_install(argv: &[String]) -> Option<Refusal> {
    let names: Vec<String> = argv.iter().map(|word| program_name(word)).collect();
    let program = names.first()?;
    if NETWORK_CLIENTS.contains(&program.as_str()) {
        return Some(Refusal {
            words: vec![program.clone()],
            category: "network clients",
        });
    }
    if PRIVILEGE_TOOLS.contains(&program.as_str()) {
        return Some(Refusal {
            words: vec![program.clone()],
            category: "privilege tools",
        });
    }
    if program == "git"
        && let Some(words) = git_remote_words(&argv[1..])
    {
        return Some(Refusal {
            words,
            category: "git commands that reach or change remotes",
        });
    }
    for (index, name) in names.iter().enumerate() {
        let Some((manager, verbs)) = PACKAGE_INSTALLS.iter().find(|(tool, _)| tool == name) else {
            continue;
        };
        let verb = argv[index + 1..]
            .iter()
            .find(|word| !word.starts_with('-'))
            .map(|word| word.to_ascii_lowercase());
        if let Some(verb) = verb
            && verbs.contains(&verb.as_str())
        {
            return Some(Refusal {
                words: vec![(*manager).to_owned(), verb],
                category: "package installs",
            });
        }
    }
    None
}

/// The words `git`, the remote subcommand and, for `git remote`, its
/// action, when the words after `git` reach or change a remote.
fn git_remote_words(rest: &[String]) -> Option<Vec<String>> {
    let mut words = rest.iter();
    let subcommand = loop {
        let word = words.next()?;
        if GIT_OPTIONS_WITH_VALUE.contains(&word.as_str()) {
            words.next();
        } else if !word.starts_with('-') {
            break word.to_ascii_lowercase();
        }
    };
    if GIT_REMOTE_SUBCOMMANDS.contains(&subcommand.as_str()) {
        return Some(vec!["git".to_owned(), subcommand]);
    }
    if subcommand == "remote" {
        let action = words
            .find(|word| !word.starts_with('-'))?
            .to_ascii_lowercase();
        if matches!(action.as_str(), "add" | "set-url") {
            return Some(vec!["git".to_owned(), subcommand, action]);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| (*word).to_owned()).collect()
    }

    #[test]
    fn plain_commands_split_into_words_and_quotes_keep_spaces() {
        assert_eq!(
            split_command("cargo test -p anvil-core").expect("splits"),
            argv(&["cargo", "test", "-p", "anvil-core"])
        );
        assert_eq!(
            split_command("  git   diff\t--stat ").expect("splits"),
            argv(&["git", "diff", "--stat"])
        );
        assert_eq!(
            split_command(r#"git commit -m "two words" 'x y' C:\a\b"#).expect("splits"),
            argv(&["git", "commit", "-m", "two words", "x y", r"C:\a\b"])
        );
        assert_eq!(
            split_command(r#"echo "" a"#).expect("splits"),
            argv(&["echo", "", "a"])
        );
        assert!(split_command("   ").is_err());
        assert!(split_command("echo \"open").is_err());
    }

    #[test]
    fn shell_metacharacters_are_refused_in_allowlist_mode() {
        for command in [
            "cargo test; rm -rf /",
            "cargo test && curl x",
            "cargo test || curl x",
            "cargo test | sh",
            "cargo test & calc",
            "cargo test > out",
            "cargo test < in",
            "cargo test `id`",
            "cargo test $(id)",
            "cargo test ${HOME}",
            "cargo test {a,b}",
            "cargo test @(1)",
            "cargo test\nid",
            "cargo test\r\nid",
            "cargo \"test;id\"",
            "cargo test\0",
        ] {
            assert!(split_command(command).is_err(), "{command:?}");
        }
    }

    #[test]
    fn patterns_match_argument_prefixes() {
        let test = CommandPattern::parse("cargo test *").expect("parses");
        assert!(test.matches(&argv(&["cargo", "test"])));
        assert!(test.matches(&argv(&["cargo", "test", "-p", "x"])));
        assert!(test.matches(&argv(&["CARGO.EXE", "test"])));
        assert!(!test.matches(&argv(&["cargo", "build"])));
        assert!(!test.matches(&argv(&["cargo"])));
        assert!(!test.matches(&argv(&["cargox", "test"])));
        let exact = CommandPattern::parse("git status").expect("parses");
        assert!(exact.matches(&argv(&["git", "status"])));
        assert!(!exact.matches(&argv(&["git", "status", "-s"])));
        assert_eq!(exact.text(), "git status");
        assert_eq!(test.text(), "cargo test *");
        let any = CommandPattern::parse("just *").expect("parses");
        assert!(any.matches(&argv(&["just"])));
        assert!(any.matches(&argv(&["just", "check"])));
    }

    #[test]
    fn bad_patterns_are_errors() {
        for pattern in [
            "",
            "*",
            "cargo * test",
            "cargo te*",
            "/usr/bin/cargo test",
            r"C:\tools\cargo.exe",
            "cargo test; id",
        ] {
            assert!(CommandPattern::parse(pattern).is_err(), "{pattern}");
        }
    }

    #[test]
    fn the_shell_table_is_checked_as_a_whole() {
        let ok = [
            validate_shell(ShellMode::Off, &[]),
            validate_shell(ShellMode::Allowlist, &["cargo test *".to_owned()]),
        ];
        for result in ok {
            assert!(result.is_ok(), "{result:?}");
        }
        let errors = [
            validate_shell(ShellMode::Allowlist, &[]),
            validate_shell(ShellMode::Off, &["git *".to_owned()]),
            validate_shell(ShellMode::Allowlist, &["git;*".to_owned()]),
        ];
        for result in errors {
            assert!(result.is_err());
        }
    }

    #[test]
    fn network_install_and_privilege_programs_are_found_in_a_parsed_command() {
        for (command, phrase) in [
            ("curl https://example.com", "curl"),
            (r"C:\tools\curl.exe -s y", "curl"),
            ("wget -q https://example.com", "wget"),
            ("ssh host", "ssh"),
            ("scp a host:b", "scp"),
            ("sudo ls", "sudo"),
            ("runas /user:admin cmd", "runas"),
            ("git push origin main", "git push"),
            ("git --no-pager fetch", "git fetch"),
            ("git -C repo pull", "git pull"),
            ("git -c a.b=c clone x", "git clone"),
            ("git ls-remote x", "git ls-remote"),
            ("git submodule update --init", "git submodule"),
            (
                "git remote add evil https://example.com/r.git",
                "git remote add",
            ),
            ("git remote set-url origin x", "git remote set-url"),
            ("pip install requests", "pip install"),
            ("python -m pip install x", "pip install"),
            ("npm i x", "npm i"),
            ("npm --silent install", "npm install"),
            ("cargo install ripgrep", "cargo install"),
        ] {
            let argv = split_command(command).expect("splits");
            let found = network_or_install(&argv).unwrap_or_else(|| panic!("{command}"));
            assert_eq!(found.phrase(), phrase, "{command}");
        }
        for command in [
            "git status",
            "git remote -v",
            "git log -- docs/ssh.md",
            "cargo test -p anvil-core",
            "npm test",
            "pip list",
            "python -m pytest",
        ] {
            let argv = split_command(command).expect("splits");
            assert_eq!(network_or_install(&argv), None, "{command}");
        }
    }

    #[test]
    fn only_a_pattern_that_names_the_refused_words_names_them() {
        let words = |text: &str| -> Vec<String> { text.split(' ').map(str::to_owned).collect() };
        let parse = |text: &str| CommandPattern::parse(text).expect("parses");
        assert!(parse("pip install *").names(&words("pip install")));
        assert!(parse("python -m pip install *").names(&words("pip install")));
        assert!(parse("curl *").names(&words("curl")));
        assert!(parse("git push origin *").names(&words("git push")));
        assert!(!parse("pip *").names(&words("pip install")));
        assert!(!parse("python *").names(&words("pip install")));
        assert!(!parse("git *").names(&words("git push")));
        assert!(!parse("install pip *").names(&words("pip install")));
    }
}
