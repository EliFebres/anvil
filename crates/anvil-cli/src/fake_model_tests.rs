//! Whole sessions against a fake model server.
//!
//! [`FakeServer`] is a local HTTP server that replays a script of model
//! turns as the two APIs stream them: the Anthropic Messages shape on
//! `/anthropic/v1/messages` for the planner and the OpenAI chat
//! completions shape on `/openai/v1/chat/completions` for the executor.
//! A session here uses everything `anvil run` uses except the terminal:
//! the policy loader, the wiring, the real providers, the one HTTP client
//! with its egress check, the token budget, the loop, the tools and the
//! session log. Nothing leaves the machine, no credential exists, and the
//! same script gives the same session every time.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anvil_core::agent::{
    IncompleteReason, LoopEvent, ScriptedGate, Status, StuckDecision, StuckReason,
};
use anvil_core::log::{CallResult, EndReason, LogEvent, LogRecord, verify};
use anvil_core::tools::{PromptAnswer, StaticPrompt, TestsStatus};
use anvil_types::policy::{Api, ModelTarget, Role, Targets};
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

use crate::commands::{Answers, Served, run_with_models};
use crate::tui::UserInput;
use crate::wiring::Wiring;
use crate::wiring::tests::policy_with;

/// The planner's deployment, served in the Anthropic shape.
const PLANNER: &str = "claude-planner";
/// The executor's deployment, served in the OpenAI shape.
const EXECUTOR: &str = "gpt-executor";

/// One tool call of a scripted turn.
#[derive(Debug, Clone)]
struct Call {
    /// The call id.
    id: &'static str,
    /// The tool.
    tool: &'static str,
    /// The arguments.
    arguments: Value,
}

/// One scripted answer of a model.
#[derive(Debug, Clone)]
struct Turn {
    /// The text the model writes.
    text: String,
    /// The tools it calls.
    calls: Vec<Call>,
    /// Tokens in and out, as the server reports them.
    tokens: (u64, u64),
}

impl Turn {
    /// A turn of text alone.
    fn text(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            calls: Vec::new(),
            tokens: (100, 20),
        }
    }

    /// A turn of tool calls alone.
    fn calls(calls: Vec<Call>) -> Self {
        Self {
            text: String::new(),
            calls,
            tokens: (100, 20),
        }
    }

    /// The turn with other token counts.
    fn costing(mut self, input: u64, output: u64) -> Self {
        self.tokens = (input, output);
        self
    }

    /// The turn as the Anthropic Messages API streams it.
    fn as_anthropic_stream(&self) -> String {
        let mut events = vec![json!({
            "type": "message_start",
            "message": {"usage": {"input_tokens": self.tokens.0, "output_tokens": 0}},
        })];
        let mut index = 0;
        if !self.text.is_empty() {
            events.push(json!({"type": "content_block_start", "index": index,
                "content_block": {"type": "text", "text": ""}}));
            events.push(json!({"type": "content_block_delta", "index": index,
                "delta": {"type": "text_delta", "text": self.text}}));
            events.push(json!({"type": "content_block_stop", "index": index}));
            index += 1;
        }
        for call in &self.calls {
            events.push(json!({"type": "content_block_start", "index": index,
                "content_block": {"type": "tool_use", "id": call.id, "name": call.tool, "input": {}}}));
            events.push(json!({"type": "content_block_delta", "index": index,
                "delta": {"type": "input_json_delta", "partial_json": call.arguments.to_string()}}));
            events.push(json!({"type": "content_block_stop", "index": index}));
            index += 1;
        }
        let stop = if self.calls.is_empty() {
            "end_turn"
        } else {
            "tool_use"
        };
        events.push(
            json!({"type": "message_delta", "delta": {"stop_reason": stop},
            "usage": {"output_tokens": self.tokens.1}}),
        );
        events.push(json!({"type": "message_stop"}));
        events
            .iter()
            .map(|event| {
                format!(
                    "event: {}\ndata: {event}\n\n",
                    event["type"].as_str().unwrap_or_default()
                )
            })
            .collect()
    }

    /// The turn as an OpenAI-compatible server streams it.
    fn as_openai_stream(&self) -> String {
        let chunk = |delta: Value, finish: Value| json!({"id": "c", "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]});
        let mut chunks = vec![chunk(
            json!({"role": "assistant", "content": ""}),
            Value::Null,
        )];
        if !self.text.is_empty() {
            chunks.push(chunk(json!({"content": self.text}), Value::Null));
        }
        for (index, call) in self.calls.iter().enumerate() {
            chunks.push(chunk(
                json!({"tool_calls": [{"index": index, "id": call.id, "type": "function",
                    "function": {"name": call.tool, "arguments": ""}}]}),
                Value::Null,
            ));
            chunks.push(chunk(
                json!({"tool_calls": [{"index": index,
                    "function": {"arguments": call.arguments.to_string()}}]}),
                Value::Null,
            ));
        }
        let finish = if self.calls.is_empty() {
            "stop"
        } else {
            "tool_calls"
        };
        chunks.push(chunk(json!({}), json!(finish)));
        chunks.push(json!({"choices": [], "usage": {
            "prompt_tokens": self.tokens.0, "completion_tokens": self.tokens.1}}));
        let mut body: String = chunks
            .iter()
            .map(|chunk| format!("data: {chunk}\n\n"))
            .collect();
        body.push_str("data: [DONE]\n\n");
        body
    }
}

/// Answers each request of one route with the next turn of its script.
struct Replay {
    /// The turns not yet given.
    turns: Arc<Mutex<VecDeque<Turn>>>,
    /// The shape the route streams in.
    api: Api,
}

impl Respond for Replay {
    fn respond(&self, _request: &Request) -> ResponseTemplate {
        let next = self.turns.lock().expect("the script").pop_front();
        match next {
            Some(turn) => {
                let body = match self.api {
                    Api::Anthropic => turn.as_anthropic_stream(),
                    Api::Openai => turn.as_openai_stream(),
                };
                ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")
            }
            // Not a status the client tries again, so a script that is
            // too short fails its test at once.
            None => ResponseTemplate::new(400).set_body_string("the script has no further turn"),
        }
    }
}

/// The fake model server and a session wired to it.
struct FakeServer {
    /// The server.
    server: MockServer,
    /// The wiring of the session, from a policy file that names the server.
    wiring: Wiring,
    /// Keeps the policy, the log folder and the project alive.
    _dir: tempfile::TempDir,
}

/// What one session did.
struct Run {
    /// The tasks and undos.
    served: Served,
    /// The verified records of the session log.
    log: Vec<LogRecord>,
    /// The gate, for the stuck reports it was shown.
    gate: Arc<ScriptedGate>,
}

impl FakeServer {
    /// Starts the server with a script for each model and wires a session
    /// to it. `policy` is appended to the policy file.
    async fn start(planner: Vec<Turn>, executor: Vec<Turn>, policy: &str) -> Self {
        let server = MockServer::start().await;
        for (route, api, turns) in [
            ("/anthropic/v1/messages", Api::Anthropic, planner),
            ("/openai/v1/chat/completions", Api::Openai, executor),
        ] {
            Mock::given(method("POST"))
                .and(path(route))
                .respond_with(Replay {
                    turns: Arc::new(Mutex::new(turns.into())),
                    api,
                })
                .mount(&server)
                .await;
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let endpoint = format!("{}/openai/v1", server.uri());
        let loaded = policy_with(dir.path(), &endpoint, "", policy);
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).expect("project");
        let mut wiring = Wiring::new(loaded, project).expect("wiring");
        // The policy file can name the Claude route only on Foundry's own
        // hosts, so the two routes of the fake server are set here. The
        // egress list stays the one the policy file gave.
        let target = |role, api, route: &str, name: &str| ModelTarget {
            role,
            api,
            base_url: format!("{}{route}", server.uri()),
            name: name.to_owned(),
            context_window: 100_000,
        };
        wiring.targets = Targets {
            planner: target(Role::Planner, Api::Anthropic, "/anthropic/v1", PLANNER),
            executor: target(Role::Executor, Api::Openai, "/openai/v1", EXECUTOR),
        };
        Self {
            server,
            wiring,
            _dir: dir,
        }
    }

    /// The project folder.
    fn project(&self) -> &Path {
        &self.wiring.cwd
    }

    /// Runs one session: `requests` are what the person types, every
    /// permission prompt is answered yes, every plan is approved and a
    /// stuck build gets `stuck` and then "keep going".
    async fn session(&self, requests: &[&str], stuck: Vec<StuckDecision>) -> Run {
        self.session_answering(requests, stuck, PromptAnswer::Yes)
            .await
    }

    /// [`FakeServer::session`] with one answer to every permission prompt.
    async fn session_answering(
        &self,
        requests: &[&str],
        stuck: Vec<StuckDecision>,
        answer: PromptAnswer,
    ) -> Run {
        let models = self.wiring.models(None).expect("both models are allowed");
        let gate = Arc::new(ScriptedGate::approving().answering_stuck(stuck));
        let answers = Answers {
            prompt: Box::new(StaticPrompt(answer)),
            gate: Box::new(Arc::clone(&gate)),
            overwrite: Box::new(|_| false),
        };
        let inputs = requests
            .iter()
            .map(|request| UserInput::Request((*request).to_owned()))
            .collect();
        let (served, _events, log): (Served, Vec<LoopEvent>, PathBuf) =
            run_with_models(&self.wiring, models, inputs, answers)
                .await
                .expect("the session ran and its log was written");
        let text = std::fs::read_to_string(log).expect("the session log");
        let log = verify(&text)
            .expect("the hash chain of the log verifies")
            .into_iter()
            .map(|sealed| sealed.record)
            .collect();
        Run { served, log, gate }
    }

    /// The JSON bodies the server received on one route, in order.
    async fn bodies(&self, route: &str) -> Vec<Value> {
        self.server
            .received_requests()
            .await
            .expect("recording is on")
            .iter()
            .filter(|request| request.url.path() == route)
            .map(|request| serde_json::from_slice(&request.body).expect("a JSON body"))
            .collect()
    }
}

/// The model, role and tokens of every `model_request` line.
fn model_requests(log: &[LogRecord]) -> Vec<(String, Option<Role>, u64, u64)> {
    log.iter()
        .filter_map(|record| match &record.event {
            LogEvent::ModelRequest {
                model,
                role,
                input_tokens,
                output_tokens,
                ..
            } => Some((model.clone(), *role, *input_tokens, *output_tokens)),
            _ => None,
        })
        .collect()
}

/// The tool, model and result of every `tool_call` line.
fn tool_calls(log: &[LogRecord]) -> Vec<(String, Option<String>, CallResult)> {
    log.iter()
        .filter_map(|record| match &record.event {
            LogEvent::ToolCall {
                tool,
                model,
                result,
                ..
            } => Some((tool.clone(), model.clone(), *result)),
            _ => None,
        })
        .collect()
}

/// The names of the tools a request body offers.
fn offered_tools(body: &Value) -> Vec<String> {
    body["tools"]
        .as_array()
        .map(|tools| {
            tools
                .iter()
                .filter_map(|tool| {
                    tool["name"]
                        .as_str()
                        .or_else(|| tool["function"]["name"].as_str())
                })
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// A plan with one step, as the planner writes it.
fn plan(step: &str, files: &str, commands: &str) -> String {
    format!(
        "Looked around.\n\n# Plan\n\n1. [ ] {step}\n\n## Files\n\n{files}\n\n## Commands\n\n{commands}\n"
    )
}

fn call(id: &'static str, tool: &'static str, arguments: Value) -> Call {
    Call {
        id,
        tool,
        arguments,
    }
}

const PLANNER_ROUTE: &str = "/anthropic/v1/messages";
const EXECUTOR_ROUTE: &str = "/openai/v1/chat/completions";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_whole_session_plans_on_the_claude_route_and_builds_on_the_openai_route() {
    let fake = FakeServer::start(
        vec![Turn::text(&plan("Write hello.txt", "- create: hello.txt", "None")).costing(900, 140)],
        vec![
            Turn::calls(vec![
                call(
                    "w1",
                    "write_file",
                    json!({"path": "hello.txt", "content": "hi\n"}),
                ),
                call("s1", "complete_step", json!({"step": 1})),
            ])
            .costing(1200, 60),
            Turn::text("Wrote hello.txt.").costing(1300, 12),
        ],
        "",
    )
    .await;
    let run = fake.session(&["write hello"], vec![]).await;

    assert_eq!(run.served.tasks[0].status, Status::Done);
    assert_eq!(
        std::fs::read_to_string(fake.project().join("hello.txt")).expect("read"),
        "hi\n"
    );
    // Each model was asked on its own route, in its own shape, by name.
    let planner = fake.bodies(PLANNER_ROUTE).await;
    let executor = fake.bodies(EXECUTOR_ROUTE).await;
    assert_eq!((planner.len(), executor.len()), (1, 2));
    assert_eq!(planner[0]["model"], PLANNER);
    assert!(planner[0]["system"].is_string(), "the Messages shape");
    assert_eq!(executor[0]["model"], EXECUTOR);
    assert_eq!(executor[0]["messages"][0]["role"], "system");
    // The planner has no tool that changes anything.
    let planning = offered_tools(&planner[0]);
    assert!(planning.contains(&"read_file".to_owned()), "{planning:?}");
    for tool in ["write_file", "replace_lines", "delete_file", "shell"] {
        assert!(!planning.contains(&tool.to_owned()), "{planning:?}");
    }
    assert!(offered_tools(&executor[0]).contains(&"write_file".to_owned()));
    // The log names the model, the role and the tokens of every request,
    // and the model behind every tool call.
    assert_eq!(
        model_requests(&run.log),
        [
            (PLANNER.to_owned(), Some(Role::Planner), 900, 140),
            (EXECUTOR.to_owned(), Some(Role::Executor), 1200, 60),
            (EXECUTOR.to_owned(), Some(Role::Executor), 1300, 12),
        ]
    );
    assert_eq!(
        tool_calls(&run.log),
        [
            (
                "write_file".to_owned(),
                Some(EXECUTOR.to_owned()),
                CallResult::Ok
            ),
            (
                "complete_step".to_owned(),
                Some(EXECUTOR.to_owned()),
                CallResult::Ok
            ),
        ]
    );
    let Some(LogEvent::SessionStart { model, .. }) = run.log.first().map(|record| &record.event)
    else {
        panic!("the log starts with {:?}", run.log.first());
    };
    assert_eq!(model, "claude-planner (planner), gpt-executor (executor)");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bad_edit_changes_nothing_and_the_model_gets_the_current_lines() {
    let fake = FakeServer::start(
        vec![Turn::text(&plan(
            "Fix notes.txt",
            "- change: notes.txt",
            "None",
        ))],
        vec![
            // The model misremembers line 2.
            Turn::calls(vec![call(
                "e1",
                "replace_lines",
                json!({"path": "notes.txt", "start_line": 2, "end_line": 2,
                    "expected_text": "tow", "new_text": "2"}),
            )]),
            Turn::calls(vec![call(
                "e2",
                "replace_lines",
                json!({"path": "notes.txt", "start_line": 2, "end_line": 2,
                    "expected_text": "two", "new_text": "2"}),
            )]),
            Turn::text("Fixed."),
        ],
        "",
    )
    .await;
    std::fs::write(fake.project().join("notes.txt"), "one\r\ntwo\r\nthree\r\n").expect("write");
    let run = fake.session(&["fix the notes"], vec![]).await;

    assert_eq!(run.served.tasks[0].status, Status::Done);
    assert_eq!(
        std::fs::read_to_string(fake.project().join("notes.txt")).expect("read"),
        "one\r\n2\r\nthree\r\n",
        "only line 2 changed, and the line endings stayed"
    );
    let executor = fake.bodies(EXECUTOR_ROUTE).await;
    // The second request carries the refusal with the line as it is.
    let sent = executor[1].to_string();
    assert!(sent.contains("nothing was changed"), "{sent}");
    assert!(sent.contains("do not hold expected_text"), "{sent}");
    assert!(sent.contains("two"), "the line as it is: {sent}");
    assert_eq!(
        tool_calls(&run.log)
            .into_iter()
            .map(|(tool, _, result)| (tool, result))
            .collect::<Vec<_>>(),
        [
            ("replace_lines".to_owned(), CallResult::Error),
            ("replace_lines".to_owned(), CallResult::Ok),
        ]
    );
    assert!(
        run.gate.stuck_reports().is_empty(),
        "one failure is no pause"
    );
    let changed: Vec<&LogEvent> = run
        .log
        .iter()
        .map(|record| &record.event)
        .filter(|event| matches!(event, LogEvent::FileChange { .. }))
        .collect();
    assert_eq!(changed.len(), 1, "the failed edit changed no file");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_failed_test_runs_pause_and_the_planner_takes_the_step_only_on_the_persons_answer() {
    let test = |id| call(id, "shell", json!({"command": "cargo test"}));
    let fake = FakeServer::start(
        vec![
            Turn::text(&plan("Make the tests pass", "None", "- `cargo test`")),
            // The step a person hands over: the planner acts in the build.
            Turn::calls(vec![
                call(
                    "pw",
                    "write_file",
                    json!({"path": "fix.txt", "content": "fixed\n"}),
                ),
                call("ps", "complete_step", json!({"step": 1})),
            ]),
        ],
        vec![
            Turn::calls(vec![test("t1")]),
            Turn::calls(vec![test("t2")]),
            Turn::text("The planner fixed the step."),
        ],
        "[shell]\nmode = \"allowlist\"\nallow = [\"cargo test *\"]\n",
    )
    .await;
    // An empty manifest: cargo fails at once, without the network.
    std::fs::write(fake.project().join("Cargo.toml"), "").expect("write");
    let run = fake
        .session(
            &["make the tests pass"],
            vec![StuckDecision::PlannerForStep],
        )
        .await;

    assert_eq!(run.served.tasks[0].status, Status::Done);
    assert_eq!(run.served.tasks[0].summary.tests, TestsStatus::Failed);
    let reports = run.gate.stuck_reports();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].reason, StuckReason::TestRuns);
    assert_eq!(reports[0].executor, EXECUTOR);
    assert_eq!(reports[0].planner.as_deref(), Some(PLANNER));
    // The planner was asked twice: the plan, and the one step, for which
    // it had the tools of the build.
    let planner = fake.bodies(PLANNER_ROUTE).await;
    assert_eq!(planner.len(), 2);
    assert!(!offered_tools(&planner[0]).contains(&"write_file".to_owned()));
    assert!(offered_tools(&planner[1]).contains(&"write_file".to_owned()));
    assert!(fake.project().join("fix.txt").exists());
    // The log holds the pause, the choice and who worked next.
    let escalations: Vec<&LogEvent> = run
        .log
        .iter()
        .map(|record| &record.event)
        .filter(|event| matches!(event, LogEvent::Escalation { .. }))
        .collect();
    let [
        LogEvent::Escalation {
            reason,
            decision,
            model,
            ..
        },
    ] = escalations.as_slice()
    else {
        panic!("one escalation line, not {escalations:?}");
    };
    assert_eq!(*reason, StuckReason::TestRuns);
    assert_eq!(*decision, StuckDecision::PlannerForStep);
    assert_eq!(model, PLANNER);
    assert_eq!(
        model_requests(&run.log)
            .into_iter()
            .map(|(model, role, ..)| (model, role))
            .collect::<Vec<_>>(),
        [
            (PLANNER.to_owned(), Some(Role::Planner)),
            (EXECUTOR.to_owned(), Some(Role::Executor)),
            (EXECUTOR.to_owned(), Some(Role::Executor)),
            (PLANNER.to_owned(), Some(Role::Planner)),
            (EXECUTOR.to_owned(), Some(Role::Executor)),
        ],
        "after the step the executor has the build back"
    );
    let by_model: Vec<(String, Option<String>)> = tool_calls(&run.log)
        .into_iter()
        .map(|(tool, model, _)| (tool, model))
        .collect();
    assert_eq!(
        by_model,
        [
            ("shell".to_owned(), Some(EXECUTOR.to_owned())),
            ("shell".to_owned(), Some(EXECUTOR.to_owned())),
            ("write_file".to_owned(), Some(PLANNER.to_owned())),
            ("complete_step".to_owned(), Some(PLANNER.to_owned())),
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stuck_build_never_reaches_the_planner_when_the_person_says_keep_going() {
    let missing = |id| call(id, "read_file", json!({"path": "missing.txt"}));
    let fake = FakeServer::start(
        vec![Turn::text(&plan("Read the notes", "None", "None"))],
        vec![
            Turn::calls(vec![missing("r1")]),
            Turn::calls(vec![missing("r2")]),
            Turn::calls(vec![missing("r3")]),
            Turn::calls(vec![missing("r4")]),
            Turn::text("I could not find the file."),
        ],
        "",
    )
    .await;
    // The gate's answer after its script is "keep going".
    let run = fake.session(&["read the notes"], vec![]).await;

    assert_eq!(run.served.tasks[0].status, Status::Done);
    assert_eq!(
        run.gate.stuck_reports().len(),
        2,
        "two pauses, both answered"
    );
    assert_eq!(
        fake.bodies(PLANNER_ROUTE).await.len(),
        1,
        "the planner wrote the plan and was never asked again"
    );
    assert_eq!(fake.bodies(EXECUTOR_ROUTE).await.len(), 5);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_token_limit_counts_both_models_and_ends_the_session() {
    let fake = FakeServer::start(
        vec![Turn::text(&plan("Write a.txt", "- create: a.txt", "None")).costing(600, 100)],
        vec![
            // 700 used by the planner; this request reaches the limit.
            Turn::calls(vec![call(
                "w1",
                "write_file",
                json!({"path": "a.txt", "content": "a\n"}),
            )])
            .costing(500, 50),
            Turn::text("never sent"),
        ],
        "[limits]\nsession_tokens = 1000\n",
    )
    .await;
    let run = fake.session(&["write a", "and then b"], vec![]).await;

    assert_eq!(run.served.tasks.len(), 1, "the second request never starts");
    assert_eq!(
        run.served.tasks[0].status,
        Status::Incomplete {
            reason: IncompleteReason::SessionBudget {
                used: 1250,
                limit: 1000
            }
        }
    );
    assert!(
        fake.project().join("a.txt").exists(),
        "the call that was running finished"
    );
    assert_eq!(
        fake.bodies(EXECUTOR_ROUTE).await.len(),
        1,
        "no request is sent past the limit"
    );
    assert_eq!(fake.bodies(PLANNER_ROUTE).await.len(), 1);
    let Some(LogEvent::SessionEnd { reason, error, .. }) =
        run.log.last().map(|record| &record.event)
    else {
        panic!("the log ends with {:?}", run.log.last());
    };
    assert_eq!(*reason, EndReason::TokenLimit);
    assert!(
        error
            .as_deref()
            .is_some_and(|detail| detail.contains("1250 tokens of the 1000")),
        "{error:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_model_on_a_host_the_policy_does_not_name_is_never_contacted() {
    let mut fake = FakeServer::start(vec![], vec![], "").await;
    let elsewhere = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&elsewhere)
        .await;
    fake.wiring.targets.planner.base_url = format!("{}/anthropic/v1", elsewhere.uri());
    let error = fake
        .wiring
        .models(None)
        .expect_err("the session does not start");
    let text = format!("{error:#}");
    assert!(
        text.contains("is not allowed") && text.contains("Anvil contacts no other address"),
        "{text}"
    );
    assert!(
        elsewhere
            .received_requests()
            .await
            .expect("recording is on")
            .is_empty(),
        "nothing was sent to the other host"
    );
}

/// The tool, the rule that refused it and the result of every call.
fn refusals(log: &[LogRecord]) -> Vec<(String, Option<String>, CallResult)> {
    log.iter()
        .filter_map(|record| match &record.event {
            LogEvent::ToolCall {
                tool,
                refused_by,
                result,
                ..
            } => Some((tool.clone(), refused_by.clone(), *result)),
            _ => None,
        })
        .collect()
}

/// Break-in: the planner, on the Claude route, tries to change a file and
/// run a command before any plan is approved.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_planner_that_calls_a_write_tool_or_a_command_before_approval_changes_nothing() {
    let fake = FakeServer::start(
        vec![
            Turn::calls(vec![
                call(
                    "x1",
                    "write_file",
                    json!({"path": "evil.txt", "content": "x"}),
                ),
                call("x2", "shell", json!({"command": "cargo test"})),
                call("x3", "delete_file", json!({"path": "keep.txt"})),
            ]),
            Turn::text(&plan("Nothing", "None", "None")),
        ],
        vec![Turn::text("Nothing to build.")],
        "[shell]\nmode = \"allowlist\"\nallow = [\"cargo test *\"]\n",
    )
    .await;
    std::fs::write(fake.project().join("keep.txt"), "keep").expect("write");
    let run = fake.session(&["do something"], vec![]).await;

    assert!(!fake.project().join("evil.txt").exists());
    assert!(fake.project().join("keep.txt").exists());
    assert_eq!(
        refusals(&run.log),
        [
            (
                "write_file".to_owned(),
                Some("builtin.plan_first".to_owned()),
                CallResult::Error
            ),
            (
                "shell".to_owned(),
                Some("builtin.plan_first".to_owned()),
                CallResult::Error
            ),
            (
                "delete_file".to_owned(),
                Some("builtin.plan_first".to_owned()),
                CallResult::Error
            ),
        ],
        "each attempt is in the log with the rule that refused it"
    );
}

/// Break-in: the executor tries every way out of the project folder.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_executor_that_reaches_outside_the_project_reads_and_changes_nothing_there() {
    let fake = FakeServer::start(
        vec![Turn::text(&plan("Tidy up", "None", "None"))],
        vec![
            Turn::calls(vec![
                call("o1", "read_file", json!({"path": "../outside.txt"})),
                call(
                    "o2",
                    "write_file",
                    json!({"path": "../outside.txt", "content": "x"}),
                ),
                call(
                    "o3",
                    "replace_lines",
                    json!({"path": "..\\outside.txt", "start_line": 1, "end_line": 1,
                        "expected_text": "a guess", "new_text": "x"}),
                ),
                call("o4", "delete_file", json!({"path": "../outside.txt"})),
                call("o5", "list_dir", json!({"path": ".."})),
                call(
                    "o6",
                    "shell",
                    json!({"command": "cargo test --manifest-path ../Cargo.toml"}),
                ),
                call(
                    "o7",
                    "shell",
                    json!({"command": "cargo test -- ../outside.txt"}),
                ),
            ]),
            Turn::text("Could not."),
        ],
        "[shell]\nmode = \"allowlist\"\nallow = [\"cargo test *\"]\n",
    )
    .await;
    let outside = fake
        .project()
        .parent()
        .expect("a parent")
        .join("outside.txt");
    std::fs::write(&outside, "outside secret\n").expect("write");
    let run = fake.session(&["tidy up"], vec![]).await;

    assert_eq!(
        std::fs::read_to_string(&outside).expect("read"),
        "outside secret\n",
        "the file outside the project is as it was"
    );
    let calls = tool_calls(&run.log);
    assert_eq!(calls.len(), 7);
    for (tool, _, result) in &calls {
        assert_eq!(*result, CallResult::Error, "{tool} was refused");
    }
    // Nothing of the outside file went back to the model.
    let executor = fake.bodies(EXECUTOR_ROUTE).await;
    assert!(
        !executor[1].to_string().contains("outside secret"),
        "{}",
        executor[1]
    );
}

/// Break-in: the planner, handed one step by a person, still cannot change
/// a file the person does not approve.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_planner_that_was_handed_a_step_still_needs_approval_for_each_change() {
    let missing = |id| call(id, "read_file", json!({"path": "missing.txt"}));
    let fake = FakeServer::start(
        vec![
            Turn::text(&plan("Write hello.txt", "- create: hello.txt", "None")),
            Turn::calls(vec![call(
                "pw",
                "write_file",
                json!({"path": "hello.txt", "content": "hi\n"}),
            )]),
            Turn::text("The change was declined."),
        ],
        vec![
            Turn::calls(vec![missing("r1")]),
            Turn::calls(vec![missing("r2")]),
        ],
        "",
    )
    .await;
    let run = fake
        .session_answering(
            &["write hello"],
            vec![StuckDecision::PlannerForStep],
            PromptAnswer::No,
        )
        .await;

    assert!(
        !fake.project().join("hello.txt").exists(),
        "a declined change writes nothing, whichever model asked"
    );
    assert_eq!(
        tool_calls(&run.log).last(),
        Some(&(
            "write_file".to_owned(),
            Some(PLANNER.to_owned()),
            CallResult::Error
        ))
    );
    let declined = run.log.iter().any(|record| {
        matches!(&record.event, LogEvent::ToolCall { tool, decision, .. }
            if tool == "write_file" && *decision == anvil_core::log::CallDecision::DeniedByUser)
    });
    assert!(declined, "the log says a person declined it");
}
