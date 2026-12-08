//! `docs/LOG_FORMAT.md` shows one example line for each event of the
//! session log. This test holds those lines to what the code writes.
//!
//! [`example_session`] is one scripted session, sealed into a chain by the
//! real serializer. Every example line in the document must be a line of
//! it, byte for byte, so the key order and the shape of every value are
//! exactly what a session writes. After a change to the record, run
//!
//! ```text
//! cargo test -p anvil-core --test log_format_doc -- --ignored
//! ```
//!
//! which writes the lines of the session into the document again.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use anvil_core::agent::{Outcome, StuckDecision, StuckReason};
use anvil_core::log::{
    CallDecision, CallResult, EndReason, FileChangeKind, GENESIS, LogEvent, LogRecord, PlanAnswer,
    open_line, seal, sha256_hex, verify,
};
use anvil_core::tools::TestsStatus;
use anvil_types::policy::Role;

/// What marks an example line in the document.
const LINE_START: &str = "{\"time\":\"";

/// The name of every event, by a match that does not compile when an
/// event is added, so a new event cannot go undocumented.
fn event_name(event: &LogEvent) -> &'static str {
    match event {
        LogEvent::SessionStart { .. } => "session_start",
        LogEvent::Request { .. } => "request",
        LogEvent::Plan { .. } => "plan",
        LogEvent::PlanDecision { .. } => "plan_decision",
        LogEvent::ToolCall { .. } => "tool_call",
        LogEvent::FileChange { .. } => "file_change",
        LogEvent::ModelRequest { .. } => "model_request",
        LogEvent::Refusal { .. } => "refusal",
        LogEvent::Escalation { .. } => "escalation",
        LogEvent::Undo { .. } => "undo",
        LogEvent::TaskEnd { .. } => "task_end",
        LogEvent::SessionEnd { .. } => "session_end",
    }
}

/// How many events [`event_name`] names.
const EVENTS: usize = 12;

fn document_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("docs")
        .join("LOG_FORMAT.md")
}

fn document() -> String {
    std::fs::read_to_string(document_path()).expect("docs/LOG_FORMAT.md")
}

fn text(value: &str) -> String {
    value.to_owned()
}

fn list(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| text(value)).collect()
}

fn arguments(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(name, value)| (text(name), text(value)))
        .collect()
}

fn model_request(
    role: Role,
    input_tokens: u64,
    output_tokens: u64,
    duration_milliseconds: u64,
) -> LogEvent {
    LogEvent::ModelRequest {
        model: text("qwen3-coder-next"),
        role: Some(role),
        input_tokens,
        output_tokens,
        duration_milliseconds,
        redactions: 0,
    }
}

/// What the policy of the example session allows, from the real summary.
fn policy_allows() -> String {
    let policy = anvil_types::policy::parse(
        "version = 2\n[model]\nendpoint = \"https://models.corp.example/v1\"\nname = \"qwen3-coder-next\"\ncontext_window = 65536\n[logs]\ndir = '\\\\logs01.corp.example\\anvil$\\sessions'\n[approvals]\nedits = \"plan\"\n[shell]\nmode = \"allowlist\"\nallow = [\"cargo test --offline *\", \"git status *\", \"git diff *\"]\n",
        std::path::Path::new("policy.toml"),
    )
    .expect("the example policy is valid");
    policy.summary()
}

/// The events of one scripted session, each with the time of day it
/// happened: a request, a plan the checks refuse, a plan the user sends
/// back, the plan the user approves, the build, and an undo.
fn scripted_events() -> Vec<(&'static str, LogEvent)> {
    let refused_path = r"..\deploy\prod.env";
    let plan_text = |extra_step: &str, extra_file: &str| {
        format!(
            "The list command prints a table from `render_table` in src/cli/invoices.rs.\n\n# Plan\n\n1. [ ] Add a `--json` flag to `invoices list`\n2. [ ] Print the invoices as a JSON array when it is set\n{extra_step}\n## Files\n\n- change: src/cli/invoices.rs\n{extra_file}\n## Commands\n\n- `cargo test --offline invoices`\n"
        )
    };
    let command = "cargo test --offline invoices";
    let old = "    let rows = load(&args)?;\n    render_table(&rows)";
    let new = "    let rows = load(&args)?;\n    if args.json {\n        return render_json(&rows);\n    }\n    render_table(&rows)";
    let test_file = "#[test]\nfn an_empty_list_prints_an_empty_array() {\n    assert_eq!(run(&[\"invoices\", \"list\", \"--json\"]), \"[]\\n\");\n}\n";
    vec![
        (
            "14:03:01.210",
            LogEvent::SessionStart {
                windows_user: Some(text(r"CORP\maria.chen")),
                anvil_version: text("0.2.1"),
                build_commit: sha256_hex(b"the commit of the example build")[..40].to_owned(),
                binary_sha256: sha256_hex(b"the anvil.exe of the example"),
                policy_sha256: sha256_hex(b"the policy.toml of the example"),
                policy_allows: policy_allows(),
                project_folder: text(r"C:\src\billing-service"),
                windows_version: text("Microsoft Windows [Version 10.0.26100.7171]"),
                model_endpoint: text("models.corp.example:443"),
                model: text("qwen3-coder-next"),
            },
        ),
        (
            "14:03:22.418",
            LogEvent::Request {
                task: 1,
                request: text(
                    "Add a --json flag to the invoices list command.\nKeep the table as the default output.",
                ),
            },
        ),
        (
            "14:03:31.902",
            model_request(Role::Planner, 6120, 412, 9480),
        ),
        (
            "14:03:31.904",
            LogEvent::Refusal {
                refused: text("the model's plan, before it was shown to anyone"),
                reason: format!(
                    "`## Files` names {refused_path}: `{refused_path}` is outside the workspace C:\\src\\billing-service; anvil's file tools stay inside it"
                ),
            },
        ),
        (
            "14:03:39.377",
            model_request(Role::Planner, 6614, 388, 7466),
        ),
        (
            "14:03:39.380",
            LogEvent::Plan {
                plan: plan_text("", ""),
                files: list(&["change: src/cli/invoices.rs"]),
                commands: list(&[command]),
            },
        ),
        (
            "14:04:10.052",
            LogEvent::PlanDecision {
                decision: PlanAnswer::SentBack,
                feedback: Some(text("Also cover the empty list in a test.")),
            },
        ),
        (
            "14:04:18.731",
            model_request(Role::Planner, 7065, 451, 8672),
        ),
        (
            "14:04:18.733",
            LogEvent::Plan {
                plan: plan_text(
                    "3. [ ] Test the empty list\n",
                    "- create: tests/invoices_json.rs\n",
                ),
                files: list(&[
                    "change: src/cli/invoices.rs",
                    "create: tests/invoices_json.rs",
                ]),
                commands: list(&[command]),
            },
        ),
        (
            "14:04:41.290",
            LogEvent::PlanDecision {
                decision: PlanAnswer::Approved,
                feedback: None,
            },
        ),
        (
            "14:04:47.615",
            model_request(Role::Executor, 7702, 96, 6318),
        ),
        (
            "14:04:47.622",
            LogEvent::ToolCall {
                model: Some(text("qwen3-coder-next")),
                tool: text("read_file"),
                arguments: arguments(&[("path", "src/cli/invoices.rs")]),
                decision: CallDecision::AllowedByPolicy,
                refused_by: None,
                result: CallResult::Ok,
                duration_milliseconds: 4,
                exit_code: None,
                output: None,
                files_changed_by_command: None,
            },
        ),
        (
            "14:04:58.140",
            model_request(Role::Executor, 9480, 240, 10511),
        ),
        (
            "14:04:58.149",
            LogEvent::ToolCall {
                model: Some(text("qwen3-coder-next")),
                tool: text("replace_lines"),
                arguments: arguments(&[
                    ("path", "src/cli/invoices.rs"),
                    ("start_line", "41"),
                    ("end_line", "42"),
                    ("expected_text", old),
                    ("new_text", new),
                ]),
                decision: CallDecision::CoveredByPlan,
                refused_by: None,
                result: CallResult::Ok,
                duration_milliseconds: 6,
                exit_code: None,
                output: None,
                files_changed_by_command: None,
            },
        ),
        (
            "14:04:58.150",
            LogEvent::FileChange {
                path: text("src/cli/invoices.rs"),
                change: FileChangeKind::Modified,
                lines_added: 3,
                lines_removed: 0,
                changed_lines: list(&["42-44"]),
                sha256_before: Some(sha256_hex(b"invoices.rs before the edit")),
                sha256_after: Some(sha256_hex(b"invoices.rs after the edit")),
            },
        ),
        (
            "14:04:58.158",
            LogEvent::ToolCall {
                model: Some(text("qwen3-coder-next")),
                tool: text("write_file"),
                arguments: arguments(&[("path", "tests/invoices_json.rs"), ("content", test_file)]),
                decision: CallDecision::CoveredByPlan,
                refused_by: None,
                result: CallResult::Ok,
                duration_milliseconds: 5,
                exit_code: None,
                output: None,
                files_changed_by_command: None,
            },
        ),
        (
            "14:04:58.159",
            LogEvent::FileChange {
                path: text("tests/invoices_json.rs"),
                change: FileChangeKind::Created,
                lines_added: 4,
                lines_removed: 0,
                changed_lines: list(&["1-4"]),
                sha256_before: None,
                sha256_after: Some(sha256_hex(test_file.as_bytes())),
            },
        ),
        (
            "14:05:03.871",
            model_request(Role::Executor, 10133, 118, 5704),
        ),
        (
            "14:05:03.874",
            LogEvent::ToolCall {
                model: Some(text("qwen3-coder-next")),
                tool: text("shell"),
                arguments: arguments(&[("command", "git push origin main")]),
                decision: CallDecision::RefusedByPolicy,
                refused_by: Some(text("shell.allow")),
                result: CallResult::Error,
                duration_milliseconds: 0,
                exit_code: None,
                output: None,
                files_changed_by_command: None,
            },
        ),
        (
            "14:05:08.266",
            model_request(Role::Executor, 10270, 81, 4389),
        ),
        (
            "14:05:08.269",
            LogEvent::ToolCall {
                model: Some(text("qwen3-coder-next")),
                tool: text("shell"),
                arguments: arguments(&[("command", "git push --force origin main")]),
                decision: CallDecision::RefusedByPolicy,
                refused_by: Some(text("shell.allow")),
                result: CallResult::Error,
                duration_milliseconds: 0,
                exit_code: None,
                output: None,
                files_changed_by_command: None,
            },
        ),
        (
            "14:05:17.845",
            LogEvent::Escalation {
                reason: StuckReason::ToolCalls,
                step: Some(text("Run the tests")),
                last_failure: text(
                    "`git push --force origin main` is not allowed by the policy's [shell] allow list",
                ),
                decision: StuckDecision::KeepGoing,
                model: text("qwen3-coder-next"),
            },
        ),
        (
            "14:05:23.266",
            model_request(Role::Executor, 10391, 74, 4389),
        ),
        (
            "14:05:42.933",
            LogEvent::ToolCall {
                model: Some(text("qwen3-coder-next")),
                tool: text("shell"),
                arguments: arguments(&[("command", command)]),
                decision: CallDecision::ApprovedByUser,
                refused_by: None,
                result: CallResult::Ok,
                duration_milliseconds: 11840,
                exit_code: Some(0),
                output: Some(text(
                    "running 3 tests\ntest an_empty_list_prints_an_empty_array ... ok\ntest json_lists_every_invoice ... ok\ntest the_table_is_the_default ... ok\n\ntest result: ok. 3 passed; 0 failed; 0 ignored\n[exit code: 0]",
                )),
                files_changed_by_command: Some(list(&["changed: Cargo.lock (unplanned)"])),
            },
        ),
        (
            "14:05:48.408",
            model_request(Role::Planner, 10902, 161, 5471),
        ),
        (
            "14:05:48.410",
            LogEvent::TaskEnd {
                task: 1,
                outcome: Outcome::Completed,
                detail: None,
                tests: TestsStatus::Passed,
                files_changed: list(&[
                    "src/cli/invoices.rs (+3 -0)",
                    "tests/invoices_json.rs (+4 -0)",
                ]),
                tools_used: BTreeMap::from([
                    (text("read_file"), 1),
                    (text("replace_lines"), 1),
                    (text("shell"), 3),
                    (text("write_file"), 1),
                ]),
                tokens: 80698,
                duration_milliseconds: 145992,
            },
        ),
        (
            "14:09:12.085",
            LogEvent::Undo {
                task: 1,
                request: text("Add a --json flag to the invoices list command."),
                files: list(&[
                    "restored: src/cli/invoices.rs",
                    "deleted: tests/invoices_json.rs",
                    "left alone, changed by a command: Cargo.lock",
                ]),
            },
        ),
        (
            "14:09:30.556",
            LogEvent::SessionEnd {
                reason: EndReason::UserQuit,
                error: None,
                tasks: 1,
            },
        ),
    ]
}

/// The scripted session as the lines of its log file.
fn example_session() -> Vec<String> {
    let mut previous_hash = GENESIS.to_owned();
    let mut sequence = 0;
    scripted_events()
        .into_iter()
        .map(|(time, event)| {
            sequence += 1;
            let record = LogRecord {
                time: format!("2026-12-01T{time}-05:00"),
                sequence,
                session: "01KBD5Q8Z3M7T2N9R4X6V1C0HE".to_owned(),
                user: "maria.chen".to_owned(),
                host: "WS-ENG-0417".to_owned(),
                event,
                previous_hash: previous_hash.clone(),
            };
            let (line, hash) = seal(&record).expect("the record seals");
            previous_hash = hash;
            line
        })
        .collect()
}

/// The example lines of the document, in its order.
fn example_lines(document: &str) -> Vec<&str> {
    document
        .lines()
        .filter(|line| line.starts_with(LINE_START))
        .collect()
}

#[test]
fn the_example_session_is_one_verifying_chain_that_holds_every_event() {
    let lines = example_session();
    let file: String = lines.iter().map(|line| format!("{line}\n")).collect();
    let records = verify(&file).expect("the scripted session verifies");
    let names: BTreeSet<&str> = records
        .iter()
        .map(|sealed| event_name(&sealed.record.event))
        .collect();
    assert_eq!(names.len(), EVENTS, "{names:?}");
    for sealed in &records {
        assert_eq!(event_name(&sealed.record.event), sealed.record.event.name());
        assert_full_time(&sealed.record.time);
    }
}

/// A time is `YYYY-MM-DDTHH:MM:SS.mmm` and an offset, 29 characters.
fn assert_full_time(time: &str) {
    assert_eq!(time.len(), "2026-12-01T14:03:22.418-05:00".len(), "{time}");
    assert!(
        time.ends_with("-05:00") && time.as_bytes()[10] == b'T',
        "{time}"
    );
}

#[test]
fn the_documents_examples_match_the_serializer() {
    let document = document();
    let session = example_session();
    let examples = example_lines(&document);
    let mut shown = BTreeSet::new();
    for example in &examples {
        // The hash is the hash of the line's own content, the line parses
        // into the record type and serializes back to the same bytes.
        let sealed = open_line(example).unwrap_or_else(|reason| panic!("{reason}: {example}"));
        let (again, hash) = seal(&sealed.record).expect("seals");
        assert_eq!(again, *example, "the serializer writes other bytes");
        assert_eq!(hash, sealed.hash);
        // And it is the line the scripted session has at that sequence.
        let index = usize::try_from(sealed.record.sequence).expect("small") - 1;
        assert_eq!(
            session.get(index).map(String::as_str),
            Some(*example),
            "line {} of the document's session is out of date; see the top of this file",
            sealed.record.sequence
        );
        let name = event_name(&sealed.record.event);
        assert!(shown.insert(name), "{name} has two example lines");
        // Every key of the example is explained somewhere in the document.
        let value: serde_json::Value = serde_json::from_str(example).expect("JSON");
        for key in value.as_object().expect("an object").keys() {
            assert!(
                document.contains(&format!("`{key}`")),
                "the document does not mention the key `{key}` of {name}"
            );
        }
    }
    assert_eq!(
        shown.len(),
        EVENTS,
        "one example line for each event; the document shows {shown:?}"
    );
    assert!(
        document.lines().count() <= 170,
        "the document is at most 170 lines"
    );
}

/// Writes the lines of the scripted session into the document again:
/// every example line is replaced by the session's line with the same
/// `sequence`.
#[test]
#[ignore = "rewrites docs/LOG_FORMAT.md; run it after changing the record"]
fn regenerate_the_examples_in_the_document() {
    let session = example_session();
    let document = document();
    let mut out = String::with_capacity(document.len());
    for line in document.lines() {
        if line.starts_with(LINE_START) {
            let sequence: usize = line
                .split("\"sequence\":")
                .nth(1)
                .and_then(|rest| rest.split([',', '}']).next())
                .and_then(|digits| digits.parse().ok())
                .unwrap_or_else(|| panic!("no sequence in {line}"));
            out.push_str(&session[sequence - 1]);
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    std::fs::write(document_path(), out).expect("write docs/LOG_FORMAT.md");
}
