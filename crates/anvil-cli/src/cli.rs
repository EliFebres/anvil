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

    #[test]
    fn the_subcommands_are_run_and_check_and_no_flag_approves_in_advance() {
        let command = <Cli as clap::CommandFactory>::command();
        let names: Vec<&str> = command
            .get_subcommands()
            .map(clap::Command::get_name)
            .filter(|name| *name != "help")
            .collect();
        assert_eq!(names, ["run", "check"]);
        let mut flags = Vec::new();
        long_flags(&command, &mut flags);
        flags.retain(|flag| flag != "help" && flag != "version");
        assert_eq!(
            flags,
            ["log"],
            "the only flag is the one that names a log to verify"
        );
        for args in [
            vec!["anvil", "--approve", "run", "fix it"],
            vec!["anvil", "run", "--approve", "fix it"],
            vec!["anvil", "-y", "run", "fix it"],
            vec!["anvil", "run", "--policy", "p.toml", "fix it"],
            vec!["anvil", "--policy", "p.toml", "run", "fix it"],
            vec!["anvil", "run", "--config", "c.toml", "fix it"],
            vec!["anvil", "check", "--approve"],
            vec!["anvil", "check", "a.toml", "--log", "b.jsonl"],
        ] {
            assert!(Cli::try_parse_from(&args).is_err(), "{args:?} parsed");
        }
        assert!(Cli::try_parse_from(["anvil", "run", "fix it"]).is_ok());
        assert!(Cli::try_parse_from(["anvil", "run"]).is_ok());
        assert!(Cli::try_parse_from(["anvil", "check"]).is_ok());
        assert!(Cli::try_parse_from(["anvil", "check", "draft.toml"]).is_ok());
        assert!(Cli::try_parse_from(["anvil", "check", "--log", "logs"]).is_ok());
    }
}
