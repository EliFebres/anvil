//! The `[model]` table: which models Anvil talks to and where they are.
//!
//! A policy names its models in one of two ways. With the default
//! provider, `endpoint` is the base URL of an OpenAI-compatible server the
//! organization hosts. With `provider = "azure-foundry"`, `resource` is the
//! name of a Microsoft Foundry resource and Anvil builds the URLs itself.
//!
//! Security rule: the addresses Anvil may contact come from this table and
//! nothing else. [`ModelPolicy::targets`] is the one function that turns
//! the table into the models of a session, each with its base URL, and
//! every later step (the egress list, the providers, `anvil check`, the
//! log) reads that result. A Foundry resource name is checked by
//! [`check_resource`] so that it can only ever be one DNS label in front of
//! a fixed Microsoft domain.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// The domain of a Foundry resource's OpenAI-compatible route.
pub const FOUNDRY_OPENAI_DOMAIN: &str = "openai.azure.com";

/// The domain of a Foundry resource's Claude route.
pub const FOUNDRY_ANTHROPIC_DOMAIN: &str = "services.ai.azure.com";

/// The longest Foundry resource name accepted.
const MAX_RESOURCE_CHARS: usize = 64;

/// `[model]`: the models Anvil talks to and how the connection is made.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelPolicy {
    /// Who serves the models. Default `openai-compatible`.
    #[serde(default)]
    pub provider: ProviderKind,
    /// With `openai-compatible`: the base URL of the API, such as
    /// `https://models.internal.example/v1`. Its scheme, host and port are
    /// the only address Anvil may contact. Plain `http` is accepted only
    /// for a loopback host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// With `azure-foundry`: the name of the Foundry resource. The
    /// addresses Anvil may contact are built from it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
    /// With `azure-foundry`: how requests are authenticated. Required, so
    /// a static key is used only when the policy says so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<Auth>,
    /// The one model for both steps, on the OpenAI-compatible route, named
    /// as the server expects it. Set this with `context_window`, or set
    /// `[model.planner]` and `[model.executor]` instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The context window of `name`, in tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u32>,
    /// The environment variable that holds the API key. Absent: requests
    /// carry no key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    /// A PEM file of certificate authorities. When set, server certificates
    /// are verified against these alone instead of the system's store.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_bundle: Option<PathBuf>,
    /// The full path of the Azure CLI's `az.cmd`, for `auth = "entra"`.
    /// When it is not set the standard install location is used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub azure_cli: Option<PathBuf>,
    /// A PEM file of certificate authorities trusted in addition to the
    /// Windows certificate store, such as the root of a TLS inspection
    /// proxy that is not installed in the store. Not with `ca_bundle`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_roots: Option<PathBuf>,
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
    /// How a model on the OpenAI-compatible route writes its tool calls.
    /// Default `native`.
    #[serde(default)]
    pub tool_calls: ToolCalls,
    /// `[model.planner]`: the model that writes the plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub planner: Option<RoleModel>,
    /// `[model.executor]`: the model that builds the approved plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executor: Option<RoleModel>,
}

/// Who serves the models.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProviderKind {
    /// A server the organization hosts, at `[model] endpoint`.
    #[default]
    #[serde(rename = "openai-compatible")]
    OpenAiCompatible,
    /// A Microsoft Foundry resource, named by `[model] resource`.
    #[serde(rename = "azure-foundry")]
    AzureFoundry,
}

/// How requests to a Foundry resource are authenticated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Auth {
    /// An Entra ID access token from the Azure CLI the user signed in
    /// with. No key is stored or configured.
    Entra,
    /// A static key from the variable `[model] api_key_env` names.
    ApiKey,
}

/// The API a model is served through.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Api {
    /// OpenAI-compatible chat completions.
    #[default]
    Openai,
    /// Anthropic Messages, for Claude models.
    Anthropic,
}

/// The step of a task a model works in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Writes the plan, with the read tools only.
    Planner,
    /// Builds the approved plan.
    Executor,
}

impl Role {
    /// The role as the policy file and the log write it.
    ///
    /// # Returns
    ///
    /// `planner` or `executor`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Planner => "planner",
            Self::Executor => "executor",
        }
    }
}

/// `[model.planner]` or `[model.executor]`: the model of one step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoleModel {
    /// The API the model is served through. Default `openai`.
    #[serde(default)]
    pub api: Api,
    /// The deployment or model name, sent in each request's `model` field.
    pub deployment: String,
    /// The model's context window, in tokens.
    pub context_window: u32,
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

/// One model of a session, resolved from the policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelTarget {
    /// The step it works in.
    pub role: Role,
    /// The API it is served through.
    pub api: Api,
    /// The base URL requests go to; the protocol adds its own path.
    pub base_url: String,
    /// The deployment or model name.
    pub name: String,
    /// Its context window, in tokens.
    pub context_window: u32,
}

/// The two models of a session. A policy that names one model has the same
/// model in both places.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Targets {
    /// The model that writes the plan.
    pub planner: ModelTarget,
    /// The model that builds the approved plan.
    pub executor: ModelTarget,
}

impl Targets {
    /// Both models, the planner first.
    ///
    /// # Returns
    ///
    /// The two targets.
    pub fn both(&self) -> [&ModelTarget; 2] {
        [&self.planner, &self.executor]
    }

    /// Whether one model does both steps.
    ///
    /// # Returns
    ///
    /// `true` when the planner and the executor are the same deployment on
    /// the same route.
    pub fn is_one_model(&self) -> bool {
        self.planner.api == self.executor.api
            && self.planner.base_url == self.executor.base_url
            && self.planner.name == self.executor.name
    }
}

impl ModelPolicy {
    /// A table for one model on an OpenAI-compatible server, with every
    /// optional key left out.
    ///
    /// # Arguments
    ///
    /// * `endpoint` - The server's base URL.
    /// * `name` - The model name as the server expects it.
    /// * `context_window` - The model's context window, in tokens.
    ///
    /// # Returns
    ///
    /// The table.
    pub fn openai_compatible(endpoint: &str, name: &str, context_window: u32) -> Self {
        Self {
            provider: ProviderKind::OpenAiCompatible,
            endpoint: Some(endpoint.to_owned()),
            resource: None,
            auth: None,
            name: Some(name.to_owned()),
            context_window: Some(context_window),
            api_key_env: None,
            azure_cli: None,
            ca_bundle: None,
            extra_roots: None,
            client_cert: None,
            client_key: None,
            proxy: None,
            tool_calls: ToolCalls::Native,
            planner: None,
            executor: None,
        }
    }

    /// The models of a session, each with the base URL its requests go to.
    ///
    /// This is the one place the table turns into addresses. With the
    /// Foundry provider a URL is built from the resource name and a fixed
    /// Microsoft domain: `<resource>.openai.azure.com` for the OpenAI
    /// route and `<resource>.services.ai.azure.com` for the Claude route.
    ///
    /// # Returns
    ///
    /// The planner and the executor.
    ///
    /// # Errors
    ///
    /// A sentence saying which keys do not fit together: no model named,
    /// `name` beside a role table, a missing `endpoint` or `resource`, a
    /// resource name that is not one DNS label, or the Claude route on a
    /// server that is not Foundry.
    pub fn targets(&self) -> Result<Targets, String> {
        let single = match (&self.name, self.context_window) {
            (Some(name), Some(context_window)) => Some(RoleModel {
                api: Api::Openai,
                deployment: name.clone(),
                context_window,
            }),
            (None, None) => None,
            _ => return Err("[model] name and context_window must be set together".to_owned()),
        };
        let (planner, executor) = match (single, &self.planner, &self.executor) {
            (Some(one), None, None) => (one.clone(), one),
            (Some(_), _, _) => {
                return Err(
                    "[model] name is the one model for both steps; remove name and context_window, or remove [model.planner] and [model.executor]"
                        .to_owned(),
                );
            }
            (None, None, None) => {
                return Err(
                    "[model] names no model: set name and context_window, or [model.planner] and [model.executor]"
                        .to_owned(),
                );
            }
            (None, Some(planner), Some(executor)) => (planner.clone(), executor.clone()),
            // One table alone is the model of both steps.
            (None, Some(one), None) | (None, None, Some(one)) => (one.clone(), one.clone()),
        };
        Ok(Targets {
            planner: self.target(Role::Planner, &planner)?,
            executor: self.target(Role::Executor, &executor)?,
        })
    }

    /// Resolves one role's model to its base URL.
    fn target(&self, role: Role, model: &RoleModel) -> Result<ModelTarget, String> {
        let base_url = match self.provider {
            ProviderKind::OpenAiCompatible => {
                if model.api != Api::Openai {
                    return Err(format!(
                        "[model.{}] api = \"anthropic\" needs provider = \"azure-foundry\"; an openai-compatible server has the OpenAI route only",
                        role.as_str()
                    ));
                }
                self.endpoint.clone().ok_or_else(|| {
                    "[model] endpoint is missing: set it to the base URL of the model server, or set provider = \"azure-foundry\" and resource".to_owned()
                })?
            }
            ProviderKind::AzureFoundry => {
                let resource = self.resource.as_deref().ok_or_else(|| {
                    "[model] resource is missing: with provider = \"azure-foundry\" it names the Foundry resource".to_owned()
                })?;
                check_resource(resource)?;
                let resource = resource.to_ascii_lowercase();
                match model.api {
                    Api::Openai => format!("https://{resource}.{FOUNDRY_OPENAI_DOMAIN}/openai/v1"),
                    Api::Anthropic => {
                        format!("https://{resource}.{FOUNDRY_ANTHROPIC_DOMAIN}/anthropic/v1")
                    }
                }
            }
        };
        Ok(ModelTarget {
            role,
            api: model.api,
            base_url,
            name: model.deployment.clone(),
            context_window: model.context_window,
        })
    }

    /// Every `host:port` Anvil may contact, without repeats, the planner's
    /// first.
    ///
    /// # Returns
    ///
    /// One or two pairs, each with the host in lower case. Empty when the
    /// table does not resolve (a loaded policy always resolves).
    pub fn addresses(&self) -> Vec<String> {
        let Ok(targets) = self.targets() else {
            return Vec::new();
        };
        let mut addresses = Vec::new();
        for target in targets.both() {
            if let Ok(parts) = parse_endpoint(&target.base_url) {
                let address = parts.host_port();
                if !addresses.contains(&address) {
                    addresses.push(address);
                }
            }
        }
        addresses
    }

    /// The addresses as one phrase, for the policy summary and the UI.
    ///
    /// # Returns
    ///
    /// `host:port`, or `host:port and host:port`.
    pub fn address_list(&self) -> String {
        self.addresses().join(" and ")
    }
}

/// Checks a Foundry resource name.
///
/// The name becomes the first label of a host name, so it may hold only
/// what one DNS label holds. A dot, a slash, a colon, an `@` or any other
/// character would let the name choose another host, and is refused.
///
/// # Arguments
///
/// * `resource` - The name as the policy writes it.
///
/// # Errors
///
/// A sentence saying what is wrong with the name.
pub fn check_resource(resource: &str) -> Result<(), String> {
    let plain = resource
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-');
    let long_enough = (2..=MAX_RESOURCE_CHARS).contains(&resource.len());
    let edges = !resource.starts_with('-') && !resource.ends_with('-');
    // A label that starts with `xn--` is an internationalized name, which
    // an HTTP client decodes into other characters.
    let ascii_name = !resource.to_ascii_lowercase().starts_with("xn--");
    if plain && long_enough && edges && ascii_name {
        Ok(())
    } else {
        Err(format!(
            "[model] resource = \"{}\" is not a Foundry resource name: 2 to {MAX_RESOURCE_CHARS} letters, digits and hyphens, not starting or ending with a hyphen",
            resource.escape_debug()
        ))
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

/// Checks the `[model]` table.
///
/// # Arguments
///
/// * `model` - The table.
///
/// # Errors
///
/// A sentence naming the key that breaks a rule.
pub(super) fn validate(model: &ModelPolicy) -> Result<(), String> {
    match model.provider {
        ProviderKind::OpenAiCompatible => {
            for (key, set) in [
                ("resource", model.resource.is_some()),
                ("auth", model.auth.is_some()),
                ("azure_cli", model.azure_cli.is_some()),
            ] {
                if set {
                    return Err(format!(
                        "[model] {key} belongs to provider = \"azure-foundry\"; remove it, or set that provider"
                    ));
                }
            }
        }
        ProviderKind::AzureFoundry => {
            if model.endpoint.is_some() {
                return Err(
                    "[model] endpoint cannot be set with provider = \"azure-foundry\": the addresses are built from resource".to_owned(),
                );
            }
            if model.client_cert.is_some() || model.client_key.is_some() {
                return Err(
                    "[model] client_cert and client_key cannot be set with provider = \"azure-foundry\": Foundry takes no client certificate".to_owned(),
                );
            }
            match model.auth {
                None => {
                    return Err(
                        "[model] auth is missing: with provider = \"azure-foundry\" set auth = \"entra\" to sign in through the Azure CLI, or auth = \"api_key\" to use a static key".to_owned(),
                    );
                }
                Some(Auth::ApiKey) if model.api_key_env.is_none() => {
                    return Err(
                        "[model] auth = \"api_key\" needs api_key_env, the name of the variable that holds the key".to_owned(),
                    );
                }
                Some(Auth::ApiKey) if model.azure_cli.is_some() => {
                    return Err(
                        "[model] azure_cli belongs to auth = \"entra\"; remove it, or set that auth".to_owned(),
                    );
                }
                Some(Auth::Entra) if model.api_key_env.is_some() => {
                    return Err(
                        "[model] api_key_env cannot be set with auth = \"entra\": requests carry the token of the signed-in user, never a static key".to_owned(),
                    );
                }
                Some(Auth::ApiKey | Auth::Entra) => {}
            }
        }
    }
    let targets = model.targets()?;
    let mut plain_http = None;
    for target in targets.both() {
        let table = if model.name.is_some() {
            "[model] name".to_owned()
        } else {
            format!("[model.{}] deployment", target.role.as_str())
        };
        if target.name.trim().is_empty() {
            return Err(format!("{table} must not be empty"));
        }
        if target.context_window == 0 {
            return Err("[model] context_window must be greater than 0".to_owned());
        }
        let endpoint = parse_endpoint(&target.base_url)
            .map_err(|reason| format!("[model] endpoint: {reason}"))?;
        if !endpoint.tls && !endpoint.is_loopback() {
            return Err(format!(
                "[model] endpoint = \"{}\" uses plain http; only https is accepted, except for localhost, 127.0.0.0/8 and [::1]",
                target.base_url
            ));
        }
        if !endpoint.tls {
            plain_http = Some(target.base_url.clone());
        }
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
        ("azure_cli", &model.azure_cli),
        ("ca_bundle", &model.ca_bundle),
        ("extra_roots", &model.extra_roots),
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
    if let Some(cli) = &model.azure_cli {
        let name = cli.file_name().and_then(|name| name.to_str());
        if !name.is_some_and(|name| name.eq_ignore_ascii_case("az.cmd")) {
            return Err(format!(
                "[model] azure_cli = '{}' must be the full path of the Azure CLI's az.cmd",
                cli.display()
            ));
        }
    }
    if model.ca_bundle.is_some() && model.extra_roots.is_some() {
        return Err(
            "[model] ca_bundle and extra_roots cannot both be set: ca_bundle trusts only its own authorities, extra_roots adds to the Windows certificate store".to_owned(),
        );
    }
    if model.client_cert.is_some() != model.client_key.is_some() {
        return Err("[model] client_cert and client_key must be set together".to_owned());
    }
    if let Some(proxy) = &model.proxy {
        validate_proxy(proxy)?;
        if let Some(endpoint) = plain_http {
            return Err(format!(
                "[model] proxy cannot be used with the plain http endpoint \"{endpoint}\": the request and its API key would cross the proxy unencrypted. Use an https endpoint, or remove the proxy"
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
