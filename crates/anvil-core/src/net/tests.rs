use std::path::PathBuf;
use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_rustls::rustls;
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::test_support::model_policy;
use anvil_types::policy::{Api, Auth, ProviderKind, RoleModel};

/// The rules for a policy whose `[model] endpoint` is `endpoint`.
fn egress_for(endpoint: &str) -> Egress {
    Egress::from_model(&model_policy(endpoint)).expect("a usable endpoint")
}

/// A client whose one allowed address is `endpoint`'s.
fn client_for(endpoint: &str) -> HttpClient {
    http_client(&egress_for(endpoint), Duration::from_secs(5)).expect("client")
}

/// How many requests a mock server has received.
async fn hits(server: &MockServer) -> usize {
    server
        .received_requests()
        .await
        .expect("recording is on")
        .len()
}

#[test]
fn the_endpoint_is_the_only_allowed_host_and_port() {
    let egress = egress_for("https://Models.corp.example/v1");
    assert_eq!(egress.allowed(), "models.corp.example:443");
    for ok in [
        "https://models.corp.example/v1",
        "https://MODELS.corp.example:443/v1/chat/completions",
        "https://models.corp.example/anything",
    ] {
        assert_eq!(egress.check(ok), Ok(()), "{ok}");
    }
    for refused in [
        "https://models.corp.example.attacker.example/v1",
        "https://models.corp.example:8443/v1",
        "https://api.openai.com/v1",
        "http://localhost:8000/v1",
        "https://127.0.0.1/v1",
    ] {
        assert!(
            matches!(egress.check(refused), Err(EgressError::NotAllowed { .. })),
            "{refused}"
        );
    }
    assert!(matches!(
        egress.check("ftp://models.corp.example"),
        Err(EgressError::BadUrl { .. })
    ));
    let local = egress_for("http://localhost:8000/v1");
    assert_eq!(local.check("http://localhost:8000/v1"), Ok(()), "loopback");
    assert!(local.check("http://localhost:8001/v1").is_err(), "the port");
    assert_eq!(host_port("https://[::1]/v1").expect("parses"), "[::1]:443");
}

#[test]
fn plain_http_is_refused_except_to_loopback() {
    for endpoint in [
        "http://localhost:8000/v1",
        "http://127.0.0.1:9/v1",
        "http://127.9.9.9/v1",
        "http://[::1]:8000/v1",
    ] {
        assert_eq!(egress_for(endpoint).check(endpoint), Ok(()), "{endpoint}");
    }
    for endpoint in [
        "http://models.corp.example/v1",
        "http://gpu.lan:8000/v1",
        "http://192.168.1.20:8000/v1",
    ] {
        assert!(
            matches!(
                Egress::from_model(&model_policy(endpoint)),
                Err(EgressError::NotHttps { .. })
            ),
            "{endpoint}"
        );
    }
    // The same host and port over plain http is still refused.
    let egress = egress_for("https://models.corp.example:8000/v1");
    assert!(matches!(
        egress.check("http://models.corp.example:8000/v1"),
        Err(EgressError::NotHttps { .. })
    ));
}

#[test]
fn the_policy_model_table_becomes_the_connection_settings() {
    let model = ModelPolicy {
        ca_bundle: Some(PathBuf::from(r"C:\pki\ca.pem")),
        client_cert: Some(PathBuf::from(r"C:\pki\me.pem")),
        client_key: Some(PathBuf::from(r"C:\pki\me.key")),
        proxy: Some("http://proxy.corp.example:3128".to_owned()),
        ..model_policy("https://m.example/v1")
    };
    let egress = Egress::from_model(&model).expect("usable");
    assert_eq!(egress.allowed(), "m.example:443");
    let connection = egress.connection();
    assert_eq!(connection.ca_bundle, Some(PathBuf::from(r"C:\pki\ca.pem")));
    assert_eq!(
        connection.client_identity,
        Some((
            PathBuf::from(r"C:\pki\me.pem"),
            PathBuf::from(r"C:\pki\me.key")
        ))
    );
    assert_eq!(
        connection.proxy.as_deref(),
        Some("http://proxy.corp.example:3128")
    );
    assert_eq!(
        egress_for("https://m.example/v1").connection(),
        &Connection::default(),
        "no proxy and the system store unless the policy says otherwise"
    );
}

#[test]
fn the_policy_and_the_client_read_the_same_address_from_an_endpoint() {
    for endpoint in [
        "https://models.internal.example/v1",
        "https://MODELS.internal.example:8443/v1/",
        "https://10.0.0.5",
        "http://localhost:11434/v1",
        "http://127.0.0.1/v1",
        "http://[::1]:8000/v1",
        "https://[2001:db8::1]/v1",
        "https://[::ffff:10.0.0.1]/v1",
        "https://[::FFFF:10.0.0.1]:8443/v1",
        "https://[2001:DB8:0:0:1:0:0:1]/v1",
        "https://[1:0:0:2:0:0:0:3]/v1",
        "https://[::]/v1",
    ] {
        let model = model_policy(endpoint);
        let egress = egress_for(endpoint);
        // What the policy summary, `anvil check` and the log print.
        assert_eq!(egress.allowed(), model.address_list(), "{endpoint}");
        // What the client reads from the URL of a request it sends there.
        assert_eq!(
            host_port(endpoint).expect("the client parses it"),
            model.address_list(),
            "{endpoint}"
        );
        assert_eq!(egress.check(endpoint), Ok(()), "{endpoint}");
    }
    assert_eq!(
        model_policy("https://[::ffff:10.0.0.1]/v1").address_list(),
        "[::ffff:a00:1]:443"
    );
    // An internationalized name: the client decodes it and refuses one
    // that does not decode, so the policy accepts none, and an endpoint
    // the policy refuses is refused here too.
    for endpoint in [
        "https://xn--a.example/v1",
        "https://xn--bcher-kva.example/v1",
        "https://b\u{fc}cher.example/v1",
    ] {
        let model = model_policy(endpoint);
        assert!(
            model.targets().is_ok() && anvil_types::policy::parse_endpoint(endpoint).is_err(),
            "{endpoint}"
        );
        assert!(
            matches!(Egress::from_model(&model), Err(EgressError::BadUrl { .. })),
            "{endpoint}"
        );
    }
    assert!(host_port("https://xn--a.example/v1").is_err());
}

#[tokio::test]
async fn a_redirect_to_a_second_server_is_not_followed() {
    let first = MockServer::start().await;
    let second = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(302).insert_header("location", format!("{}/x", second.uri())),
        )
        .mount(&first)
        .await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&second)
        .await;
    let client = client_for(&first.uri());
    let response = client
        .get(&first.uri())
        .api_key("authorization", "Bearer k1", &first.uri())
        .send()
        .await
        .expect("response");
    assert_eq!(response.status().as_u16(), 302, "the redirect came back");
    assert_eq!(hits(&first).await, 1);
    assert_eq!(hits(&second).await, 0, "the second server received nothing");
}

#[tokio::test]
async fn a_host_or_port_other_than_the_endpoint_is_refused_before_any_connection() {
    let allowed = MockServer::start().await;
    // Another port on the same host, and the same listener under another
    // host name: neither is the endpoint.
    let other = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&other)
        .await;
    let client = client_for(&allowed.uri());
    let other_port = format!("{}/v1/chat/completions", other.uri());
    let other_host = format!(
        "http://localhost:{}/v1/chat/completions",
        other.address().port()
    );
    for url in [other_port, other_host] {
        let error = client
            .post(&url)
            .json(&serde_json::json!({"x": 1}))
            .send()
            .await
            .expect_err("refused");
        assert!(
            matches!(error, SendError::Refused(EgressError::NotAllowed { .. })),
            "{url}: {error}"
        );
    }
    assert_eq!(hits(&other).await, 0, "no request reached the other server");

    let remote = client_for("https://models.corp.example/v1");
    let error = remote.get(&other.uri()).send().await.expect_err("refused");
    assert!(
        matches!(error, SendError::Refused(EgressError::NotAllowed { .. })),
        "{error}"
    );
    assert_eq!(hits(&other).await, 0);
    assert_eq!(hits(&allowed).await, 0);
}

#[tokio::test]
async fn an_api_key_never_reaches_another_host() {
    let home = MockServer::start().await;
    let other = MockServer::start().await;
    for server in [&home, &other] {
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .and(header("authorization", "Bearer k1"))
            .respond_with(ResponseTemplate::new(200))
            .mount(server)
            .await;
    }
    let base = format!("{}/v1", home.uri());
    // The client may contact `other`, so only the key binding stops the
    // request: the key belongs to `home`.
    let client = client_for(&other.uri());
    let error = client
        .get(&format!("{}/v1/models", other.uri()))
        .api_key("authorization", "Bearer k1", &base)
        .send()
        .await
        .expect_err("refused");
    assert!(
        matches!(error, SendError::Refused(EgressError::KeyElsewhere { .. })),
        "{error}"
    );
    assert!(!error.to_string().contains("k1"), "{error}");
    assert_eq!(hits(&other).await, 0, "the other host received nothing");
    let response = client_for(&base)
        .get(&format!("{base}/models"))
        .api_key("authorization", "Bearer k1", &base)
        .send()
        .await
        .expect("sent");
    assert_eq!(response.status().as_u16(), 200, "the key reached its host");
}

#[tokio::test]
async fn a_header_http_cannot_carry_is_refused_before_sending() {
    let server = MockServer::start().await;
    let client = client_for(&server.uri());
    let error = client
        .get(&server.uri())
        .header("x-test", "line\nbreak")
        .send()
        .await
        .expect_err("refused");
    assert!(matches!(error, SendError::BadHeader { .. }), "{error}");
    assert_eq!(hits(&server).await, 0);
}

/// The environment variable the proxy child test reads.
const CHILD_TARGET: &str = "ANVIL_NET_TEST_TARGET";

/// Not a test of its own: [`proxy_variables_are_ignored`] runs it in a
/// child process with proxy variables set, because changing this process's
/// environment would need `unsafe`.
#[tokio::test]
#[ignore = "run by proxy_variables_are_ignored"]
async fn proxy_child() {
    let Ok(target) = std::env::var(CHILD_TARGET) else {
        return;
    };
    let _ = client_for(&target).get(&target).send().await;
}

/// Runs [`proxy_child`] with every proxy variable pointing at `proxy`.
fn run_child(target: &str, proxy: &str) {
    let status = std::process::Command::new(std::env::current_exe().expect("test binary"))
        .args(["net::tests::proxy_child", "--exact", "--ignored"])
        .env_clear()
        .envs(anvil_types::child_env::vars())
        .env(CHILD_TARGET, target)
        .env("HTTP_PROXY", proxy)
        .env("http_proxy", proxy)
        .env("HTTPS_PROXY", proxy)
        .env("ALL_PROXY", proxy)
        .output()
        .expect("child runs");
    assert!(
        status.status.success(),
        "{}",
        String::from_utf8_lossy(&status.stdout)
    );
}

#[tokio::test]
async fn proxy_variables_are_ignored() {
    let target = MockServer::start().await;
    let proxy = MockServer::start().await;
    for server in [&target, &proxy] {
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200))
            .mount(server)
            .await;
    }
    run_child(&target.uri(), &proxy.uri());
    assert_eq!(hits(&target).await, 1, "the request went direct");
    assert_eq!(hits(&proxy).await, 0, "HTTP_PROXY was not used");
}

#[tokio::test]
async fn the_policy_proxy_carries_every_request() {
    let target = MockServer::start().await;
    let proxy = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&proxy)
        .await;
    let model = ModelPolicy {
        proxy: Some(proxy.uri()),
        ..model_policy(&target.uri())
    };
    let egress = Egress::from_model(&model).expect("usable");
    let client = http_client(&egress, Duration::from_secs(5)).expect("client");
    client.get(&target.uri()).send().await.expect("sent");
    assert_eq!(hits(&proxy).await, 1);
    assert_eq!(hits(&target).await, 0);
}

/// The test-only certificates in `tests/fixtures/tls`.
fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/tls")
        .join(name)
}

/// Starts an https server on loopback with the fixture certificate,
/// requiring a client certificate signed by the fixture CA when
/// `mutual` is set. It answers every connection with `200 ok`.
async fn tls_server(mutual: bool) -> String {
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(fixture("server.pem"))
        .expect("server.pem")
        .collect::<Result<_, _>>()
        .expect("certs");
    let key = PrivateKeyDer::from_pem_file(fixture("server.key")).expect("server.key");
    let builder = rustls::ServerConfig::builder();
    let builder = if mutual {
        let mut roots = rustls::RootCertStore::empty();
        for ca in CertificateDer::pem_file_iter(fixture("ca.pem")).expect("ca.pem") {
            roots.add(ca.expect("ca")).expect("root");
        }
        let verifier = rustls::server::WebPkiClientVerifier::builder(Arc::new(roots))
            .build()
            .expect("verifier");
        builder.with_client_cert_verifier(verifier)
    } else {
        builder.with_no_client_auth()
    };
    let config = builder.with_single_cert(certs, key).expect("config");
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let Ok(mut tls) = acceptor.accept(stream).await else {
                    return;
                };
                let mut request = Vec::new();
                let mut buffer = [0_u8; 1024];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    match tls.read(&mut buffer).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => request.extend_from_slice(&buffer[..n]),
                    }
                }
                let _ = tls
                    .write_all(
                        b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok",
                    )
                    .await;
                let _ = tls.shutdown().await;
            });
        }
    });
    format!("https://localhost:{port}/")
}

/// A client whose endpoint is `url`, with the given TLS files.
fn tls_client(url: &str, ca: Option<PathBuf>, identity: Option<(PathBuf, PathBuf)>) -> HttpClient {
    let (client_cert, client_key) = identity.unzip();
    let model = ModelPolicy {
        ca_bundle: ca,
        client_cert,
        client_key,
        ..model_policy(url)
    };
    let egress = Egress::from_model(&model).expect("usable");
    http_client(&egress, Duration::from_secs(5)).expect("client")
}

#[tokio::test]
async fn the_ca_bundle_replaces_the_system_trust_store() {
    let url = tls_server(false).await;
    let trusted = tls_client(&url, Some(fixture("ca.pem")), None);
    let response = trusted.get(&url).send().await.expect("verified");
    assert_eq!(response.text().await.expect("body"), "ok");
    let system = tls_client(&url, None, None);
    let error = system.get(&url).send().await.expect_err("unknown issuer");
    assert!(matches!(error, SendError::Http(_)), "{error}");
}

#[tokio::test]
async fn extra_roots_are_trusted_in_addition_to_the_windows_store() {
    let url = tls_server(false).await;
    let with_root = ModelPolicy {
        extra_roots: Some(fixture("ca.pem")),
        ..model_policy(&url)
    };
    let egress = Egress::from_model(&with_root).expect("usable");
    assert_eq!(egress.connection().extra_roots, Some(fixture("ca.pem")));
    let client = http_client(&egress, Duration::from_secs(5)).expect("client");
    let response = client.get(&url).send().await.expect("verified");
    assert_eq!(response.text().await.expect("body"), "ok");
    // The same server, without the file: the Windows store does not know
    // the test authority, and the certificate is refused.
    let without = tls_client(&url, None, None);
    let error = without.get(&url).send().await.expect_err("unknown issuer");
    assert!(matches!(error, SendError::Http(_)), "{error}");
}

#[tokio::test]
async fn a_certificate_from_an_authority_in_neither_place_is_refused() {
    // The server's authority is the fixture CA; the client is told to
    // trust another certificate, so verification must still fail.
    let url = tls_server(false).await;
    for model in [
        ModelPolicy {
            extra_roots: Some(fixture("client.pem")),
            ..model_policy(&url)
        },
        ModelPolicy {
            ca_bundle: Some(fixture("client.pem")),
            ..model_policy(&url)
        },
    ] {
        let egress = Egress::from_model(&model).expect("usable");
        let client = http_client(&egress, Duration::from_secs(5)).expect("client");
        let error = client.get(&url).send().await.expect_err("unknown issuer");
        assert!(matches!(error, SendError::Http(_)), "{error}");
    }
}

#[test]
fn a_roots_file_without_a_certificate_stops_the_client() {
    let dir = tempfile::tempdir().expect("dir");
    let empty = dir.path().join("empty.pem");
    std::fs::write(&empty, "# no certificate here\n").expect("write");
    for model in [
        ModelPolicy {
            extra_roots: Some(empty.clone()),
            ..model_policy("https://m.example/v1")
        },
        ModelPolicy {
            ca_bundle: Some(empty.clone()),
            ..model_policy("https://m.example/v1")
        },
        ModelPolicy {
            extra_roots: Some(dir.path().join("absent.pem")),
            ..model_policy("https://m.example/v1")
        },
    ] {
        let egress = Egress::from_model(&model).expect("usable");
        let error = http_client(&egress, Duration::from_secs(1)).expect_err("no roots");
        assert!(error.to_string().contains("[model] "), "{error}");
    }
}

#[tokio::test]
async fn a_client_certificate_is_presented_for_mutual_tls() {
    let url = tls_server(true).await;
    let anonymous = tls_client(&url, Some(fixture("ca.pem")), None);
    assert!(
        anonymous.get(&url).send().await.is_err(),
        "the server requires a certificate"
    );
    let identified = tls_client(
        &url,
        Some(fixture("ca.pem")),
        Some((fixture("client.pem"), fixture("client.key"))),
    );
    let response = identified.get(&url).send().await.expect("accepted");
    assert_eq!(response.status().as_u16(), 200);
}

#[test]
fn unreadable_or_invalid_tls_files_stop_the_client() {
    let dir = tempfile::tempdir().expect("dir");
    let missing = ModelPolicy {
        ca_bundle: Some(dir.path().join("absent.pem")),
        ..model_policy("https://m.example/v1")
    };
    let egress = Egress::from_model(&missing).expect("usable");
    let error = http_client(&egress, Duration::from_secs(1)).expect_err("missing file");
    assert!(error.to_string().contains("[model] ca_bundle"), "{error}");
    let garbage = dir.path().join("garbage.pem");
    std::fs::write(&garbage, "not a key").expect("write");
    let invalid = ModelPolicy {
        client_cert: Some(garbage.clone()),
        client_key: Some(garbage),
        ..model_policy("https://m.example/v1")
    };
    let egress = Egress::from_model(&invalid).expect("usable");
    let error = http_client(&egress, Duration::from_secs(1)).expect_err("invalid identity");
    assert!(error.to_string().contains("client certificate"), "{error}");
}

/// A Foundry `[model]` table whose planner and executor use the given
/// routes.
fn foundry(planner: Api, executor: Api) -> ModelPolicy {
    let role = |api| RoleModel {
        api,
        deployment: "d".to_owned(),
        context_window: 1000,
    };
    ModelPolicy {
        provider: ProviderKind::AzureFoundry,
        endpoint: None,
        resource: Some("contoso".to_owned()),
        auth: Some(Auth::ApiKey),
        name: None,
        context_window: None,
        api_key_env: Some("K".to_owned()),
        planner: Some(role(planner)),
        executor: Some(role(executor)),
        ..model_policy("https://unused.example")
    }
}

#[test]
fn a_foundry_policy_allows_exactly_the_hosts_its_models_use() {
    let two = Egress::from_model(&foundry(Api::Anthropic, Api::Openai)).expect("usable");
    assert_eq!(
        two.addresses(),
        [
            "contoso.services.ai.azure.com:443",
            "contoso.openai.azure.com:443"
        ]
    );
    two.check("https://contoso.services.ai.azure.com/anthropic/v1/messages")
        .expect("the Claude route");
    two.check("https://contoso.openai.azure.com/openai/v1/chat/completions")
        .expect("the OpenAI route");
    for elsewhere in [
        "https://other.openai.azure.com/openai/v1/chat/completions",
        "https://contoso.openai.azure.com.evil.example/openai/v1",
        "https://openai.azure.com/openai/v1",
        "https://contoso.openai.azure.com:8443/openai/v1",
        "http://contoso.openai.azure.com/openai/v1",
        "https://contoso.cognitiveservices.azure.com/openai/v1",
        "https://login.microsoftonline.com/common/oauth2/v2.0/token",
        "https://management.azure.com/subscriptions",
    ] {
        assert!(two.check(elsewhere).is_err(), "{elsewhere}");
    }
}

#[tokio::test]
async fn the_foundry_host_of_a_route_no_model_uses_is_refused_before_any_connection() {
    let only_openai = Egress::from_model(&foundry(Api::Openai, Api::Openai)).expect("usable");
    assert_eq!(only_openai.addresses(), ["contoso.openai.azure.com:443"]);
    let client = http_client(&only_openai, Duration::from_secs(1)).expect("a client");
    let error = client
        .post("https://contoso.services.ai.azure.com/anthropic/v1/messages")
        .send()
        .await
        .expect_err("the Claude route is not in use");
    assert!(
        matches!(error, SendError::Refused(EgressError::NotAllowed { .. })),
        "{error}"
    );
    let only_claude = Egress::from_model(&foundry(Api::Anthropic, Api::Anthropic)).expect("usable");
    assert_eq!(
        only_claude.addresses(),
        ["contoso.services.ai.azure.com:443"]
    );
    assert!(
        only_claude
            .check("https://contoso.openai.azure.com/openai/v1/chat/completions")
            .is_err()
    );
}
