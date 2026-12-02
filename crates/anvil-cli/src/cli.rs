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
    /// Work on a task: plan, then build once you approve the plan. Needs a
    /// terminal; there is no unattended mode.
    Run {
        /// The task.
        #[arg(required = true, trailing_var_arg = true)]
        task: Vec<String>,
    },
    // Reused by `anvil check` in a later step.
    /// Check a policy file before rollout.
    Policy {
        /// Which policy action to take.
        #[command(subcommand)]
        command: PolicyCommand,
    },
    /// Write ~/.anvil/.env and ~/.anvil/config.toml without overwriting anything
    /// already filled in; exit 2 while placeholders remain. With --endpoint, set up
    /// one OpenAI-compatible server for every role instead of the example provider.
    Setup {
        /// The base URL of an OpenAI-compatible server, such as
        /// `https://gpu.example/v1`; its model list is read first.
        #[arg(long, value_name = "URL")]
        endpoint: Option<String>,
        /// The model to use when the server lists several.
        #[arg(long, requires = "endpoint")]
        model: Option<String>,
        /// The environment variable that holds the endpoint's key
        /// (default ANVIL_ENDPOINT_KEY).
        #[arg(long, value_name = "NAME", requires = "endpoint")]
        key_env: Option<String>,
    },
    // Reused by `anvil check` in a later step.
    /// Check keys, providers and tools, one row per check with the
    /// fix for each failure.
    Doctor {
        /// List every destination the configuration can reach, and why, instead.
        #[arg(long)]
        egress: bool,
    },
    // Reused by `anvil check` in a later step.
    /// Check a session's audit log.
    Audit {
        /// Which audit action to take.
        #[command(subcommand)]
        command: AuditCommand,
    },
}

/// Subcommands under `anvil audit`.
#[derive(Debug, Subcommand)]
pub enum AuditCommand {
    /// Walk a session's hash chain and exit non-zero at the first break.
    Verify {
        /// A session id of this repository, or the path of an audit file
        /// such as a mirrored copy.
        target: String,
        /// A mirrored copy to compare with byte for byte. For a session id
        /// under a policy with `[audit] mirror_dir`, the copy there is
        /// compared without this flag.
        #[arg(long)]
        mirror: Option<std::path::PathBuf>,
    },
}

/// Subcommands under `anvil policy`.
#[derive(Debug, Subcommand)]
pub enum PolicyCommand {
    /// Validate a policy file for an administrator: syntax, schema and
    /// values. Exits 1 with the reasons when it is invalid.
    Check {
        /// The policy file to check.
        file: PathBuf,
        /// Also check that only an administrator can change the file and
        /// its folder, as anvil does at startup.
        #[arg(long)]
        ownership: bool,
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
    fn no_flag_approves_in_advance() {
        let mut flags = Vec::new();
        long_flags(&<Cli as clap::CommandFactory>::command(), &mut flags);
        assert!(flags.contains(&"endpoint".to_owned()), "{flags:?}");
        for removed in ["yes", "allow-tool", "allow_tool"] {
            assert!(!flags.iter().any(|flag| flag == removed), "{flags:?}");
        }
        for args in [
            vec!["anvil", "--yes", "run", "fix it"],
            vec!["anvil", "run", "--yes", "fix it"],
            vec!["anvil", "-y", "run", "fix it"],
            vec!["anvil", "--allow-tool", "edit_file", "run", "fix it"],
            vec!["anvil", "run", "--allow-tool", "edit_file", "fix it"],
            vec!["anvil", "run", "--allow-tool=edit_file", "fix it"],
            vec!["anvil", "doctor", "--yes"],
        ] {
            assert!(Cli::try_parse_from(&args).is_err(), "{args:?} parsed");
        }
        assert!(Cli::try_parse_from(["anvil", "run", "fix it"]).is_ok());
    }
}
