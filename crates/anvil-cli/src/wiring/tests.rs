//! What the wiring builds from a policy: one address, the file boundary,
//! the commands, redaction and the key. Each test starts from a policy
//! file in a temporary folder, loaded through the same loader the binary
//! uses, without the ownership check.

use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use anvil_core::provider::models::list_models;
use anvil_core::provider::{CompletionRequest, Message, ProviderError};
use anvil_core::tools::{Phase, PromptAnswer, StaticPrompt, ToolOutcome};
use anvil_types::policy::LoadedPolicy;
use futures_util::StreamExt as _;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;

/// The endpoint of the test policies that never send anything.
const ENDPOINT: &str = "https://models.internal.example/v1";

/// Writes and loads a policy under `dir`: the file is `dir/etc/policy.toml`
/// and the log folder `dir/logs`.
///
/// `model_keys` are extra lines of the `[model]` table; `extra` is
/// appended after the required tables.
pub(crate) fn policy_with(
    dir: &Path,
    endpoint: &str,
    model_keys: &str,
    extra: &str,
) -> Arc<LoadedPolicy> {
    let file = dir.join("etc").join("policy.toml");
    std::fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
    let text = format!(
        "version = 2\n[model]\nendpoint = \"{endpoint}\"\nname = \"test-model\"\ncontext_window = 100000\n{model_keys}\n[logs]\ndir = '{}'\n{extra}",
        dir.join("logs").display()
    );
    std::fs::write(&file, text).expect("write the policy");
    Arc::new(anvil_types::policy::load(&file).expect("a valid policy"))
}

/// [`policy_with`] for the endpoint that is never contacted.
pub(crate) fn policy_in(dir: &Path, extra: &str) -> Arc<LoadedPolicy> {
    policy_with(dir, ENDPOINT, "", extra)
}

/// A wiring over [`policy_in`], with `dir/project` as the project root.
pub(crate) fn wiring_in(dir: &Path, extra: &str) -> Wiring {
    let project = dir.join("project");
    std::fs::create_dir_all(&project).expect("project");
    Wiring::new(policy_in(dir, extra), project).expect("wiring")
}

/// A policy `[shell]` table that allows the given patterns.
pub(crate) fn shell_allow(patterns: &[&str]) -> String {
    let list: Vec<String> = patterns.iter().map(|p| format!("\"{p}\"")).collect();
    format!(
        "[shell]\nmode = \"allowlist\"\nallow = [{}]\n",
        list.join(", ")
    )
}

/// How many requests a mock server has received.
async fn hits(server: &MockServer) -> usize {
    server
        .received_requests()
        .await
        .expect("recording is on")
        .len()
}

/// Runs one built-in tool through the wiring's registry and context, with
/// every prompt answered yes for the session.
async fn run_tool(wiring: &Wiring, tool: &str, args: serde_json::Value) -> (ToolOutcome, String) {
    let registry = wiring.registry(Box::new(StaticPrompt(PromptAnswer::Task)));
    let call = anvil_core::provider::ToolCall {
        id: "t1".to_owned(),
        name: tool.to_owned(),
        arguments_json: args.to_string(),
    };
    let execution = registry.execute(&call, &wiring.tool_context()).await;
    (execution.outcome, execution.result.content)
}

#[test]
fn the_egress_set_is_exactly_the_policy_endpoint() {
    let dir = tempfile::tempdir().expect("dir");
    let wiring = wiring_in(dir.path(), "");
    assert_eq!(wiring.egress.allowed(), "models.internal.example:443");
    assert_eq!(
        wiring
            .egress
            .check("https://models.internal.example/v1/chat/completions"),
        Ok(())
    );
    for elsewhere in [
        "https://models.internal.example:8443/v1",
        "https://other.internal.example/v1",
        "http://models.internal.example/v1",
        "http://localhost:8000/v1",
    ] {
        assert!(wiring.egress.check(elsewhere).is_err(), "{elsewhere}");
    }
    assert_eq!(
        wiring.egress.connection().proxy,
        None,
        "no proxy unless the policy names one"
    );
}

#[tokio::test]
async fn the_wired_client_refuses_every_other_host_and_port_before_connecting() {
    let model = MockServer::start().await;
    let other = MockServer::start().await;
    for server in [&model, &other] {
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_raw(r#"{"data": [{"id": "test-model"}]}"#, "application/json"),
            )
            .mount(server)
            .await;
    }
    let dir = tempfile::tempdir().expect("dir");
    let policy = policy_with(dir.path(), &format!("{}/v1", model.uri()), "", "");
    let wiring = Wiring::new(policy, dir.path().join("project")).expect("wiring");
    let timeout = std::time::Duration::from_secs(5);
    let other_port = format!("{}/v1", other.uri());
    let other_host = format!("http://localhost:{}/v1", model.address().port());
    for url in [other_port.as_str(), other_host.as_str()] {
        let error = list_models(url, None, &wiring.egress, timeout)
            .await
            .expect_err("refused");
        assert!(
            matches!(error, ProviderError::Refused { .. }),
            "{url}: {error}"
        );
    }
    assert_eq!(hits(&other).await, 0, "the other port saw no connection");
    assert_eq!(
        hits(&model).await,
        0,
        "nor did the endpoint under another name"
    );
    let served = list_models(
        &format!("{}/v1", model.uri()),
        None,
        &wiring.egress,
        timeout,
    )
    .await
    .expect("the endpoint itself answers");
    assert_eq!(served[0].id, "test-model");
}

#[tokio::test]
async fn a_redirect_from_the_endpoint_is_not_followed() {
    let model = MockServer::start().await;
    let other = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", format!("{}/v1/chat/completions", other.uri())),
        )
        .mount(&model)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&other)
        .await;
    let dir = tempfile::tempdir().expect("dir");
    let policy = policy_with(dir.path(), &format!("{}/v1", model.uri()), "", "");
    let wiring = Wiring::new(policy, dir.path().join("project")).expect("wiring");
    let provider = wiring
        .provider(&wiring.targets.executor, None)
        .expect("provider");
    let request = CompletionRequest {
        messages: vec![Message::user("hi")],
        ..CompletionRequest::default()
    };
    let items: Vec<_> = provider.complete(request).collect().await;
    assert!(
        matches!(
            items.last(),
            Some(Err(ProviderError::Http { status: 302, .. }))
        ),
        "{items:?}"
    );
    assert_eq!(hits(&model).await, 1);
    assert_eq!(hits(&other).await, 0, "the redirect target saw nothing");
}

#[test]
fn shell_mode_off_registers_no_shell_tool_and_an_allowlist_registers_it() {
    let dir = tempfile::tempdir().expect("dir");
    let prompt = || Box::new(StaticPrompt(PromptAnswer::No));
    let off = wiring_in(dir.path(), "");
    let names = off.registry(prompt()).names().join(",");
    assert_eq!(
        names,
        "delete_file,glob,grep,list_dir,outline,read_file,replace_lines,write_file"
    );
    let explicit = wiring_in(dir.path(), "[shell]\nmode = \"off\"\n");
    assert!(explicit.registry(prompt()).get("shell").is_none());
    // While a plan is written, nothing that changes a file is offered.
    let planning = off.registry(prompt());
    assert_eq!(
        planning.phase(Phase::Plan).names().join(","),
        "glob,grep,list_dir,outline,read_file"
    );

    let on = wiring_in(dir.path(), &shell_allow(&["git status *", "cargo test *"]));
    let registry = on.registry(prompt());
    let shell = registry.get("shell").expect("the shell tool");
    assert!(
        shell
            .description()
            .contains("Allowed commands: git status *; cargo test *."),
        "{}",
        shell.description()
    );
}

#[tokio::test]
async fn the_wired_file_tools_cannot_write_the_policy_file_or_the_log_folder() {
    let dir = tempfile::tempdir().expect("dir");
    // The project root is the folder that holds both, the worst case.
    let policy = policy_in(dir.path(), "");
    let before = std::fs::read_to_string(&policy.path).expect("policy");
    std::fs::create_dir_all(dir.path().join("logs").join("2026-01-01")).expect("mkdir");
    let wiring = Wiring::new(policy, dir.path().to_path_buf()).expect("wiring");
    for target in [
        "etc/policy.toml",
        "ETC/POLICY.TOML",
        "logs/2026-01-01/s.jsonl",
        "logs/new/s.jsonl",
        "LOGS/x.txt",
    ] {
        for (tool, args) in [
            (
                "write_file",
                serde_json::json!({"path": target, "content": "version = 2"}),
            ),
            (
                "replace_lines",
                serde_json::json!({"path": target, "start_line": 1, "end_line": 1, "expected_text": "version", "new_text": "x"}),
            ),
        ] {
            let (outcome, text) = run_tool(&wiring, tool, args).await;
            assert_eq!(outcome, ToolOutcome::Blocked, "{tool} {target}: {text}");
            assert!(
                text.contains("never write there"),
                "{tool} {target}: {text}"
            );
        }
    }
    assert_eq!(
        std::fs::read_to_string(dir.path().join("etc").join("policy.toml")).expect("policy"),
        before
    );
    assert!(!dir.path().join("logs").join("new").exists());
    let (outcome, _) = run_tool(
        &wiring,
        "write_file",
        serde_json::json!({"path": "notes.txt", "content": "x"}),
    )
    .await;
    assert_eq!(outcome, ToolOutcome::Completed, "other files are writable");
}

#[tokio::test]
async fn the_policys_files_deny_reaches_the_file_tools() {
    let dir = tempfile::tempdir().expect("dir");
    let wiring = wiring_in(dir.path(), "[files]\ndeny = [\"**/*.vault\"]\n");
    std::fs::write(wiring.cwd.join("keys.vault"), "needle").expect("write");
    std::fs::write(wiring.cwd.join("notes.txt"), "needle").expect("write");
    let (_, text) = run_tool(
        &wiring,
        "read_file",
        serde_json::json!({"path": "keys.vault"}),
    )
    .await;
    assert!(text.contains("[files] deny"), "{text}");
    let (_, found) = run_tool(&wiring, "grep", serde_json::json!({"pattern": "needle"})).await;
    assert!(
        found.contains("notes.txt") && !found.contains("keys.vault"),
        "{found}"
    );

    // The patterns the review wrote, which look right and now are.
    let wiring = wiring_in(
        dir.path(),
        "[files]\ndeny = [\"*.secret\", \"private/**\"]\n",
    );
    std::fs::create_dir_all(wiring.cwd.join("private").join("deep")).expect("mkdir");
    std::fs::create_dir_all(wiring.cwd.join("src")).expect("mkdir");
    for file in ["src/db.secret", "private/deep/notes.txt", "notes.txt"] {
        std::fs::write(wiring.cwd.join(file), "needle").expect("write");
    }
    for refused in [
        "src/db.secret",
        "private/deep/notes.txt",
        "PRIVATE/DEEP/NOTES.TXT",
    ] {
        let (_, text) =
            run_tool(&wiring, "read_file", serde_json::json!({ "path": refused })).await;
        assert!(text.contains("[files] deny"), "{refused}: {text}");
    }
    let (_, found) = run_tool(&wiring, "grep", serde_json::json!({"pattern": "needle"})).await;
    assert!(
        found.contains("notes.txt") && !found.contains("db.secret") && !found.contains("deep"),
        "{found}"
    );

    // A pattern that does not compile is refused when the policy is
    // read, long before a session is wired.
    let file = dir.path().join("etc").join("policy.toml");
    let text = std::fs::read_to_string(&file)
        .expect("read")
        .replace("\"*.secret\"", "\"a[\"");
    std::fs::write(&file, text).expect("write");
    let error = anvil_types::policy::load(&file).expect_err("a bad pattern");
    assert!(error.to_string().contains("[files] deny"), "{error}");
}

#[test]
fn redaction_is_always_on_and_policy_patterns_add_shapes() {
    let dir = tempfile::tempdir().expect("dir");
    let key = format!("sk-{}", "a1".repeat(20));
    let plain = wiring_in(dir.path(), "");
    let out = plain.guard.redact(&format!("key {key} id E123456"));
    assert_eq!(out.text, "key [REDACTED:api_key] id E123456");

    let extra = wiring_in(
        dir.path(),
        "[redaction]\npatterns = [{ kind = \"employee-id\", regex = 'E[0-9]{6}' }]\n",
    );
    let out = extra.guard.redact(&format!("key {key} id E123456"));
    assert_eq!(out.text, "key [REDACTED:api_key] id [REDACTED:employee-id]");
}

#[test]
fn the_budget_and_the_context_window_come_from_the_policy() {
    let dir = tempfile::tempdir().expect("dir");
    let default = wiring_in(dir.path(), "");
    let config = default.loop_config();
    assert_eq!(default.targets.executor.context_window, 100_000);
    assert_eq!(default.targets.planner.context_window, 100_000);
    assert_eq!(config.limits.build.max_tokens, 2_000_000);
    assert_eq!(config.cwd, default.cwd);

    let small = wiring_in(dir.path(), "[limits]\nsession_tokens = 1\n");
    assert_eq!(small.loop_config().limits.plan.max_tokens, 1);
    let budget = small.budget.lock().expect("lock");
    assert_eq!(budget.limit(), 1);
}

#[test]
fn a_key_variable_that_is_not_set_stops_the_session_and_says_what_to_do() {
    let dir = tempfile::tempdir().expect("dir");
    let policy = policy_with(
        dir.path(),
        ENDPOINT,
        "api_key_env = \"ANVIL_TEST_KEY_THAT_IS_NEVER_SET\"",
        "",
    );
    let wiring = Wiring::new(policy, dir.path().join("project")).expect("wiring");
    let error = wiring
        .provider(&wiring.targets.executor, None)
        .err()
        .expect("no key, no provider");
    let text = format!("{error:#}");
    assert!(text.contains("ANVIL_TEST_KEY_THAT_IS_NEVER_SET"), "{text}");
    assert!(text.contains("is not set"), "{text}");
    assert!(text.contains("[model] api_key_env"), "{text}");

    let none = wiring_in(dir.path(), "");
    assert!(
        none.provider(&none.targets.executor, None).is_ok(),
        "a policy may name no key variable"
    );
}

/// The variable the policy of [`key_child`] names for the API key.
const KEY_VARIABLE: &str = "ANVIL_WIRING_TEST_MODEL_CREDENTIAL";

/// The key the outer test sets in [`KEY_VARIABLE`], whose name holds a
/// word that marks a secret. [`PLAIN_KEY_VARIABLE`] is the variable only
/// the policy marks.
const KEY_VALUE: &str = "wiring-test-key-value-0123456789";

/// Turns [`key_child`] from a no-op into the test body.
const KEY_CHILD: &str = "ANVIL_WIRING_TEST_KEY_CHILD";

/// Not a test of its own: the half of
/// [`the_key_comes_from_the_one_named_variable_goes_only_to_the_endpoint_and_is_redacted`]
/// that needs the key in its environment.
#[test]
fn key_child() {
    if std::env::var_os(KEY_CHILD).is_none() {
        return;
    }
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    runtime.block_on(async {
        let model = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(500).set_body_string(format!("echo {KEY_VALUE}")))
            .mount(&model)
            .await;
        let dir = tempfile::tempdir().expect("dir");
        let policy = policy_with(
            dir.path(),
            &format!("{}/v1", model.uri()),
            &format!("api_key_env = \"{KEY_VARIABLE}\""),
            &shell_allow(&["git status *"]),
        );
        let wiring = Wiring::new(policy, dir.path().join("project"))
            .expect("wiring")
            .with_test_commands();
        std::fs::create_dir_all(&wiring.cwd).expect("project");

        // The key reaches the endpoint as a bearer token.
        let provider = wiring
            .provider(&wiring.targets.executor, None)
            .expect("provider");
        let request = CompletionRequest {
            messages: vec![Message::user("hi")],
            ..CompletionRequest::default()
        };
        let items: Vec<_> = provider.complete(request).collect().await;
        let sent = model.received_requests().await.expect("recorded");
        assert!(!sent.is_empty(), "{items:?}");
        for request in &sent {
            assert_eq!(
                request
                    .headers
                    .get("authorization")
                    .and_then(|value| value.to_str().ok()),
                Some(format!("Bearer {KEY_VALUE}").as_str())
            );
        }
        // A server that echoes the key cannot put it in an error.
        assert!(
            !format!("{items:?}").contains(KEY_VALUE),
            "the key is in the provider's error: {items:?}"
        );

        // Its value is redacted wherever it turns up, by the variable's name.
        let out = wiring.guard.redact(&format!("token={KEY_VALUE}"));
        assert_eq!(out.text, format!("token=[REDACTED:env:{KEY_VARIABLE}]"));

        // No child process sees it: the command prints its whole environment.
        let (outcome, text) = run_tool(
            &wiring,
            "shell",
            serde_json::json!({
                "command": "cmd /d /c set"
            }),
        )
        .await;
        assert_eq!(outcome, ToolOutcome::Completed, "{text}");
        assert!(text.contains("PATH") || text.contains("Path"), "{text}");
        assert!(!text.contains(KEY_VARIABLE), "{text}");
        assert!(!text.contains(KEY_VALUE), "{text}");
        assert!(
            !text.contains("REDACTED"),
            "nothing had to be redacted: {text}"
        );
    });
}

#[test]
fn the_key_comes_from_the_one_named_variable_goes_only_to_the_endpoint_and_is_redacted() {
    let exe = std::env::current_exe().expect("the test binary");
    let out = Command::new(exe)
        .args([
            "wiring::tests::key_child",
            "--exact",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(KEY_CHILD, "1")
        .env(KEY_VARIABLE, KEY_VALUE)
        .output()
        .expect("the test binary runs");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{text}");
    assert!(text.contains("1 passed"), "the child ran: {text}");
}

/// A key variable whose name does not look like a secret's.
const PLAIN_KEY_VARIABLE: &str = "ANVIL_WIRING_TEST_MODEL_ACCESS";

/// Makes [`short_key_child`] run.
const SHORT_KEY_CHILD: &str = "ANVIL_WIRING_TEST_SHORT_CHILD";

/// The part of
/// [`the_policys_key_is_redacted_when_it_is_short_or_looks_like_a_placeholder`]
/// that needs the key in its environment.
#[test]
fn short_key_child() {
    let Some(key) = std::env::var_os(SHORT_KEY_CHILD) else {
        return;
    };
    let key = key.to_string_lossy();
    let dir = tempfile::tempdir().expect("dir");
    let wiring = Wiring::new(
        policy_with(
            dir.path(),
            ENDPOINT,
            &format!("api_key_env = \"{PLAIN_KEY_VARIABLE}\""),
            "",
        ),
        dir.path().join("project"),
    )
    .expect("wiring");
    let out = wiring
        .guard
        .redact(&format!("Bearer {key} and again {key}"));
    assert_eq!(
        out.text,
        format!(
            "Bearer [REDACTED:env:{PLAIN_KEY_VARIABLE}] and again [REDACTED:env:{PLAIN_KEY_VARIABLE}]"
        )
    );
}

#[test]
fn the_policys_key_is_redacted_when_it_is_short_or_looks_like_a_placeholder() {
    let exe = std::env::current_exe().expect("the test binary");
    for key in ["k3y", "<wrapped-key>"] {
        let out = Command::new(&exe)
            .args([
                "wiring::tests::short_key_child",
                "--exact",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(SHORT_KEY_CHILD, key)
            .env(PLAIN_KEY_VARIABLE, key)
            .output()
            .expect("the test binary runs");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.status.success(), "{key}: {text}");
        assert!(text.contains("1 passed"), "the child ran: {text}");
    }
}

/// A Foundry policy with Entra sign-in whose Azure CLI is a stand-in
/// `az.cmd` under `dir/cli` that runs `body`. The project is `dir/project`.
fn entra_wiring(dir: &Path, body: &str) -> Wiring {
    let cli = dir.join("cli").join("az.cmd");
    std::fs::create_dir_all(cli.parent().expect("parent")).expect("mkdir");
    std::fs::write(&cli, format!("@echo off\r\n{body}\r\n")).expect("write");
    let file = dir.join("etc").join("policy.toml");
    std::fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
    let text = format!(
        "version = 2\n[model]\nprovider = \"azure-foundry\"\nresource = \"contoso\"\nauth = \"entra\"\nazure_cli = '{}'\n[model.executor]\ndeployment = \"gpt\"\ncontext_window = 100000\n[logs]\ndir = '{}'\n",
        cli.display(),
        dir.join("logs").display()
    );
    std::fs::write(&file, text).expect("write the policy");
    let policy = Arc::new(anvil_types::policy::load(&file).expect("a valid policy"));
    let project = dir.join("project");
    std::fs::create_dir_all(&project).expect("project");
    Wiring::new(policy, project).expect("wiring")
}

#[tokio::test]
async fn signing_in_fetches_a_token_the_guard_then_redacts_everywhere() {
    let token = "entra-access-token-of-no-known-shape";
    let dir = tempfile::tempdir().expect("dir");
    let wiring = entra_wiring(
        dir.path(),
        &format!("echo {{\"accessToken\": \"{token}\", \"expires_on\": 4102444800}}"),
    );
    assert!(
        wiring.guard.redact(token).text.contains(token),
        "not known yet"
    );
    let source = wiring
        .sign_in()
        .await
        .expect("signed in")
        .expect("a source");
    assert_eq!(source.token().await.expect("a token"), token);
    let shown = wiring
        .guard
        .redact(&format!("curl -H 'Authorization: Bearer {token}'"))
        .text;
    assert!(!shown.contains(token), "{shown}");
    assert!(
        wiring
            .provider(&wiring.targets.executor, Some(&source))
            .is_ok()
    );
    assert!(
        wiring.provider(&wiring.targets.executor, None).is_err(),
        "an Entra policy has no provider without a sign-in"
    );
}

#[tokio::test]
async fn a_session_does_not_start_when_the_azure_cli_is_not_signed_in() {
    let dir = tempfile::tempdir().expect("dir");
    let wiring = entra_wiring(
        dir.path(),
        "echo ERROR: Please run 'az login' to setup account. 1>&2\r\nexit /b 1",
    );
    let error = wiring.sign_in().await.expect_err("not signed in");
    assert!(error.to_string().contains("Run `az login`"), "{error}");
}

#[tokio::test]
async fn a_policy_without_entra_sign_in_starts_no_program_to_sign_in() {
    let dir = tempfile::tempdir().expect("dir");
    let wiring = wiring_in(dir.path(), "");
    assert!(wiring.sign_in().await.expect("nothing to do").is_none());
}
