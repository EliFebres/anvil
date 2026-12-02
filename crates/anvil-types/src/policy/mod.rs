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
//! The file names the one model endpoint Anvil may contact, the folder the
//! session logs go to, and what the model may do: whether file changes and
//! commands ask every time, which commands exist at all, which files are
//! never read, the token ceiling and extra redaction patterns.

pub mod ownership;

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::shell::{ShellMode, validate_shell};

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

/// `[model]`: the one model Anvil talks to and how the connection is made.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelPolicy {
    /// The base URL of an OpenAI-compatible API, such as
    /// `https://models.internal.example/v1`. Its scheme, host and port are
    /// the only address Anvil may contact. Plain `http` is accepted only
    /// for a loopback host.
    pub endpoint: String,
    /// The model name exactly as the server expects it.
    pub name: String,
    /// The model's context window in tokens.
    pub context_window: u32,
    /// The environment variable that holds the API key. Absent: requests
    /// carry no `Authorization` header.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    /// A PEM file of certificate authorities. When set, server certificates
    /// are verified against these alone instead of the system's store.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_bundle: Option<PathBuf>,
    /// A PEM client certificate chain for mutual TLS; needs `client_key`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_cert: Option<PathBuf>,
    /// The PEM private key of `client_cert`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_key: Option<PathBuf>,
    /// An `http://` or `https://` proxy URL without credentials that every
    /// request goes through. Absent: no proxy, and proxy environment
    /// variables are ignored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy: Option<String>,
    /// How the model writes its tool calls. Default `native`.
    #[serde(default)]
    pub tool_calls: ToolCalls,
}

/// How the model writes its tool calls.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolCalls {
    /// Through the API's own tool-call fields.
    #[default]
    Native,
    /// As a fenced block in its text, for a model whose server does not
    /// parse tool calls.
    Text,
}

impl ModelPolicy {
    /// The scheme, host and port of `endpoint`.
    ///
    /// # Returns
    ///
    /// The parts.
    ///
    /// # Errors
    ///
    /// A sentence saying why the endpoint is not usable; see
    /// [`parse_endpoint`].
    pub fn endpoint_parts(&self) -> Result<Endpoint, String> {
        parse_endpoint(&self.endpoint)
    }

    /// The one `host:port` Anvil may contact.
    ///
    /// # Returns
    ///
    /// The pair with the host in lower case, or the endpoint as written
    /// when it does not parse (a loaded policy always parses).
    pub fn host_port(&self) -> String {
        self.endpoint_parts()
            .map_or_else(|_| self.endpoint.clone(), |parts| parts.host_port())
    }
}

/// The parts of a model endpoint that decide where requests go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    /// Whether the scheme is `https`.
    pub tls: bool,
    /// The host in lower case; an IPv6 address keeps its brackets and is
    /// written as an HTTP client writes it.
    pub host: String,
    /// The port, filled in from the scheme when the URL leaves it out.
    pub port: u16,
}

impl Endpoint {
    /// The pair as text. The policy summary, `anvil check` and the session
    /// log all print an address through here, and it is the text the HTTP
    /// client compares a request's address with.
    ///
    /// # Returns
    ///
    /// `host:port`.
    pub fn host_port(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }

    /// Whether the host is this machine: `localhost`, `127.0.0.0/8` or `::1`.
    ///
    /// # Returns
    ///
    /// `true` for a loopback host.
    pub fn is_loopback(&self) -> bool {
        self.host == "localhost"
            || self
                .host
                .trim_matches(['[', ']'])
                .parse::<IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    }
}

/// Reads the scheme, host and port of a model endpoint.
///
/// The accepted form is narrow on purpose, so the address this function
/// reports is the address the HTTP client connects to: `http://` or
/// `https://`, a DNS name, an IPv4 address in dotted decimal or a
/// bracketed IPv6 address, an optional port, an optional path. Credentials
/// (`user@`), a query, a fragment, a backslash and white space are refused.
///
/// # Arguments
///
/// * `url` - The endpoint as the policy writes it.
///
/// # Returns
///
/// The parts, the port defaulting to 443 for `https` and 80 for `http`.
///
/// # Errors
///
/// A sentence saying what is wrong with the URL.
pub fn parse_endpoint(url: &str) -> Result<Endpoint, String> {
    let (tls, rest) = if let Some(rest) = url.strip_prefix("https://") {
        (true, rest)
    } else if let Some(rest) = url.strip_prefix("http://") {
        (false, rest)
    } else {
        return Err(format!("`{url}` must start with https:// or http://"));
    };
    if let Some(bad) = url
        .chars()
        .find(|c| c.is_whitespace() || c.is_control() || matches!(c, '?' | '#' | '\\' | '@'))
    {
        return Err(format!(
            "`{url}` holds `{}`; an endpoint is a scheme, a host, an optional port and a path",
            bad.escape_debug()
        ));
    }
    let authority = rest.split('/').next().unwrap_or_default();
    let (host, port) = if let Some(inner) = authority.strip_prefix('[') {
        let (address, after) = inner
            .split_once(']')
            .ok_or_else(|| format!("`{url}` has an unclosed `[`"))?;
        let address: Ipv6Addr = address
            .parse()
            .map_err(|_| format!("`{url}`: `{address}` is not an IPv6 address"))?;
        let port = match after.strip_prefix(':') {
            Some(port) => Some(port),
            None if after.is_empty() => None,
            None => return Err(format!("`{url}` has text after the address")),
        };
        (format!("[{}]", ipv6_text(address)), port)
    } else {
        let (host, port) = match authority.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        };
        check_host_name(url, host)?;
        (host.to_ascii_lowercase(), port)
    };
    let port = match port {
        Some(text) => text
            .parse::<u16>()
            .ok()
            .filter(|port| *port != 0 && text.chars().all(|c| c.is_ascii_digit()))
            .ok_or_else(|| format!("`{url}`: `{text}` is not a port number"))?,
        None if tls => 443,
        None => 80,
    };
    Ok(Endpoint { tls, host, port })
}

/// An IPv6 address as an HTTP client writes it in a URL: eight groups in
/// lower-case hexadecimal, the first longest run of two or more zero
/// groups written as `::`, and no dotted quad, so an IPv4-mapped address
/// is `::ffff:a00:1`.
fn ipv6_text(address: Ipv6Addr) -> String {
    let groups = address.segments();
    let (mut best_start, mut best_len) = (0, 0);
    let mut index = 0;
    while index < groups.len() {
        let run = groups[index..]
            .iter()
            .take_while(|group| **group == 0)
            .count();
        if run > best_len {
            (best_start, best_len) = (index, run);
        }
        index += run.max(1);
    }
    if best_len < 2 {
        return groups.map(|group| format!("{group:x}")).join(":");
    }
    let hex = |groups: &[u16]| -> String {
        let text: Vec<String> = groups.iter().map(|group| format!("{group:x}")).collect();
        text.join(":")
    };
    format!(
        "{}::{}",
        hex(&groups[..best_start]),
        hex(&groups[best_start + best_len..])
    )
}

/// Checks a host that is not a bracketed IPv6 address: a DNS name, or an
/// IPv4 address in dotted decimal.
fn check_host_name(url: &str, host: &str) -> Result<(), String> {
    let plain = !host.is_empty()
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
        && host.split('.').all(|label| !label.is_empty());
    if !plain {
        return Err(format!(
            "`{url}` needs a host: a DNS name, an IPv4 address or an IPv6 address in brackets"
        ));
    }
    // The HTTP client decodes such a label and refuses the ones that do
    // not decode; this crate cannot, so the two would not agree.
    if host
        .split('.')
        .any(|label| label.to_ascii_lowercase().starts_with("xn--"))
    {
        return Err(format!(
            "`{url}`: an internationalized name (a label that starts with `xn--`) is not accepted; use another name of the server or its address"
        ));
    }
    // A host whose last label is a number is an IPv4 address to an HTTP
    // client, which also reads short and hexadecimal forms; only dotted
    // decimal is accepted here, so both read the same address.
    let last = host.rsplit('.').next().unwrap_or_default();
    let numeric = last.chars().all(|c| c.is_ascii_digit())
        || last.starts_with("0x")
        || last.starts_with("0X");
    if numeric && host.parse::<Ipv4Addr>().is_err() {
        return Err(format!(
            "`{url}`: write the IPv4 address `{host}` as four decimal numbers"
        ));
    }
    Ok(())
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
    /// File changes (`write_file`, `edit_file`, `delete_file`). Default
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
            self.model.host_port(),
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
    validate_model(&policy.model).map_err(invalid)?;
    if !policy.logs.dir.is_absolute() {
        return Err(invalid(format!(
            "[logs] dir = {} must be an absolute path",
            policy.logs.dir.display()
        )));
    }
    validate_shell(policy.shell.mode, &policy.shell.allow).map_err(invalid)?;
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

/// Checks the `[model]` table.
fn validate_model(model: &ModelPolicy) -> Result<(), String> {
    let endpoint = model
        .endpoint_parts()
        .map_err(|reason| format!("[model] endpoint: {reason}"))?;
    if !endpoint.tls && !endpoint.is_loopback() {
        return Err(format!(
            "[model] endpoint = \"{}\" uses plain http; only https is accepted, except for localhost, 127.0.0.0/8 and [::1]",
            model.endpoint
        ));
    }
    if model.name.trim().is_empty() {
        return Err("[model] name must not be empty".to_owned());
    }
    if model.context_window == 0 {
        return Err("[model] context_window must be greater than 0".to_owned());
    }
    if let Some(name) = &model.api_key_env {
        let usable =
            !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !usable {
            return Err(format!(
                "[model] api_key_env = \"{name}\" is not the name of an environment variable (letters, digits and `_`); it names the variable, it never holds the key"
            ));
        }
    }
    for (key, path) in [
        ("ca_bundle", &model.ca_bundle),
        ("client_cert", &model.client_cert),
        ("client_key", &model.client_key),
    ] {
        if let Some(path) = path
            && !path.is_absolute()
        {
            return Err(format!(
                "[model] {key} = {} must be an absolute path",
                path.display()
            ));
        }
    }
    if model.client_cert.is_some() != model.client_key.is_some() {
        return Err("[model] client_cert and client_key must be set together".to_owned());
    }
    if let Some(proxy) = &model.proxy {
        validate_proxy(proxy)?;
        if !endpoint.tls {
            return Err(format!(
                "[model] proxy cannot be used with the plain http endpoint \"{}\": the request and its API key would cross the proxy unencrypted. Use an https endpoint, or remove the proxy",
                model.endpoint
            ));
        }
    }
    Ok(())
}

/// Checks `[model] proxy`: an `http://` or `https://` URL with a host, an
/// optional port and nothing else, read by the same rules as the endpoint
/// ([`parse_endpoint`]).
fn validate_proxy(proxy: &str) -> Result<(), String> {
    if proxy.contains('@') {
        return Err(format!(
            "[model] proxy = \"{proxy}\" carries credentials, and the policy file is readable by every user"
        ));
    }
    parse_endpoint(proxy).map_err(|reason| format!("[model] proxy: {reason}"))?;
    let after_scheme = proxy.split_once("://").map_or("", |(_, rest)| rest);
    match after_scheme.split_once('/') {
        Some((_, path)) if !path.is_empty() => Err(format!(
            "[model] proxy = \"{proxy}\" has a path; a proxy is a scheme, a host and an optional port"
        )),
        _ => Ok(()),
    }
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
