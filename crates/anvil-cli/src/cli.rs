//! Command-line definition for `anvil`.

use std::path::PathBuf;
use std::sync::LazyLock;

use clap::{Parser, Subcommand};

/// The commit a release build was made from, set by the release workflow
/// through `ANVIL_BUILD_SHA`; `None` for a build from source.
pub const BUILD_COMMIT: Option<&str> = option_env!("ANVIL_BUILD_SHA");

/// What `anvil --version` prints after the program name.
static VERSION: LazyLock<String> =
    LazyLock::new(|| version_line(env!("CARGO_PKG_VERSION"), BUILD_COMMIT));

/// The version line: the package version, plus the build commit when known.
fn version_line(version: &str, commit: Option<&str>) -> String {
    match commit.map(str::trim).filter(|commit| !commit.is_empty()) {
        Some(commit) => format!("{version} ({commit})"),
        None => version.to_owned(),
    }
}

/// A coding agent harness for open-weight models in regulated,
/// restricted-network environments.
#[derive(Debug, Parser)]
#[command(name = "anvil", version = VERSION.as_str(), about, arg_required_else_help = true)]
pub struct Cli {
    /// What to do.
    #[command(subcommand)]
    pub command: Command,
}

/// Top-level subcommands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Open a session in this folder: send a request, approve its plan,
    /// let it build; then send the next. Needs the installed policy and a
    /// terminal; there is no unattended mode.
    Run {
        /// A first request, to save typing it into the session.
        #[arg(trailing_var_arg = true)]
        task: Vec<String>,
    },
    /// Write the policy file by answering questions, for an administrator.
    ///
    /// Asks one question at a time in a plain terminal, shows the finished
    /// file, and asks before it writes. From an elevated terminal it
    /// installs the policy; otherwise it writes the file and prints the
    /// commands that install it. Editing policy.example.toml by hand gives
    /// the same result. Exits 0 when the file was written and 1 otherwise.
    Setup {
        /// Write the policy file here and install nothing.
        #[arg(long, value_name = "FILE")]
        output: Option<PathBuf>,
    },
    /// Check the installed policy, a draft policy file, or session logs.
    ///
    /// With no argument: one row each for the policy file, who can change
    /// it, whether it parses, the model endpoint, the model, the key
    /// variable and the log folder, then what the policy allows. Exits 0
    /// when every row passes and 1 otherwise.
    Check {
        /// A draft policy file to validate instead: syntax, schema and
        /// values, without the ownership check and without the network.
        #[arg(value_name = "FILE", conflicts_with = "log")]
        file: Option<PathBuf>,
        /// Verify the hash chain of one session log, or of every .jsonl
        /// file under a folder, instead. Exits 1 at the first break.
        #[arg(long, value_name = "FILE_OR_FOLDER")]
        log: Option<PathBuf>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_version_names_the_build_commit_when_there_is_one() {
        assert_eq!(version_line("0.2.0", Some("abc123")), "0.2.0 (abc123)");
        assert_eq!(version_line("0.2.0", Some(" ")), "0.2.0");
        assert_eq!(version_line("0.2.0", None), "0.2.0");
        let rendered = <Cli as clap::CommandFactory>::command().render_version();
        assert!(
            rendered.starts_with(&format!("anvil {}", env!("CARGO_PKG_VERSION"))),
            "{rendered}"
        );
    }

    /// Every long flag of a command and of its subcommands.
    fn long_flags(command: &clap::Command, found: &mut Vec<String>) {
        found.extend(
            command
                .get_arguments()
                .filter_map(|arg| arg.get_long().map(str::to_owned)),
        );
        for sub in command.get_subcommands() {
            long_flags(sub, found);
        }
    }

    /// One line for a command and one for each of its arguments, with
    /// every name the parser accepts for it: long and short flags and
    /// their aliases, hidden ones included.
    fn surface(command: &clap::Command, path: &str, lines: &mut Vec<String>) {
        let aliases: Vec<&str> = command.get_all_aliases().collect();
        lines.push(format!("{path} aliases={aliases:?}"));
        for arg in command.get_arguments() {
            let mut names: Vec<String> = Vec::new();
            names.extend(arg.get_long().map(|long| format!("--{long}")));
            names.extend(arg.get_short().map(|short| format!("-{short}")));
            names.extend(
                arg.get_all_aliases()
                    .unwrap_or_default()
                    .iter()
                    .map(|alias| format!("--{alias}")),
            );
            names.extend(
                arg.get_all_short_aliases()
                    .unwrap_or_default()
                    .iter()
                    .map(|alias| format!("-{alias}")),
            );
            let kind = if arg.is_positional() {
                "positional"
            } else {
                "flag"
            };
            lines.push(format!("{path}: {kind} {} {names:?}", arg.get_id()));
        }
        for sub in command.get_subcommands() {
            surface(sub, &format!("{path} {}", sub.get_name()), lines);
        }
    }

    /// The whole command line of the built parser. A new subcommand, flag,
    /// short flag, alias or positional argument, however it is spelled,
    /// changes this list and fails the test.
    #[test]
    fn the_parser_has_exactly_these_subcommands_flags_and_arguments() {
        let mut command = <Cli as clap::CommandFactory>::command();
        command.build();
        let mut lines = Vec::new();
        surface(&command, "anvil", &mut lines);
        let expected = [
            "anvil aliases=[]",
            "anvil: flag help [\"--help\", \"-h\"]",
            "anvil: flag version [\"--version\", \"-V\"]",
            "anvil run aliases=[]",
            "anvil run: positional task []",
            "anvil run: flag help [\"--help\", \"-h\"]",
            "anvil setup aliases=[]",
            "anvil setup: flag output [\"--output\"]",
            "anvil setup: flag help [\"--help\", \"-h\"]",
            "anvil check aliases=[]",
            "anvil check: positional file []",
            "anvil check: flag log [\"--log\"]",
            "anvil check: flag help [\"--help\", \"-h\"]",
            "anvil help aliases=[]",
            "anvil help run aliases=[]",
            "anvil help setup aliases=[]",
            "anvil help check aliases=[]",
            "anvil help help aliases=[]",
        ];
        assert_eq!(
            lines,
            expected,
            "the command line changed:\n{}",
            lines.join("\n")
        );
    }

    #[test]
    fn the_subcommands_are_run_setup_and_check_and_no_flag_approves_in_advance() {
        let command = <Cli as clap::CommandFactory>::command();
        let names: Vec<&str> = command
            .get_subcommands()
            .map(clap::Command::get_name)
            .filter(|name| *name != "help")
            .collect();
        assert_eq!(names, ["run", "setup", "check"]);
        let mut flags = Vec::new();
        long_flags(&command, &mut flags);
        flags.retain(|flag| flag != "help" && flag != "version");
        assert_eq!(
            flags,
            ["output", "log"],
            "the only flags name a file to write and a log to verify"
        );
        for args in [
            vec!["anvil", "--approve", "run", "fix it"],
            vec!["anvil", "run", "--approve", "fix it"],
            vec!["anvil", "-y", "run", "fix it"],
            vec!["anvil", "run", "--policy", "p.toml", "fix it"],
            vec!["anvil", "--policy", "p.toml", "run", "fix it"],
            vec!["anvil", "run", "--config", "c.toml", "fix it"],
            vec!["anvil", "check", "--approve"],
            vec!["anvil", "setup", "--approve"],
            vec!["anvil", "setup", "--policy", "p.toml"],
            vec!["anvil", "setup", "extra"],
            vec!["anvil", "check", "a.toml", "--log", "b.jsonl"],
        ] {
            assert!(Cli::try_parse_from(&args).is_err(), "{args:?} parsed");
        }
        assert!(Cli::try_parse_from(["anvil", "run", "fix it"]).is_ok());
        assert!(Cli::try_parse_from(["anvil", "run"]).is_ok());
        assert!(Cli::try_parse_from(["anvil", "setup"]).is_ok());
        assert!(Cli::try_parse_from(["anvil", "setup", "--output", "p.toml"]).is_ok());
        assert!(Cli::try_parse_from(["anvil", "check"]).is_ok());
        assert!(Cli::try_parse_from(["anvil", "check", "draft.toml"]).is_ok());
        assert!(Cli::try_parse_from(["anvil", "check", "--log", "logs"]).is_ok());
    }
}
