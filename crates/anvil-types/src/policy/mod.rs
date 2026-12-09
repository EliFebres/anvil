//! The policy: the one file that says what Anvil may do on a machine.
//!
//! The file sits at a fixed system path ([`system_path`]). No environment
//! variable, flag or file moves it or turns it off; tests pass another
//! path to [`load`] as a function argument. Before it is read at startup,
//! [`ownership::check`] makes sure only an administrator can change it
//! ([`load_checked`] does both).
//!
//! Anvil does not run without it. A policy that is missing, cannot be
//! read, is not safely owned, does not parse, has an unknown key or names
//! a version other than [`POLICY_VERSION`] is an error that says what is
//! wrong and what to do.
//!
//! The file names the models and so the only addresses Anvil may contact
//! ([`model`]), the folder the session logs go to, and what the model may do: whether file changes and
//! commands ask every time, which commands exist at all, which files are
//! never read, the token ceiling and extra redaction patterns.

pub mod model;
pub mod ownership;

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::flags::ShellRule;
use crate::shell::{ShellMode, validate_shell};

pub use model::{
    Api, Auth, Endpoint, ModelPolicy, ModelTarget, ProviderKind, Role, RoleModel, Targets,
    ToolCalls, parse_endpoint,
};

/// The policy file name inside the system folder.
pub const POLICY_FILE: &str = "policy.toml";

/// The one schema version this build understands.
pub const POLICY_VERSION: u32 = 2;

/// The document that describes the policy file.
pub const SETUP_DOC: &str = "docs/SETUP.md";

/// The default of `[limits] session_tokens`.
pub const DEFAULT_SESSION_TOKENS: u64 = 2_000_000;

/// The system folder that holds the policy.
///
/// # Returns
///
/// `C:\ProgramData\anvil`. The path is a fixed literal, not
/// `%ProgramData%`, which a user can change for their own processes.
pub fn system_dir() -> PathBuf {
    PathBuf::from(r"C:\ProgramData\anvil")
}

/// The one path Anvil reads a policy from.
///
/// # Returns
///
/// [`system_dir`] joined with [`POLICY_FILE`].
pub fn system_path() -> PathBuf {
    system_dir().join(POLICY_FILE)
}

/// Why a policy file cannot be used. Each one stops Anvil.
#[derive(Debug, Error)]
pub enum PolicyError {
    /// There is no file at the path.
    #[error(
        "there is no policy file at {path}. Anvil does not run without one. An administrator installs it; {SETUP_DOC} describes the file, and `anvil check <file>` validates a draft"
    )]
    Missing {
        /// The file.
        path: PathBuf,
    },
    /// The file exists but cannot be read.
    #[error(
        "the policy file {path} cannot be read: {source}. Ask an administrator to check that the file exists and that every user may read it"
    )]
    Read {
        /// The file.
        path: PathBuf,
        /// The I/O error.
        #[source]
        source: std::io::Error,
    },
    /// The file or its folder could be changed by someone other than an
    /// administrator.
    #[error("the policy file {path} is not safely owned: {detail}")]
    Unsafe {
        /// The file.
        path: PathBuf,
        /// Which check failed and how to fix it.
        detail: String,
    },
    /// The file is written in the format of an earlier release.
    #[error(
        "the policy file {path} is in an old format ({found}). The policy format changed in Anvil 0.2.1: write a `version = {POLICY_VERSION}` file as {SETUP_DOC} describes"
    )]
    OldFormat {
        /// The file.
        path: PathBuf,
        /// What marks it as old, such as `version = 1`.
        found: String,
    },
    /// The file is not valid TOML for the policy schema, or has an unknown key.
    #[error(
        "the policy file {path} is invalid: {source}. Correct the file; {SETUP_DOC} lists every key"
    )]
    Parse {
        /// The file.
        path: PathBuf,
        /// The TOML error.
        #[source]
        source: toml::de::Error,
    },
    /// The file parses but breaks a rule of its own.
    #[error(
        "the policy file {path} is invalid: {detail}. Correct the file; {SETUP_DOC} lists every key"
    )]
    Invalid {
        /// The file.
        path: PathBuf,
        /// What is wrong.
        detail: String,
    },
}

/// `[logs]`: where the session logs go.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogsPolicy {
    /// The absolute folder every session's log is written under.
    pub dir: PathBuf,
}

impl LogsPolicy {
    /// Whether the log folder is on a network share (a UNC path).
    ///
    /// The log folder is the one path Anvil writes outside the project,
    /// and a share users can add files to but not change is a good place
    /// for it, so this is allowed and reported.
    ///
    /// # Returns
    ///
    /// `true` for a UNC path.
    pub fn on_network_share(&self) -> bool {
        use std::path::{Component, Prefix};
        matches!(
            self.dir.components().next(),
            Some(Component::Prefix(prefix))
                if matches!(prefix.kind(), Prefix::UNC(..) | Prefix::VerbatimUNC(..))
        )
    }
}

/// When a person is asked before a file change or a command.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ApprovalMode {
    /// Before every one.
    #[default]
    Each,
    /// Not for a file or command the approved plan named; before every
    /// other one.
    Plan,
}

impl ApprovalMode {
    /// The mode as written in the policy file.
    ///
    /// # Returns
    ///
    /// `each` or `plan`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Each => "each",
            Self::Plan => "plan",
        }
    }
}

/// `[approvals]`: when a person is asked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ApprovalsPolicy {
    /// File changes (`write_file`, `replace_lines`, `delete_file`). Default
    /// `each`.
    pub edits: ApprovalMode,
    /// Commands (`shell`). Default `each`.
    pub commands: ApprovalMode,
}

/// `[shell]`: which commands the `shell` tool may run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ShellPolicy {
    /// `off` or `allowlist`. Default `off`: the tool does not exist.
    pub mode: ShellMode,
    /// Argument-prefix patterns for `allowlist` mode, such as `cargo test *`.
    pub allow: Vec<String>,
    /// `[[shell.rules]]`: flag rules for single programs, on top of the
    /// built-in ones ([`crate::flags`]).
    pub rules: Vec<ShellRule>,
}

/// `[files]`: what the file tools never read.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct FilesPolicy {
    /// Path globs the file tools refuse and searches skip, on top of the
    /// built-in list of secret files.
    pub deny: Vec<String>,
}

/// `[limits]`: the ceiling on spending.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct LimitsPolicy {
    /// Weighted tokens (input, output and a tenth of cached input) a
    /// session may use before it stops. Default 2000000.
    pub session_tokens: u64,
}

impl Default for LimitsPolicy {
    fn default() -> Self {
        Self {
            session_tokens: DEFAULT_SESSION_TOKENS,
        }
    }
}

/// One pattern a policy adds to redaction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RedactionPattern {
    /// The kind written into `[REDACTED:<kind>]`: lowercase letters,
    /// digits, `_` and `-`.
    pub kind: String,
    /// The regular expression (Rust `regex` syntax).
    pub regex: String,
}

/// `[redaction]`: shapes redacted besides the built-in ones. Redaction
/// itself is always on.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct RedactionPolicy {
    /// Extra patterns.
    pub patterns: Vec<RedactionPattern>,
}

impl RedactionPolicy {
    /// The policy's patterns in the form the redactor takes.
    ///
    /// # Returns
    ///
    /// One [`crate::redact::ExtraPattern`] per entry of `patterns`.
    pub fn extra_patterns(&self) -> Vec<crate::redact::ExtraPattern> {
        self.patterns
            .iter()
            .map(|pattern| crate::redact::ExtraPattern {
                kind: pattern.kind.clone(),
                regex: pattern.regex.clone(),
            })
            .collect()
    }
}

/// The whole policy file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    /// The schema version; must be [`POLICY_VERSION`].
    pub version: u32,
    /// The model and the one address Anvil may contact.
    pub model: ModelPolicy,
    /// Where the session logs go.
    pub logs: LogsPolicy,
    /// When a person is asked.
    #[serde(default)]
    pub approvals: ApprovalsPolicy,
    /// Which commands the `shell` tool may run.
    #[serde(default)]
    pub shell: ShellPolicy,
    /// What the file tools never read.
    #[serde(default)]
    pub files: FilesPolicy,
    /// The ceiling on spending.
    #[serde(default)]
    pub limits: LimitsPolicy,
    /// Extra redaction patterns.
    #[serde(default)]
    pub redaction: RedactionPolicy,
}

impl Policy {
    /// What the policy lets Anvil do, in sentences an administrator can
    /// read without knowing the file format.
    ///
    /// # Returns
    ///
    /// Three sentences: what Anvil may do to files, which commands it may
    /// run and the one address it may contact; what a person may approve
    /// for the rest of a task; then where the session logs go.
    pub fn summary(&self) -> String {
        let files = match self.approvals.edits {
            ApprovalMode::Each => "change them after asking each time",
            ApprovalMode::Plan => {
                "change the files an approved plan names without asking again and any other file after asking"
            }
        };
        let commands = match (self.shell.mode, self.approvals.commands) {
            (ShellMode::Off, _) => "run no commands".to_owned(),
            (ShellMode::Allowlist, ApprovalMode::Each) => format!(
                "run only the listed commands after asking each time ({})",
                self.shell.allow.join("; ")
            ),
            (ShellMode::Allowlist, ApprovalMode::Plan) => format!(
                "run only the listed commands, those an approved plan names without asking again and any other after asking ({})",
                self.shell.allow.join("; ")
            ),
        };
        format!(
            "Anvil may read files in this project, {files}, {commands}, and contact {} only. A person may approve one file or one exact command for the rest of a task. It writes one log for each session under {}{}.",
            self.model.address_list(),
            self.logs.dir.display(),
            if self.logs.on_network_share() {
                ", which is a network share"
            } else {
                ""
            }
        )
    }
}

impl Policy {
    /// What an administrator should know about this policy that is
    /// allowed but easy to overlook. `anvil check` prints each as a row
    /// or a note.
    ///
    /// # Returns
    ///
    /// One sentence for a log folder on a network share, and one for each
    /// `[shell] allow` pattern that names a subcommand which downloads or
    /// installs software.
    pub fn notes(&self) -> Vec<String> {
        let mut notes = Vec::new();
        if self.logs.on_network_share() {
            notes.push(format!(
                "[logs] dir = {} is a network share: the session logs leave this machine for that server",
                self.logs.dir.display()
            ));
        }
        for text in &self.shell.allow {
            let named = crate::shell::CommandPattern::parse(text)
                .ok()
                .and_then(|pattern| pattern.fetches_or_installs());
            if let Some(phrase) = named {
                notes.push(format!(
                    "[shell] allow holds `{text}`: `{phrase}` downloads or installs software, so the model can, once a person approves the command"
                ));
            }
        }
        for rule in &self.shell.rules {
            for flag in &rule.allow_flags {
                notes.push(format!(
                    "[[shell.rules]] lets `{}` take `{flag}`: the model can then run code it writes on the command line, once a person approves the command",
                    rule.program
                ));
            }
        }
        notes
    }
}

/// A policy read from disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedPolicy {
    /// The policy.
    pub policy: Policy,
    /// Where it was read from.
    pub path: PathBuf,
    /// The SHA-256 of the file's bytes, lowercase hex.
    pub sha256: String,
}

impl LoadedPolicy {
    /// The label session logs and `anvil check` use for this policy.
    ///
    /// # Returns
    ///
    /// `sha256:<hex>` of the policy file.
    pub fn label(&self) -> String {
        format!("sha256:{}", self.sha256)
    }
}

/// Parses and checks policy text.
///
/// # Arguments
///
/// * `text` - The file's contents.
/// * `path` - The file, for error messages.
///
/// # Returns
///
/// The policy.
///
/// # Errors
///
/// [`PolicyError::OldFormat`] for `version = 1` or a file with a
/// `[network]` table, [`PolicyError::Parse`] for bad TOML or an unknown
/// key, and [`PolicyError::Invalid`] when a value breaks a rule: another
/// version, an endpoint that is not a usable URL or uses plain http to a
/// host that is not loopback, an empty model name, a context window or
/// token ceiling of zero, a relative path, a client certificate without
/// its key, a proxy that is not a scheme, a host and an optional port,
/// that carries credentials or that goes with a plain http endpoint, a
/// `[shell]` table whose keys do not fit together or a pattern that breaks
/// the rules of [`crate::shell::CommandPattern`], a `[files] deny` pattern
/// that does not compile, or a redaction pattern that does not compile,
/// matches the empty string or has a bad kind. Nothing a session checks
/// later is left out here, so `anvil check <file>` and a session agree.
pub fn parse(text: &str, path: &Path) -> Result<Policy, PolicyError> {
    let parse_error = |source| PolicyError::Parse {
        path: path.to_path_buf(),
        source,
    };
    let invalid = |detail: String| PolicyError::Invalid {
        path: path.to_path_buf(),
        detail,
    };
    let table: toml::Table = toml::from_str(text).map_err(parse_error)?;
    let version = table.get("version").and_then(toml::Value::as_integer);
    let old = if version == Some(1) {
        Some("version = 1")
    } else if table.contains_key("network") {
        Some("it has a [network] table")
    } else {
        None
    };
    if let Some(found) = old {
        return Err(PolicyError::OldFormat {
            path: path.to_path_buf(),
            found: found.to_owned(),
        });
    }
    if let Some(other) = version.filter(|version| *version != i64::from(POLICY_VERSION)) {
        return Err(invalid(format!(
            "version = {other} is not supported; this Anvil reads version = {POLICY_VERSION}"
        )));
    }
    let policy: Policy = toml::from_str(text).map_err(parse_error)?;
    model::validate(&policy.model).map_err(invalid)?;
    if !policy.logs.dir.is_absolute() {
        return Err(invalid(format!(
            "[logs] dir = {} must be an absolute path",
            policy.logs.dir.display()
        )));
    }
    validate_shell(policy.shell.mode, &policy.shell.allow).map_err(invalid)?;
    if policy.shell.mode == ShellMode::Off && !policy.shell.rules.is_empty() {
        return Err(invalid(
            "[[shell.rules]] is only used with [shell] mode = \"allowlist\"".to_owned(),
        ));
    }
    crate::flags::validate_rules(&policy.shell.rules).map_err(invalid)?;
    crate::deny::DenyList::parse(&policy.files.deny)
        .map_err(|reason| invalid(format!("[files] deny: {reason}")))?;
    if policy.limits.session_tokens == 0 {
        return Err(invalid(
            "[limits] session_tokens must be greater than 0".to_owned(),
        ));
    }
    for pattern in &policy.redaction.patterns {
        crate::redact::compile_extra(&pattern.kind, &pattern.regex)
            .map_err(|error| invalid(format!("[redaction] patterns: {error}")))?;
    }
    Ok(policy)
}

/// Reads and checks the policy at `path`, without the ownership check.
///
/// Startup calls [`load_checked`]; `anvil check <file>` and tests call
/// this alone.
///
/// # Arguments
///
/// * `path` - The policy file.
///
/// # Returns
///
/// The policy.
///
/// # Errors
///
/// [`PolicyError::Missing`] when there is no file, [`PolicyError::Read`]
/// when it cannot be read, otherwise as [`parse`].
pub fn load(path: &Path) -> Result<LoadedPolicy, PolicyError> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(PolicyError::Missing {
                path: path.to_path_buf(),
            });
        }
        Err(source) => {
            return Err(PolicyError::Read {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    let text = String::from_utf8(bytes.clone()).map_err(|_| PolicyError::Invalid {
        path: path.to_path_buf(),
        detail: "the file is not UTF-8 text".to_owned(),
    })?;
    let policy = parse(&text, path)?;
    let sha256 = Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok(LoadedPolicy {
        policy,
        path: path.to_path_buf(),
        sha256,
    })
}

/// Checks who can change the policy at `path`, then reads it.
///
/// # Arguments
///
/// * `path` - The policy file; the binary passes [`system_path`].
///
/// # Returns
///
/// The policy.
///
/// # Errors
///
/// [`PolicyError::Missing`] when there is no file, [`PolicyError::Read`]
/// when the file cannot be inspected, [`PolicyError::Unsafe`] when it or
/// its folder could be changed by someone other than an administrator,
/// otherwise as [`load`].
pub fn load_checked(path: &Path) -> Result<LoadedPolicy, PolicyError> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(PolicyError::Missing {
                path: path.to_path_buf(),
            });
        }
        Err(source) => {
            return Err(PolicyError::Read {
                path: path.to_path_buf(),
                source,
            });
        }
    }
    ownership::check(path).map_err(|detail| PolicyError::Unsafe {
        path: path.to_path_buf(),
        detail,
    })?;
    load(path)
}

#[cfg(test)]
mod tests;
