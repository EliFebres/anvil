//! Tests of the policy schema, its validation and the loader.

use super::*;

const MINIMAL: &str = "version = 2\n[model]\nendpoint = \"https://models.internal.example/v1\"\nname = \"m\"\ncontext_window = 65536\n[logs]\ndir = 'C:\\ProgramData\\anvil\\logs'\n";

fn write(dir: &Path, name: &str, text: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, text).expect("write");
    path
}

fn parsed(text: &str) -> Policy {
    parse(text, Path::new(POLICY_FILE)).unwrap_or_else(|error| panic!("{text}: {error}"))
}

/// `MINIMAL` with another endpoint.
fn with_endpoint(endpoint: &str) -> String {
    MINIMAL.replace("https://models.internal.example/v1", endpoint)
}

/// `MINIMAL` with extra lines in the `[model]` table.
fn with_model_keys(lines: &str) -> String {
    MINIMAL.replace("[logs]", &format!("{lines}\n[logs]"))
}

#[test]
fn a_missing_policy_is_an_error_that_says_what_to_do() {
    let dir = tempfile::tempdir().expect("dir");
    let path = dir.path().join(POLICY_FILE);
    for error in [
        load(&path).expect_err("no file"),
        load_checked(&path).expect_err("no file"),
        load_checked(&dir.path().join("absent").join(POLICY_FILE)).expect_err("no folder"),
    ] {
        assert!(matches!(error, PolicyError::Missing { .. }), "{error}");
        let text = error.to_string();
        assert!(text.contains("there is no policy file at"), "{text}");
        assert!(text.contains("does not run without one"), "{text}");
        assert!(text.contains("docs/SETUP.md"), "{text}");
        assert!(text.contains("anvil check <file>"), "{text}");
    }
}

#[test]
fn a_version_1_policy_is_refused_and_points_to_the_setup_document() {
    let dir = tempfile::tempdir().expect("dir");
    let old = [
        "version = 1\n[network]\nallowed_hosts = [\"models.corp.example:443\"]\n".to_owned(),
        "version = 1\n".to_owned(),
        format!("{MINIMAL}[network]\nallowed_hosts = [\"a:1\"]\n"),
    ];
    for text in &old {
        let path = write(dir.path(), POLICY_FILE, text);
        let error = load(&path).expect_err(text);
        assert!(matches!(error, PolicyError::OldFormat { .. }), "{error}");
        let message = error.to_string();
        assert!(message.contains("changed in Anvil 0.2.1"), "{message}");
        assert!(message.contains("docs/SETUP.md"), "{message}");
    }
    for version in ["0", "3", "20"] {
        let text = MINIMAL.replace("version = 2", &format!("version = {version}"));
        let error = parse(&text, Path::new(POLICY_FILE)).expect_err(version);
        assert!(matches!(error, PolicyError::Invalid { .. }), "{error}");
        assert!(error.to_string().contains("is not supported"), "{error}");
    }
    let none = MINIMAL.replace("version = 2\n", "");
    assert!(matches!(
        parse(&none, Path::new(POLICY_FILE)),
        Err(PolicyError::Parse { .. })
    ));
}

#[test]
fn an_unknown_key_anywhere_is_an_error_that_names_it() {
    let unknown = [
        format!("{MINIMAL}[unknown]\nx = 1\n"),
        format!("yes = true\n{MINIMAL}"),
        with_model_keys("allow_http = true"),
        with_model_keys("allowed_hosts = [\"a:1\"]"),
        with_model_keys("verify_tls = false"),
        with_model_keys("insecure = true"),
        with_model_keys("accept_invalid_certs = true"),
        format!("{MINIMAL}mirror = 'C:\\logs'\n"),
        format!("{MINIMAL}[approvals]\nplan = \"skip\"\n"),
        format!("{MINIMAL}[shell]\nmode = \"off\"\nsandbox = true\n"),
        format!("{MINIMAL}[files]\nextra_roots = []\n"),
        format!("{MINIMAL}[limits]\nbuild_tokens = 1\n"),
        format!("{MINIMAL}[redaction]\nenabled = false\n"),
        format!("{MINIMAL}[redaction]\npatterns = [{{ kind = \"k\", regex = 'x', on = true }}]\n"),
        format!("{MINIMAL}[features]\nhooks = true\n"),
        format!("{MINIMAL}[permissions]\nallow = [\"shell\"]\n"),
        format!("{MINIMAL}[audit]\nrequired = false\n"),
    ];
    for text in &unknown {
        let error = parse(text, Path::new(POLICY_FILE)).expect_err(text);
        assert!(
            matches!(error, PolicyError::Parse { .. }),
            "{text}: {error}"
        );
        let message = error.to_string();
        assert!(message.contains("unknown field"), "{message}");
        assert!(message.contains("docs/SETUP.md"), "{message}");
    }
}

#[test]
fn a_minimal_policy_takes_the_restrictive_defaults() {
    let dir = tempfile::tempdir().expect("dir");
    let path = write(dir.path(), POLICY_FILE, MINIMAL);
    let loaded = load(&path).expect("loads");
    let p = &loaded.policy;
    assert_eq!(p.approvals.edits, ApprovalMode::Each);
    assert_eq!(p.approvals.commands, ApprovalMode::Each);
    assert_eq!(p.shell.mode, ShellMode::Off, "no shell unless turned on");
    assert!(p.shell.allow.is_empty());
    assert!(p.files.deny.is_empty());
    assert_eq!(p.limits.session_tokens, 2_000_000);
    assert!(p.redaction.patterns.is_empty());
    assert_eq!(p.model.api_key_env, None);
    assert_eq!(p.model.proxy, None);
    assert_eq!(p.model.tool_calls, ToolCalls::Native);
    assert_eq!(loaded.sha256.len(), 64);
    assert!(loaded.label().starts_with("sha256:"));
    assert_eq!(loaded.path, path);
}

#[test]
fn values_that_break_a_rule_are_errors() {
    let invalid = [
        with_endpoint("models.internal.example"),
        with_endpoint("ftp://models.internal.example"),
        with_endpoint("https://"),
        with_endpoint("https://user:pw@models.internal.example"),
        with_endpoint("https://models.internal.example:0"),
        with_endpoint("https://models.internal.example:port"),
        with_endpoint("https://models.internal.example/v1?x=1"),
        with_endpoint("https://127.1"),
        with_endpoint("https://0x7f.0.0.1"),
        with_endpoint("http://models.internal.example/v1"),
        with_endpoint("http://10.0.0.5:8000/v1"),
        MINIMAL.replace("name = \"m\"", "name = \" \""),
        MINIMAL.replace("context_window = 65536", "context_window = 0"),
        MINIMAL.replace("'C:\\ProgramData\\anvil\\logs'", "'logs'"),
        with_model_keys("api_key_env = \"\""),
        with_model_keys("api_key_env = \"sk-not a name\""),
        with_model_keys("ca_bundle = 'relative/ca.pem'"),
        with_model_keys("extra_roots = 'relative/roots.pem'"),
        with_model_keys("ca_bundle = 'C:\\pki\\ca.pem'\nextra_roots = 'C:\\pki\\roots.pem'"),
        with_model_keys("client_cert = 'C:\\pki\\me.pem'"),
        with_model_keys("client_key = 'C:\\pki\\me.key'"),
        with_model_keys("proxy = \"system\""),
        with_model_keys("proxy = \"socks5://p:1\""),
        with_model_keys("proxy = \"http://\""),
        with_model_keys("proxy = \"http://user:pw@proxy.corp:3128\""),
        format!("{MINIMAL}[shell]\nmode = \"allowlist\"\n"),
        format!("{MINIMAL}[shell]\nmode = \"off\"\nallow = [\"git *\"]\n"),
        format!("{MINIMAL}[shell]\nmode = \"allowlist\"\nallow = [\"git status; id\"]\n"),
        format!("{MINIMAL}[files]\ndeny = [\" \"]\n"),
        format!("{MINIMAL}[limits]\nsession_tokens = 0\n"),
        format!("{MINIMAL}[redaction]\npatterns = [{{ kind = \"Bad\", regex = 'x' }}]\n"),
        format!("{MINIMAL}[redaction]\npatterns = [{{ kind = \"k\", regex = '(' }}]\n"),
        format!("{MINIMAL}[redaction]\npatterns = [{{ kind = \"k\", regex = 'x*' }}]\n"),
    ];
    for text in &invalid {
        let error = parse(text, Path::new(POLICY_FILE)).expect_err(text);
        assert!(
            matches!(error, PolicyError::Invalid { .. }),
            "{text}: {error}"
        );
    }
    let parse_errors = [
        "version = 2\n[model\n".to_owned(),
        format!("{MINIMAL}[shell]\nmode = \"ask\"\n"),
        format!("{MINIMAL}[shell]\nmode = \"sometimes\"\n"),
        format!("{MINIMAL}[approvals]\nedits = \"never\"\n"),
        with_model_keys("tool_calls = \"xml\""),
        format!("{MINIMAL}[redaction]\npatterns = [{{ kind = \"k\" }}]\n"),
        "version = 2\n[logs]\ndir = 'C:\\logs'\n".to_owned(),
        MINIMAL.replace("[logs]\ndir = 'C:\\ProgramData\\anvil\\logs'\n", ""),
    ];
    for text in &parse_errors {
        let error = parse(text, Path::new(POLICY_FILE)).expect_err(text);
        assert!(
            matches!(error, PolicyError::Parse { .. }),
            "{text}: {error}"
        );
    }
}

#[test]
fn the_endpoint_gives_the_one_allowed_host_and_port() {
    for (endpoint, pair) in [
        (
            "https://models.internal.example/v1",
            "models.internal.example:443",
        ),
        (
            "https://MODELS.internal.example:8443/v1/",
            "models.internal.example:8443",
        ),
        ("https://10.0.0.5", "10.0.0.5:443"),
        ("http://localhost:11434/v1", "localhost:11434"),
        ("http://127.0.0.1/v1", "127.0.0.1:80"),
        ("http://127.8.9.10:8000", "127.8.9.10:8000"),
        ("http://[::1]:8000/v1", "[::1]:8000"),
        ("https://[2001:db8::1]/v1", "[2001:db8::1]:443"),
    ] {
        let policy = parsed(&with_endpoint(endpoint));
        assert_eq!(policy.model.address_list(), pair, "{endpoint}");
    }
}

#[test]
fn plain_http_is_accepted_only_for_loopback() {
    for endpoint in [
        "http://localhost:8000/v1",
        "http://LOCALHOST/v1",
        "http://127.0.0.1:8000/v1",
        "http://127.255.255.254/v1",
        "http://[::1]/v1",
    ] {
        parsed(&with_endpoint(endpoint));
    }
    for endpoint in [
        "http://models.internal.example/v1",
        "http://gpu.lan:8000/v1",
        "http://192.168.1.10:8000/v1",
        "http://0.0.0.0:8000/v1",
        "http://localhost.example/v1",
        "http://[::2]/v1",
    ] {
        let error = parse(&with_endpoint(endpoint), Path::new(POLICY_FILE)).expect_err(endpoint);
        assert!(error.to_string().contains("plain http"), "{error}");
    }
}

#[test]
fn every_table_parses_with_every_key_set() {
    let text = format!(
        "{}{}",
        with_model_keys(
            "api_key_env = \"ANVIL_API_KEY\"\nca_bundle = 'C:\\pki\\ca.pem'\nclient_cert = 'C:\\pki\\me.pem'\nclient_key = 'C:\\pki\\me.key'\nproxy = \"http://proxy.internal.example:8080\"\ntool_calls = \"text\""
        ),
        "[approvals]\nedits = \"plan\"\ncommands = \"plan\"\n[shell]\nmode = \"allowlist\"\nallow = [\"cargo test *\", \"git status\"]\n[files]\ndeny = [\"**/*.kdbx\"]\n[limits]\nsession_tokens = 5\n[redaction]\npatterns = [{ kind = \"employee-id\", regex = 'E[0-9]{6}' }]\n"
    );
    let policy = parsed(&text);
    assert_eq!(policy.model.api_key_env.as_deref(), Some("ANVIL_API_KEY"));
    assert!(policy.model.ca_bundle.is_some() && policy.model.client_key.is_some());
    assert_eq!(
        policy.model.proxy.as_deref(),
        Some("http://proxy.internal.example:8080")
    );
    assert_eq!(policy.model.tool_calls, ToolCalls::Text);
    assert_eq!(policy.approvals.edits, ApprovalMode::Plan);
    assert_eq!(policy.approvals.commands, ApprovalMode::Plan);
    assert_eq!(policy.shell.mode, ShellMode::Allowlist);
    assert_eq!(policy.shell.allow.len(), 2);
    assert_eq!(policy.files.deny, vec!["**/*.kdbx".to_owned()]);
    assert_eq!(policy.limits.session_tokens, 5);
    assert_eq!(policy.redaction.extra_patterns()[0].kind, "employee-id");
}

#[test]
fn the_summary_says_in_plain_sentences_what_the_policy_allows() {
    assert_eq!(
        parsed(MINIMAL).summary(),
        "Anvil may read files in this project, change them after asking each time, run no commands, and contact models.internal.example:443 only. A person may approve one file or one exact command for the rest of a task. It writes one log for each session under C:\\ProgramData\\anvil\\logs."
    );
    let allowlist = format!(
        "{}[shell]\nmode = \"allowlist\"\nallow = [\"git status *\", \"python -m pytest *\"]\n",
        with_endpoint("http://localhost:11434/v1")
    );
    assert_eq!(
        parsed(&allowlist).summary(),
        "Anvil may read files in this project, change them after asking each time, run only the listed commands after asking each time (git status *; python -m pytest *), and contact localhost:11434 only. A person may approve one file or one exact command for the rest of a task. It writes one log for each session under C:\\ProgramData\\anvil\\logs."
    );
    let plan = format!(
        "{MINIMAL}[approvals]\nedits = \"plan\"\ncommands = \"plan\"\n[shell]\nmode = \"allowlist\"\nallow = [\"cargo test *\"]\n"
    );
    assert_eq!(
        parsed(&plan).summary(),
        "Anvil may read files in this project, change the files an approved plan names without asking again and any other file after asking, run only the listed commands, those an approved plan names without asking again and any other after asking (cargo test *), and contact models.internal.example:443 only. A person may approve one file or one exact command for the rest of a task. It writes one log for each session under C:\\ProgramData\\anvil\\logs."
    );
}

#[test]
fn the_system_path_is_one_fixed_literal() {
    assert_eq!(
        system_path(),
        PathBuf::from(r"C:\ProgramData\anvil\policy.toml")
    );
}

#[test]
fn a_policy_the_current_user_owns_is_refused_and_the_message_says_how_to_fix_it() {
    let dir = tempfile::tempdir().expect("dir");
    let path = write(dir.path(), POLICY_FILE, MINIMAL);
    load(&path).expect("the file itself is a valid policy");
    let error = load_checked(&path).expect_err("a user-owned file is not safe");
    assert!(matches!(error, PolicyError::Unsafe { .. }), "{error}");
    let message = error.to_string();
    assert!(message.contains("is not safely owned"), "{message}");
    assert!(message.contains("only Administrators"), "{message}");
    assert!(message.contains("docs/SETUP.md"), "{message}");
}

#[test]
fn a_policy_that_is_not_text_is_refused() {
    let dir = tempfile::tempdir().expect("dir");
    let path = dir.path().join(POLICY_FILE);
    std::fs::write(&path, [0xff, 0xfe, 0x00]).expect("write");
    let error = load(&path).expect_err("not text");
    assert!(error.to_string().contains("not UTF-8"), "{error}");
}

#[test]
fn a_proxy_with_a_plain_http_endpoint_is_refused_because_the_key_would_cross_it_in_clear() {
    for endpoint in [
        "http://localhost:11434/v1",
        "http://127.0.0.1:8000/v1",
        "http://[::1]:8000/v1",
    ] {
        let text = with_endpoint(endpoint).replace(
            "[logs]",
            "proxy = \"http://proxy.internal.example:8080\"\n[logs]",
        );
        let error = parse(&text, Path::new(POLICY_FILE)).expect_err(endpoint);
        assert!(matches!(error, PolicyError::Invalid { .. }), "{error}");
        let message = error.to_string();
        assert!(message.contains("proxy"), "{message}");
        assert!(message.contains("plain http"), "{message}");
    }
    parsed(&with_model_keys(
        "proxy = \"http://proxy.internal.example:8080\"",
    ));
}

#[test]
fn parse_refuses_every_value_a_session_would_refuse_later() {
    let invalid = [
        format!("{MINIMAL}[files]\ndeny = [\"a[\"]\n"),
        format!("{MINIMAL}[files]\ndeny = ['C:/secrets/*']\n"),
        with_endpoint("https://xn--a.example/v1"),
        with_endpoint("https://xn--bcher-kva.example/v1"),
        with_model_keys("proxy = \"http://pro xy:99999999/?a#b\""),
        with_model_keys("proxy = \"http://proxy.internal.example:99999999\""),
        with_model_keys("proxy = \"http://proxy.internal.example:8080/path\""),
        with_model_keys("proxy = \"http://proxy.internal.example:8080/?a\""),
        with_model_keys("proxy = \"http://proxy.internal.example:8080#b\""),
        with_model_keys("proxy = \"socks5://proxy.internal.example:1080\""),
        format!("{MINIMAL}[shell]\nmode = \"allowlist\"\nallow = [\"cmd /c *\"]\n"),
        format!("{MINIMAL}[shell]\nmode = \"allowlist\"\nallow = [\"powershell *\"]\n"),
        format!("{MINIMAL}[shell]\nmode = \"allowlist\"\nallow = [\"cargo *\"]\n"),
        format!("{MINIMAL}[shell]\nmode = \"allowlist\"\nallow = [\"git push *\"]\n"),
    ];
    for text in &invalid {
        let error = parse(text, Path::new(POLICY_FILE)).expect_err(text);
        assert!(
            matches!(error, PolicyError::Invalid { .. }),
            "{text}: {error}"
        );
    }
    for proxy in [
        "http://proxy.internal.example:8080",
        "https://proxy.internal.example",
        "http://10.0.0.9:3128/",
    ] {
        parsed(&with_model_keys(&format!("proxy = \"{proxy}\"")));
    }
}

#[test]
fn an_ipv6_endpoint_is_written_the_way_the_client_writes_it() {
    for (endpoint, pair) in [
        ("https://[::ffff:10.0.0.1]/v1", "[::ffff:a00:1]:443"),
        ("https://[::FFFF:10.0.0.1]:8443/v1", "[::ffff:a00:1]:8443"),
        ("https://[2001:DB8:0:0:0:0:0:1]/v1", "[2001:db8::1]:443"),
        (
            "https://[2001:db8:0:0:1:0:0:1]/v1",
            "[2001:db8::1:0:0:1]:443",
        ),
        ("https://[1:0:0:2:0:0:0:3]/v1", "[1:0:0:2::3]:443"),
        ("https://[::]/v1", "[::]:443"),
        ("http://[::1]/v1", "[::1]:80"),
        ("https://[1:2:3:4:5:6:7:8]/v1", "[1:2:3:4:5:6:7:8]:443"),
        ("https://[1:0:3:4:5:6:7:8]/v1", "[1:0:3:4:5:6:7:8]:443"),
    ] {
        let policy = parsed(&with_endpoint(endpoint));
        assert_eq!(policy.model.address_list(), pair, "{endpoint}");
    }
}

#[test]
fn a_log_folder_on_a_network_share_is_accepted_and_said_to_be_one() {
    let text = MINIMAL.replace(
        r"'C:\ProgramData\anvil\logs'",
        r"'\\server\share\anvil\logs'",
    );
    let policy = parsed(&text);
    assert!(policy.logs.on_network_share());
    assert!(
        policy.summary().contains("which is a network share"),
        "{}",
        policy.summary()
    );
    assert!(!parsed(MINIMAL).logs.on_network_share());
    assert!(!parsed(MINIMAL).summary().contains("network share"));
}

/// A Foundry policy: `model_keys` are the lines of `[model]` and its role
/// tables.
fn foundry(model_keys: &str) -> String {
    format!(
        "version = 2\n[model]\nprovider = \"azure-foundry\"\n{model_keys}\n[logs]\ndir = 'C:\\ProgramData\\anvil\\logs'\n"
    )
}

const TWO_ROUTES: &str = "resource = \"Contoso-AI\"\nauth = \"api_key\"\napi_key_env = \"ANVIL_API_KEY\"\n[model.planner]\napi = \"anthropic\"\ndeployment = \"claude\"\ncontext_window = 200000\n[model.executor]\napi = \"openai\"\ndeployment = \"gpt-mini\"\ncontext_window = 128000";

#[test]
fn a_foundry_policy_builds_its_addresses_from_the_resource_name_alone() {
    let policy = parsed(&foundry(TWO_ROUTES));
    let targets = policy.model.targets().expect("resolves");
    assert_eq!(
        targets.planner.base_url,
        "https://contoso-ai.services.ai.azure.com/anthropic/v1"
    );
    assert_eq!(targets.planner.api, Api::Anthropic);
    assert_eq!(targets.planner.name, "claude");
    assert_eq!(
        targets.executor.base_url,
        "https://contoso-ai.openai.azure.com/openai/v1"
    );
    assert_eq!(targets.executor.context_window, 128_000);
    assert!(!targets.is_one_model());
    assert_eq!(
        policy.model.addresses(),
        [
            "contoso-ai.services.ai.azure.com:443",
            "contoso-ai.openai.azure.com:443"
        ]
    );
    assert!(
        policy.summary().contains(
            "contact contoso-ai.services.ai.azure.com:443 and contoso-ai.openai.azure.com:443 only"
        ),
        "{}",
        policy.summary()
    );
}

#[test]
fn a_foundry_host_is_allowed_only_when_a_configured_model_uses_its_route() {
    let role = |api: &str| format!("api = \"{api}\"\ndeployment = \"d\"\ncontext_window = 1000");
    let head = "resource = \"contoso\"\nauth = \"api_key\"\napi_key_env = \"K\"";
    let both_openai = foundry(&format!(
        "{head}\n[model.planner]\n{}\n[model.executor]\n{}",
        role("openai"),
        role("openai")
    ));
    assert_eq!(
        parsed(&both_openai).model.addresses(),
        ["contoso.openai.azure.com:443"]
    );
    let one_claude = foundry(&format!("{head}\n[model.planner]\n{}", role("anthropic")));
    let policy = parsed(&one_claude);
    assert_eq!(
        policy.model.addresses(),
        ["contoso.services.ai.azure.com:443"]
    );
    assert!(
        policy.model.targets().expect("resolves").is_one_model(),
        "one table is the model of both steps"
    );
    let by_name = foundry(&format!("{head}\nname = \"gpt\"\ncontext_window = 1000"));
    assert_eq!(
        parsed(&by_name).model.addresses(),
        ["contoso.openai.azure.com:443"]
    );
}

#[test]
fn a_resource_name_that_could_point_at_another_host_is_refused() {
    let hostile = [
        "evil.example",
        "contoso.openai.azure.com.evil.example",
        "x@evil.example",
        "x/..",
        "x/y",
        "x:8443",
        "x?y",
        "x#y",
        "x y",
        "x\\\\y",
        "x%2e",
        "-x",
        "x-",
        "x",
        "",
        "xn--80ak6aa92e",
        "contos\u{43e}",
        "x\\nhost",
        &"a".repeat(65),
    ];
    for resource in hostile {
        let text = foundry(&TWO_ROUTES.replace("Contoso-AI", resource));
        let error = parse(&text, Path::new(POLICY_FILE)).expect_err(resource);
        assert!(
            matches!(error, PolicyError::Invalid { .. }),
            "{resource}: {error}"
        );
        assert!(
            error.to_string().contains("is not a Foundry resource name"),
            "{resource}: {error}"
        );
    }
    for resource in ["ab", "contoso-ai-01", &"a".repeat(64)] {
        parsed(&foundry(&TWO_ROUTES.replace("Contoso-AI", resource)));
    }
}

#[test]
fn foundry_keys_that_do_not_fit_together_are_errors() {
    let invalid = [
        // No explicit auth: a static key is never an unstated default.
        foundry(&TWO_ROUTES.replace("auth = \"api_key\"\n", "")),
        foundry(&TWO_ROUTES.replace("api_key_env = \"ANVIL_API_KEY\"\n", "")),
        foundry(&TWO_ROUTES.replace("resource = \"Contoso-AI\"\n", "")),
        foundry(&format!(
            "endpoint = \"https://elsewhere.example/v1\"\n{TWO_ROUTES}"
        )),
        foundry(&format!("name = \"m\"\ncontext_window = 1\n{TWO_ROUTES}")),
        foundry(&format!(
            "client_cert = 'C:\\pki\\me.pem'\nclient_key = 'C:\\pki\\me.key'\n{TWO_ROUTES}"
        )),
        foundry(&TWO_ROUTES.replace("context_window = 128000", "context_window = 0")),
        foundry(&TWO_ROUTES.replace("deployment = \"claude\"", "deployment = \" \"")),
        foundry("resource = \"contoso\"\nauth = \"api_key\"\napi_key_env = \"K\""),
        // The generic provider has no Foundry keys and no Claude route.
        with_model_keys("resource = \"contoso\""),
        with_model_keys("auth = \"api_key\""),
        with_model_keys("[model.planner]\ndeployment = \"d\"\ncontext_window = 1"),
        MINIMAL.replace("context_window = 65536\n", ""),
        MINIMAL.replace(
            "name = \"m\"\ncontext_window = 65536",
            "[model.planner]\napi = \"anthropic\"\ndeployment = \"d\"\ncontext_window = 1",
        ),
        MINIMAL.replace("endpoint = \"https://models.internal.example/v1\"\n", ""),
    ];
    for text in &invalid {
        let error = parse(text, Path::new(POLICY_FILE)).expect_err(text);
        assert!(
            matches!(error, PolicyError::Invalid { .. }),
            "{text}: {error}"
        );
    }
    let parse_errors = [
        foundry(&TWO_ROUTES.replace("auth = \"api_key\"", "auth = \"none\"")),
        foundry(&TWO_ROUTES.replace("api = \"openai\"", "api = \"gemini\"")),
        foundry(&TWO_ROUTES.replace(
            "deployment = \"gpt-mini\"",
            "deployment = \"gpt-mini\"\nendpoint = \"https://evil.example\"",
        )),
        MINIMAL.replace("[model]", "[model]\nprovider = \"bedrock\""),
    ];
    for text in &parse_errors {
        let error = parse(text, Path::new(POLICY_FILE)).expect_err(text);
        assert!(
            matches!(error, PolicyError::Parse { .. }),
            "{text}: {error}"
        );
    }
}

#[test]
fn an_openai_compatible_server_may_serve_a_planner_and_an_executor_on_one_host() {
    let text = MINIMAL.replace(
        "name = \"m\"\ncontext_window = 65536",
        "[model.planner]\ndeployment = \"big\"\ncontext_window = 200000\n[model.executor]\ndeployment = \"small\"\ncontext_window = 32000",
    );
    let policy = parsed(&text);
    let targets = policy.model.targets().expect("resolves");
    assert_eq!(targets.planner.name, "big");
    assert_eq!(targets.executor.name, "small");
    assert_eq!(targets.planner.base_url, targets.executor.base_url);
    assert_eq!(
        policy.model.addresses(),
        ["models.internal.example:443"],
        "both models are on the one host the policy names"
    );
    assert!(
        parsed(MINIMAL)
            .model
            .targets()
            .expect("resolves")
            .is_one_model()
    );
}

/// A Foundry `[model]` table that signs in through the Azure CLI.
const ENTRA: &str = "resource = \"contoso\"\nauth = \"entra\"\n[model.executor]\ndeployment = \"gpt\"\ncontext_window = 128000";

#[test]
fn entra_sign_in_takes_no_key_and_an_optional_full_path_to_az_cmd() {
    let policy = parsed(&foundry(ENTRA));
    assert_eq!(policy.model.auth, Some(Auth::Entra));
    assert_eq!(policy.model.api_key_env, None);
    assert_eq!(policy.model.azure_cli, None);
    let with_cli = ENTRA.replace(
        "auth = \"entra\"",
        "auth = \"entra\"\nazure_cli = 'D:\\tools\\azure\\AZ.CMD'",
    );
    assert_eq!(
        parsed(&foundry(&with_cli)).model.azure_cli,
        Some(PathBuf::from(r"D:\tools\azure\AZ.CMD"))
    );
}

#[test]
fn a_static_key_or_another_program_cannot_ride_along_with_entra_sign_in() {
    let cli = |path: &str| {
        foundry(&ENTRA.replace(
            "auth = \"entra\"",
            &format!("auth = \"entra\"\nazure_cli = '{path}'"),
        ))
    };
    let invalid = [
        // A key beside Entra would be a second, unstated way in.
        foundry(&ENTRA.replace("auth = \"entra\"", "auth = \"entra\"\napi_key_env = \"K\"")),
        // The program is az.cmd at a full path, nothing else.
        cli("az.cmd"),
        cli(r".\az.cmd"),
        cli(r"tools\az.cmd"),
        cli(r"C:\Windows\System32\cmd.exe"),
        cli(r"C:\tools\az.cmd.exe"),
        cli(r"C:\tools\evil.cmd"),
        cli(r"C:\tools\az"),
        // The key belongs to Entra sign-in only.
        foundry(&TWO_ROUTES.replace(
            "auth = \"api_key\"",
            "auth = \"api_key\"\nazure_cli = 'C:\\tools\\az.cmd'",
        )),
        with_model_keys("azure_cli = 'C:\\tools\\az.cmd'"),
    ];
    for text in &invalid {
        let error = parse(text, Path::new(POLICY_FILE)).expect_err(text);
        assert!(
            matches!(error, PolicyError::Invalid { .. }),
            "{text}: {error}"
        );
    }
    // No key names arguments for the CLI: they are fixed in the code.
    for key in [
        "azure_cli_args = [\"x\"]",
        "token_command = \"x\"",
        "tenant = \"t\"",
    ] {
        let text = foundry(&ENTRA.replace("auth = \"entra\"", &format!("auth = \"entra\"\n{key}")));
        let error = parse(&text, Path::new(POLICY_FILE)).expect_err(key);
        assert!(matches!(error, PolicyError::Parse { .. }), "{key}: {error}");
    }
}

#[test]
fn shell_rules_are_read_checked_and_noted() {
    let with = |rules: &str| {
        format!("{MINIMAL}\n[shell]\nmode = \"allowlist\"\nallow = [\"node build.js *\"]\n{rules}")
    };
    let policy = parse(
        &with("[[shell.rules]]\nprogram = \"node\"\nrefuse_flags = [\"--inspect\"]\nallow_flags = [\"-p\"]\n"),
        Path::new("p.toml"),
    )
    .expect("a valid policy");
    assert_eq!(policy.shell.rules.len(), 1);
    assert_eq!(policy.shell.rules[0].refuse_flags, ["--inspect"]);
    assert!(
        policy
            .notes()
            .iter()
            .any(|note| note.contains("lets `node` take `-p`")),
        "{:?}",
        policy.notes()
    );
    for (rules, part) in [
        (
            "[[shell.rules]]\nprogram = \"powershell\"\nallow_flags = [\"-Command\"]\n",
            "never starts",
        ),
        (
            "[[shell.rules]]\nprogram = \"git\"\nallow_flags = [\"--git-dir\"]\n",
            "can only lift",
        ),
        (
            "[[shell.rules]]\nprogram = \"node\"\nskip = true\n",
            "unknown field",
        ),
    ] {
        let error = parse(&with(rules), Path::new("p.toml"))
            .expect_err(part)
            .to_string();
        assert!(error.contains(part), "{error}");
    }
    let off = format!("{MINIMAL}\n[[shell.rules]]\nprogram = \"node\"\n");
    let error = parse(&off, Path::new("p.toml"))
        .expect_err("off")
        .to_string();
    assert!(error.contains("only used with [shell] mode"), "{error}");
}
