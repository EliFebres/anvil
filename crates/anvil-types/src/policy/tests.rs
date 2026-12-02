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
        assert_eq!(policy.model.host_port(), pair, "{endpoint}");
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
        assert_eq!(policy.model.host_port(), pair, "{endpoint}");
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
