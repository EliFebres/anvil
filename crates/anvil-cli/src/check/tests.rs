//! Tests of `anvil check`: the rows about a loaded policy, a draft file
//! and the logs.

use anvil_core::guard::DataGuard;
use anvil_core::log::{EndReason, LogEvent, PlanAnswer, SessionLog};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::wiring::tests::{policy_in, policy_with};

#[test]
fn report_renders_aligned_rows_with_fixes_under_failures_and_the_summary_last() {
    let mut report = Report::default();
    report.pass("policy file", "C:\\ProgramData\\anvil\\policy.toml");
    report.fail("api key", "ANVIL_API_KEY is not set", "set it");
    report.skip("endpoint", "not checked");
    report.summary = Some("Anvil may read files.".to_owned());
    assert_eq!(
        report.render(),
        "PASS  policy file  C:\\ProgramData\\anvil\\policy.toml\n\
         FAIL  api key      ANVIL_API_KEY is not set\n      fix: set it\n\
         SKIP  endpoint     not checked\n\n\
         Result: not ready. 1 of 3 checks failed; fix each FAIL row and run `anvil check` again.\n\n\
         Anvil may read files.\n"
    );
    let mut ready = Report::default();
    ready.pass("policy file", "p");
    assert!(
        ready
            .render()
            .ends_with("\n\nResult: ready. Every check passed (1).\n")
    );
    ready.skip("api key", "the policy names no key variable");
    assert!(
        ready
            .render()
            .ends_with("Result: ready. Every check that applies passed (1); 1 did not apply.\n")
    );
    assert_eq!(ready.exit_code(), 0);
    assert_eq!(report.failures(), 1);
    assert_eq!(report.exit_code(), 1);
    assert_eq!(Report::default().exit_code(), 0);
}

/// A server that lists `models` at `/v1/models`.
async fn model_server(models: &[&str]) -> MockServer {
    let server = MockServer::start().await;
    let data: Vec<serde_json::Value> = models
        .iter()
        .map(|id| serde_json::json!({ "id": id }))
        .collect();
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({ "data": data })))
        .mount(&server)
        .await;
    server
}

#[tokio::test]
async fn a_reachable_endpoint_that_serves_the_model_and_a_writable_log_folder_pass() {
    let server = model_server(&["other", "test-model"]).await;
    let dir = tempfile::tempdir().expect("dir");
    let policy = policy_with(dir.path(), &format!("{}/v1", server.uri()), "", "");
    let mut report = Report::default();
    session_rows(&mut report, &policy).await;
    assert_eq!(report.failures(), 0, "{}", report.render());
    assert_eq!(report.row("endpoint").status, Status::Pass);
    assert!(report.row("endpoint").detail.contains("2 model(s)"));
    assert_eq!(report.row("model").status, Status::Pass);
    assert_eq!(report.row("api key").status, Status::Skip);
    assert_eq!(report.row("log folder").status, Status::Pass);
    let logs = dir.path().join("logs");
    assert_eq!(
        std::fs::read_dir(&logs).expect("the folder exists").count(),
        0,
        "the probe file is deleted again"
    );
}

#[tokio::test]
async fn a_model_the_server_does_not_list_fails_with_the_names_it_does() {
    let server = model_server(&["alpha", "beta"]).await;
    let dir = tempfile::tempdir().expect("dir");
    let policy = policy_with(dir.path(), &format!("{}/v1", server.uri()), "", "");
    let mut report = Report::default();
    session_rows(&mut report, &policy).await;
    let row = report.row("model");
    assert_eq!(row.status, Status::Fail);
    assert!(row.detail.contains("test-model"), "{}", row.detail);
    assert_eq!(
        row.fix.as_deref(),
        Some("set the model name in the policy's [model] table to one of: alpha, beta")
    );
    assert_eq!(report.exit_code(), 1);
}

#[tokio::test]
async fn an_endpoint_that_does_not_answer_is_a_failed_row_not_a_crash() {
    // Nothing listens on port 9 of this machine.
    let dir = tempfile::tempdir().expect("dir");
    let policy = policy_with(dir.path(), "http://127.0.0.1:9/v1", "", "");
    let mut report = Report::default();
    session_rows(&mut report, &policy).await;
    assert_eq!(report.row("endpoint").status, Status::Fail);
    assert!(report.row("endpoint").detail.starts_with("127.0.0.1:9: "));
    assert_eq!(report.row("model").status, Status::Skip);
    assert_eq!(report.exit_code(), 1);
}

#[tokio::test]
async fn a_key_variable_that_is_not_set_fails_and_nothing_is_sent() {
    let server = model_server(&["test-model"]).await;
    let dir = tempfile::tempdir().expect("dir");
    let policy = policy_with(
        dir.path(),
        &format!("{}/v1", server.uri()),
        "api_key_env = \"ANVIL_TEST_KEY_THAT_IS_NEVER_SET\"",
        "",
    );
    let mut report = Report::default();
    session_rows(&mut report, &policy).await;
    let key = report.row("api key");
    assert_eq!(key.status, Status::Fail);
    assert!(key.detail.contains("ANVIL_TEST_KEY_THAT_IS_NEVER_SET"));
    assert_eq!(report.row("endpoint").status, Status::Skip);
    assert!(
        server
            .received_requests()
            .await
            .expect("recorded")
            .is_empty(),
        "no request without the key the policy asks for"
    );
}

#[tokio::test]
async fn a_log_folder_that_cannot_be_created_fails() {
    let server = model_server(&["test-model"]).await;
    let dir = tempfile::tempdir().expect("dir");
    // A file where the log folder should be.
    std::fs::write(dir.path().join("logs"), "not a folder").expect("write");
    let policy = policy_with(dir.path(), &format!("{}/v1", server.uri()), "", "");
    let mut report = Report::default();
    session_rows(&mut report, &policy).await;
    assert_eq!(report.row("log folder").status, Status::Fail);
    assert_eq!(report.exit_code(), 1);
}

#[test]
fn a_draft_is_validated_without_ownership_or_network_and_summarized() {
    let dir = tempfile::tempdir().expect("dir");
    let policy = policy_in(dir.path(), "");
    let (text, code) = draft(&policy.path);
    assert_eq!(code, 0, "{text}");
    assert!(text.starts_with("ok: "), "{text}");
    assert!(
        text.contains("is a valid version 2 policy, sha256:"),
        "{text}"
    );
    assert!(
        text.contains(
            "Anvil may read files in this project, change them after asking each time, run no commands, and contact models.internal.example:443 only."
        ),
        "{text}"
    );

    let bad = dir.path().join("bad.toml");
    std::fs::write(&bad, "version = 1\n[network]\nallowed_hosts = [\"a:1\"]\n").expect("write");
    let (text, code) = draft(&bad);
    assert_eq!(code, 1);
    assert!(text.starts_with("error: "), "{text}");
    assert!(text.contains("changed in Anvil 0.2.1"), "{text}");
    assert!(text.contains("docs/SETUP.md"), "{text}");

    let (text, code) = draft(&dir.path().join("absent.toml"));
    assert_eq!(code, 1);
    assert!(text.contains("there is no policy file at"), "{text}");
}

#[test]
fn a_draft_is_refused_for_every_value_a_session_would_refuse() {
    let dir = tempfile::tempdir().expect("dir");
    let valid = std::fs::read_to_string(&policy_in(dir.path(), "").path).expect("read");
    let draft_of = |text: String| {
        let file = dir.path().join("draft.toml");
        std::fs::write(&file, text).expect("write");
        draft(&file)
    };
    let with_model_key = |line: &str| valid.replace("[logs]", &format!("{line}\n[logs]"));
    for (text, names) in [
        (format!("{valid}[files]\ndeny = [\"a[\"]\n"), "[files] deny"),
        (
            valid.replace("models.internal.example", "xn--a.example"),
            "[model] endpoint",
        ),
        (
            with_model_key("proxy = \"http://pro xy:99999999/?a#b\""),
            "[model] proxy",
        ),
        (
            format!(
                "{valid}[shell]\nmode = \"allowlist\"\nallow = [\"cmd /c *\", \"powershell *\"]\n"
            ),
            "`cmd /c *` in [shell] allow",
        ),
        (
            format!("{valid}[shell]\nmode = \"allowlist\"\nallow = [\"cargo *\"]\n"),
            "`cargo *` in [shell] allow",
        ),
        (
            format!("{valid}[shell]\nmode = \"allowlist\"\nallow = [\"git push *\"]\n"),
            "`git push *` in [shell] allow",
        ),
    ] {
        let (shown, code) = draft_of(text);
        assert_eq!(code, 1, "{shown}");
        assert!(shown.starts_with("error: "), "{shown}");
        assert!(shown.contains(names), "{names}: {shown}");
    }
    // A draft that passes makes a session: nothing is left for later.
    let (shown, code) = draft_of(format!(
        "{valid}[shell]\nmode = \"allowlist\"\nallow = [\"cargo test *\", \"pip install *\"]\n[files]\ndeny = [\"*.secret\", \"private/**\"]\n"
    ));
    assert_eq!(code, 0, "{shown}");
    assert!(
        shown.contains("note: [shell] allow holds `pip install *`: `pip install` downloads or installs software"),
        "{shown}"
    );
    assert!(!shown.contains("`cargo test *`:"), "{shown}");
    let loaded = anvil_types::policy::load(&dir.path().join("draft.toml")).expect("loads");
    crate::wiring::Wiring::new(std::sync::Arc::new(loaded), dir.path().join("project"))
        .expect("what check accepts, a session accepts");
}

#[tokio::test]
async fn a_log_folder_on_a_network_share_is_reported_in_its_row_and_in_a_note() {
    let dir = tempfile::tempdir().expect("dir");
    let local = std::fs::read_to_string(&policy_in(dir.path(), "").path).expect("read");
    let logs = dir.path().join("logs").display().to_string();
    let drive = &logs[..1];
    // The administrative share of this machine: a network path that is here.
    let share = format!(r"\\localhost\{drive}${}", &logs[2..]);
    let file = dir.path().join("share.toml");
    std::fs::write(&file, local.replace(&logs, &share)).expect("write");
    let (shown, code) = draft(&file);
    assert_eq!(code, 0, "{shown}");
    assert!(
        shown.contains("note: [logs] dir") && shown.contains("is a network share"),
        "{shown}"
    );
    let loaded = anvil_types::policy::load(&file).expect("loads");
    let mut report = Report::default();
    session_rows(&mut report, &loaded).await;
    let row = report.row("log folder");
    assert!(
        row.detail.contains("it is a network share"),
        "{}",
        row.detail
    );
    let (shown, _) = draft(&policy_in(dir.path(), "").path);
    assert!(!shown.contains("note:"), "{shown}");
}

/// Writes a three-line log at `path`: the start of a session, a plan
/// answer and the end.
fn write_log(path: &Path, session: &str) {
    write_log_as(path, session, "u");
}

/// [`write_log`] for a session of `user`.
fn write_log_as(path: &Path, session: &str, user: &str) {
    let log = SessionLog::create(path, session, user, "h", DataGuard::default()).expect("create");
    let events = [
        LogEvent::SessionStart {
            windows_user: None,
            anvil_version: "0.0.0".to_owned(),
            build_commit: "unknown".to_owned(),
            binary_sha256: "unknown".to_owned(),
            policy_sha256: "0".repeat(64),
            policy_allows: "Anvil may read files in this project.".to_owned(),
            project_folder: r"C:\src\app".to_owned(),
            windows_version: "unknown".to_owned(),
            model_endpoint: "models.internal.example:443".to_owned(),
            model: "m".to_owned(),
        },
        LogEvent::PlanDecision {
            decision: PlanAnswer::Approved,
            feedback: None,
        },
        LogEvent::SessionEnd {
            reason: EndReason::UserQuit,
            error: None,
            tasks: 1,
        },
    ];
    for event in events {
        log.append(event).expect("append");
    }
}

/// The text of a file.
fn text_of(path: &Path) -> String {
    std::fs::read_to_string(path).expect("read")
}

#[test]
fn log_verification_passes_intact_logs_and_stops_at_the_first_break_naming_file_and_line() {
    let dir = tempfile::tempdir().expect("dir");
    let first = dir.path().join("2026-01-01").join("090000-u-s1.jsonl");
    let second = dir.path().join("2026-01-02").join("090000-u-s2.jsonl");
    write_log(&first, "s1");
    write_log(&second, "s2");
    std::fs::write(dir.path().join("2026-01-02").join("notes.txt"), "not a log").expect("write");

    let (text, code) = logs(&first);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("chain intact, 3 lines"), "{text}");

    let (text, code) = logs(dir.path());
    assert_eq!(code, 0, "{text}");
    assert_eq!(text.matches("chain intact").count(), 2, "{text}");
    assert!(!text.contains("notes.txt"), "{text}");

    // Change one word inside the second line of the second log.
    let original = std::fs::read_to_string(&second).expect("read");
    let tampered = original.replacen("\"decision\":\"approved\"", "\"decision\":\"rejected\"", 1);
    assert_ne!(original, tampered);
    std::fs::write(&second, tampered).expect("write");
    let (text, code) = logs(dir.path());
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("090000-u-s1.jsonl: chain intact"), "{text}");
    let broken = text
        .lines()
        .find(|line| line.starts_with("broken: "))
        .expect("a broken line");
    assert!(broken.contains("090000-u-s2.jsonl"), "{broken}");
    assert!(
        broken.contains("line 2: the hash does not match the content of the line"),
        "the file, the line and what is wrong in plain words: {broken}"
    );

    let (text, code) = logs(&second);
    assert_eq!(code, 1);
    assert!(text.contains("line 2"), "{text}");
}

#[test]
fn a_folder_without_logs_an_empty_log_and_a_missing_file_fail() {
    let dir = tempfile::tempdir().expect("dir");
    let (text, code) = logs(dir.path());
    assert_eq!(code, 1);
    assert!(text.contains("no .jsonl file under"), "{text}");

    let empty = dir.path().join("empty.jsonl");
    std::fs::write(&empty, "").expect("write");
    let (text, code) = logs(&empty);
    assert_eq!(code, 1, "{text}");

    // A log whose first line was cut off no longer starts its session.
    let whole = dir.path().join("whole.jsonl");
    write_log(&whole, "s1");
    let text = std::fs::read_to_string(&whole).expect("read");
    let headless: String = text
        .lines()
        .skip(1)
        .map(|line| format!("{line}\n"))
        .collect();
    let cut = dir.path().join("cut.jsonl");
    std::fs::write(&cut, headless).expect("write");
    let (text, code) = logs(&cut);
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("cut.jsonl"), "{text}");
    assert!(
        text.contains("line 1: the first line is plan_decision, not session_start"),
        "{text}"
    );

    // A line removed from the middle, and two lines in the wrong order.
    let whole = text_of(&whole);
    let lines: Vec<&str> = whole.lines().collect();
    for (name, kept, line) in [
        ("gap.jsonl", &[0usize, 2][..], 2),
        ("swapped.jsonl", &[0, 2, 1][..], 2),
    ] {
        let file = dir.path().join(name);
        let body: String = kept.iter().map(|&i| format!("{}\n", lines[i])).collect();
        std::fs::write(&file, body).expect("write");
        let (text, code) = logs(&file);
        assert_eq!(code, 1, "{text}");
        assert!(
            text.contains(&format!(
                "{name}: line {line}: sequence is 3 where 2 was expected"
            )),
            "{text}"
        );
    }

    let (text, code) = logs(&dir.path().join("absent.jsonl"));
    assert_eq!(code, 1);
    assert!(text.starts_with("error: "), "{text}");
}

/// Runs `icacls` on a folder of the test's own.
fn icacls(dir: &Path, arguments: &[&str]) {
    let output = std::process::Command::new(r"C:\Windows\System32\icacls.exe")
        .arg(dir)
        .args(arguments)
        .output()
        .expect("icacls runs");
    assert!(
        output.status.success(),
        "icacls {arguments:?}: {}",
        String::from_utf8_lossy(&output.stdout)
    );
}

/// The recommended log folder lets users add files and not delete them.
/// The probe must pass there and leave nothing behind, which a probe that
/// deletes its file by name cannot do.
#[tokio::test]
async fn the_log_folder_row_passes_where_users_may_add_files_but_not_delete_them() {
    let server = model_server(&["test-model"]).await;
    let dir = tempfile::tempdir().expect("dir");
    let logs = dir.path().join("logs");
    std::fs::create_dir_all(&logs).expect("mkdir");
    // Administrators and SYSTEM: full control. Users: list the folder,
    // add files and add folders, and no right on the files themselves.
    icacls(
        &logs,
        &[
            "/inheritance:r",
            "/grant:r",
            "*S-1-5-32-544:(OI)(CI)F",
            "*S-1-5-18:(OI)(CI)F",
            "*S-1-5-32-545:(CI)(RX,WD,AD)",
        ],
    );
    let policy = policy_with(dir.path(), &format!("{}/v1", server.uri()), "", "");
    let mut report = Report::default();
    session_rows(&mut report, &policy).await;
    let row = report.row("log folder").clone();
    let left_behind = std::fs::read_dir(&logs).map(|entries| entries.count());
    // The test's own account owns the folder, so it may put the access
    // list back, and the folder can then be removed.
    icacls(&logs, &["/reset", "/T"]);
    assert_eq!(row.status, Status::Pass, "{}", row.detail);
    assert_eq!(left_behind.expect("list"), 0, "the probe file is gone");
}

#[test]
fn a_log_under_a_file_name_of_another_user_or_session_fails_verification() {
    let dir = tempfile::tempdir().expect("dir");
    let day = dir.path().join("2026-01-01");
    let own = day.join("090000-u-s1.jsonl");
    write_log(&own, "s1");
    let (text, code) = logs(&own);
    assert_eq!(code, 0, "{text}");

    // The same lines under a name that claims another user, another
    // session, or no session at all.
    for (name, wrong) in [
        ("090000-somebody.else-s1.jsonl", "user"),
        ("090000-u-s2.jsonl", "session"),
        ("090000-maria-01KBD5Q8Z3M7T2N9R4X6V1C0HE.jsonl", "user"),
        ("copy.jsonl", "name"),
        ("u-s1.jsonl", "name"),
    ] {
        let copy = day.join(name);
        std::fs::copy(&own, &copy).expect("copy");
        let (text, code) = logs(&copy);
        assert_eq!(code, 1, "{name}: {text}");
        let broken = text
            .lines()
            .find(|line| line.starts_with("broken: "))
            .unwrap_or_else(|| panic!("{name}: {text}"));
        assert!(
            broken.contains(name) && broken.contains("user `u`") && broken.contains("session `s1`"),
            "{wrong}: {broken}"
        );
        std::fs::remove_file(&copy).expect("remove");
    }

    // A user name is compared the way the file name spells it.
    let spelled = day.join("101500-CORP_dev.one-s9.jsonl");
    write_log_as(&spelled, "s9", "CORP/dev.one");
    let (text, code) = logs(&spelled);
    assert_eq!(code, 0, "{text}");
}

/// Loads a policy whose `[model]` table is `model`, under `dir`.
fn loaded(dir: &Path, model: &str) -> std::sync::Arc<LoadedPolicy> {
    let file = dir.join("etc").join("policy.toml");
    std::fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
    let text = format!(
        "version = 2\n[model]\n{model}\n[logs]\ndir = '{}'\n",
        dir.join("logs").display()
    );
    std::fs::write(&file, text).expect("write the policy");
    std::sync::Arc::new(policy::load(&file).expect("a valid policy"))
}

#[tokio::test]
async fn the_planner_and_the_executor_must_both_be_served() {
    let server = model_server(&["big", "small"]).await;
    let dir = tempfile::tempdir().expect("dir");
    let two = |executor: &str| {
        format!(
            "endpoint = \"{}/v1\"\n[model.planner]\ndeployment = \"big\"\ncontext_window = 1000\n[model.executor]\ndeployment = \"{executor}\"\ncontext_window = 1000",
            server.uri()
        )
    };
    let mut report = Report::default();
    session_rows(&mut report, &loaded(dir.path(), &two("small"))).await;
    let row = report.row("model");
    assert_eq!(row.status, Status::Pass, "{}", row.detail);
    assert_eq!(row.detail, "big and small is served");

    let mut report = Report::default();
    session_rows(&mut report, &loaded(dir.path(), &two("absent"))).await;
    let row = report.row("model");
    assert_eq!(row.status, Status::Fail);
    assert_eq!(row.detail, "the server does not list absent");
    assert_eq!(report.exit_code(), 1);
}

#[tokio::test]
async fn a_foundry_policy_whose_user_is_not_signed_in_fails_the_model_row() {
    let dir = tempfile::tempdir().expect("dir");
    let cli = dir.path().join("cli").join("az.cmd");
    std::fs::create_dir_all(cli.parent().expect("parent")).expect("mkdir");
    std::fs::write(
        &cli,
        "@echo off\r\necho ERROR: Please run 'az login' to setup account. 1>&2\r\nexit /b 1\r\n",
    )
    .expect("write");
    let model = format!(
        "provider = \"azure-foundry\"\nresource = \"contoso\"\nauth = \"entra\"\nazure_cli = '{}'\n[model.executor]\ndeployment = \"gpt\"\ncontext_window = 1000",
        cli.display()
    );
    let mut report = Report::default();
    session_rows(&mut report, &loaded(dir.path(), &model)).await;
    assert_eq!(report.row("api key").status, Status::Skip);
    let endpoint = report.row("endpoint");
    assert_eq!(endpoint.status, Status::Pass);
    assert!(
        endpoint.detail.starts_with("contoso.openai.azure.com:443"),
        "{}",
        endpoint.detail
    );
    // Without a token nothing is sent to the resource.
    let row = report.row("model");
    assert_eq!(row.status, Status::Fail);
    assert!(row.detail.contains("Run `az login`"), "{}", row.detail);
    assert_eq!(report.exit_code(), 1);
}
