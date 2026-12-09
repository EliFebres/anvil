//! Where anvil may send an HTTP request, and the one place it builds an
//! HTTP client.
//!
//! anvil talks HTTP to the model servers the policy's `[model]` table
//! names and to nothing else: one `host:port`, or two when a Foundry
//! resource serves the planner and the executor on different routes.
//! [`http_client`] is the only function that builds a client (`clippy.toml` and `tests/one_http_client.rs` forbid building
//! one anywhere else). The client it returns, [`HttpClient`], has
//! redirects off, uses the trust roots, client certificate and proxy of its
//! [`Egress`], and checks every request in [`HttpRequest::send`] before a
//! connection is made:
//!
//! - The URL's `host:port` must be one the policy's models use. The list
//!   comes from [`ModelPolicy::targets`] and nothing adds to it.
//! - Plain http is accepted only to loopback (`localhost`, `127.0.0.0/8`,
//!   `::1`). Nothing exempts another host.
//! - An API key added with [`HttpRequest::api_key`] is sent only to the
//!   `host:port` of the URL it was configured with.
//!
//! Because redirects are off, the URL checked is the only one the request
//! reaches.
//!
//! Server certificates are always verified. Without a policy key the
//! Windows certificate store decides, so a corporate root an administrator
//! installed there is trusted. `[model] extra_roots` adds one PEM file to
//! the store; `[model] ca_bundle` replaces the store. Nothing here, and no
//! policy key, turns verification off (`tests/one_http_client.rs` fails on
//! the client option that would).

use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anvil_types::policy::{ModelPolicy, parse_endpoint};
use reqwest::Url;
use reqwest::header::{HeaderName, HeaderValue};
use thiserror::Error;

/// The response [`HttpRequest::send`] returns, for crates that read one
/// without depending on reqwest.
pub use reqwest::Response as HttpResponse;

/// Why a URL may not be called.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum EgressError {
    /// The text is not an absolute http or https URL.
    #[error("`{url}` is not an http or https URL: {detail}")]
    BadUrl {
        /// The URL as configured.
        url: String,
        /// What is wrong with it.
        detail: String,
    },
    /// Plain http to a host that is not loopback.
    #[error(
        "`{url}` uses plain http; only https is allowed, except to localhost, 127.0.0.0/8 and [::1]"
    )]
    NotHttps {
        /// The URL.
        url: String,
    },
    /// The policy's models are on another host or port.
    #[error(
        "`{url}` is not allowed: the policy's [model] table gives {allowed}, and Anvil contacts no other address"
    )]
    NotAllowed {
        /// The URL.
        url: String,
        /// Every allowed `host:port`.
        allowed: String,
    },
    /// An API key would go to a host other than its own.
    #[error("the API key for {home} is not sent to `{url}`, which is another host")]
    KeyElsewhere {
        /// The URL of the request.
        url: String,
        /// The `host:port` the key belongs to.
        home: String,
    },
}

/// Why a request was not sent or did not complete.
#[derive(Debug, Error)]
pub enum SendError {
    /// The egress rules refused the request; nothing was sent.
    #[error("request refused: {0}")]
    Refused(#[from] EgressError),
    /// A header name or value cannot be sent; nothing was sent.
    #[error("the header `{name}` cannot be sent: it has characters HTTP does not allow")]
    BadHeader {
        /// The header name.
        name: String,
    },
    /// reqwest failed to build or send the request.
    #[error(transparent)]
    Http(#[from] reqwest::Error),
}

/// Why the client could not be built.
#[derive(Debug, Error)]
pub enum ClientError {
    /// A certificate or key file cannot be read.
    #[error("cannot read [model] {key} at {path}: {source}")]
    Read {
        /// The policy key that names the file.
        key: &'static str,
        /// The file.
        path: PathBuf,
        /// The I/O error.
        #[source]
        source: std::io::Error,
    },
    /// A file of certificate authorities holds no certificate.
    #[error(
        "[model] {key} at {path} holds no certificate; it must be a PEM file with at least one `BEGIN CERTIFICATE` block"
    )]
    Empty {
        /// The policy key that names the file.
        key: &'static str,
        /// The file.
        path: PathBuf,
    },
    /// A file, the proxy or the TLS setup was refused by reqwest.
    #[error("cannot use {what}: {source}")]
    Setup {
        /// What was being set up.
        what: String,
        /// The reqwest error.
        #[source]
        source: reqwest::Error,
    },
}

/// How connections are made: trust roots, client certificate and proxy.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Connection {
    /// PEM certificate authorities that replace the system's store.
    pub ca_bundle: Option<PathBuf>,
    /// PEM certificate authorities trusted in addition to the system's
    /// store.
    pub extra_roots: Option<PathBuf>,
    /// PEM client certificate and private key for mutual TLS.
    pub client_identity: Option<(PathBuf, PathBuf)>,
    /// The proxy every request goes through. `None`: no proxy, and proxy
    /// environment variables are ignored.
    pub proxy: Option<String>,
}

/// The addresses requests may go to, and how connections are made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Egress {
    /// Every `host:port` requests may go to, in lowercase.
    allowed: Vec<String>,
    /// The same list as one phrase, for messages and the log.
    shown: String,
    /// Trust roots, client certificate and proxy.
    connection: Connection,
}

impl Egress {
    /// The rules a policy's `[model]` table gives: the `host:port` of each
    /// model it names and nothing else, with its CA bundle, client
    /// certificate and proxy.
    ///
    /// # Arguments
    ///
    /// * `model` - The policy's `[model]` table.
    ///
    /// # Returns
    ///
    /// The rules.
    ///
    /// # Errors
    ///
    /// [`EgressError::BadUrl`] when the table names no usable address, and
    /// [`EgressError::NotHttps`] when one uses plain http to a host that
    /// is not loopback.
    pub fn from_model(model: &ModelPolicy) -> Result<Self, EgressError> {
        let bad = |url: &str, detail: String| EgressError::BadUrl {
            url: url.to_owned(),
            detail,
        };
        let targets = model
            .targets()
            .map_err(|detail| bad(model.endpoint.as_deref().unwrap_or_default(), detail))?;
        let mut allowed = Vec::new();
        for target in targets.both() {
            // The text the policy summary, `anvil check` and the log
            // print; a request's own address must come out the same.
            let address = parse_endpoint(&target.base_url)
                .map_err(|detail| bad(&target.base_url, detail))?
                .host_port();
            if !allowed.contains(&address) {
                allowed.push(address);
            }
        }
        let egress = Self {
            shown: allowed.join(" and "),
            allowed,
            connection: Connection {
                ca_bundle: model.ca_bundle.clone(),
                extra_roots: model.extra_roots.clone(),
                client_identity: model.client_cert.clone().zip(model.client_key.clone()),
                proxy: model.proxy.clone(),
            },
        };
        for target in targets.both() {
            egress.check(&target.base_url)?;
        }
        Ok(egress)
    }

    /// Every `host:port` requests may go to, as one phrase.
    ///
    /// # Returns
    ///
    /// `host:port`, or `host:port and host:port`, in lowercase.
    pub fn allowed(&self) -> &str {
        &self.shown
    }

    /// Every `host:port` requests may go to.
    ///
    /// # Returns
    ///
    /// One or two pairs, in lowercase.
    pub fn addresses(&self) -> &[String] {
        &self.allowed
    }

    /// Trust roots, client certificate and proxy.
    ///
    /// # Returns
    ///
    /// The settings.
    pub fn connection(&self) -> &Connection {
        &self.connection
    }

    /// Decides whether a request to `url` may be sent.
    ///
    /// # Arguments
    ///
    /// * `url` - The URL of the request.
    ///
    /// # Errors
    ///
    /// The reason the URL is refused.
    pub fn check(&self, url: &str) -> Result<(), EgressError> {
        let parsed = parse(url)?;
        let host = parsed.host_str().unwrap_or_default();
        if !self.allowed.contains(&host_port(url)?) {
            return Err(EgressError::NotAllowed {
                url: url.to_owned(),
                allowed: self.shown.clone(),
            });
        }
        if parsed.scheme() == "http" && !is_loopback(host) {
            return Err(EgressError::NotHttps {
                url: url.to_owned(),
            });
        }
        Ok(())
    }
}

/// The `host:port` a URL connects to, host in lowercase and the port
/// filled in from the scheme when the URL leaves it out.
///
/// # Arguments
///
/// * `url` - An http or https URL.
///
/// # Returns
///
/// The pair, such as `models.internal.example:443`.
///
/// # Errors
///
/// [`EgressError::BadUrl`] when the text is not an http or https URL.
pub fn host_port(url: &str) -> Result<String, EgressError> {
    let parsed = parse(url)?;
    let host = parsed.host_str().unwrap_or_default().to_lowercase();
    let port = parsed.port_or_known_default().unwrap_or_default();
    Ok(format!("{host}:{port}"))
}

/// The HTTP client every request goes through.
///
/// Cloning is cheap and shares the connection pool.
#[derive(Debug, Clone)]
pub struct HttpClient {
    /// The reqwest client, never handed out.
    #[allow(clippy::disallowed_types)]
    inner: reqwest::Client,
    /// The rules every request is checked against.
    egress: Arc<Egress>,
}

impl HttpClient {
    /// Starts a GET request.
    ///
    /// # Arguments
    ///
    /// * `url` - The URL; checked when the request is sent.
    ///
    /// # Returns
    ///
    /// The request.
    pub fn get(&self, url: &str) -> HttpRequest {
        self.request(reqwest::Method::GET, url)
    }

    /// Starts a POST request.
    ///
    /// # Arguments
    ///
    /// * `url` - The URL; checked when the request is sent.
    ///
    /// # Returns
    ///
    /// The request.
    pub fn post(&self, url: &str) -> HttpRequest {
        self.request(reqwest::Method::POST, url)
    }

    /// The rules this client checks requests against.
    ///
    /// # Returns
    ///
    /// The rules.
    pub fn egress(&self) -> &Egress {
        &self.egress
    }

    /// Starts a request with any method.
    fn request(&self, method: reqwest::Method, url: &str) -> HttpRequest {
        HttpRequest {
            client: self.clone(),
            builder: self.inner.request(method, url),
            keys: Vec::new(),
            bad_header: None,
        }
    }
}

/// An API key and the endpoint it belongs to.
#[derive(Clone)]
struct BoundKey {
    /// The header that carries it.
    header: String,
    /// The header value.
    value: String,
    /// The URL the key belongs to.
    configured: String,
}

impl std::fmt::Debug for BoundKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BoundKey")
            .field("header", &self.header)
            .field("value", &"[redacted]")
            .field("configured", &self.configured)
            .finish()
    }
}

/// One request being prepared. Nothing is sent until [`HttpRequest::send`].
#[derive(Debug)]
pub struct HttpRequest {
    /// The client that sends it.
    client: HttpClient,
    /// The request so far.
    builder: reqwest::RequestBuilder,
    /// API keys and other secret headers, added only after the URL is
    /// checked.
    keys: Vec<BoundKey>,
    /// A header that could not be added; refuses the send.
    bad_header: Option<String>,
}

impl HttpRequest {
    /// Adds a header.
    ///
    /// # Arguments
    ///
    /// * `name` - The header name.
    /// * `value` - The value.
    ///
    /// # Returns
    ///
    /// The request.
    pub fn header(mut self, name: &str, value: &str) -> Self {
        match (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(value),
        ) {
            (Ok(name), Ok(value)) => self.builder = self.builder.header(name, value),
            _ => self.bad_header = Some(name.to_owned()),
        }
        self
    }

    /// Sets a JSON body and the `content-type` header.
    ///
    /// # Arguments
    ///
    /// * `body` - The value to serialize.
    ///
    /// # Returns
    ///
    /// The request.
    pub fn json<T: serde::Serialize + ?Sized>(mut self, body: &T) -> Self {
        self.builder = self.builder.json(body);
        self
    }

    /// Adds a secret header, such as an API key, that may only go to the
    /// host it belongs to. May be called more than once.
    ///
    /// # Arguments
    ///
    /// * `header` - The header that carries it, such as `authorization`.
    /// * `value` - The full header value, such as `Bearer <key>`.
    /// * `configured` - The URL the key belongs to, the base URL of the
    ///   model it is for; the request is refused unless its `host:port` is
    ///   this URL's.
    ///
    /// # Returns
    ///
    /// The request.
    pub fn api_key(mut self, header: &str, value: &str, configured: &str) -> Self {
        self.keys.push(BoundKey {
            header: header.to_owned(),
            value: value.to_owned(),
            configured: configured.to_owned(),
        });
        self
    }

    /// Checks the request against the egress rules and sends it.
    ///
    /// # Returns
    ///
    /// The response. A redirect status is returned as it is, never followed.
    ///
    /// # Errors
    ///
    /// [`SendError::Refused`] when the URL is not allowed or the API key
    /// belongs to another host, [`SendError::BadHeader`] for a header that
    /// cannot be sent (nothing is sent in these cases), and
    /// [`SendError::Http`] when reqwest fails.
    pub async fn send(self) -> Result<reqwest::Response, SendError> {
        if let Some(name) = self.bad_header {
            return Err(SendError::BadHeader { name });
        }
        let mut request = self.builder.build()?;
        let url = request.url().as_str().to_owned();
        self.client.egress.check(&url)?;
        for key in self.keys {
            let home = host_port(&key.configured)?;
            if host_port(&url)? != home {
                return Err(EgressError::KeyElsewhere { url, home }.into());
            }
            let (Ok(name), Ok(mut value)) = (
                HeaderName::from_bytes(key.header.as_bytes()),
                HeaderValue::from_str(&key.value),
            ) else {
                return Err(SendError::BadHeader { name: key.header });
            };
            value.set_sensitive(true);
            request.headers_mut().insert(name, value);
        }
        Ok(self.client.inner.execute(request).await?)
    }
}

/// Builds the HTTP client: redirects off, the [`Egress`] connection
/// settings applied, and every request checked against its rules.
///
/// # Arguments
///
/// * `egress` - Where requests may go and how connections are made.
/// * `connect_timeout` - How long to wait for a TCP connection.
///
/// # Returns
///
/// The client.
///
/// # Errors
///
/// [`ClientError`] when a certificate or key file cannot be read or used,
/// the proxy URL is refused, or the TLS backend cannot be set up.
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
pub fn http_client(egress: &Egress, connect_timeout: Duration) -> Result<HttpClient, ClientError> {
    let connection = &egress.connection;
    let mut builder = reqwest::Client::builder()
        .connect_timeout(connect_timeout)
        .redirect(reqwest::redirect::Policy::none());
    builder = match &connection.proxy {
        None => builder.no_proxy(),
        Some(url) => {
            let proxy = reqwest::Proxy::all(url.as_str()).map_err(|source| ClientError::Setup {
                what: format!("the proxy {url}"),
                source,
            })?;
            builder.proxy(proxy)
        }
    };
    if let Some(path) = &connection.ca_bundle {
        builder = builder.tls_certs_only(roots("ca_bundle", path)?);
    }
    if let Some(path) = &connection.extra_roots {
        builder = builder.tls_certs_merge(roots("extra_roots", path)?);
    }
    if let Some((cert, key)) = &connection.client_identity {
        let mut pem = read("client_key", key)?;
        pem.push(b'\n');
        pem.extend(read("client_cert", cert)?);
        let identity = reqwest::Identity::from_pem(&pem).map_err(|source| ClientError::Setup {
            what: format!("the client certificate {}", cert.display()),
            source,
        })?;
        builder = builder.identity(identity);
    }
    let inner = builder.build().map_err(|source| ClientError::Setup {
        what: "the TLS backend".to_owned(),
        source,
    })?;
    Ok(HttpClient {
        inner,
        egress: Arc::new(egress.clone()),
    })
}

/// Reads the certificate authorities of a PEM file named by a `[model]`
/// key. A file without a certificate is an error: it would otherwise add
/// nothing, or leave a client that trusts nobody.
fn roots(key: &'static str, path: &Path) -> Result<Vec<reqwest::Certificate>, ClientError> {
    let pem = read(key, path)?;
    let roots =
        reqwest::Certificate::from_pem_bundle(&pem).map_err(|source| ClientError::Setup {
            what: format!("[model] {key} = {}", path.display()),
            source,
        })?;
    if roots.is_empty() {
        return Err(ClientError::Empty {
            key,
            path: path.to_path_buf(),
        });
    }
    Ok(roots)
}

/// Reads a certificate or key file named by a `[model]` key.
fn read(key: &'static str, path: &Path) -> Result<Vec<u8>, ClientError> {
    std::fs::read(path).map_err(|source| ClientError::Read {
        key,
        path: path.to_path_buf(),
        source,
    })
}

/// Parses an http or https URL.
fn parse(url: &str) -> Result<Url, EgressError> {
    let parsed = Url::parse(url).map_err(|error| EgressError::BadUrl {
        url: url.to_owned(),
        detail: error.to_string(),
    })?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(EgressError::BadUrl {
            url: url.to_owned(),
            detail: "it needs an http or https scheme and a host".to_owned(),
        });
    }
    Ok(parsed)
}

/// Whether a host name or address is this machine.
fn is_loopback(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host
            .trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

#[cfg(test)]
mod tests;
