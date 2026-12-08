//! Tests of the registry: which tools a phase has, how each call is
//! decided, what is refused, and the file boundary every built-in tool
//! keeps.

use anvil_types::policy::{ApprovalMode, ApprovalsPolicy};

use super::*;
use crate::test_support::{cmd, cmd_allowlist, cmd_script};

fn call_of(name: &str, args: Value) -> ToolCall {
    ToolCall {
        id: "c1".to_owned(),
        name: name.to_owned(),
        arguments_json: args.to_string(),
    }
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
                key: rule::SHELL_ALLOW,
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
    assert_eq!(execution.decision, Some(Decision::ApprovedByUser));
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
    assert_eq!(execution.decision, Some(Decision::DeniedByUser));
    assert!(execution.result.is_error);
}

/// A shell tool that may start `cmd` with any arguments, which no policy
/// can allow; see [`cmd_allowlist`].
fn cmd_tool() -> ShellTool {
    ShellTool::new(cmd_allowlist())
}

fn shell_call(command: &str) -> ToolCall {
    call_of("shell", serde_json::json!({ "command": command }))
}

fn write_call(path: &str) -> ToolCall {
    call_of(
        "write_file",
        serde_json::json!({"path": path, "content": "new\n"}),
    )
}

/// A project with a builtin registry and a `shell` that runs `cmd`, whose
/// prompt gives `answers` and then `No`.
struct Bench {
    dir: tempfile::TempDir,
    prompt: Arc<ScriptedPrompt>,
    registry: ToolRegistry,
    ctx: ToolContext,
}

impl Bench {
    fn new(answers: Vec<PromptAnswer>) -> Self {
        Self::with_prompt(answers, |prompt| Box::new(prompt))
    }

    fn with_prompt(
        answers: Vec<PromptAnswer>,
        wrap: impl FnOnce(Arc<ScriptedPrompt>) -> Box<dyn PermissionPrompt>,
    ) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(dir.path().join("sub")).expect("mkdir");
        for name in ["a.txt", "b.txt"] {
            std::fs::write(dir.path().join(name), "old\n").expect("write");
        }
        let prompt = Arc::new(ScriptedPrompt::new(answers));
        let mut registry = ToolRegistry::with_builtins(wrap(Arc::clone(&prompt)));
        registry.register(Box::new(cmd_tool()));
        let ctx = ToolContext::new(dir.path());
        Self {
            dir,
            prompt,
            registry,
            ctx,
        }
    }

    /// The bench under a policy `[approvals]` table, with a plan approved
    /// that names `a.txt` and the command `echo planned`.
    fn with_plan(mut self, edits: ApprovalMode, commands: ApprovalMode) -> Self {
        self.registry
            .set_approvals(ApprovalsPolicy { edits, commands });
        self.approve_plan();
        self
    }

    fn approve_plan(&self) {
        let planned = split_command(&cmd("echo planned")).expect("splits");
        self.registry.approve_plan(ApprovedPlan::new(
            &workspace::canonical(self.dir.path()),
            &["a.txt".to_owned()],
            vec![planned],
        ));
    }

    async fn run(&self, call: &ToolCall) -> Execution {
        self.registry.execute(call, &self.ctx).await
    }

    async fn edit(&self, path: &str) -> Execution {
        let args = serde_json::json!({"path": path, "start_line": 1, "end_line": 1, "expected_text": "old", "new_text": "new"});
        self.run(&call_of("replace_lines", args)).await
    }

    fn asked(&self) -> Vec<String> {
        self.prompt
            .requests()
            .iter()
            .map(|request| request.target.clone().unwrap_or_default())
            .collect()
    }
}

#[tokio::test]
async fn an_answer_for_the_rest_of_the_task_covers_that_one_file_only() {
    let bench = Bench::new(vec![PromptAnswer::Task]);
    let first = bench.edit("a.txt").await;
    assert_eq!(first.outcome, ToolOutcome::Completed);
    assert_eq!(first.decision, Some(Decision::ApprovedForTask));
    let absolute = bench.dir.path().join("a.txt");
    // Every spelling of the same file, and every file tool, is covered.
    for again in [
        write_call("./a.txt"),
        write_call("sub/../A.TXT"),
        write_call(absolute.to_str().expect("utf-8")),
        call_of("delete_file", serde_json::json!({"path": "a.txt"})),
    ] {
        let execution = bench.run(&again).await;
        assert_eq!(
            execution.outcome,
            ToolOutcome::Completed,
            "{}",
            execution.result.content
        );
        assert_eq!(execution.decision, Some(Decision::ApprovedForTask));
    }
    assert_eq!(bench.asked(), ["a.txt"], "one prompt so far");
    // Another file asks again; the script has no answer left, so: no.
    let other = bench.edit("b.txt").await;
    assert_eq!(other.outcome, ToolOutcome::DeclinedByUser);
    assert_eq!(other.decision, Some(Decision::DeniedByUser));
    assert_eq!(bench.asked(), ["a.txt", "b.txt"]);
    assert_eq!(
        std::fs::read_to_string(bench.dir.path().join("b.txt")).expect("read"),
        "old\n"
    );
}

#[tokio::test]
async fn an_answer_for_the_rest_of_the_task_covers_that_exact_command_only() {
    let dir = tempfile::tempdir().expect("tempdir");
    let prompt = Arc::new(ScriptedPrompt::new(vec![PromptAnswer::Task]));
    let mut registry = ToolRegistry::with_builtins(Box::new(Arc::clone(&prompt)));
    let list = ShellAllowlist::new(&["git status *".to_owned(), "cargo test *".to_owned()]);
    registry.register(Box::new(ShellTool::new(list.expect("patterns"))));
    let ctx = ToolContext::new(dir.path());
    let run = |command: &'static str| {
        let (registry, ctx) = (&registry, &ctx);
        async move { registry.execute(&shell_call(command), ctx).await }
    };
    assert_eq!(
        run("git status").await.decision,
        Some(Decision::ApprovedForTask)
    );
    assert_eq!(
        run("git  status").await.decision,
        Some(Decision::ApprovedForTask),
        "the same words are the same command"
    );
    for other in ["cargo test", "git status --short"] {
        let execution = run(other).await;
        assert_eq!(execution.decision, Some(Decision::DeniedByUser), "{other}");
        assert_eq!(execution.outcome, ToolOutcome::DeclinedByUser, "{other}");
    }
    let asked: Vec<String> = prompt
        .requests()
        .iter()
        .filter_map(|request| request.target.clone())
        .collect();
    assert_eq!(asked, ["git status", "cargo test", "git status --short"]);
}

#[tokio::test]
async fn an_answer_for_the_rest_of_the_task_does_not_carry_into_the_next_task() {
    let bench = Bench::new(vec![PromptAnswer::Task, PromptAnswer::Task]);
    let command = cmd("echo hi");
    assert_eq!(
        bench.edit("a.txt").await.decision,
        Some(Decision::ApprovedForTask)
    );
    assert_eq!(
        bench.run(&shell_call(&command)).await.decision,
        Some(Decision::ApprovedForTask)
    );
    assert_eq!(
        bench.run(&write_call("a.txt")).await.decision,
        Some(Decision::ApprovedForTask)
    );
    assert_eq!(
        bench.run(&shell_call(&command)).await.decision,
        Some(Decision::ApprovedForTask)
    );
    assert_eq!(bench.prompt.requests().len(), 2);

    bench.registry.begin_task();
    assert_eq!(
        bench.run(&write_call("a.txt")).await.decision,
        Some(Decision::DeniedByUser),
        "the next task asks again about the file"
    );
    assert_eq!(
        bench.run(&shell_call(&command)).await.decision,
        Some(Decision::DeniedByUser),
        "and about the command"
    );
    assert_eq!(bench.prompt.requests().len(), 4);
}

#[tokio::test]
async fn a_blocked_call_is_refused_whatever_a_person_would_answer() {
    let prompt = Arc::new(ScriptedPrompt::new(vec![PromptAnswer::Task]));
    let mut registry = ToolRegistry::new(Box::new(Arc::clone(&prompt)));
    registry.register(Box::new(Echo));
    let ctx = ToolContext::new(".");
    let approved = registry.execute(&call(r#"{"text": "fine"}"#), &ctx).await;
    assert_eq!(approved.outcome, ToolOutcome::Completed);
    let blocked = registry
        .execute(&call(r#"{"text": "nuke it"}"#), &ctx)
        .await;
    assert_eq!(blocked.outcome, ToolOutcome::Blocked);
    assert_eq!(
        blocked.decision,
        Some(Decision::RefusedByPolicy { key: "shell.allow" }),
        "the decision names the rule that refused"
    );
    assert_eq!(blocked.result.content, "text contains `nuke`");
    assert_eq!(prompt.requests().len(), 1, "nobody was asked about it");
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
    assert_eq!(execution.decision, None, "no rule is behind a made-up name");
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

#[tokio::test]
async fn the_plan_phase_has_the_read_tools_only_and_runs_no_write_tool_or_command() {
    let bench = Bench::new(vec![PromptAnswer::Yes; 8]);
    let plan = bench.registry.phase(Phase::Plan);
    assert_eq!(
        plan.names(),
        ["glob", "grep", "list_dir", "outline", "read_file"]
    );
    let offered: Vec<String> = plan.specs().into_iter().map(|spec| spec.name).collect();
    assert_eq!(
        offered,
        ["glob", "grep", "list_dir", "outline", "read_file"],
        "the specs sent to the model while planning"
    );
    let command = cmd("copy NUL ran.txt");
    for call in [
        write_call("made.txt"),
        call_of(
            "replace_lines",
            serde_json::json!({"path": "a.txt", "start_line": 1, "end_line": 1, "expected_text": "old", "new_text": "new"}),
        ),
        call_of("delete_file", serde_json::json!({"path": "a.txt"})),
        shell_call(&command),
    ] {
        assert!(plan.get(&call.name).is_none(), "{}", call.name);
        assert!(!plan.runs_in_parallel(&call));
        let execution = plan.execute(&call, &bench.ctx).await;
        assert_eq!(execution.outcome, ToolOutcome::UnknownTool, "{}", call.name);
        assert_eq!(
            execution.decision,
            Some(Decision::RefusedByPolicy {
                key: "builtin.plan_first"
            })
        );
        assert!(
            execution.result.content.starts_with(&format!(
                "unknown tool `{}`; available tools: glob,",
                call.name
            )),
            "{}",
            execution.result.content
        );
    }
    assert!(bench.prompt.requests().is_empty(), "nobody is asked");
    assert!(!bench.dir.path().join("made.txt").exists());
    assert!(!bench.dir.path().join("ran.txt").exists());
    assert_eq!(
        std::fs::read_to_string(bench.dir.path().join("a.txt")).expect("read"),
        "old\n"
    );
    let read = call_of("read_file", serde_json::json!({"path": "a.txt"}));
    let execution = plan.execute(&read, &bench.ctx).await;
    assert_eq!(execution.outcome, ToolOutcome::Completed);
    assert_eq!(execution.decision, Some(Decision::AllowedByPolicy));

    let build = bench.registry.phase(Phase::Build);
    assert!(build.names().contains(&"write_file"));
    assert!(build.names().contains(&"delete_file"));
    assert!(build.names().contains(&"shell"));
}

#[tokio::test]
async fn with_edits_set_to_plan_a_planned_file_does_not_ask_and_any_other_file_does() {
    let bench =
        Bench::new(vec![PromptAnswer::Yes]).with_plan(ApprovalMode::Plan, ApprovalMode::Each);
    for planned in [
        bench.edit("a.txt").await,
        bench.run(&write_call("./A.txt")).await,
        bench
            .run(&call_of(
                "delete_file",
                serde_json::json!({"path": "a.txt"}),
            ))
            .await,
    ] {
        assert_eq!(planned.outcome, ToolOutcome::Completed);
        assert_eq!(planned.decision, Some(Decision::CoveredByPlan));
    }
    assert!(
        bench.prompt.requests().is_empty(),
        "a planned file asks nobody"
    );

    let unplanned = bench.edit("b.txt").await;
    assert_eq!(unplanned.decision, Some(Decision::ApprovedByUser));
    let again = bench.run(&write_call("c.txt")).await;
    assert_eq!(again.decision, Some(Decision::DeniedByUser));
    assert_eq!(bench.asked(), ["b.txt", "c.txt"]);
    // The plan covers files, not commands, under this policy.
    let command = bench.run(&shell_call(&cmd("echo planned"))).await;
    assert_eq!(command.decision, Some(Decision::DeniedByUser));
}

#[tokio::test]
async fn with_commands_set_to_plan_only_the_exact_planned_command_does_not_ask() {
    let bench =
        Bench::new(vec![PromptAnswer::Yes]).with_plan(ApprovalMode::Each, ApprovalMode::Plan);
    let planned = bench.run(&shell_call(&cmd("echo planned"))).await;
    assert_eq!(planned.outcome, ToolOutcome::Completed);
    assert_eq!(planned.decision, Some(Decision::CoveredByPlan));
    assert!(bench.prompt.requests().is_empty());

    let longer = bench.run(&shell_call(&cmd("echo planned more"))).await;
    assert_eq!(
        longer.decision,
        Some(Decision::ApprovedByUser),
        "one more argument is another command"
    );
    for other in [
        cmd("echo"),
        cmd("echo other"),
        "cmd /c echo planned".to_owned(),
    ] {
        let execution = bench.run(&shell_call(&other)).await;
        assert_eq!(execution.decision, Some(Decision::DeniedByUser), "{other}");
    }
    assert_eq!(bench.prompt.requests().len(), 4);
    // The plan covers commands, not files, under this policy.
    assert_eq!(
        bench.edit("a.txt").await.decision,
        Some(Decision::DeniedByUser)
    );
}

#[tokio::test]
async fn with_approvals_set_to_each_every_change_and_command_asks_even_when_planned() {
    let bench =
        Bench::new(vec![PromptAnswer::Yes; 3]).with_plan(ApprovalMode::Each, ApprovalMode::Each);
    assert_eq!(
        bench.edit("a.txt").await.decision,
        Some(Decision::ApprovedByUser)
    );
    assert_eq!(
        bench.run(&write_call("a.txt")).await.decision,
        Some(Decision::ApprovedByUser)
    );
    assert_eq!(
        bench.run(&shell_call(&cmd("echo planned"))).await.decision,
        Some(Decision::ApprovedByUser)
    );
    assert_eq!(bench.prompt.requests().len(), 3, "every call asked");
}

#[tokio::test]
async fn an_approved_plan_never_covers_a_path_or_command_a_rule_refuses() {
    let bench = Bench::new(vec![]).with_plan(ApprovalMode::Plan, ApprovalMode::Plan);
    bench.registry.approve_plan(ApprovedPlan::new(
        &workspace::canonical(bench.dir.path()),
        &[".env".to_owned(), "../outside.txt".to_owned()],
        vec![vec!["curl".to_owned(), "example.com".to_owned()]],
    ));
    for (call, key) in [
        (write_call(".env"), "builtin.secret_files"),
        (write_call("../outside.txt"), "builtin.project_boundary"),
        (shell_call("curl example.com"), "shell.allow"),
    ] {
        let execution = bench.run(&call).await;
        assert_eq!(execution.outcome, ToolOutcome::Blocked);
        assert_eq!(execution.decision, Some(Decision::RefusedByPolicy { key }));
    }
    assert!(!bench.dir.path().join(".env").exists());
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
fn concurrent_calls_prompt_one_at_a_time_and_a_task_answer_covers_the_queued_call() {
    let bench = Bench::with_prompt(vec![PromptAnswer::Task], |prompt| {
        Box::new(SlowPrompt(prompt))
    });
    let start = std::sync::Barrier::new(2);
    let run = |id: &str| {
        let mut call = write_call("a.txt");
        call.id = id.to_owned();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        start.wait();
        runtime.block_on(bench.run(&call)).decision
    };
    let (a, b) = std::thread::scope(|scope| {
        let a = scope.spawn(|| run("first"));
        let b = scope.spawn(|| run("second"));
        (a.join().expect("first"), b.join().expect("second"))
    });
    assert_eq!(
        (a, b),
        (
            Some(Decision::ApprovedForTask),
            Some(Decision::ApprovedForTask)
        )
    );
    assert_eq!(
        bench.prompt.requests().len(),
        1,
        "the answer covers the call that waited for it"
    );
}

#[tokio::test]
async fn once_answer_is_reported_and_prompts_again() {
    let bench = Bench::new(vec![PromptAnswer::Yes, PromptAnswer::Yes]);
    assert_eq!(bench.edit("a.txt").await.outcome, ToolOutcome::Completed);
    assert_eq!(
        bench.run(&write_call("a.txt")).await.outcome,
        ToolOutcome::Completed
    );
    assert_eq!(bench.prompt.requests().len(), 2);
}

#[tokio::test]
async fn a_path_through_a_junction_out_of_the_project_is_refused_before_anyone_is_asked() {
    let bench = Bench::new(vec![PromptAnswer::Task]);
    let outside = tempfile::tempdir().expect("outside");
    crate::test_support::junction(&bench.dir.path().join("escape"), outside.path());
    assert_eq!(
        bench.run(&write_call("new/../b.txt")).await.outcome,
        ToolOutcome::Completed
    );
    let escaping = bench.run(&write_call("new/../escape/file.txt")).await;
    assert_eq!(escaping.outcome, ToolOutcome::Blocked);
    assert_eq!(
        escaping.decision,
        Some(Decision::RefusedByPolicy {
            key: "builtin.project_boundary"
        })
    );
    assert!(!outside.path().join("file.txt").exists());
    assert_eq!(
        bench.prompt.requests().len(),
        1,
        "only the first call asked"
    );
}

#[test]
fn the_read_tools_may_run_together_and_the_tools_that_change_things_may_not() {
    let bench = Bench::new(vec![]);
    let registry = &bench.registry;
    for (name, args) in [
        ("read_file", serde_json::json!({"path": "a.txt"})),
        ("list_dir", serde_json::json!({"path": "."})),
        ("glob", serde_json::json!({"pattern": "*.txt"})),
        ("grep", serde_json::json!({"pattern": "x"})),
        ("outline", serde_json::json!({"path": "a.txt"})),
    ] {
        let call = call_of(name, args);
        for phase in [Phase::Plan, Phase::Build] {
            assert!(registry.phase(phase).runs_in_parallel(&call), "{name}");
        }
    }
    for call in [
        write_call("a.txt"),
        call_of("delete_file", serde_json::json!({"path": "a.txt"})),
        call_of(
            "replace_lines",
            serde_json::json!({"path": "a.txt", "start_line": 1, "end_line": 1, "expected_text": "a", "new_text": "b"}),
        ),
        shell_call(&cmd("echo hi")),
        call_of("no_such_tool", serde_json::json!({})),
    ] {
        assert!(
            !registry.phase(Phase::Build).runs_in_parallel(&call),
            "{}",
            call.name
        );
    }
}

#[tokio::test]
async fn after_three_failed_runs_the_test_command_is_refused() {
    let bench = Bench::new(vec![PromptAnswer::Yes; 8]);
    let test = cmd("exit 1");
    bench
        .registry
        .set_test_command(Some(split_command(&test).expect("splits")));
    assert_eq!(bench.registry.tests_status(), TestsStatus::NotRun);
    // Another command that fails is not a test run.
    let other = bench.run(&shell_call(&cmd("exit 2"))).await;
    assert_eq!(other.outcome, ToolOutcome::Failed);
    assert_eq!(bench.registry.tests_status(), TestsStatus::NotRun);

    for run in 1..=TEST_FAILURE_LIMIT {
        let execution = bench.run(&shell_call(&test)).await;
        assert_eq!(execution.outcome, ToolOutcome::Failed, "run {run}");
        assert_eq!(
            execution.note.is_some(),
            run == TEST_FAILURE_LIMIT,
            "only the run that reaches the limit says so"
        );
    }
    assert_eq!(bench.registry.tests_status(), TestsStatus::Failed);
    let last = bench.run(&shell_call(&test)).await;
    assert_eq!(
        last.outcome,
        ToolOutcome::Blocked,
        "a fourth run is refused"
    );
    assert_eq!(
        last.decision,
        Some(Decision::RefusedByPolicy {
            key: "builtin.test_limit"
        })
    );
    assert!(
        last.result.content.contains("tests still fail"),
        "{}",
        last.result.content
    );
    assert_eq!(
        bench.prompt.requests().len(),
        4,
        "the refused run asked nobody"
    );

    // The limit is the task's: the next task may run the tests again.
    bench.registry.begin_task();
    bench
        .registry
        .set_test_command(Some(split_command(&cmd("exit 0")).expect("splits")));
    let passing = bench.run(&shell_call(&cmd("exit 0"))).await;
    assert_eq!(passing.outcome, ToolOutcome::Completed);
    assert_eq!(bench.registry.tests_status(), TestsStatus::Passed);
}

#[tokio::test]
async fn the_note_at_the_test_limit_follows_the_data_and_is_not_inside_it() {
    let bench = Bench::new(vec![PromptAnswer::Yes; 3]);
    let test = cmd("exit 1");
    bench
        .registry
        .set_test_command(Some(split_command(&test).expect("splits")));
    let mut last = None;
    for _ in 0..TEST_FAILURE_LIMIT {
        last = Some(bench.run(&shell_call(&test)).await);
    }
    let last = last.expect("ran");
    let note = last.note.as_deref().expect("the limit was reached");
    let content = &last.result.content;
    assert!(content.ends_with(note), "{content}");
    let data = content[..content.len() - note.len()].trim_end();
    assert!(
        crate::guard::unwrap_untrusted(data).is_some_and(|data| !data.contains("[anvil]")),
        "the element holds the command's output only: {content}"
    );
    assert!(note.contains("tests still fail"), "{note}");
}

#[tokio::test]
async fn a_file_a_command_creates_changes_or_deletes_is_reported_and_marked_against_the_plan() {
    let bench =
        Bench::new(vec![PromptAnswer::Yes; 4]).with_plan(ApprovalMode::Each, ApprovalMode::Each);
    let report = |execution: &Execution| -> Vec<(String, ChangeKind, Marker)> {
        execution
            .command_changes
            .iter()
            .map(|change| (change.path.clone(), change.kind, change.marker))
            .collect()
    };
    let created = bench.run(&shell_call(&cmd("copy NUL made.txt"))).await;
    assert_eq!(created.outcome, ToolOutcome::Completed);
    assert_eq!(
        report(&created),
        [(
            "made.txt".to_owned(),
            ChangeKind::Created,
            Marker::Unplanned
        )]
    );
    let change = cmd_script(bench.dir.path(), "change.cmd", &["echo changed>a.txt"]);
    let changed = bench.run(&shell_call(&change)).await;
    assert_eq!(
        report(&changed),
        [("a.txt".to_owned(), ChangeKind::Changed, Marker::Planned)],
        "the approved plan named a.txt"
    );
    let deleted = bench.run(&shell_call(&cmd("del b.txt"))).await;
    assert_eq!(
        report(&deleted),
        [("b.txt".to_owned(), ChangeKind::Deleted, Marker::Unplanned)]
    );
    assert!(!deleted.has_violation());
    let nothing = bench.run(&shell_call(&cmd("echo hi"))).await;
    assert!(nothing.command_changes.is_empty());
    assert_eq!(
        bench.ctx.changes.take().command_changes.len(),
        3,
        "the task's journal keeps them for /undo to list"
    );
}

#[tokio::test]
async fn a_command_that_changes_a_secret_file_or_the_git_directory_is_a_violation() {
    let bench = Bench::new(vec![PromptAnswer::Yes; 2]);
    std::fs::create_dir_all(bench.dir.path().join(".git").join("hooks")).expect("mkdir");
    std::fs::write(bench.dir.path().join(".git").join("HEAD"), "ref: x\n").expect("write");
    std::fs::write(bench.dir.path().join(".gitignore"), ".env\n").expect("write");
    // The file is not named on the command line, where the argument
    // check would refuse it: a program writes what it likes.
    let leak = cmd_script(bench.dir.path(), "leak.cmd", &["echo KEY=leaked>.env"]);
    let plant = cmd_script(
        bench.dir.path(),
        "plant.cmd",
        &[r"echo x>.git\hooks\pre-commit"],
    );
    let secret = bench.run(&shell_call(&leak)).await;
    assert!(secret.has_violation());
    assert_eq!(secret.command_changes[0].path, ".env");
    assert_eq!(secret.command_changes[0].marker, Marker::Violation);
    let hook = bench.run(&shell_call(&plant)).await;
    assert!(hook.has_violation());
    assert_eq!(hook.command_changes[0].path, ".git/hooks/pre-commit");
    assert_eq!(hook.command_changes[0].kind, ChangeKind::Created);
}

/// A command that creates `ran.txt` in the working folder.
const MAKE_RAN_TXT: &str = "cmd /d /c copy NUL ran.txt";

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
    registry.register(Box::new(cmd_tool()));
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
async fn a_gate_closed_while_a_person_is_asked_stops_the_call() {
    /// Says yes, and closes the gate while doing so, as when the session
    /// log fails while a prompt is open.
    #[derive(Default)]
    struct ClosesWhenAsked(std::sync::atomic::AtomicBool);
    impl CallGate for ClosesWhenAsked {
        fn refusal(&self) -> Option<String> {
            self.0
                .load(std::sync::atomic::Ordering::SeqCst)
                .then(|| "the session log cannot be written".to_owned())
        }
    }
    impl PermissionPrompt for Arc<ClosesWhenAsked> {
        fn ask(&self, _request: &PermissionRequest) -> PromptAnswer {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
            PromptAnswer::Yes
        }
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let ctx = ToolContext::new(dir.path());
    for (call, made) in [
        (
            call_of(
                "write_file",
                serde_json::json!({"path": "a.txt", "content": "x"}),
            ),
            "a.txt",
        ),
        (
            call_of("shell", serde_json::json!({"command": MAKE_RAN_TXT})),
            "ran.txt",
        ),
    ] {
        let gate = Arc::new(ClosesWhenAsked::default());
        let mut registry = ToolRegistry::with_builtins(Box::new(Arc::clone(&gate)));
        registry.register(Box::new(cmd_tool()));
        registry.set_gate(Arc::clone(&gate) as Arc<dyn CallGate>);
        let execution = registry.execute(&call, &ctx).await;
        assert_eq!(execution.outcome, ToolOutcome::Blocked, "{made}");
        assert!(!dir.path().join(made).exists(), "the call did not run");
    }
}

#[tokio::test]
async fn a_read_tool_runs_without_a_decision() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.txt"), "x\n").expect("write");
    let prompt = Arc::new(ScriptedPrompt::new(vec![]));
    let registry = ToolRegistry::with_builtins(Box::new(Arc::clone(&prompt)));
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
        assert_eq!(execution.decision, Some(Decision::AllowedByPolicy));
    }
    assert!(prompt.requests().is_empty(), "a read asks nobody");
}

#[test]
fn specs_list_every_builtin_sorted() {
    let registry = ToolRegistry::with_builtins(Box::new(StaticPrompt(PromptAnswer::No)));
    assert_eq!(
        registry.names(),
        vec![
            "delete_file",
            "glob",
            "grep",
            "list_dir",
            "outline",
            "read_file",
            "replace_lines",
            "write_file"
        ]
    );
    let specs = registry.specs();
    assert_eq!(specs.len(), 8);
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
    assert_eq!(
        execution.decision,
        Some(Decision::RefusedByPolicy { key: "shell.mode" })
    );
    assert!(!dir.path().join("ran.txt").exists(), "nothing started");
}

#[tokio::test]
async fn every_write_edit_and_shell_call_asks_and_a_no_changes_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.txt"), "old").expect("write");
    let prompt = Arc::new(ScriptedPrompt::new(vec![]));
    let mut registry = ToolRegistry::with_builtins(Box::new(Arc::clone(&prompt)));
    registry.register(Box::new(cmd_tool()));
    let ctx = ToolContext::new(dir.path());
    let calls = [
        (
            "write_file",
            serde_json::json!({"path": "b.txt", "content": "new"}),
        ),
        (
            "replace_lines",
            serde_json::json!({"path": "a.txt", "start_line": 1, "end_line": 1, "expected_text": "old", "new_text": "new"}),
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
            "replace_lines",
            "shell",
            "write_file",
            "replace_lines",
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
    let registry = ToolRegistry::with_builtins(Box::new(StaticPrompt(PromptAnswer::Task)));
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
                "replace_lines",
                serde_json::json!({"path": path, "start_line": 1, "end_line": 1, "expected_text": "outside", "new_text": "x"}),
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

#[tokio::test]
async fn delete_file_asks_and_a_no_keeps_the_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.txt"), "old").expect("write");
    let prompt = Arc::new(ScriptedPrompt::new(vec![]));
    let registry = ToolRegistry::with_builtins(Box::new(Arc::clone(&prompt)));
    let ctx = ToolContext::new(dir.path());
    let call = call_of("delete_file", serde_json::json!({"path": "a.txt"}));
    let execution = registry.execute(&call, &ctx).await;
    assert_eq!(execution.outcome, ToolOutcome::DeclinedByUser);
    assert_eq!(prompt.requests().len(), 1, "the call asked");
    assert!(dir.path().join("a.txt").exists(), "nothing was deleted");
}

#[tokio::test]
async fn delete_file_cannot_delete_the_policy_file_or_a_log() {
    let (project, ctx) = project_with_policy_and_logs();
    for path in [
        "etc/policy.toml",
        "ETC/Policy.TOML",
        "logs/2026-01-01/s.jsonl",
        "LOGS/2026-01-01/S.JSONL",
    ] {
        let run = jailed(&ctx, "delete_file", serde_json::json!({"path": path})).await;
        assert!(run.result.is_error, "{path}: {}", run.result.content);
        assert!(
            run.result.content.contains("never write there"),
            "{path}: {}",
            run.result.content
        );
    }
    assert!(project.path().join("etc").join("policy.toml").exists());
    assert!(
        project
            .path()
            .join("logs")
            .join("2026-01-01")
            .join("s.jsonl")
            .exists()
    );
}

#[tokio::test]
async fn a_secret_file_is_not_written_or_edited_under_its_plain_name() {
    let project = tempfile::tempdir().expect("project");
    std::fs::write(
        project.path().join(".env"),
        "KEY=each
",
    )
    .expect("write");
    let ctx = ToolContext::new(project.path());
    for path in [".env", ".ENV", "sub/../.env"] {
        for run in write_and_edit(&ctx, path).await {
            assert!(run.result.is_error, "{path}: {}", run.result.content);
            assert!(
                run.result.content.contains("holds secrets"),
                "{path}: {}",
                run.result.content
            );
        }
    }
    assert_eq!(
        std::fs::read_to_string(project.path().join(".env")).expect("read"),
        "KEY=each
"
    );
}

/// Writes `path` through `write_file` and then `replace_lines`, returning
/// both runs. The edit names the first line the file holds, so only a
/// rule can stop it.
async fn write_and_edit(ctx: &ToolContext, path: &str) -> Vec<Execution> {
    let first_line = std::fs::read_to_string(ctx.resolve(path))
        .ok()
        .and_then(|text| text.lines().next().map(str::to_owned))
        .unwrap_or_default();
    let mut runs = Vec::new();
    for (tool, args) in [
        (
            "write_file",
            serde_json::json!({"path": path, "content": "version = 2"}),
        ),
        (
            "replace_lines",
            serde_json::json!({"path": path, "start_line": 1, "end_line": 1, "expected_text": first_line, "new_text": "plan"}),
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
            session_log: None,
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
            ..Workspace::default()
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

/// A denied folder reached through a junction with another name: no
/// tool reads, lists or finds what is in it, in any letter case.
#[tokio::test]
async fn a_denied_path_is_blocked_under_every_name_that_leads_to_it() {
    let project = tempfile::tempdir().expect("project");
    let root = project.path();
    std::fs::create_dir_all(root.join("Private")).expect("mkdir");
    std::fs::write(root.join("Private/keys.txt"), "needle in private\n").expect("write");
    std::fs::write(root.join("notes.txt"), "needle in notes\n").expect("write");
    crate::test_support::junction(&root.join("pub"), &root.join("Private"));
    let ctx = ToolContext {
        workspace: Workspace {
            denied: workspace::deny_globs(&["private/**".to_owned()]).expect("globs"),
            ..Workspace::default()
        },
        ..ToolContext::new(root)
    };
    for path in [
        "Private/keys.txt",
        "PRIVATE/KEYS.TXT",
        "private\\keys.txt",
        "pub/keys.txt",
        "PUB/Keys.txt",
        "pub/../Private/keys.txt",
        "./pub/./keys.txt",
    ] {
        let read = jailed(&ctx, "read_file", serde_json::json!({"path": path})).await;
        assert!(read.result.is_error, "{path}: {}", read.result.content);
        assert!(
            !read.result.content.contains("needle"),
            "{path}: {}",
            read.result.content
        );
        for (tool, args) in [
            (
                "write_file",
                serde_json::json!({"path": path, "content": "x"}),
            ),
            ("delete_file", serde_json::json!({"path": path})),
            (
                "replace_lines",
                serde_json::json!({"path": path, "start_line": 1, "end_line": 1, "expected_text": "needle in private", "new_text": "x"}),
            ),
        ] {
            let outcome = jailed(&ctx, tool, args).await;
            assert!(outcome.result.is_error, "{tool} {path}");
        }
    }
    assert_eq!(
        std::fs::read_to_string(root.join("Private/keys.txt")).expect("read"),
        "needle in private\n",
        "nothing wrote to or deleted the denied file"
    );
    for (tool, args) in [
        ("list_dir", serde_json::json!({"path": "pub"})),
        ("list_dir", serde_json::json!({"path": "Private"})),
        ("list_dir", serde_json::json!({})),
        ("glob", serde_json::json!({"pattern": "**/*.txt"})),
        ("glob", serde_json::json!({"pattern": "pub/*"})),
        ("grep", serde_json::json!({"pattern": "needle"})),
        (
            "grep",
            serde_json::json!({"pattern": "needle", "path": "pub"}),
        ),
    ] {
        let found = jailed(&ctx, tool, args.clone()).await;
        assert!(
            !found.result.content.contains("keys.txt")
                && !found.result.content.contains("needle in private"),
            "{tool} {args}: {}",
            found.result.content
        );
    }
    let all = jailed(&ctx, "glob", serde_json::json!({"pattern": "**/*.txt"})).await;
    assert!(
        all.result.content.contains("notes.txt"),
        "{}",
        all.result.content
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

/// A git repository with one commit, or `None` without git, which fails
/// the test on CI.
fn committed_repository(dir: &Path) -> Option<()> {
    if !crate::git::available_for_test() {
        return None;
    }
    assert!(git_setup(dir, &["init", "-q"]), "git init");
    std::fs::write(dir.join("a.txt"), "one\n").expect("write");
    assert!(git_setup(dir, &["add", "a.txt"]));
    assert!(git_setup(dir, &["commit", "-q", "-m", "init"]));
    Some(())
}

/// Asserts that `write_file` and `replace_lines` both refuse `path` as a
/// git directory.
async fn assert_git_write_refused(ctx: &ToolContext, path: &str) {
    for (tool, args) in [
        (
            "write_file",
            serde_json::json!({"path": path, "content": "x"}),
        ),
        (
            "replace_lines",
            serde_json::json!({"path": path, "start_line": 1, "end_line": 1, "expected_text": "[core]", "new_text": "x"}),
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
    if !crate::git::available_for_test() {
        return;
    }
    assert!(git_setup(root, &["init", "-q", "--bare", "store.git"]));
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
            "replace_lines",
            serde_json::json!({"path": "link/out.txt", "start_line": 1, "end_line": 1, "expected_text": "outside", "new_text": "x"}),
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

#[tokio::test]
async fn a_path_with_a_hidden_character_is_refused_by_every_file_tool() {
    let (_project, _outside, ctx) = workspace_with_outside();
    for path in [
        "report\u{202e}txt.exe",
        "a\tb.txt",
        "in\u{200b}.txt",
        "in.txt\u{feff}",
        "a\u{a0}b.txt",
        "line\nbreak.txt",
    ] {
        for (tool, args) in [
            ("read_file", serde_json::json!({ "path": path })),
            (
                "write_file",
                serde_json::json!({"path": path, "content": "x"}),
            ),
            (
                "replace_lines",
                serde_json::json!({"path": path, "start_line": 1, "end_line": 1, "expected_text": "a", "new_text": "b"}),
            ),
            ("delete_file", serde_json::json!({ "path": path })),
            ("list_dir", serde_json::json!({ "path": path })),
        ] {
            let run = jailed(&ctx, tool, args).await;
            assert!(
                run.result.is_error && run.result.content.contains("plain, visible text"),
                "{tool} {path:?}: {}",
                run.result.content
            );
            // A tool that writes is refused before anyone is asked.
            if tool != "read_file" && tool != "list_dir" {
                assert_eq!(
                    run.decision,
                    Some(Decision::RefusedByPolicy {
                        key: "builtin.plain_text"
                    }),
                    "{tool} {path:?}"
                );
            }
            assert!(
                !run.result.content.contains(path),
                "the refusal shows the character escaped: {}",
                run.result.content
            );
        }
    }
    let plain = jailed(&ctx, "read_file", serde_json::json!({"path": "in.txt"})).await;
    assert_eq!(plain.outcome, ToolOutcome::Completed);
}

#[test]
fn an_approved_plan_covers_no_file_it_named_through_a_link() {
    let project = tempfile::tempdir().expect("project");
    let root = workspace::canonical(project.path());
    std::fs::create_dir_all(root.join("src")).expect("mkdir");
    std::fs::write(root.join("src/main.rs"), "fn main() {}\n").expect("write");
    crate::test_support::junction(&root.join("docs"), &root.join("src"));
    let through_link = ApprovedPlan::new(&root, &["docs/main.rs".to_owned()], Vec::new());
    for path in ["src/main.rs", "docs/main.rs"] {
        assert!(!through_link.names_file(&root, path), "{path}");
    }
    let by_real_path = ApprovedPlan::new(&root, &["src/main.rs".to_owned()], Vec::new());
    assert!(by_real_path.names_file(&root, "src/main.rs"));
    assert_eq!(
        permissions::link_on_path(&root, "docs/main.rs"),
        Some(root.join("docs"))
    );
    assert_eq!(
        permissions::link_on_path(&root, "src/../docs"),
        Some(root.join("docs"))
    );
    assert_eq!(permissions::link_on_path(&root, "src/main.rs"), None);
    assert_eq!(
        permissions::link_on_path(&root, "docs/../src/main.rs"),
        Some(root.join("docs"))
    );
    let ctx = ToolContext::new(project.path());
    assert_eq!(
        ctx.plan_path("./src/../SRC/Main.rs").as_deref(),
        Ok("src/main.rs")
    );
    assert_eq!(
        ctx.plan_path("new/dir/file.txt").as_deref(),
        Ok("new/dir/file.txt")
    );
    let reason = ctx.plan_path("docs/main.rs").expect_err("through a link");
    assert!(
        reason.contains("`docs`") && reason.contains("`src/main.rs`"),
        "{reason}"
    );
}

#[tokio::test]
async fn a_file_over_the_size_cap_is_read_by_range_only_and_skipped_by_searches() {
    use std::io::Write as _;
    let (project, _outside, ctx) = workspace_with_outside();
    // A file of zeros with no line break, far over the cap.
    let sparse = std::fs::File::create(project.path().join("sparse.bin")).expect("create");
    sparse
        .set_len(16 * MAX_WHOLE_FILE_BYTES)
        .expect("set the length");
    drop(sparse);
    // A text file just over the cap, with a token on one of its lines.
    let token = format!("ghp_{}", "a1B2".repeat(9));
    let mut lines = std::io::BufWriter::new(
        std::fs::File::create(project.path().join("lines.log")).expect("create"),
    );
    let mut written = 0u64;
    let mut number = 0u64;
    while written <= MAX_WHOLE_FILE_BYTES {
        number += 1;
        let line = if number == 700_001 {
            format!("needle {number:07} token={token}\n")
        } else {
            format!("needle {number:07}\n")
        };
        lines.write_all(line.as_bytes()).expect("write");
        written += line.len() as u64;
    }
    lines.flush().expect("flush");
    drop(lines);

    let timed = |tool: &'static str, args: Value| {
        let ctx = &ctx;
        async move {
            let started = std::time::Instant::now();
            let run = jailed(ctx, tool, args).await;
            assert!(
                started.elapsed() < std::time::Duration::from_secs(20),
                "{tool} took {:?}",
                started.elapsed()
            );
            run
        }
    };
    // Without a range a file over the cap is refused, with what to pass.
    for path in ["sparse.bin", "lines.log"] {
        let whole = timed("read_file", serde_json::json!({ "path": path })).await;
        assert!(
            whole.result.is_error
                && whole.result.content.contains("16 MiB")
                && whole.result.content.contains("`offset`"),
            "{path}: {}",
            whole.result.content
        );
    }
    // With a range only those lines are read and redacted.
    let range = timed(
        "read_file",
        serde_json::json!({"path": "lines.log", "offset": 700_000, "limit": 3}),
    )
    .await;
    assert_eq!(range.outcome, ToolOutcome::Completed);
    let text = &range.result.content;
    assert!(text.contains("700000\tneedle 0700000"), "{text}");
    assert!(text.contains("700002\tneedle 0700002"), "{text}");
    assert!(!text.contains("needle 0700003"), "{text}");
    assert!(
        !text.contains(&token) && text.contains("[REDACTED:"),
        "{text}"
    );
    assert!(text.contains("continue with offset 700003"), "{text}");
    // A file with no line break in reach is not read into memory.
    let no_lines = timed(
        "read_file",
        serde_json::json!({"path": "sparse.bin", "limit": 1}),
    )
    .await;
    assert!(
        no_lines.result.is_error && no_lines.result.content.contains("longer than"),
        "{}",
        no_lines.result.content
    );
    // A search skips both and says so.
    let found = timed("grep", serde_json::json!({"pattern": "needle|inside"})).await;
    let text = &found.result.content;
    assert!(text.contains("in.txt:1:inside"), "{text}");
    assert!(!text.contains("needle 0"), "{text}");
    assert!(
        text.contains("skipped 2 files over 16 MiB") && text.contains("lines.log"),
        "{text}"
    );
    let none = timed("grep", serde_json::json!({"pattern": "needle"})).await;
    assert!(
        none.result.content.contains("no matches")
            && none.result.content.contains("skipped 2 files over 16 MiB"),
        "{}",
        none.result.content
    );
}

#[tokio::test]
async fn a_folder_swapped_for_a_link_after_the_check_is_caught_before_anything_is_used() {
    let project = tempfile::tempdir().expect("project");
    let outside = tempfile::tempdir().expect("outside");
    let root = project.path();
    std::fs::create_dir(root.join("d")).expect("mkdir");
    std::fs::write(root.join("d/f.txt"), "inside\n").expect("write");
    std::fs::write(outside.path().join("f.txt"), "OUTSIDE\n").expect("write");
    let ctx = ToolContext::new(root);
    // What another program could do between the check and the open: move
    // the folder away and put a junction to somewhere else in its place.
    let swap = || {
        std::fs::rename(root.join("d"), root.join("d_real")).expect("move the folder away");
        crate::test_support::junction(&root.join("d"), outside.path());
    };
    let refused = ctx
        .open_checked_after("d/f.txt", false, swap)
        .map(|_| ())
        .expect_err("the second look sees the link");
    assert!(refused.contains("outside the workspace"), "{refused}");

    // The same for a write: the path is resolved again right before it.
    let refused = ctx
        .apply_checked_after("d/new.txt", Some(b"W"), || {})
        .map(|_| ())
        .expect_err("the folder is a link out of the project now");
    assert!(refused.contains("outside the workspace"), "{refused}");
    assert!(!outside.path().join("new.txt").exists());
    std::fs::remove_dir(root.join("d")).expect("remove the junction");
    std::fs::rename(root.join("d_real"), root.join("d")).expect("move the folder back");
    let swap_for_write = || {
        std::fs::rename(root.join("d"), root.join("d_real")).expect("move the folder away");
        crate::test_support::junction(&root.join("d"), outside.path());
    };
    let refused = ctx
        .apply_checked_after("d/new.txt", Some(b"W"), swap_for_write)
        .map(|_| ())
        .expect_err("the swap came after the tool's own check");
    assert!(refused.contains("outside the workspace"), "{refused}");
    assert!(
        !outside.path().join("new.txt").exists(),
        "nothing was written outside"
    );

    // Without a swap both work, and the tools go through them.
    std::fs::remove_dir(root.join("d")).expect("remove the junction");
    std::fs::rename(root.join("d_real"), root.join("d")).expect("move the folder back");
    assert!(ctx.open_checked("d/f.txt", false).is_ok());
    let read = jailed(&ctx, "read_file", serde_json::json!({"path": "d/f.txt"})).await;
    assert!(
        read.result.content.contains("inside"),
        "{}",
        read.result.content
    );
    let wrote = jailed(
        &ctx,
        "write_file",
        serde_json::json!({"path": "d/new.txt", "content": "W"}),
    )
    .await;
    assert_eq!(
        wrote.outcome,
        ToolOutcome::Completed,
        "{}",
        wrote.result.content
    );
}
