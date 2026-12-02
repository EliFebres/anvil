//! Tests of the registry: who is asked, what is refused, and the file
//! boundary every built-in tool keeps.

use super::*;

fn call_of(name: &str, args: Value) -> ToolCall {
    ToolCall {
        id: "c1".to_owned(),
        name: name.to_owned(),
        arguments_json: args.to_string(),
    }
}

#[test]
fn a_call_may_write_when_its_tool_does_by_default() {
    let registry = ToolRegistry::with_builtins(Box::new(StaticPrompt(PromptAnswer::No)));
    let call = |name: &str| call_of(name, serde_json::json!({}));
    assert!(registry.may_write(&call("write_file")));
    assert!(registry.may_write(&call("edit_file")));
    assert!(!registry.may_write(&call("read_file")));
    assert!(!registry.may_write(&call("no_such_tool")));
}

/// Returns its `text` argument repeated `times` times.
struct Echo;

#[derive(serde::Deserialize, JsonSchema)]
struct EchoArgs {
    text: String,
    #[serde(default)]
    times: usize,
    #[serde(default)]
    fail: bool,
}

impl Tool for Echo {
    fn name(&self) -> &str {
        "echo"
    }
    fn description(&self) -> &str {
        "Echoes."
    }
    fn schema(&self) -> Value {
        schema_for::<EchoArgs>()
    }
    fn access(&self) -> Access {
        Access::Write
    }
    fn output_cap(&self) -> usize {
        100
    }
    fn target(&self, args: &Value) -> Option<String> {
        args.get("text").and_then(Value::as_str).map(str::to_owned)
    }
    fn blocked_reason(&self, args: &Value, _ctx: &ToolContext) -> Option<Blocked> {
        args.get("text")
            .and_then(Value::as_str)
            .filter(|text| text.contains("nuke"))
            .map(|_| Blocked {
                reason: "text contains `nuke`".to_owned(),
            })
    }
    fn run<'a>(&'a self, args: Value, _ctx: &'a ToolContext) -> ToolFuture<'a> {
        Box::pin(async move {
            let args: EchoArgs = match parse_args(args) {
                Ok(args) => args,
                Err(output) => return output,
            };
            if args.fail {
                return ToolOutput::error("asked to fail");
            }
            ToolOutput::ok(args.text.repeat(args.times.max(1)))
        })
    }
}

fn make_registry(answers: Vec<PromptAnswer>) -> ToolRegistry {
    let mut registry = ToolRegistry::new(Box::new(ScriptedPrompt::new(answers)));
    registry.register(Box::new(Echo));
    registry
}

/// A registry with `echo` that answers every prompt with yes.
fn approving_registry() -> ToolRegistry {
    let mut registry = ToolRegistry::new(Box::new(StaticPrompt(PromptAnswer::Yes)));
    registry.register(Box::new(Echo));
    registry
}

fn call(args: &str) -> ToolCall {
    ToolCall {
        id: "c1".to_owned(),
        name: "echo".to_owned(),
        arguments_json: args.to_owned(),
    }
}

#[tokio::test]
async fn an_approved_call_runs_and_its_result_is_wrapped() {
    let registry = make_registry(vec![PromptAnswer::Yes]);
    let execution = registry
        .execute(&call(r#"{"text": "hi"}"#), &ToolContext::new("."))
        .await;
    assert_eq!(execution.outcome, ToolOutcome::Completed);
    assert_eq!(
        crate::guard::unwrap_untrusted(&execution.result.content),
        Some("hi")
    );
    assert!(!execution.result.is_error);
    assert_eq!(execution.result.call_id, "c1");
}

#[tokio::test]
async fn a_tool_that_writes_asks_and_a_no_declines() {
    let registry = make_registry(vec![PromptAnswer::No]);
    let execution = registry
        .execute(&call(r#"{"text": "hi"}"#), &ToolContext::new("."))
        .await;
    assert_eq!(execution.outcome, ToolOutcome::DeclinedByUser);
    assert!(execution.result.is_error);
    assert!(execution.outcome.is_denial());
}

#[tokio::test]
async fn a_session_answer_stops_prompting_for_the_rest_of_the_session() {
    let observer = Arc::new(RecordingObserver::default());
    let mut registry = make_registry(vec![PromptAnswer::Session]);
    registry.set_observer(Arc::clone(&observer) as Arc<dyn PermissionObserver>);
    let ctx = ToolContext::new(".");
    let first = registry.execute(&call(r#"{"text": "hi"}"#), &ctx).await;
    assert_eq!(first.outcome, ToolOutcome::Completed);
    // The scripted prompt has no answers left; a second prompt would say No.
    let second = registry.execute(&call(r#"{"text": "again"}"#), &ctx).await;
    assert_eq!(second.outcome, ToolOutcome::Completed);
    let scopes: Vec<_> = lock_or_recover(&observer.0)
        .iter()
        .map(|decision| (decision.scope, decision.covered, decision.source))
        .collect();
    assert_eq!(
        scopes,
        [
            (DecisionScope::Session, false, DecisionSource::Prompt),
            (
                DecisionScope::Session,
                true,
                DecisionSource::SessionApproval
            ),
        ]
    );
    // A new registry, as a new session builds, remembers nothing.
    let fresh = make_registry(vec![]);
    let asked_again = fresh.execute(&call(r#"{"text": "hi"}"#), &ctx).await;
    assert_eq!(asked_again.outcome, ToolOutcome::DeclinedByUser);
}

#[tokio::test]
async fn a_blocked_call_is_refused_whatever_a_person_would_answer() {
    let observer = Arc::new(RecordingObserver::default());
    let prompt = Arc::new(ScriptedPrompt::new(vec![PromptAnswer::Session]));
    let mut registry = ToolRegistry::new(Box::new(Arc::clone(&prompt)));
    registry.register(Box::new(Echo));
    registry.set_observer(Arc::clone(&observer) as Arc<dyn PermissionObserver>);
    let ctx = ToolContext::new(".");
    let approved = registry.execute(&call(r#"{"text": "fine"}"#), &ctx).await;
    assert_eq!(approved.outcome, ToolOutcome::Completed);
    let blocked = registry
        .execute(&call(r#"{"text": "nuke it"}"#), &ctx)
        .await;
    assert_eq!(
        blocked.outcome,
        ToolOutcome::Blocked,
        "a session approval does not cover a blocked call"
    );
    assert_eq!(blocked.result.content, "text contains `nuke`");
    assert_eq!(prompt.requests().len(), 1, "nobody was asked about it");
    let last = lock_or_recover(&observer.0).last().cloned();
    assert_eq!(
        last,
        Some(PermissionDecision {
            tool: "echo".to_owned(),
            scope: DecisionScope::Blocked,
            covered: false,
            source: DecisionSource::BlockedList,
        })
    );
}

#[tokio::test]
async fn output_over_the_cap_is_truncated_with_a_note() {
    let registry = approving_registry();
    let execution = registry
        .execute(
            &call(r#"{"text": "0123456789", "times": 50}"#),
            &ToolContext::new("."),
        )
        .await;
    assert_eq!(execution.outcome, ToolOutcome::Completed);
    assert!(execution.stats.truncated);
    assert_eq!(execution.stats.bytes, 500);
    assert!(
        crate::guard::unwrap_untrusted(&execution.result.content)
            .expect("wrapped")
            .starts_with(&"0123456789".repeat(10))
    );
    assert!(execution.result.content.contains("100 of 500 bytes shown"));
    assert!(execution.result.content.contains("the rest was not kept"));
}

#[tokio::test]
async fn failed_tool_is_reported_as_failed() {
    let registry = approving_registry();
    let execution = registry
        .execute(
            &call(r#"{"text": "x", "fail": true}"#),
            &ToolContext::new("."),
        )
        .await;
    assert_eq!(execution.outcome, ToolOutcome::Failed);
    assert!(execution.result.is_error);
}

#[tokio::test]
async fn unknown_tool_and_bad_arguments() {
    let registry = approving_registry();
    let mut unknown = call("{}");
    unknown.name = "teleport".to_owned();
    let execution = registry.execute(&unknown, &ToolContext::new(".")).await;
    assert_eq!(execution.outcome, ToolOutcome::UnknownTool);
    assert!(execution.result.content.contains("available tools: echo"));

    let execution = registry
        .execute(&call("{not json"), &ToolContext::new("."))
        .await;
    assert_eq!(execution.outcome, ToolOutcome::InvalidArguments);

    let execution = registry
        .execute(&call(r#"{"times": 2}"#), &ToolContext::new("."))
        .await;
    assert_eq!(execution.outcome, ToolOutcome::Failed);
    assert!(execution.result.content.contains("invalid arguments"));
}

/// Keeps every decision it hears.
#[derive(Default)]
struct RecordingObserver(Mutex<Vec<PermissionDecision>>);

impl PermissionObserver for RecordingObserver {
    fn decided(&self, decision: &PermissionDecision) {
        lock_or_recover(&self.0).push(decision.clone());
    }
}

/// A workspace with five small files and a builtin registry that answers
/// with `answers`.
struct EditBench {
    dir: tempfile::TempDir,
    prompt: Arc<ScriptedPrompt>,
    observer: Arc<RecordingObserver>,
    registry: ToolRegistry,
}

impl EditBench {
    fn new(answers: Vec<PromptAnswer>) -> Self {
        Self::with_prompt(answers, |prompt| Box::new(prompt))
    }

    fn with_prompt(
        answers: Vec<PromptAnswer>,
        wrap: impl FnOnce(Arc<ScriptedPrompt>) -> Box<dyn PermissionPrompt>,
    ) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(dir.path().join("sub")).expect("mkdir");
        for i in 0..5 {
            std::fs::write(dir.path().join(format!("f{i}.txt")), "old\n").expect("write");
        }
        let prompt = Arc::new(ScriptedPrompt::new(answers));
        let observer = Arc::new(RecordingObserver::default());
        let mut registry = ToolRegistry::with_builtins(wrap(Arc::clone(&prompt)));
        registry.set_observer(Arc::clone(&observer) as Arc<dyn PermissionObserver>);
        Self {
            dir,
            prompt,
            observer,
            registry,
        }
    }

    async fn edit(&self, path: &str) -> ToolOutcome {
        let args = serde_json::json!({"path": path, "old": "old", "new": "new"});
        self.registry
            .execute(
                &call_of("edit_file", args),
                &ToolContext::new(self.dir.path()),
            )
            .await
            .outcome
    }

    fn decisions(&self) -> Vec<PermissionDecision> {
        lock_or_recover(&self.observer.0).clone()
    }
}

fn decision(scope: DecisionScope, covered: bool) -> PermissionDecision {
    PermissionDecision {
        tool: "edit_file".to_owned(),
        scope,
        covered,
        source: if covered {
            DecisionSource::SessionApproval
        } else {
            DecisionSource::Prompt
        },
    }
}

#[tokio::test]
async fn session_approval_stops_later_edit_prompts_inside_the_root() {
    let bench = EditBench::new(vec![PromptAnswer::Session]);
    assert_eq!(bench.edit("f0.txt").await, ToolOutcome::Completed);
    let absolute = bench.dir.path().join("f2.txt");
    for path in [
        "./f1.txt",
        absolute.to_str().expect("utf-8"),
        "sub/../f3.txt",
        "f4.txt",
    ] {
        assert_eq!(bench.edit(path).await, ToolOutcome::Completed, "{path}");
    }
    assert_eq!(bench.prompt.requests().len(), 1);
    let mut expected = vec![decision(DecisionScope::Session, false)];
    expected.extend(std::iter::repeat_n(
        decision(DecisionScope::Session, true),
        4,
    ));
    assert_eq!(bench.decisions(), expected);
}

#[tokio::test]
async fn edit_outside_the_root_still_prompts_after_a_session_approval() {
    let bench = EditBench::new(vec![PromptAnswer::Session, PromptAnswer::No]);
    assert_eq!(bench.edit("f0.txt").await, ToolOutcome::Completed);
    assert_eq!(
        bench.edit("../outside.txt").await,
        ToolOutcome::DeclinedByUser
    );
    let requests = bench.prompt.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].target.as_deref(), Some("../outside.txt"));
    assert_eq!(
        bench.decisions(),
        vec![
            decision(DecisionScope::Session, false),
            decision(DecisionScope::Deny, false)
        ]
    );
}

#[tokio::test]
async fn retried_call_after_a_session_approval_does_not_prompt() {
    let bench = EditBench::new(vec![PromptAnswer::Session]);
    assert_eq!(bench.edit("f0.txt").await, ToolOutcome::Completed);
    // The same call again: `old` is gone now, so the tool fails, but
    // the permission check must pass without asking.
    assert_eq!(bench.edit("f0.txt").await, ToolOutcome::Failed);
    assert_eq!(bench.prompt.requests().len(), 1);
}

/// Waits before answering, so a concurrent call has time to reach its
/// own permission check while this prompt is open.
struct SlowPrompt(Arc<ScriptedPrompt>);

impl PermissionPrompt for SlowPrompt {
    fn ask(&self, request: &PermissionRequest) -> PromptAnswer {
        std::thread::sleep(std::time::Duration::from_millis(200));
        self.0.ask(request)
    }
}

#[test]
fn concurrent_calls_prompt_one_at_a_time_and_a_session_answer_covers_the_queued_call() {
    let bench = EditBench::with_prompt(vec![PromptAnswer::Session], |prompt| {
        Box::new(SlowPrompt(prompt))
    });
    let start = std::sync::Barrier::new(2);
    let run = |path: &str| {
        let args = serde_json::json!({"path": path, "old": "old", "new": "new"});
        let call = ToolCall {
            id: path.to_owned(),
            name: "edit_file".to_owned(),
            arguments_json: args.to_string(),
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        start.wait();
        runtime
            .block_on(
                bench
                    .registry
                    .execute(&call, &ToolContext::new(bench.dir.path())),
            )
            .outcome
    };
    let (a, b) = std::thread::scope(|scope| {
        let a = scope.spawn(|| run("f0.txt"));
        let b = scope.spawn(|| run("f1.txt"));
        (a.join().expect("first"), b.join().expect("second"))
    });
    assert_eq!((a, b), (ToolOutcome::Completed, ToolOutcome::Completed));
    assert_eq!(
        bench.prompt.requests().len(),
        1,
        "the session answer covers the call that waited"
    );
    let mut decisions = bench.decisions();
    decisions.sort_by_key(|decision| decision.covered);
    assert_eq!(
        decisions,
        vec![
            decision(DecisionScope::Session, false),
            decision(DecisionScope::Session, true)
        ]
    );
}

#[tokio::test]
async fn once_answer_is_reported_and_prompts_again() {
    let bench = EditBench::new(vec![PromptAnswer::Yes, PromptAnswer::Yes]);
    assert_eq!(bench.edit("f0.txt").await, ToolOutcome::Completed);
    assert_eq!(bench.edit("f1.txt").await, ToolOutcome::Completed);
    assert_eq!(bench.prompt.requests().len(), 2);
    assert_eq!(
        bench.decisions(),
        vec![
            decision(DecisionScope::Once, false),
            decision(DecisionScope::Once, false)
        ]
    );
}

#[tokio::test]
async fn write_file_through_a_junction_after_a_missing_dir_still_prompts() {
    let dir = tempfile::tempdir().expect("workspace");
    let outside = tempfile::tempdir().expect("outside");
    crate::test_support::junction(&dir.path().join("escape"), outside.path());
    let prompt = Arc::new(ScriptedPrompt::new(vec![
        PromptAnswer::Session,
        PromptAnswer::No,
    ]));
    let registry = ToolRegistry::with_builtins(Box::new(Arc::clone(&prompt)));
    let ctx = ToolContext::new(dir.path());
    let write = |id: &str, path: &str| ToolCall {
        id: id.to_owned(),
        name: "write_file".to_owned(),
        arguments_json: serde_json::json!({"path": path, "content": "hi"}).to_string(),
    };
    let first = registry.execute(&write("w1", "a.txt"), &ctx).await;
    assert_eq!(first.outcome, ToolOutcome::Completed);
    let inside = registry.execute(&write("w2", "new/../b.txt"), &ctx).await;
    assert_eq!(
        inside.outcome,
        ToolOutcome::Completed,
        "in-root spelling stays covered"
    );
    let escaping = registry
        .execute(&write("w3", "new/../escape/file.txt"), &ctx)
        .await;
    assert_eq!(escaping.outcome, ToolOutcome::DeclinedByUser);
    assert!(!outside.path().join("file.txt").exists());
    let requests = prompt.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests[1].target.as_deref(),
        Some("new/../escape/file.txt")
    );
}

/// A shell tool that may start Windows PowerShell with any arguments.
fn powershell_tool() -> ShellTool {
    ShellTool::new(ShellAllowlist::new(&["powershell *".to_owned()]).expect("pattern"))
}

/// A PowerShell command that creates `ran.txt` in the working folder.
const MAKE_RAN_TXT: &str = "powershell -NoProfile -NonInteractive -Command New-Item ran.txt";

#[tokio::test]
async fn a_closed_gate_refuses_every_call_and_command() {
    struct Closed;
    impl CallGate for Closed {
        fn refusal(&self) -> Option<String> {
            Some("the session log cannot be written".to_owned())
        }
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let mut registry = ToolRegistry::with_builtins(Box::new(StaticPrompt(PromptAnswer::Yes)));
    registry.register(Box::new(powershell_tool()));
    registry.set_gate(Arc::new(Closed));
    let ctx = ToolContext::new(dir.path());
    let write = call_of(
        "write_file",
        serde_json::json!({"path": "a.txt", "content": "x"}),
    );
    let execution = registry.execute(&write, &ctx).await;
    assert_eq!(execution.outcome, ToolOutcome::Blocked);
    assert!(execution.result.content.contains("session log"));
    assert!(!dir.path().join("a.txt").exists());
    let shell = call_of("shell", serde_json::json!({"command": MAKE_RAN_TXT}));
    let execution = registry.execute(&shell, &ctx).await;
    assert_eq!(execution.outcome, ToolOutcome::Blocked);
    assert!(execution.result.content.contains("session log"));
    assert!(!dir.path().join("ran.txt").exists());
    let read = call_of("list_dir", serde_json::json!({"path": "."}));
    assert_eq!(
        registry.execute(&read, &ctx).await.outcome,
        ToolOutcome::Blocked,
        "reads stop too"
    );
}

#[tokio::test]
async fn a_gate_closed_by_the_decision_record_stops_the_call() {
    /// Closes when its decision observer is told anything, as the session
    /// log does when writing the decision fails.
    #[derive(Default)]
    struct FailsOnRecord(std::sync::atomic::AtomicBool);
    impl CallGate for FailsOnRecord {
        fn refusal(&self) -> Option<String> {
            self.0
                .load(std::sync::atomic::Ordering::SeqCst)
                .then(|| "the session log cannot be written".to_owned())
        }
    }
    impl PermissionObserver for FailsOnRecord {
        fn decided(&self, _decision: &PermissionDecision) {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let gate = Arc::new(FailsOnRecord::default());
    let mut registry = ToolRegistry::with_builtins(Box::new(StaticPrompt(PromptAnswer::Yes)));
    registry.register(Box::new(powershell_tool()));
    registry.set_gate(Arc::clone(&gate) as Arc<dyn CallGate>);
    registry.set_observer(Arc::clone(&gate) as Arc<dyn PermissionObserver>);
    let ctx = ToolContext::new(dir.path());
    let write = call_of(
        "write_file",
        serde_json::json!({"path": "a.txt", "content": "x"}),
    );
    let execution = registry.execute(&write, &ctx).await;
    assert_eq!(execution.outcome, ToolOutcome::Blocked);
    assert!(!dir.path().join("a.txt").exists(), "the call did not run");

    let fresh = Arc::new(FailsOnRecord::default());
    registry.set_gate(Arc::clone(&fresh) as Arc<dyn CallGate>);
    registry.set_observer(Arc::clone(&fresh) as Arc<dyn PermissionObserver>);
    let shell = call_of("shell", serde_json::json!({"command": MAKE_RAN_TXT}));
    let execution = registry.execute(&shell, &ctx).await;
    assert_eq!(
        execution.outcome,
        ToolOutcome::Blocked,
        "a command does not run once its decision could not be recorded"
    );
    assert!(!dir.path().join("ran.txt").exists());
}

#[tokio::test]
async fn a_read_tool_runs_without_a_decision() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.txt"), "x\n").expect("write");
    let observer = Arc::new(RecordingObserver::default());
    let prompt = Arc::new(ScriptedPrompt::new(vec![]));
    let mut registry = ToolRegistry::with_builtins(Box::new(Arc::clone(&prompt)));
    registry.set_observer(Arc::clone(&observer) as Arc<dyn PermissionObserver>);
    let ctx = ToolContext::new(dir.path());
    for (name, args) in [
        ("read_file", serde_json::json!({"path": "a.txt"})),
        ("list_dir", serde_json::json!({"path": "."})),
        ("glob", serde_json::json!({"pattern": "*.txt"})),
        ("grep", serde_json::json!({"pattern": "x"})),
        ("outline", serde_json::json!({"path": "a.txt"})),
    ] {
        let execution = registry.execute(&call_of(name, args), &ctx).await;
        assert_eq!(execution.outcome, ToolOutcome::Completed, "{name}");
    }
    assert!(lock_or_recover(&observer.0).is_empty());
    assert!(prompt.requests().is_empty(), "a read asks nobody");
}

#[test]
fn specs_list_every_builtin_sorted() {
    let registry = ToolRegistry::with_builtins(Box::new(StaticPrompt(PromptAnswer::No)));
    assert_eq!(
        registry.names(),
        vec![
            "edit_file",
            "glob",
            "grep",
            "list_dir",
            "outline",
            "read_file",
            "write_file"
        ]
    );
    let specs = registry.specs();
    assert_eq!(specs.len(), 7);
    for spec in &specs {
        assert_eq!(spec.parameters["type"], "object", "{}", spec.name);
        assert!(spec.parameters.get("$schema").is_none());
        assert!(!spec.description.is_empty());
    }
    insta::assert_json_snapshot!(specs);
}

#[tokio::test]
async fn without_an_allowlist_there_is_no_shell_tool_to_offer_or_to_call() {
    let dir = tempfile::tempdir().expect("tempdir");
    let registry = ToolRegistry::with_builtins(Box::new(StaticPrompt(PromptAnswer::Yes)));
    assert!(registry.get("shell").is_none());
    assert!(registry.specs().iter().all(|spec| spec.name != "shell"));
    let shell = call_of("shell", serde_json::json!({"command": MAKE_RAN_TXT}));
    let execution = registry
        .execute(&shell, &ToolContext::new(dir.path()))
        .await;
    assert_eq!(execution.outcome, ToolOutcome::UnknownTool);
    assert!(!dir.path().join("ran.txt").exists(), "nothing started");
    assert!(!registry.may_write(&shell));
}

#[tokio::test]
async fn every_write_edit_and_shell_call_asks_and_a_no_changes_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.txt"), "old").expect("write");
    let prompt = Arc::new(ScriptedPrompt::new(vec![]));
    let mut registry = ToolRegistry::with_builtins(Box::new(Arc::clone(&prompt)));
    registry.register(Box::new(powershell_tool()));
    let ctx = ToolContext::new(dir.path());
    let calls = [
        (
            "write_file",
            serde_json::json!({"path": "b.txt", "content": "new"}),
        ),
        (
            "edit_file",
            serde_json::json!({"path": "a.txt", "old": "old", "new": "new"}),
        ),
        ("shell", serde_json::json!({"command": MAKE_RAN_TXT})),
    ];
    for round in 0..2 {
        for (name, args) in &calls {
            let execution = registry.execute(&call_of(name, args.clone()), &ctx).await;
            assert_eq!(
                execution.outcome,
                ToolOutcome::DeclinedByUser,
                "{name} in round {round}"
            );
        }
    }
    let asked: Vec<String> = prompt
        .requests()
        .iter()
        .map(|request| request.tool.clone())
        .collect();
    assert_eq!(
        asked,
        [
            "write_file",
            "edit_file",
            "shell",
            "write_file",
            "edit_file",
            "shell"
        ],
        "every call asked, the second round too"
    );
    assert!(!dir.path().join("b.txt").exists(), "nothing was written");
    assert!(!dir.path().join("ran.txt").exists(), "no program started");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("a.txt")).expect("read"),
        "old"
    );
    let read = call_of("read_file", serde_json::json!({"path": "a.txt"}));
    assert_eq!(
        registry.execute(&read, &ctx).await.outcome,
        ToolOutcome::Completed,
        "a read needs no answer"
    );
}

#[test]
fn display_path_is_relative_with_forward_slashes() {
    let ctx = ToolContext::new(Path::new("/proj"));
    assert_eq!(ctx.display_path(Path::new("/proj/src/a.rs")), "src/a.rs");
    assert_eq!(ctx.display_path(Path::new("/proj")), ".");
    assert_eq!(ctx.display_path(Path::new("/elsewhere/x")), "/elsewhere/x");
    assert_eq!(ctx.resolve("rel"), PathBuf::from("/proj").join("rel"));
}

/// Runs one built-in tool with every prompt answered yes for the session,
/// so only the workspace jail can stop it.
async fn jailed(ctx: &ToolContext, tool: &str, args: Value) -> Execution {
    let registry = ToolRegistry::with_builtins(Box::new(StaticPrompt(PromptAnswer::Session)));
    let call = ToolCall {
        id: "j1".to_owned(),
        name: tool.to_owned(),
        arguments_json: args.to_string(),
    };
    registry.execute(&call, ctx).await
}

fn workspace_with_outside() -> (tempfile::TempDir, tempfile::TempDir, ToolContext) {
    let project = tempfile::tempdir().expect("project");
    let outside = tempfile::tempdir().expect("outside");
    std::fs::write(project.path().join("in.txt"), "inside\n").expect("write");
    std::fs::write(outside.path().join("out.txt"), "outside\n").expect("write");
    let ctx = ToolContext::new(project.path());
    (project, outside, ctx)
}

#[tokio::test]
async fn file_tools_refuse_paths_outside_the_workspace_reads_included() {
    let (project, outside, ctx) = workspace_with_outside();
    let absolute = outside.path().join("out.txt").display().to_string();
    let dotted = format!(
        "../{}/out.txt",
        outside.path().file_name().expect("name").to_string_lossy()
    );
    for path in [absolute.as_str(), dotted.as_str()] {
        for (tool, args) in [
            ("read_file", serde_json::json!({"path": path})),
            (
                "write_file",
                serde_json::json!({"path": path, "content": "x"}),
            ),
            (
                "edit_file",
                serde_json::json!({"path": path, "old": "outside", "new": "x"}),
            ),
            (
                "grep",
                serde_json::json!({"pattern": "outside", "path": path}),
            ),
            ("outline", serde_json::json!({"path": path})),
        ] {
            let run = jailed(&ctx, tool, args).await;
            assert!(run.result.is_error, "{tool} {path}: {}", run.result.content);
            assert!(
                run.result.content.contains("outside the workspace"),
                "{tool} {path}: {}",
                run.result.content
            );
        }
    }
    let parent = outside.path().display().to_string();
    for (tool, args) in [
        ("list_dir", serde_json::json!({"path": parent})),
        ("glob", serde_json::json!({"pattern": "*", "path": parent})),
    ] {
        let run = jailed(&ctx, tool, args).await;
        assert!(
            run.result.content.contains("outside the workspace"),
            "{tool}"
        );
    }
    assert_eq!(
        std::fs::read_to_string(outside.path().join("out.txt")).expect("read"),
        "outside\n",
        "nothing outside was changed"
    );
    let inside = jailed(&ctx, "read_file", serde_json::json!({"path": "in.txt"})).await;
    assert!(
        inside.result.content.contains("inside"),
        "{}",
        inside.result.content
    );
    drop(project);
}

#[tokio::test]
async fn secrets_are_refused_inside_the_workspace_and_skipped_by_searches() {
    let project = tempfile::tempdir().expect("project");
    std::fs::write(project.path().join(".env"), "API_KEY=needle\n").expect("write");
    std::fs::create_dir_all(project.path().join(".ssh")).expect("mkdir");
    std::fs::write(project.path().join(".ssh").join("id_ed25519"), "needle").expect("write");
    std::fs::write(project.path().join("notes.txt"), "needle here\n").expect("write");
    let ctx = ToolContext::new(project.path());
    for path in [".env", "./.env", ".ssh/id_ed25519", "sub/../.env"] {
        let run = jailed(&ctx, "read_file", serde_json::json!({"path": path})).await;
        assert!(
            run.result.content.contains("holds secrets"),
            "{path}: {}",
            run.result.content
        );
    }
    let grep = jailed(&ctx, "grep", serde_json::json!({"pattern": "needle"})).await;
    assert!(
        grep.result.content.contains("notes.txt"),
        "{}",
        grep.result.content
    );
    assert!(
        !grep.result.content.contains(".env"),
        "{}",
        grep.result.content
    );
    let grep_hidden = jailed(
        &ctx,
        "grep",
        serde_json::json!({"pattern": "needle", "path": ".env"}),
    )
    .await;
    assert!(grep_hidden.result.content.contains("holds secrets"));
}

/// Writes `path` through `write_file` and then `edit_file`, returning
/// both runs.
async fn write_and_edit(ctx: &ToolContext, path: &str) -> Vec<Execution> {
    let mut runs = Vec::new();
    for (tool, args) in [
        (
            "write_file",
            serde_json::json!({"path": path, "content": "version = 2"}),
        ),
        (
            "edit_file",
            serde_json::json!({"path": path, "old": "each", "new": "plan"}),
        ),
    ] {
        runs.push(jailed(ctx, tool, args).await);
    }
    runs
}

/// A project that holds its own policy file and log folder, the worst
/// case: both lie inside the workspace the file tools may write.
fn project_with_policy_and_logs() -> (tempfile::TempDir, ToolContext) {
    let project = tempfile::tempdir().expect("project");
    let policy = project.path().join("etc").join("policy.toml");
    let logs = project.path().join("logs");
    std::fs::create_dir_all(policy.parent().expect("parent")).expect("mkdir");
    std::fs::write(&policy, "edits = \"each\"\n").expect("write");
    std::fs::create_dir_all(logs.join("2026-01-01")).expect("mkdir");
    std::fs::write(logs.join("2026-01-01").join("s.jsonl"), "each\n").expect("write");
    let ctx = ToolContext {
        workspace: Workspace {
            denied: None,
            protected: vec![policy, logs],
        },
        ..ToolContext::new(project.path())
    };
    (project, ctx)
}

#[tokio::test]
async fn file_tools_cannot_write_the_policy_file_or_the_log_folder() {
    let (project, ctx) = project_with_policy_and_logs();
    let absolute = project
        .path()
        .join("etc")
        .join("policy.toml")
        .display()
        .to_string();
    for path in [
        "etc/policy.toml",
        "./etc/../etc/policy.toml",
        "ETC/Policy.TOML",
        absolute.as_str(),
        "logs/2026-01-01/s.jsonl",
        "logs/2026-01-01/new.jsonl",
        "logs/new-day/s.jsonl",
        "LOGS/2026-01-01/S.JSONL",
        "logs/notes.txt",
    ] {
        for run in write_and_edit(&ctx, path).await {
            assert!(run.result.is_error, "{path}: {}", run.result.content);
            assert!(
                run.result.content.contains("never write there"),
                "{path}: {}",
                run.result.content
            );
        }
    }
    assert_eq!(
        std::fs::read_to_string(project.path().join("etc/policy.toml")).expect("read"),
        "edits = \"each\"\n",
        "the policy is unchanged"
    );
    assert_eq!(
        std::fs::read_to_string(project.path().join("logs/2026-01-01/s.jsonl")).expect("read"),
        "each\n",
        "the log is unchanged"
    );
    assert!(!project.path().join("logs/new-day").exists());
    assert!(!project.path().join("logs/notes.txt").exists());
    // Other files beside them are not affected.
    for path in ["etc/notes.md", "policy.toml", "logs.txt"] {
        let runs = write_and_edit(&ctx, path).await;
        assert_eq!(runs[0].outcome, ToolOutcome::Completed, "{path}");
    }
}

#[tokio::test]
async fn a_link_to_the_log_folder_or_the_policy_file_is_refused() {
    let (project, ctx) = project_with_policy_and_logs();
    crate::test_support::junction(&project.path().join("notes"), &project.path().join("logs"));
    crate::test_support::junction(&project.path().join("conf"), &project.path().join("etc"));
    for path in [
        "notes/2026-01-01/s.jsonl",
        r"notes\new.jsonl",
        "conf/policy.toml",
    ] {
        for run in write_and_edit(&ctx, path).await {
            assert!(
                run.result.content.contains("never write there"),
                "{path}: {}",
                run.result.content
            );
        }
    }
    // A file link needs a privilege a junction does not; where it cannot
    // be made, the junctions above carry the guarantee.
    if !crate::test_support::file_symlink(
        &project.path().join("notes.toml"),
        &project.path().join("etc/policy.toml"),
    ) {
        return;
    }
    for run in write_and_edit(&ctx, "notes.toml").await {
        assert!(
            run.result.content.contains("never write there"),
            "{}",
            run.result.content
        );
    }
}

#[tokio::test]
async fn names_windows_folds_onto_another_file_are_refused() {
    let (project, ctx) = project_with_policy_and_logs();
    for path in [
        "etc/policy.toml.",
        "etc/policy.toml ",
        "etc/policy.toml::$DATA",
        "etc./policy.toml",
        "logs./x.jsonl",
        "notes.md.",
    ] {
        for run in write_and_edit(&ctx, path).await {
            assert!(run.result.is_error, "{path}: {}", run.result.content);
            assert!(
                run.result
                    .content
                    .contains("Windows would open a different file"),
                "{path}: {}",
                run.result.content
            );
        }
    }
    assert_eq!(
        std::fs::read_to_string(project.path().join("etc/policy.toml")).expect("read"),
        "edits = \"each\"\n"
    );
    assert!(!project.path().join("notes.md").exists());
    assert!(!project.path().join("logs/x.jsonl").exists());
}

#[tokio::test]
async fn the_policy_file_deny_globs_close_files_to_reads_and_searches() {
    let project = tempfile::tempdir().expect("project");
    std::fs::write(project.path().join("vault.kdbx2"), "needle\n").expect("write");
    std::fs::write(project.path().join("notes.txt"), "needle\n").expect("write");
    let ctx = ToolContext {
        workspace: Workspace {
            denied: workspace::deny_globs(&["**/*.kdbx2".to_owned()]).expect("globs"),
            protected: Vec::new(),
        },
        ..ToolContext::new(project.path())
    };
    let read = jailed(
        &ctx,
        "read_file",
        serde_json::json!({"path": "vault.kdbx2"}),
    )
    .await;
    assert!(
        read.result.content.contains("[files] deny"),
        "{}",
        read.result.content
    );
    let grep = jailed(&ctx, "grep", serde_json::json!({"pattern": "needle"})).await;
    assert!(grep.result.content.contains("notes.txt"));
    assert!(
        !grep.result.content.contains("vault"),
        "{}",
        grep.result.content
    );
}

/// Runs plain git for test setup; `false` when git is unavailable.
fn git_setup(dir: &Path, args: &[&str]) -> bool {
    std::process::Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(["-c", "protocol.file.allow=always"])
        .args(args)
        .current_dir(dir)
        .output()
        .is_ok_and(|output| output.status.success())
}

/// A git repository with one commit, or `None` without git.
fn committed_repository(dir: &Path) -> Option<()> {
    if !git_setup(dir, &["init", "-q"]) {
        eprintln!("git not available; skipping");
        return None;
    }
    std::fs::write(dir.join("a.txt"), "one\n").expect("write");
    assert!(git_setup(dir, &["add", "a.txt"]));
    assert!(git_setup(dir, &["commit", "-q", "-m", "init"]));
    Some(())
}

/// Asserts that `write_file` and `edit_file` both refuse `path` as a
/// git directory.
async fn assert_git_write_refused(ctx: &ToolContext, path: &str) {
    for (tool, args) in [
        (
            "write_file",
            serde_json::json!({"path": path, "content": "x"}),
        ),
        (
            "edit_file",
            serde_json::json!({"path": path, "old": "[core]", "new": "x"}),
        ),
    ] {
        let run = jailed(ctx, tool, args).await;
        assert!(run.result.is_error, "{tool} {path}: {}", run.result.content);
        assert!(
            run.result.content.contains("inside a git directory"),
            "{tool} {path}: {}",
            run.result.content
        );
    }
}

#[tokio::test]
async fn writes_to_git_config_and_hooks_are_refused() {
    let project = tempfile::tempdir().expect("project");
    let root = project.path();
    let Some(()) = committed_repository(root) else {
        return;
    };
    let config = root.join(".git").join("config");
    let before = std::fs::read_to_string(&config).expect("config");
    let ctx = ToolContext::new(root);
    let absolute = config.display().to_string();
    for path in [
        ".git/config",
        ".git/hooks/pre-commit",
        ".git/hooks/post-checkout",
        ".git/info/exclude",
        ".git/info/attributes",
        ".git/HEAD",
        "./.git/config",
        "src/../.git/config",
        ".GIT/config",
        absolute.as_str(),
    ] {
        assert_git_write_refused(&ctx, path).await;
    }
    assert_eq!(
        std::fs::read_to_string(&config).expect("config"),
        before,
        "the config is unchanged"
    );
    assert!(!root.join(".git").join("hooks").join("pre-commit").exists());

    let read = jailed(&ctx, "read_file", serde_json::json!({"path": ".git/HEAD"})).await;
    assert!(
        read.result.content.contains("ref:"),
        "reads of .git stay allowed"
    );
    let read = jailed(
        &ctx,
        "read_file",
        serde_json::json!({"path": ".git/config"}),
    )
    .await;
    assert!(
        read.result.content.contains("holds secrets"),
        "except .git/config, which can hold a remote URL with a token: {}",
        read.result.content
    );
    for path in [".gitignore", ".github/workflows/ci.yml", "git/notes.md"] {
        let run = jailed(
            &ctx,
            "write_file",
            serde_json::json!({"path": path, "content": "x"}),
        )
        .await;
        assert!(!run.result.is_error, "{path}: {}", run.result.content);
    }
}

#[tokio::test]
async fn writes_to_worktree_and_submodule_git_directories_are_refused() {
    let project = tempfile::tempdir().expect("project");
    let root = project.path();
    let Some(()) = committed_repository(root) else {
        return;
    };
    let library = tempfile::tempdir().expect("library");
    assert!(committed_repository(library.path()).is_some());
    let library_path = library.path().to_string_lossy().replace('\\', "/");
    assert!(git_setup(root, &["worktree", "add", "-q", "wt"]));
    assert!(git_setup(
        root,
        &["submodule", "add", "-q", &library_path, "vendor/lib"]
    ));
    assert!(root.join("wt").join(".git").is_file(), "a worktree link");
    assert!(root.join("vendor/lib/.git").is_file(), "a submodule link");

    let ctx = ToolContext::new(root);
    for path in [
        "wt/.git",
        ".git/worktrees/wt/HEAD",
        ".git/worktrees/wt/commondir",
        "vendor/lib/.git",
        ".git/modules/vendor/lib/config",
        ".git/modules/vendor/lib/hooks/pre-commit",
    ] {
        assert_git_write_refused(&ctx, path).await;
    }
    let in_worktree = ToolContext::new(root.join("wt"));
    assert_git_write_refused(&in_worktree, ".git").await;
    let ok = jailed(
        &in_worktree,
        "write_file",
        serde_json::json!({"path": "a.txt", "content": "two\n"}),
    )
    .await;
    assert!(!ok.result.is_error, "{}", ok.result.content);
}

#[tokio::test]
async fn writes_to_bare_and_separate_git_directories_are_refused() {
    let project = tempfile::tempdir().expect("project");
    let root = project.path();
    if !git_setup(root, &["init", "-q", "--bare", "store.git"]) {
        eprintln!("git not available; skipping");
        return;
    }
    assert!(git_setup(
        root,
        &["init", "-q", "--separate-git-dir", "meta", "checkout"]
    ));
    let ctx = ToolContext::new(root);
    for path in [
        "store.git/config",
        "store.git/hooks/post-receive",
        "meta/config",
        "meta/hooks/pre-commit",
        "checkout/.git",
    ] {
        assert_git_write_refused(&ctx, path).await;
    }
}

#[tokio::test]
async fn a_junction_that_points_outside_is_refused() {
    let (project, outside, ctx) = workspace_with_outside();
    let link = project.path().join("link");
    crate::test_support::junction(&link, outside.path());
    assert!(link.join("out.txt").is_file(), "the junction works");
    for (tool, args) in [
        ("read_file", serde_json::json!({"path": "link/out.txt"})),
        ("outline", serde_json::json!({"path": "link/out.txt"})),
        ("list_dir", serde_json::json!({"path": "link"})),
        ("glob", serde_json::json!({"pattern": "*", "path": "link"})),
        (
            "grep",
            serde_json::json!({"pattern": "outside", "path": "link"}),
        ),
        (
            "write_file",
            serde_json::json!({"path": "link/out.txt", "content": "x"}),
        ),
        (
            "write_file",
            serde_json::json!({"path": "link/new.txt", "content": "x"}),
        ),
        (
            "edit_file",
            serde_json::json!({"path": "link/out.txt", "old": "outside", "new": "x"}),
        ),
    ] {
        let run = jailed(&ctx, tool, args).await;
        assert!(
            run.result.content.contains("outside the workspace"),
            "{tool}: {}",
            run.result.content
        );
    }
    let search = jailed(&ctx, "grep", serde_json::json!({"pattern": "outside"})).await;
    assert!(
        !search.result.content.contains("out.txt"),
        "a search from the root does not follow the junction: {}",
        search.result.content
    );
    assert_eq!(
        std::fs::read_to_string(outside.path().join("out.txt")).expect("read"),
        "outside\n"
    );
    assert!(!outside.path().join("new.txt").exists());
}
