//! The `[shell]` table of the policy: whether the `shell` tool exists, and
//! the conservative command parser its `allowlist` mode depends on.
//!
//! Two modes:
//!
//! - `off`: the `shell` tool is not registered.
//! - `allowlist`: a command is split into an argument vector by
//!   [`split_command`] and started as that vector. Any shell
//!   metacharacter is refused, and the vector must start with the exact
//!   words of one of the [`CommandPattern`]s, such as `cargo test *`.
//!
//! A deny list of dangerous subcommands cannot be complete, so the rule
//! is the other way round: for a package manager, a build tool or an
//! interpreter the pattern itself must spell out the subcommand, and
//! programs that run whatever their arguments say are not accepted in a
//! pattern at all. [`CommandPattern`] states the whole rule.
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

/// The longest command line, in characters.
pub const MAX_COMMAND_CHARS: usize = 2000;

/// The longest run of spaces a command may hold. A longer run can push the
/// rest of the command out of what a person is shown.
pub const MAX_SPACE_RUN: usize = 8;

/// Ranges of characters that take no room on screen or change the order
/// text is drawn in: the soft hyphen, zero-width and joining characters,
/// the bidirectional controls, invisible fillers, variation selectors and
/// the tag characters.
const INVISIBLE: &[(char, char)] = &[
    ('\u{ad}', '\u{ad}'),
    ('\u{34f}', '\u{34f}'),
    ('\u{61c}', '\u{61c}'),
    ('\u{115f}', '\u{1160}'),
    ('\u{17b4}', '\u{17b5}'),
    ('\u{180b}', '\u{180f}'),
    ('\u{200b}', '\u{200f}'),
    ('\u{202a}', '\u{202e}'),
    ('\u{2060}', '\u{206f}'),
    ('\u{3164}', '\u{3164}'),
    ('\u{fe00}', '\u{fe0f}'),
    ('\u{feff}', '\u{feff}'),
    ('\u{ffa0}', '\u{ffa0}'),
    ('\u{fff9}', '\u{fffb}'),
    ('\u{1d173}', '\u{1d17a}'),
    ('\u{e0000}', '\u{e0fff}'),
];

/// The first character of `text` that a person would not see as written:
/// a control character (tab, line breaks, NUL and ESC among them), an
/// invisible or text-direction character ([`INVISIBLE`]), or a space
/// character other than the plain space.
///
/// A command and a path are shown to a person before they are approved,
/// so neither may hold one.
///
/// # Arguments
///
/// * `text` - A command line or a path.
///
/// # Returns
///
/// What the character is, with its code point, or `None` when every
/// character is shown as written.
pub fn hidden_character(text: &str) -> Option<String> {
    text.chars().find_map(|c| {
        let kind = if c.is_control() {
            "a control character"
        } else if INVISIBLE
            .iter()
            .any(|(first, last)| (*first..=*last).contains(&c))
        {
            "an invisible or text-direction character"
        } else if c.is_whitespace() && c != ' ' {
            "a space character other than the plain space"
        } else {
            return None;
        };
        Some(format!("{kind} (U+{:04X})", u32::from(c)))
    })
}

/// Why a command line cannot be shown to a person in full and as written,
/// if it cannot: it holds a character of [`hidden_character`], more than
/// [`MAX_COMMAND_CHARS`] characters, or a run of more than
/// [`MAX_SPACE_RUN`] spaces.
fn display_refusal(command: &str) -> Option<String> {
    if let Some(what) = hidden_character(command) {
        return Some(format!(
            "the command holds {what}; a command is plain, visible text with single spaces between its words"
        ));
    }
    if command.chars().count() > MAX_COMMAND_CHARS {
        return Some(format!(
            "the command is longer than {MAX_COMMAND_CHARS} characters"
        ));
    }
    let longest_run = command
        .split(|c| c != ' ')
        .map(str::len)
        .max()
        .unwrap_or_default();
    (longest_run > MAX_SPACE_RUN).then(|| {
        format!(
            "the command holds a run of more than {MAX_SPACE_RUN} spaces, which can hide what follows"
        )
    })
}

/// Splits a command line into an argument vector, refusing anything a shell
/// would treat specially and anything a person could not read as written.
///
/// Words are separated by spaces. A word may be quoted with `"` or `'` to
/// keep spaces; the quotes are removed and nothing inside is interpreted.
/// A backslash is an ordinary character, so Windows paths work.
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
/// [`METACHARACTERS`] or one a person would not see as written
/// ([`hidden_character`]), is longer than [`MAX_COMMAND_CHARS`]
/// characters, has a run of more than [`MAX_SPACE_RUN`] spaces, or has an
/// unterminated quote.
pub fn split_command(command: &str) -> Result<Vec<String>, String> {
    if let Some(found) = command.chars().find(|c| METACHARACTERS.contains(c)) {
        return Err(format!(
            "`{}` is a shell metacharacter; in allowlist mode a command is one program with plain arguments",
            found.escape_debug()
        ));
    }
    if let Some(reason) = display_refusal(command) {
        return Err(reason);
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
            None if c == ' ' => {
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

/// The program word as patterns and commands are compared: the file name
/// in lower case, without a final `.exe`.
///
/// Every other suffix stays, so `npm.cmd` is not `npm` and `python.bat`
/// is not `python`: the model cannot pick another file by adding one.
///
/// # Arguments
///
/// * `program` - The program as written.
///
/// # Returns
///
/// The word, such as `cargo` for `CARGO.EXE` and `npm.cmd` for `npm.cmd`.
pub fn program_word(program: &str) -> String {
    let base = program
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(program)
        .to_ascii_lowercase();
    match base.strip_suffix(".exe") {
        Some(stem) => stem.to_owned(),
        None => base,
    }
}

/// Whether a program word names a batch file, which Windows runs through
/// `cmd.exe`.
///
/// # Arguments
///
/// * `word` - A word from [`program_word`].
///
/// # Returns
///
/// `true` for a name that ends in `.cmd` or `.bat`.
pub fn is_batch(word: &str) -> bool {
    word.ends_with(".cmd") || word.ends_with(".bat")
}

/// The tool a program word stands for, whatever file starts it and
/// whatever version its name carries: `npm` for `npm.cmd`, `python` for
/// `python3.12.exe`, `pip` for `pip3`.
///
/// # Arguments
///
/// * `program` - The program as written.
///
/// # Returns
///
/// The name in lower case without `.exe`, `.cmd` or `.bat` and without
/// trailing digits and dots.
pub fn program_name(program: &str) -> String {
    let word = program_word(program);
    let stem = word
        .strip_suffix(".cmd")
        .or_else(|| word.strip_suffix(".bat"))
        .unwrap_or(&word);
    let family = stem.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    if family.is_empty() { stem } else { family }.to_owned()
}

/// Programs no pattern may name: Anvil starts none of them.
///
/// Each one runs whatever its arguments say, so no list of words could
/// limit it: command interpreters and script hosts (`cmd`, `powershell`,
/// `wscript`, `mshta`), loaders (`rundll32`, `regsvr32`), installers
/// (`msiexec`, `winget`, `choco`, `scoop`), network clients (`curl`,
/// `ssh`, `certutil`, `bitsadmin`), system configuration tools (`net`,
/// `sc`, `schtasks`, `reg`, `wmic`) and privilege tools (`runas`).
/// Compared by [`program_name`], which drops trailing digits.
pub const REFUSED_PROGRAMS: &[&str] = &[
    "cmd",
    "powershell",
    "pwsh",
    "bash",
    "sh",
    "wsl",
    "wscript",
    "cscript",
    "mshta",
    "rundll",
    "regsvr",
    "msiexec",
    "forfiles",
    "start",
    "certutil",
    "bitsadmin",
    "winget",
    "choco",
    "scoop",
    "curl",
    "wget",
    "nc",
    "ncat",
    "netcat",
    "ssh",
    "scp",
    "sftp",
    "ftp",
    "tftp",
    "telnet",
    "rsync",
    "net",
    "sc",
    "schtasks",
    "reg",
    "wmic",
    "sudo",
    "runas",
    "doas",
    "gsudo",
];

/// Package managers, build tools and interpreters: programs whose first
/// argument chooses what they do, so a pattern must spell that argument
/// out and `*` may not stand in for it. `cargo test *` is a pattern;
/// `cargo *` is not. Compared by [`program_name`].
pub const SUBCOMMAND_PROGRAMS: &[&str] = &[
    "cargo", "rustup", "npm", "npx", "pnpm", "pnpx", "yarn", "corepack", "node", "deno", "bun",
    "bunx", "pip", "pipx", "uv", "uvx", "poetry", "pdm", "hatch", "tox", "nox", "conda", "mamba",
    "dotnet", "nuget", "msbuild", "go", "gradle", "gradlew", "mvn", "mvnw", "make", "nmake",
    "cmake", "ninja", "just", "gem", "bundle", "rake", "ruby", "perl", "php", "composer", "java",
    "lua", "rscript",
];

/// Python launchers. A pattern for one names a module as the two words
/// `-m <module>`, or a script; `python *` and `python -mpip *` are not
/// patterns. Compared by [`program_name`].
pub const PYTHON_PROGRAMS: &[&str] = &["python", "py", "pypy"];

/// The only subcommands git runs under a pattern: they read the
/// repository or change the work tree, the index and local refs. A
/// pattern that names any other git subcommand is refused when the policy
/// is validated, because the command could never run.
pub const GIT_SUBCOMMANDS: [&str; 20] = [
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

/// git subcommands that contact or configure a remote. No pattern may
/// name one.
pub const GIT_REMOTE_SUBCOMMANDS: &[&str] = &[
    "push",
    "clone",
    "fetch",
    "pull",
    "ls-remote",
    "submodule",
    "remote",
    "archive",
    "send-pack",
    "fetch-pack",
    "request-pull",
    "send-email",
];

/// Modules that download, install or serve when Python runs them with `-m`.
const PYTHON_FETCH_MODULES: &[&str] = &["pip", "ensurepip", "venv", "http.server", "webbrowser"];

/// Subcommands that download or install software, by [`program_name`].
/// One runs only under a pattern whose own words name it, such as `pip
/// install *`; `anvil check` points such a pattern out. For Python the
/// entries are modules run with `-m`.
pub const FETCH_OR_INSTALL: &[(&str, &[&str])] = &[
    (
        "cargo",
        &[
            "install",
            "add",
            "fetch",
            "publish",
            "update",
            "login",
            "search",
            "vendor",
            "generate-lockfile",
        ],
    ),
    (
        "npm",
        &[
            "install",
            "i",
            "in",
            "ins",
            "inst",
            "insta",
            "instal",
            "isnt",
            "isnta",
            "isntal",
            "isntall",
            "add",
            "ci",
            "clean-install",
            "ic",
            "install-clean",
            "isntall-clean",
            "install-test",
            "it",
            "install-ci-test",
            "cit",
            "clean-install-test",
            "sit",
            "x",
            "exec",
            "init",
            "innit",
            "create",
            "publish",
            "update",
            "up",
            "upgrade",
            "udpate",
            "link",
            "ln",
        ],
    ),
    (
        "pnpm",
        &[
            "install", "i", "add", "update", "up", "dlx", "create", "publish", "link", "exec",
        ],
    ),
    (
        "yarn",
        &[
            "install", "add", "upgrade", "up", "dlx", "create", "publish", "link",
        ],
    ),
    (
        "bun",
        &[
            "install", "i", "add", "update", "upgrade", "x", "create", "publish", "link",
        ],
    ),
    ("deno", &["install", "add", "cache", "upgrade", "publish"]),
    ("pip", &["install", "download", "wheel"]),
    ("pipx", &["install", "run", "upgrade", "inject"]),
    ("python", PYTHON_FETCH_MODULES),
    ("py", PYTHON_FETCH_MODULES),
    ("pypy", PYTHON_FETCH_MODULES),
    (
        "poetry",
        &["install", "add", "update", "lock", "publish", "self"],
    ),
    (
        "uv",
        &[
            "add", "pip", "tool", "sync", "run", "lock", "venv", "python", "publish",
        ],
    ),
    (
        "dotnet",
        &[
            "restore", "add", "tool", "new", "nuget", "workload", "publish",
        ],
    ),
    ("go", &["install", "get", "mod"]),
    (
        "rustup",
        &[
            "install",
            "update",
            "toolchain",
            "component",
            "target",
            "self",
        ],
    ),
    ("gem", &["install", "update", "fetch", "push"]),
    ("conda", &["install", "update", "create"]),
    ("mamba", &["install", "update", "create"]),
];

/// Characters `cmd.exe` gives a meaning to. An argument of a batch file
/// may hold none of them, because `cmd.exe` reads the whole command line
/// before the batch file sees it.
pub const BATCH_METACHARACTERS: &[char] = &['%', '^', '&', '|', '<', '>', '"', '(', ')', '!'];

/// One allowlist pattern: literal words that must start the argument
/// vector, optionally followed by `*` for any further arguments.
///
/// The rule a policy author follows:
///
/// - A command runs only when its first words are exactly the pattern's
///   words, in order, with nothing inserted. `cargo test *` allows `cargo
///   test` and `cargo test -p anvil-core`, and not `cargo --offline test`.
/// - The program word of a command must be the pattern's, apart from
///   letter case and a final `.exe` ([`program_word`]). A batch file is
///   named with its suffix: `npm.cmd test *`.
/// - For a program in [`SUBCOMMAND_PROGRAMS`], and for git, the word after
///   the program is the subcommand and must be spelled out. For a program
///   in [`PYTHON_PROGRAMS`] the pattern goes on with `-m` and a module, or
///   with a script. A pattern without `*` is one fixed command and may
///   hold any words (`cargo --version`).
/// - git patterns name one of [`GIT_SUBCOMMANDS`]; none names a remote
///   subcommand.
/// - No pattern names a program in [`REFUSED_PROGRAMS`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandPattern {
    /// The literal words, the program first as a [`program_word`].
    words: Vec<String>,
    /// Whether further arguments are allowed.
    any_rest: bool,
}

/// Whether a pattern word can stand where a subcommand, a module or a
/// script belongs: it starts like a name, not like an option (`-x`,
/// `+toolchain`, `/x`) or a response file (`@file`).
fn names_something(word: &str) -> bool {
    word.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '.' || c == '_')
}

impl CommandPattern {
    /// Parses and validates a pattern of a policy.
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
    /// A message that says what to write instead when the text does not
    /// split ([`split_command`]), has no program, names the program by a
    /// path, uses `*` anywhere but as the last word, or breaks one of the
    /// rules on [`CommandPattern`].
    pub fn parse(text: &str) -> Result<Self, String> {
        let pattern = Self::shape(text)?;
        pattern.check_program()?;
        Ok(pattern)
    }

    /// A pattern without the rules about which programs and subcommands a
    /// policy may name, for tests that need a program which echoes, waits
    /// and starts another process. Compiled for tests only, so no policy
    /// reaches it.
    ///
    /// # Arguments
    ///
    /// * `text` - The pattern, such as `cmd *`.
    ///
    /// # Returns
    ///
    /// The pattern.
    ///
    /// # Errors
    ///
    /// A message when the text does not have the shape of a pattern.
    #[cfg(any(test, feature = "test-support"))]
    pub fn unvalidated(text: &str) -> Result<Self, String> {
        Self::shape(text)
    }

    /// Splits a pattern into its words and its final `*`.
    fn shape(text: &str) -> Result<Self, String> {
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
        words[0] = program_word(program);
        Ok(Self { words, any_rest })
    }

    /// Checks the rules about the program and the words after it.
    fn check_program(&self) -> Result<(), String> {
        let program = &self.words[0];
        let name = program_name(program);
        let first = self.words.get(1).map(String::as_str);
        // A pattern without `*` is one fixed command, such as
        // `cargo --version`: nothing in it is left to the model.
        let fixed = !self.any_rest && self.words.len() >= 2;
        if REFUSED_PROGRAMS.contains(&name.as_str()) {
            return Err(format!(
                "Anvil does not start `{program}`: it is a shell, a script host, an installer, a network client or a system tool, and no pattern can limit what it does. Name the program that does the work, such as `cargo test *`"
            ));
        }
        if name == "git" {
            return match first {
                Some(word) if GIT_SUBCOMMANDS.contains(&word) => Ok(()),
                Some(word) if GIT_REMOTE_SUBCOMMANDS.contains(&word) => Err(format!(
                    "`git {word}` reaches a remote, and Anvil's git never does; remove the pattern. git runs only {}",
                    GIT_SUBCOMMANDS.join(", ")
                )),
                _ => Err(format!(
                    "a git pattern names one of the subcommands Anvil's git runs, right after `git`, as in `git status *`: {}",
                    GIT_SUBCOMMANDS.join(", ")
                )),
            };
        }
        if PYTHON_PROGRAMS.contains(&name.as_str()) {
            let module =
                first == Some("-m") && self.words.get(2).is_some_and(|word| names_something(word));
            let script = first.is_some_and(names_something);
            return if module || script || fixed {
                Ok(())
            } else {
                Err(format!(
                    "the pattern must say what {program} runs, and `*` may not stand in for it; name the module as two words or a script, as in `{program} -m pytest *` or `{program} scripts/check.py *`"
                ))
            };
        }
        if SUBCOMMAND_PROGRAMS.contains(&name.as_str())
            && !first.is_some_and(names_something)
            && !fixed
        {
            return Err(format!(
                "the pattern must name the subcommand of {program} right after the program, and `*` may not stand in for it, as in `{program} test *`"
            ));
        }
        Ok(())
    }

    /// Whether an argument vector fits the pattern.
    ///
    /// # Arguments
    ///
    /// * `argv` - The words of a command, the program first.
    ///
    /// # Returns
    ///
    /// `true` when the program word and the following literal words are
    /// the command's first words, exactly and in order, and there are no
    /// further arguments or the pattern ends in `*`.
    pub fn matches(&self, argv: &[String]) -> bool {
        let Some((program, args)) = argv.split_first() else {
            return false;
        };
        if program_word(program) != self.words[0] {
            return false;
        }
        let literal = &self.words[1..];
        if args.len() < literal.len() || (!self.any_rest && args.len() != literal.len()) {
            return false;
        }
        literal.iter().zip(args).all(|(want, got)| want == got)
    }

    /// How many words the pattern spells out, the program included.
    ///
    /// # Returns
    ///
    /// The count; `2` for `pip install *`.
    pub fn literal_words(&self) -> usize {
        self.words.len()
    }

    /// The subcommand the pattern names that downloads or installs, if it
    /// names one.
    ///
    /// # Returns
    ///
    /// Such as `pip install` for `pip install *`; `None` for `pip list *`.
    pub fn fetches_or_installs(&self) -> Option<String> {
        fetch_or_install(&self.words).map(|found| found.phrase())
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

/// A command that downloads or installs software.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// The command's first words that make it one: the program, then the
    /// subcommand, or `-m` and the module (`["pip", "install"]`,
    /// `["python", "-m", "pip"]`). A pattern names the command when it
    /// spells out at least this many words.
    pub words: Vec<String>,
}

impl Refusal {
    /// The refused words as text.
    ///
    /// # Returns
    ///
    /// Such as `pip install` or `python -m pip`.
    pub fn phrase(&self) -> String {
        self.words.join(" ")
    }
}

/// Whether a parsed command downloads or installs software.
///
/// The subcommand is the word right after the program, and for Python the
/// module is the word after `-m`; both are looked up in
/// [`FETCH_OR_INSTALL`] by [`program_name`]. A pattern matches a command
/// only word for word, so the position is the same in both.
///
/// # Arguments
///
/// * `argv` - The words of a command, the program first.
///
/// # Returns
///
/// What was found, or `None`.
pub fn fetch_or_install(argv: &[String]) -> Option<Refusal> {
    let name = program_name(argv.first()?);
    let (_, verbs) = FETCH_OR_INSTALL.iter().find(|(tool, _)| *tool == name)?;
    let python = PYTHON_PROGRAMS.contains(&name.as_str());
    let position = if python { 2 } else { 1 };
    if python && argv.get(1).map(String::as_str) != Some("-m") {
        return None;
    }
    let verb = argv.get(position)?.to_ascii_lowercase();
    verbs.contains(&verb.as_str()).then(|| Refusal {
        words: argv[..=position].to_vec(),
    })
}

/// Why the arguments of a batch file are refused, if they are.
///
/// # Arguments
///
/// * `argv` - The words of a command, the program first.
///
/// # Returns
///
/// The reason when the program is a batch file ([`is_batch`]) and an
/// argument holds one of [`BATCH_METACHARACTERS`]; otherwise `None`.
pub fn batch_argument_refusal(argv: &[String]) -> Option<String> {
    let (program, args) = argv.split_first()?;
    if !is_batch(&program_word(program)) {
        return None;
    }
    args.iter().find_map(|arg| {
        let found = arg.chars().find(|c| BATCH_METACHARACTERS.contains(c))?;
        Some(format!(
            "`{arg}` holds `{found}`, which cmd.exe gives a meaning to; an argument of the batch file `{program}` may not hold it"
        ))
    })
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
            split_command("  git   diff --stat ").expect("splits"),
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
    fn a_command_a_person_could_not_read_as_written_does_not_split() {
        let padded = format!("git status{}--short", " ".repeat(MAX_SPACE_RUN + 1));
        let long = "a".repeat(MAX_COMMAND_CHARS + 1);
        for command in [
            "git\tstatus",
            "git status \u{1b}[2K",
            "git status \u{202e}--short",
            "git status \u{200b}",
            "git status\u{a0}--short",
            padded.as_str(),
            long.as_str(),
        ] {
            assert!(split_command(command).is_err(), "{command:?}");
        }
        let fits = format!("git status{}--short", " ".repeat(MAX_SPACE_RUN));
        assert_eq!(split_command(&fits).expect("splits").len(), 3);
        assert!(split_command(&"a".repeat(MAX_COMMAND_CHARS)).is_ok());
        assert_eq!(hidden_character("src/caf\u{e9} menu.txt"), None);
        assert_eq!(
            hidden_character("a\u{202e}b").as_deref(),
            Some("an invisible or text-direction character (U+202E)")
        );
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
        assert!(!test.matches(&argv(&["cargo", "TEST"])));
        let exact = CommandPattern::parse("git status").expect("parses");
        assert!(exact.matches(&argv(&["git", "status"])));
        assert!(!exact.matches(&argv(&["git", "status", "-s"])));
        assert_eq!(exact.text(), "git status");
        assert_eq!(test.text(), "cargo test *");
        assert_eq!(test.literal_words(), 2);
        let any = CommandPattern::parse("ruff *").expect("parses");
        assert!(any.matches(&argv(&["ruff"])));
        assert!(any.matches(&argv(&["ruff", "check"])));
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
            validate_shell(ShellMode::Off, &["git status *".to_owned()]),
            validate_shell(ShellMode::Allowlist, &["git;*".to_owned()]),
        ];
        for result in errors {
            assert!(result.is_err());
        }
    }

    #[test]
    fn a_star_may_not_stand_in_for_a_subcommand_a_module_or_a_script() {
        for pattern in [
            "cargo *",
            "cargo",
            "cargo +stable *",
            "cargo --color always *",
            "CARGO.EXE *",
            "npm *",
            "npm.cmd *",
            "npm --loglevel silent *",
            "npx *",
            "npx --no-install eslint *",
            "pnpm *",
            "yarn *",
            "pip *",
            "pip3 *",
            "pip --retries 1 *",
            "python *",
            "python3 *",
            "python3.12 *",
            "py *",
            "py -3 *",
            "python -m *",
            "python",
            "python -mpip *",
            "python -mpytest *",
            "python -c *",
            "python -m -x *",
            "dotnet *",
            "git *",
            "git",
            "git -c x=y status *",
            "git --no-pager log *",
            "uv *",
            "pipx *",
            "poetry *",
            "go *",
            "node *",
            "node -e *",
            "deno *",
            "bun *",
            "gradle *",
            "mvn *",
            "make *",
            "make -f other.mk *",
            "just *",
            "rustup *",
            "java @args *",
        ] {
            let error =
                validate_shell(ShellMode::Allowlist, &[pattern.to_owned()]).expect_err(pattern);
            assert!(
                error.contains(&format!("`{pattern}` in [shell] allow")),
                "the message names the pattern: {error}"
            );
            assert!(error.contains("as in `"), "and what to write: {error}");
        }
        for pattern in [
            "cargo test *",
            "cargo fmt --check *",
            "npm.cmd test *",
            "pip list",
            "python -m pytest *",
            "py -m pytest *",
            "python scripts/check.py *",
            "python3.12 -m unittest *",
            "dotnet test *",
            "git status *",
            "git log *",
            "uv run pytest *",
            "go test *",
            "node scripts/lint.js *",
            "make test",
            "just check",
            "ruff check *",
            "pytest *",
            "rustc --version",
            "cargo --version",
            "python --version",
            "npm.cmd --version",
        ] {
            assert_eq!(
                validate_shell(ShellMode::Allowlist, &[pattern.to_owned()]),
                Ok(()),
                "{pattern}"
            );
        }
    }

    #[test]
    fn shells_loaders_installers_and_network_clients_are_refused_in_every_pattern() {
        for program in [
            "cmd",
            "powershell",
            "pwsh",
            "wscript",
            "cscript",
            "mshta",
            "rundll32",
            "regsvr32",
            "msiexec",
            "certutil",
            "bitsadmin",
            "winget",
            "choco",
            "scoop",
            "curl",
            "wget",
            "ssh",
            "scp",
            "sftp",
            "ftp",
            "net",
            "sc",
            "schtasks",
            "reg",
            "wmic",
            "start",
            "bash",
            "sudo",
            "runas",
        ] {
            for pattern in [
                format!("{program} *"),
                format!("{program} /c echo hello"),
                format!("{}.EXE --version", program.to_uppercase()),
                format!("{program}.cmd *"),
            ] {
                let error = validate_shell(ShellMode::Allowlist, std::slice::from_ref(&pattern))
                    .expect_err(&pattern);
                assert!(error.contains("Anvil does not start"), "{pattern}: {error}");
            }
        }
    }

    #[test]
    fn the_subcommands_that_download_or_install_are_found_at_their_position() {
        for (command, phrase) in [
            ("pip install requests", "pip install"),
            ("pip3 download x", "pip3 download"),
            ("pip wheel x", "pip wheel"),
            ("python -m pip install x", "python -m pip"),
            ("py -m ensurepip", "py -m ensurepip"),
            ("python -m venv .venv", "python -m venv"),
            ("python3 -m http.server", "python3 -m http.server"),
            (
                "python -m webbrowser https://example.com",
                "python -m webbrowser",
            ),
            ("npm i x", "npm i"),
            ("npm.cmd install", "npm.cmd install"),
            ("npm ci", "npm ci"),
            ("npm clean-install", "npm clean-install"),
            ("npm x cowsay", "npm x"),
            ("npm exec cowsay", "npm exec"),
            ("npm init foo", "npm init"),
            ("npm create foo", "npm create"),
            ("npm publish", "npm publish"),
            ("npm update", "npm update"),
            ("npm link", "npm link"),
            ("npm isntall left-pad", "npm isntall"),
            ("npm install-test", "npm install-test"),
            ("cargo install ripgrep", "cargo install"),
            ("cargo add serde", "cargo add"),
            ("cargo fetch", "cargo fetch"),
            ("cargo publish", "cargo publish"),
            ("cargo update", "cargo update"),
            ("cargo login", "cargo login"),
            ("dotnet restore", "dotnet restore"),
            ("dotnet add package Foo", "dotnet add"),
            ("dotnet tool install foo", "dotnet tool"),
            ("dotnet new console", "dotnet new"),
            ("dotnet nuget push", "dotnet nuget"),
            ("dotnet workload install x", "dotnet workload"),
            ("dotnet publish", "dotnet publish"),
            ("uv add requests", "uv add"),
            ("uv pip install x", "uv pip"),
            ("uv tool install ruff", "uv tool"),
            ("uv sync", "uv sync"),
            ("uv run x", "uv run"),
        ] {
            let argv = split_command(command).expect("splits");
            let found = fetch_or_install(&argv).unwrap_or_else(|| panic!("{command}"));
            assert_eq!(found.phrase(), phrase, "{command}");
        }
        for command in [
            "cargo test -p anvil-core",
            "cargo test install",
            "npm test",
            "pip list",
            "python -m pytest",
            "python manage.py test",
            "dotnet test",
            "git status",
        ] {
            let argv = split_command(command).expect("splits");
            assert_eq!(fetch_or_install(&argv), None, "{command}");
        }
        let names = |text: &str| {
            CommandPattern::parse(text)
                .expect("parses")
                .fetches_or_installs()
        };
        assert_eq!(names("pip install *").as_deref(), Some("pip install"));
        assert_eq!(names("python -m pip *").as_deref(), Some("python -m pip"));
        assert_eq!(names("pip list *"), None);
    }

    #[test]
    fn every_command_of_the_review_is_refused_under_the_patterns_a_policy_can_hold() {
        let narrow: Vec<CommandPattern> = [
            "cargo test *",
            "cargo build *",
            "npm test *",
            "npm.cmd test *",
            "npm run *",
            "pip list *",
            "pip show *",
            "python -m pytest *",
            "py -m pytest *",
            "python manage.py *",
            "dotnet test *",
            "dotnet build *",
            "uv run *",
            "git status *",
            "git log *",
        ]
        .iter()
        .map(|pattern| CommandPattern::parse(pattern).expect(pattern))
        .collect();
        let extra = [
            "python -m pip install x",
            "pip install x",
            "npm install left-pad",
            "cargo install ripgrep",
            "git -c x=y push",
            "git push origin main",
            "cargo test2",
        ];
        let reviewed = REVIEW_BYPASSES.iter().map(|(_, command)| *command);
        for command in reviewed.chain(extra) {
            let argv = split_command(command).expect("splits");
            let matched: Vec<String> = narrow
                .iter()
                .filter(|pattern| pattern.matches(&argv))
                .map(CommandPattern::text)
                .collect();
            assert!(matched.is_empty(), "`{command}` runs under {matched:?}");
        }
    }

    #[test]
    fn a_batch_file_takes_no_argument_cmd_would_read() {
        for argument in [
            "%PATH%", "a^b", "a&b", "a|b", "a<b", "a>b", "a\"b", "(a", "a)", "a!b!",
        ] {
            let batch = argv(&["npm.cmd", "test", "--", argument]);
            let reason = batch_argument_refusal(&batch).unwrap_or_else(|| panic!("{argument}"));
            assert!(reason.contains("cmd.exe"), "{reason}");
            let plain = argv(&["cargo", "test", "--", argument]);
            assert_eq!(batch_argument_refusal(&plain), None, "{argument}");
        }
        for program in ["npm.cmd", "NPM.CMD", "build.bat"] {
            assert_eq!(
                batch_argument_refusal(&argv(&[program, "test", "--watch=false", "a b"])),
                None
            );
        }
        assert!(is_batch("npm.cmd") && is_batch("x.bat") && !is_batch("npm"));
    }

    #[test]
    fn a_program_is_named_by_its_tool_whatever_file_and_version() {
        for (program, word, name) in [
            ("cargo", "cargo", "cargo"),
            ("CARGO.EXE", "cargo", "cargo"),
            ("npm.cmd", "npm.cmd", "npm"),
            ("Python3.12.exe", "python3.12", "python"),
            ("pip3", "pip3", "pip"),
            ("rundll32.exe", "rundll32", "rundll"),
            ("build.bat", "build.bat", "build"),
            ("7z", "7z", "7z"),
        ] {
            assert_eq!(program_word(program), word, "{program}");
            assert_eq!(program_name(program), name, "{program}");
        }
    }

    /// The pairs the review found: a broad pattern and a command that
    /// fetched or installed under it.
    const REVIEW_BYPASSES: [(&str, &str); 27] = [
        ("python *", "python -mpip install x"),
        ("py *", "py -mpip install x"),
        ("python *", "python -m pip --retries 1 install x"),
        ("pip *", "pip --retries 1 install x"),
        ("pip *", "pip wheel x"),
        ("python *", "python -m ensurepip"),
        ("python *", "python -m webbrowser https://example.com"),
        ("python *", "python -m http.server"),
        ("npm *", "npm clean-install"),
        ("npm *", "npm x cowsay"),
        ("npm *", "npm init foo"),
        ("npm *", "npm publish"),
        ("npm *", "npm --loglevel silent install left-pad"),
        ("npm *", "npm isntall left-pad"),
        ("npm *", "npm install-test"),
        ("cargo *", "cargo add serde"),
        ("cargo *", "cargo fetch"),
        ("cargo *", "cargo publish"),
        ("cargo *", "cargo +stable install ripgrep"),
        ("cargo *", "cargo --color always install ripgrep"),
        ("dotnet *", "dotnet restore"),
        ("dotnet *", "dotnet add package Foo"),
        ("dotnet *", "dotnet tool install foo"),
        ("uv *", "uv add requests"),
        ("uv *", "uv tool install ruff"),
        ("winget *", "winget add foo"),
        (
            "powershell *",
            "powershell iwr https://example.com -OutFile x",
        ),
    ];

    #[test]
    fn no_pattern_the_review_used_lets_its_command_through() {
        for (pattern, command) in REVIEW_BYPASSES {
            let argv = split_command(command).expect("splits");
            let runs = CommandPattern::parse(pattern).is_ok_and(|pattern| pattern.matches(&argv));
            assert!(!runs, "`{command}` runs under `{pattern}`");
        }
    }

    #[test]
    fn a_pattern_that_names_a_git_remote_subcommand_is_refused_when_validated() {
        for pattern in [
            "git push *",
            "git fetch *",
            "git pull",
            "git clone *",
            "git ls-remote *",
            "git submodule *",
            "git remote *",
        ] {
            let error =
                validate_shell(ShellMode::Allowlist, &[pattern.to_owned()]).expect_err(pattern);
            assert!(error.contains(pattern), "{error}");
            assert!(error.contains("remote"), "{pattern}: {error}");
        }
    }

    #[test]
    fn the_model_cannot_choose_another_suffix_for_the_program() {
        let python = CommandPattern::parse("python -m pytest *").expect("parses");
        for program in ["python.bat", "python.cmd", "python.com", "python.ps1"] {
            let argv = argv(&[program, "-m", "pytest"]);
            assert!(!python.matches(&argv), "{program}");
        }
        assert!(python.matches(&argv(&["PYTHON.EXE", "-m", "pytest"])));
        let npm = CommandPattern::parse("npm.cmd test *").expect("parses");
        assert!(npm.matches(&argv(&["NPM.CMD", "test"])));
        for program in ["npm", "npm.exe", "npm.bat", "npm.cmd.bat"] {
            assert!(!npm.matches(&argv(&[program, "test"])), "{program}");
        }
    }
}
