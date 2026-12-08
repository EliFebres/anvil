//! The agent loop: an explicit state machine from request to built change.
//!
//! [`AgentLoop::run_task`] runs one task and drives [`state::transition`]:
//! Plan, a person approves the plan, Build. Every task starts in Plan,
//! where the registry offers the read tools only; the tools that change a
//! file or run a command exist once a person approved the plan. The
//! planner model writes the plan and the executor model builds it
//! ([`models`]); with one model configured it is both. A loop lives as
//! long as the session: the planner's conversation carries over from task
//! to task, and each build starts a conversation of its own from the
//! approved plan ([`handover`]). A conversation is compacted by the model
//! that works in it when its window fills.
//! Nothing here prints and nothing here writes a file: the plan and the
//! conversation live in memory, and the only things the loop changes on
//! disk are the files the model's tool calls write.

pub mod checks;
pub mod complete_step;
pub mod escalation;
pub mod events;
pub mod gate;
pub mod handover;
pub mod models;
pub mod plan;
pub mod prompts;
pub mod state;
pub mod summary;
pub mod turn;

use std::collections::BTreeMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use anvil_types::shell::split_command;
use futures_util::{StreamExt, stream};

#[cfg(any(test, feature = "test-support"))]
pub use crate::test_support::ScriptedGate;
pub use complete_step::SharedPlan;
pub use escalation::{FailureCounter, StuckDecision, StuckReason, StuckReport};
pub use events::{EventSink, EventTap, LoopEvent, file_change_events, finished_events};
pub use gate::{PlanDecision, PlanGate, ViolationDecision};
pub use models::{LoopModel, Models};
pub use plan::{FileAction, Plan, PlanStep, PlannedCommand, PlannedFile};
pub use prompts::{Instruction, PromptSection};
pub use state::{IncompleteReason, Limits, State, StateBudget, Status};
pub use summary::{Outcome, TaskSummary};

use self::prompts::{PromptInputs, system_prompt};
use self::state::{StateOutcome, Step, transition};
use self::turn::{Turn, complete_turn};
use crate::context::{Conversation, project_instruction};
use crate::provider::{
    CompletionRequest, Message, ProviderError, ToolCall, ToolResult, ToolSpec, lock_or_recover,
};
use crate::tools::{
    ApprovedPlan, CancelSignal, CommandChange, Execution, Marker, Phase, ToolContext, ToolOutcome,
    ToolRegistry, shell, workspace,
};

/// Most tool calls of one model turn that run at the same time.
const MAX_PARALLEL_CALLS: usize = 4;

/// The tool whose presence puts the shell into the environment section.
const SHELL_TOOL: &str = shell::SHELL_TOOL_NAME;

/// How often in one round of planning a plan that names a refused path or
/// command goes back to the model before the task fails.
const MAX_PLAN_CHECK_RETURNS: u32 = 2;

/// Settings of a session's loop.
#[derive(Debug, Clone)]
pub struct LoopConfig {
    /// The project root.
    pub cwd: PathBuf,
    /// Budgets per state, applied to each task.
    pub limits: Limits,
}

/// Turns and tokens spent in one state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Spend {
    /// Completions made.
    pub turns: u32,
    /// Tokens used, as the provider reported them.
    pub tokens: u64,
}

/// What [`AgentLoop::run_task`] returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskResult {
    /// How the task ended, in detail.
    pub status: Status,
    /// The finish summary, as emitted in [`LoopEvent::TaskFinished`].
    pub summary: TaskSummary,
}

/// Why a task is stopped from outside the loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Interrupt {
    /// The user cancelled the turn.
    Cancelled,
    /// The session cannot go on, such as when its log cannot be written.
    Failed(String),
}

/// How a run of model turns in one state ended.
enum ModelEnd {
    /// The model ended its turn without tool calls; here is its text.
    Finished(String),
    /// Something stopped the state before the model finished.
    Interrupted(StateOutcome),
}

/// What the loop keeps for the task that is running.
#[derive(Debug, Default)]
struct TaskRun {
    /// The user's request, redacted.
    request: String,
    /// Spend per state.
    spend: BTreeMap<State, Spend>,
    /// How often each state was entered.
    visits: BTreeMap<State, u32>,
    /// How often each tool was called.
    tools: BTreeMap<String, u32>,
    /// The project's test command, when the policy's allowlist permits one.
    test_command: Option<String>,
    /// Set when the task must stop before the next model turn.
    stop: Option<IncompleteReason>,
    /// The approved plan, word for word as the planner wrote it.
    approved_plan: String,
    /// The model that answered last, which is the one whose tool calls
    /// run next.
    model_at_work: String,
    /// Failures in a row while building.
    failures: FailureCounter,
    /// The first line of the last failure while building.
    last_failure: String,
    /// Set while the planner works on one step of the build because a
    /// person said so; cleared when a step is ticked.
    planner_has_step: bool,
}

/// The loop of one session.
pub struct AgentLoop {
    config: LoopConfig,
    models: Models,
    registry: ToolRegistry,
    ctx: ToolContext,
    gate: Box<dyn PlanGate>,
    events: EventSink,
    /// The conversation the running model works in: the planner's, kept
    /// from task to task, or the executor's while a plan is built.
    conversation: Conversation,
    /// The planner's conversation, set aside while the executor builds.
    planning: Option<Conversation>,
    /// The project's guidance file, read once and already wrapped as
    /// untrusted data.
    instructions: Vec<Instruction>,
    /// The running task's plan, shared with the `complete_step` tool. In
    /// memory only.
    plan: SharedPlan,
    /// How many tasks the session has started.
    tasks: u32,
    /// The running task.
    task: TaskRun,
}

impl AgentLoop {
    /// Prepares a session's loop. Nothing happens until
    /// [`AgentLoop::run_task`].
    ///
    /// The project's guidance file (`CLAUDE.md`, or `AGENTS.md` when there
    /// is none) is read once here, redacted and wrapped as untrusted data;
    /// a file that changes during the session does not change the prompt.
    ///
    /// # Arguments
    ///
    /// * `config` - Project root and budgets.
    /// * `models` - The planner and the executor.
    /// * `registry` - Tools and the rules that decide each call.
    /// * `ctx` - Where tools run.
    /// * `gate` - Asks a person about each plan and each violation.
    /// * `events` - Where events go.
    ///
    /// # Returns
    ///
    /// The loop.
    pub fn new(
        config: LoopConfig,
        models: Models,
        mut registry: ToolRegistry,
        ctx: ToolContext,
        gate: Box<dyn PlanGate>,
        events: EventSink,
    ) -> Self {
        let plan: SharedPlan = Arc::new(Mutex::new(None));
        registry.register(Box::new(complete_step::CompleteStep::new(Arc::clone(
            &plan,
        ))));
        let instructions = project_instruction(&ctx)
            .map(|file| Instruction {
                text: ctx.guard.guard("instructions", &file.text).0,
                source: file.source,
            })
            .into_iter()
            .collect();
        Self {
            config,
            models,
            registry,
            ctx,
            gate,
            events,
            conversation: Conversation::new(),
            planning: None,
            instructions,
            plan,
            tasks: 0,
            task: TaskRun::default(),
        }
    }

    /// Runs one task: plan, approval, build, and the finish summary.
    ///
    /// The request is redacted before anything sees it. The task starts in
    /// Plan whatever came before it: the approved plan, the answers given
    /// "for the rest of this task" and the test runs of the previous task
    /// are dropped first.
    ///
    /// # Arguments
    ///
    /// * `request` - What the user asked for.
    /// * `interrupt` - Resolves when the task must stop: the user
    ///   cancelled the turn, or the session cannot go on. The model's
    ///   stream is dropped. A tool call in flight is not: its tool is told
    ///   to stop (a running command is ended with every process it
    ///   started), the call ends with its result, its check and its finish
    ///   event, and every call after it is reported as not run. So every
    ///   call that started has exactly one finish event.
    ///
    /// # Returns
    ///
    /// How the task ended and its finish summary.
    pub async fn run_task(
        &mut self,
        request: String,
        interrupt: impl Future<Output = Interrupt>,
    ) -> TaskResult {
        let started = Instant::now();
        self.tasks += 1;
        self.task = TaskRun {
            // The request goes to the provider, so it is redacted once,
            // before anything sees it.
            request: self.ctx.guard.redact(&request).text,
            ..TaskRun::default()
        };
        *lock_or_recover(&self.plan) = None;
        let cancel = CancelSignal::default();
        self.ctx.cancel = cancel.clone();
        self.registry.begin_task();
        self.find_test_command();
        self.events.emit(LoopEvent::TaskStarted {
            task: self.tasks,
            request: self.task.request.clone(),
        });
        self.conversation
            .push(Message::user(self.task.request.clone()));

        let status = {
            let work = self.work();
            tokio::pin!(work);
            tokio::pin!(interrupt);
            let mut interrupted = None;
            let finished = loop {
                tokio::select! {
                    biased;
                    interrupt = &mut interrupt, if interrupted.is_none() => {
                        // The work is told to stop and runs on to the
                        // point where it can, so a call in flight ends.
                        interrupted = Some(interrupt);
                        cancel.cancel();
                    }
                    status = &mut work => break status,
                }
            };
            match interrupted {
                Some(Interrupt::Cancelled) => Status::Incomplete {
                    reason: IncompleteReason::Cancelled,
                },
                Some(Interrupt::Failed(detail)) => Status::Incomplete {
                    reason: IncompleteReason::Unexpected { detail },
                },
                None => finished,
            }
        };
        // The executor's conversation ends with its build. The planner's
        // comes back and is told how the build went.
        let built = self.planning.take().map(|planning| {
            self.conversation = planning;
        });
        self.answer_open_calls();
        if built.is_some() {
            let changed: Vec<String> = self
                .ctx
                .changes
                .file_stats()
                .into_iter()
                .map(|file| file.path)
                .collect();
            let note = handover::result_note(&status.to_string(), &changed);
            self.push_message(Message::user(note));
        }
        let summary = TaskSummary {
            task: self.tasks,
            outcome: status.outcome(),
            detail: (status != Status::Done).then(|| status.to_string()),
            files: self.ctx.changes.file_stats(),
            tests: self.registry.tests_status(),
            tools: self.task.tools.clone(),
            tokens: self.task.spend.values().map(|spend| spend.tokens).sum(),
            duration: started.elapsed(),
        };
        self.events.emit(LoopEvent::TaskFinished {
            status: status.clone(),
            summary: summary.clone(),
        });
        TaskResult { status, summary }
    }

    /// Runs the state machine of one task to its end.
    async fn work(&mut self) -> Status {
        let mut state = State::Plan;
        self.enter(state);
        loop {
            let outcome = self.run_state(state).await;
            match transition(state, outcome) {
                Step::Next(next) => {
                    self.events.emit(LoopEvent::Transition {
                        from: state,
                        to: next,
                    });
                    state = next;
                    self.enter(state);
                }
                Step::Finish(status) => {
                    self.events.emit(LoopEvent::Transition {
                        from: state,
                        to: State::Done,
                    });
                    return status;
                }
            }
        }
    }

    /// Names the project's test command for this task, when the project
    /// has one and the policy's allowlist permits it.
    fn find_test_command(&mut self) {
        let command = checks::likely_test_command(&self.config.cwd)
            .filter(|command| self.registry.command_refusal(&self.ctx, command).is_none());
        self.registry.set_test_command(
            command
                .as_deref()
                .and_then(|command| split_command(command).ok()),
        );
        self.task.test_command = command;
    }

    /// Gives every tool call of an interrupted turn a result, so the
    /// conversation the next task continues is one a provider accepts.
    fn answer_open_calls(&mut self) {
        let Some(Message::Assistant { tool_calls, .. }) = self.conversation.messages().last()
        else {
            return;
        };
        if tool_calls.is_empty() {
            return;
        }
        let results = tool_calls
            .iter()
            .map(|call| ToolResult {
                call_id: call.id.clone(),
                content: "not run: the task was stopped".to_owned(),
                is_error: true,
            })
            .collect();
        self.conversation.push(Message::ToolResults { results });
    }

    /// Records a state entry.
    fn enter(&mut self, state: State) {
        let visit = self.task.visits.entry(state).or_insert(0);
        *visit += 1;
        let visit = *visit;
        self.events.emit(LoopEvent::StateEntered { state, visit });
    }

    /// Appends to the conversation. User text (plan feedback) is redacted
    /// first; tool results were redacted by the registry.
    fn push_message(&mut self, message: Message) {
        let message = match message {
            Message::User { text } => Message::user(self.ctx.guard.redact(&text).text),
            other => other,
        };
        self.conversation.push(message);
    }

    /// Builds the system prompt for a state.
    fn system_prompt_for(&self, state: State, tools: &[ToolSpec]) -> String {
        let environment = self.environment();
        system_prompt(&PromptInputs {
            state,
            environment: Some(&environment),
            instructions: &self.instructions,
            tools,
            test_command: self.task.test_command.as_deref(),
            task: &self.task.request,
        })
    }

    /// Where the agent runs; how commands start is left out when the
    /// `shell` tool is not registered.
    fn environment(&self) -> PromptSection {
        let shell = self.registry.get(SHELL_TOOL).map(|_| shell::SHELL_FACT);
        prompts::environment_section(shell)
    }

    /// The model that works in a state: the planner while planning, the
    /// executor while building.
    fn model_for(&self, state: State) -> &LoopModel {
        match state {
            State::Build if self.task.planner_has_step => &self.models.planner,
            State::Build => &self.models.executor,
            State::Plan | State::Done => &self.models.planner,
        }
    }

    /// Pauses a build that is stuck and asks a person what happens next
    /// ([`escalation`]). The planner takes a step only on the answer that
    /// says so.
    ///
    /// # Returns
    ///
    /// The outcome that ends the task when the person stopped it.
    fn pause_if_stuck(&mut self) -> Option<StateOutcome> {
        let reason = self.task.failures.stuck()?;
        let step = lock_or_recover(&self.plan).as_ref().and_then(|plan| {
            plan.steps
                .iter()
                .find(|step| !step.done)
                .map(|step| step.text.clone())
        });
        let report = StuckReport {
            reason,
            step,
            last_failure: self.task.last_failure.clone(),
            executor: self.models.executor.name.clone(),
            planner: (!self.models.one_model).then(|| self.models.planner.name.clone()),
        };
        let decision = match self.gate.stuck(&report) {
            // There is no other model to hand the step to.
            StuckDecision::PlannerForStep if report.planner.is_none() => StuckDecision::KeepGoing,
            decision => decision,
        };
        self.task.failures.reset();
        self.task.planner_has_step = decision == StuckDecision::PlannerForStep;
        let model = self.model_for(State::Build).name.clone();
        self.events.emit(LoopEvent::StuckReviewed {
            report,
            decision,
            model,
        });
        (decision == StuckDecision::Stop).then_some(StateOutcome::Stop(IncompleteReason::Stuck))
    }

    /// Compacts the conversation when the next request would be too large
    /// for the model of `state`, which also writes the summary.
    async fn compact_if_needed(&mut self, state: State, system: &str) {
        let model = self.model_for(state);
        let context_window = model.context_window;
        if !self.conversation.needs_compaction(system, context_window) {
            return;
        }
        let max_chars = usize::try_from(context_window)
            .unwrap_or(usize::MAX)
            .saturating_mul(2);
        let provider = Arc::clone(&model.provider);
        let started = Instant::now();
        let cancel = self.ctx.cancel.clone();
        let result = tokio::select! {
            biased;
            () = cancel.cancelled() => return,
            result = self
                .conversation
                .compact(&*provider, &self.task.request, max_chars) => result,
        };
        match result {
            Ok(Some(compaction)) => {
                let model = self.model_for(state);
                self.events.emit(LoopEvent::Compacted {
                    dropped_messages: compaction.dropped_messages,
                    model: model.name.clone(),
                    role: model.role,
                    usage: compaction.usage,
                    latency_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                });
            }
            // The context is large but there are too few turns to compact.
            Ok(None) => {}
            Err(error) => self.warn(format!(
                "compaction failed; continuing uncompacted: {error}"
            )),
        }
    }

    /// Dispatches to the state's handler.
    async fn run_state(&mut self, state: State) -> StateOutcome {
        match state {
            State::Plan => self.run_plan().await,
            State::Build => self.run_build().await,
            State::Done => StateOutcome::Stop(IncompleteReason::Unexpected {
                detail: "the Done state was run".to_owned(),
            }),
        }
    }

    /// Plan: read, then answer, or write a plan and get it approved.
    ///
    /// A reply without a plan is the answer and ends the task. A plan in
    /// the wrong shape goes back to the model once with the exact reason;
    /// one that names a path the file boundary refuses or a command the
    /// allowlist refuses goes back with that reason. Only a plan that
    /// passes both is shown to the person.
    async fn run_plan(&mut self) -> StateOutcome {
        let tools = self.registry.phase(Phase::Plan).specs();
        let mut intro = None;
        let mut shape_returned = false;
        let mut check_returns = 0;
        loop {
            let text = match self
                .run_model_state(State::Plan, intro.take(), tools.clone())
                .await
            {
                ModelEnd::Finished(text) => text,
                ModelEnd::Interrupted(outcome) => return outcome,
            };
            let plan = match Plan::parse(&text) {
                Ok(None) => return StateOutcome::Answered,
                Ok(Some(plan)) => plan,
                Err(reason) if shape_returned => {
                    self.refuse_plan(&reason);
                    return StateOutcome::Stop(IncompleteReason::Unexpected {
                        detail: format!(
                            "the model did not write a plan in the required shape: {reason}"
                        ),
                    });
                }
                Err(reason) => {
                    self.refuse_plan(&reason);
                    shape_returned = true;
                    intro = Some(format!(
                        "Your plan cannot be used: {reason}. Write the whole plan again in exactly the required shape."
                    ));
                    continue;
                }
            };
            if let Some(reason) = self.plan_refusal(&plan) {
                self.refuse_plan(&reason);
                if check_returns >= MAX_PLAN_CHECK_RETURNS {
                    return StateOutcome::Stop(IncompleteReason::Unexpected {
                        detail: format!("the model's plan cannot be carried out: {reason}"),
                    });
                }
                check_returns += 1;
                intro = Some(format!(
                    "Your plan cannot be carried out: {reason}. Write the whole plan again without it."
                ));
                continue;
            }
            shape_returned = false;
            check_returns = 0;
            let plan = self.as_shown(plan);
            *lock_or_recover(&self.plan) = Some(plan.clone());
            self.events
                .emit(LoopEvent::PlanUpdated { plan: plan.clone() });
            self.task.approved_plan.clone_from(&text);
            self.events.emit(LoopEvent::PlanProposed {
                text,
                plan: plan.clone(),
            });
            let decision = self.gate.review(&plan);
            self.events.emit(LoopEvent::PlanReviewed {
                decision: decision.clone(),
            });
            match decision {
                PlanDecision::Approve => {
                    self.registry.approve_plan(ApprovedPlan::new(
                        &workspace::canonical(&self.ctx.cwd),
                        &plan.file_paths(),
                        plan.commands
                            .iter()
                            .map(|command| command.argv.clone())
                            .collect(),
                    ));
                    return StateOutcome::Finished;
                }
                PlanDecision::Revise(feedback) => {
                    intro = Some(format!(
                        "The user wants the plan revised:\n{feedback}\n\nEnd your turn with the full revised plan."
                    ));
                }
                PlanDecision::Abort => return StateOutcome::Stop(IncompleteReason::PlanRejected),
            }
        }
    }

    /// Reports a plan that went back to the model without being shown.
    fn refuse_plan(&self, reason: &str) {
        self.events.emit(LoopEvent::Refused {
            what: "the model's plan, before it was shown to anyone".to_owned(),
            reason: reason.to_owned(),
        });
    }

    /// The plan with every file written the way the person is shown it:
    /// resolved, from the project root; see [`ToolContext::plan_path`].
    fn as_shown(&self, mut plan: Plan) -> Plan {
        for file in &mut plan.files {
            if let Ok(shown) = self.ctx.plan_path(&file.path) {
                file.path = shown;
            }
        }
        plan
    }

    /// Why a plan cannot be carried out, if it cannot: it names a file
    /// the file boundary refuses for a write or reaches through a link,
    /// or a command the policy's allowlist refuses.
    fn plan_refusal(&self, plan: &Plan) -> Option<String> {
        let file = plan.files.iter().find_map(|file| {
            self.ctx
                .path_refusal(&file.path, true)
                .map(|blocked| blocked.reason)
                .or_else(|| self.ctx.plan_path(&file.path).err())
                .map(|reason| format!("`## Files` names {}: {reason}", file.path.escape_debug()))
        });
        file.or_else(|| {
            plan.commands.iter().find_map(|command| {
                self.registry
                    .command_refusal(&self.ctx, &command.text)
                    .map(|reason| format!("`## Commands` names `{}`: {reason}", command.text))
            })
        })
    }

    /// Build: the executor carries out the approved plan, in a
    /// conversation of its own that starts from the plan and the files it
    /// names ([`handover`]). The planner's conversation is set aside and
    /// comes back when the task ends.
    async fn run_build(&mut self) -> StateOutcome {
        let tools = self.registry.phase(Phase::Build).specs();
        // Redacted like everything a model receives: the plan is the
        // planner's text, and a model can write a secret it has seen.
        let first = self.handover_message().await;
        let first = self.ctx.guard.redact(&first).text;
        let building = Conversation::starting_with(Message::user(first));
        self.planning = Some(std::mem::replace(&mut self.conversation, building));
        match self.run_model_state(State::Build, None, tools).await {
            ModelEnd::Finished(_) => StateOutcome::Finished,
            ModelEnd::Interrupted(outcome) => outcome,
        }
    }

    /// Reads the files the approved plan changes or deletes and writes
    /// the executor's first message. Each read goes through the one path
    /// every tool call takes, so the file boundary, the deny list and
    /// redaction apply. The reads are Anvil's, not a model's, so they are
    /// not reported as tool calls: the plan in the log names the files.
    async fn handover_message(&mut self) -> String {
        let plan = lock_or_recover(&self.plan).clone();
        let calls = plan.as_ref().map(handover::file_reads).unwrap_or_default();
        let tools = self.registry.phase(Phase::Build);
        let mut results = Vec::with_capacity(calls.len());
        for call in &calls {
            results.push(tools.execute(call, &self.ctx).await.result);
        }
        let files: Vec<(String, String)> = plan
            .iter()
            .flat_map(|plan| &plan.files)
            .filter(|file| file.action != FileAction::Create)
            .map(|file| file.path.clone())
            .zip(results.into_iter().map(|result| result.content))
            .collect();
        let window = usize::try_from(self.models.executor.context_window).unwrap_or(usize::MAX);
        handover::message(
            &self.task.approved_plan,
            &files,
            window.saturating_mul(handover::FILES_CHARS_PER_WINDOW_TOKEN),
        )
    }

    /// Runs the model's turns in `state` until it stops calling tools.
    async fn run_model_state(
        &mut self,
        state: State,
        intro: Option<String>,
        tools: Vec<ToolSpec>,
    ) -> ModelEnd {
        if let Some(intro) = intro {
            self.push_message(Message::user(intro));
        }
        let cancel = self.ctx.cancel.clone();
        let stopped = || ModelEnd::Interrupted(StateOutcome::Stop(IncompleteReason::Cancelled));
        loop {
            if let Some(reason) = self.budget_exceeded(state) {
                return ModelEnd::Interrupted(StateOutcome::Stop(reason));
            }
            // Lets a stop that is already asked for be seen before the
            // next request is made.
            tokio::task::yield_now().await;
            if cancel.is_cancelled() {
                return stopped();
            }
            let system = self.system_prompt_for(state, &tools);
            self.compact_if_needed(state, &system).await;
            if cancel.is_cancelled() {
                return stopped();
            }
            let request_len = self.conversation.messages().len();
            let request = CompletionRequest {
                system,
                messages: self.conversation.messages().to_vec(),
                tools: tools.clone(),
                max_output_tokens: None,
            };
            let provider = Arc::clone(&self.model_for(state).provider);
            let turn = tokio::select! {
                biased;
                () = cancel.cancelled() => return stopped(),
                turn = complete_turn(&*provider, request, &self.events) => turn,
            };
            let turn = match turn {
                Ok(turn) => turn,
                Err(error) => return ModelEnd::Interrupted(self.provider_failure(error)),
            };
            self.record_turn(state, &turn);
            if let Some(usage) = turn.usage {
                self.conversation.record_usage(request_len, usage);
            }
            self.push_message(turn.message());
            if turn.tool_calls.is_empty() {
                return ModelEnd::Finished(turn.text);
            }
            let results = self.run_tools(phase_of(state), &turn.tool_calls).await;
            self.push_message(Message::ToolResults { results });
            if let Some(reason) = self.task.stop.take() {
                return ModelEnd::Interrupted(StateOutcome::Stop(reason));
            }
            if state == State::Build
                && !cancel.is_cancelled()
                && let Some(stopped) = self.pause_if_stuck()
            {
                return ModelEnd::Interrupted(stopped);
            }
            if cancel.is_cancelled() {
                return stopped();
            }
        }
    }

    /// Executes each call through the phase's tools and reports it. This
    /// is the one path a call takes, whether it runs alone or beside
    /// others, so a tool the phase does not have cannot run either way.
    ///
    /// Consecutive calls that a tool says may run together run
    /// concurrently, at most [`MAX_PARALLEL_CALLS`] at a time; every other
    /// call runs alone, in order. Results keep call order. When a command
    /// changed a file it must not touch, nothing further runs until the
    /// person answered, and nothing at all when the answer ends the task.
    /// When the task is being stopped, the calls in flight end and every
    /// later call is reported as not run. Each call is announced once and
    /// finished once, whichever of these happens.
    async fn run_tools(&mut self, phase: Phase, calls: &[ToolCall]) -> Vec<ToolResult> {
        let mut results = Vec::with_capacity(calls.len());
        let mut next = 0;
        while next < calls.len() {
            // Lets a stop that is already asked for be seen before the
            // next call starts.
            tokio::task::yield_now().await;
            if self.ctx.cancel.is_cancelled() {
                self.skip_calls(
                    &calls[next..],
                    "not run: the task was stopped",
                    &mut results,
                );
                break;
            }
            let tools = self.registry.phase(phase);
            let together = calls[next..]
                .iter()
                .take_while(|call| tools.runs_in_parallel(call))
                .count()
                .max(1);
            let batch = &calls[next..next + together];
            for call in batch {
                self.announce(call);
            }
            let executions: Vec<Execution> = {
                let ctx = &self.ctx;
                stream::iter(batch)
                    .map(|call| tools.execute(call, ctx))
                    .buffered(MAX_PARALLEL_CALLS)
                    .collect()
                    .await
            };
            next += together;
            let mut ended = false;
            for (call, execution) in batch.iter().zip(executions) {
                let violations = violations_of(&execution);
                results.push(self.finish_call(call, execution));
                ended |= !violations.is_empty() && self.task_ends_after(violations);
            }
            if ended {
                self.task.stop = Some(IncompleteReason::Violation);
                self.skip_calls(
                    &calls[next..],
                    "not run: a command changed a file it must not touch and the user ended the task",
                    &mut results,
                );
                break;
            }
        }
        results
    }

    /// Reports calls that will not run: each is announced and finished
    /// with `message` as its result.
    fn skip_calls(&mut self, calls: &[ToolCall], message: &str, results: &mut Vec<ToolResult>) {
        for call in calls {
            self.events
                .emit(LoopEvent::ToolStarted { call: call.clone() });
            let skipped = Execution::not_run(call, message);
            results.push(self.finish_call(call, skipped));
        }
    }

    /// Puts a command's violations to the person and reports the answer.
    ///
    /// # Returns
    ///
    /// `true` when the person ended the task.
    fn task_ends_after(&mut self, changes: Vec<CommandChange>) -> bool {
        let decision = self.gate.violation(&changes);
        self.events
            .emit(LoopEvent::ViolationReviewed { changes, decision });
        decision == ViolationDecision::End
    }

    /// Reports that a call is about to run.
    fn announce(&self, call: &ToolCall) {
        self.events
            .emit(LoopEvent::ToolStarted { call: call.clone() });
        if let Some(edit) = crate::tools::preview::proposed_edit(call, &self.ctx) {
            self.events.emit(edit);
        }
    }

    /// Books a finished call: the tool count, the finish event, and the
    /// plan when a step was ticked.
    fn finish_call(&mut self, call: &ToolCall, execution: Execution) -> ToolResult {
        *self.task.tools.entry(call.name.clone()).or_insert(0) += 1;
        for event in finished_events(call, &execution, &self.task.model_at_work) {
            self.events.emit(event);
        }
        if let Some(note) = &execution.note {
            self.events.emit(LoopEvent::Refused {
                what: "further runs of the test command in this task".to_owned(),
                reason: note.clone(),
            });
        }
        self.book_failure(&execution);
        if call.name == complete_step::COMPLETE_STEP
            && execution.outcome == ToolOutcome::Completed
            && let Some(plan) = lock_or_recover(&self.plan).clone()
        {
            // The step is done: the executor has the next one, and its
            // failures start at zero.
            self.task.failures.step_finished();
            self.task.planner_has_step = false;
            self.events.emit(LoopEvent::PlanUpdated { plan });
        }
        execution.result
    }

    /// Counts a finished call for [`AgentLoop::pause_if_stuck`]. A call a
    /// person declined is their decision, not a failure of the model.
    fn book_failure(&mut self, execution: &Execution) {
        if execution.outcome == ToolOutcome::DeclinedByUser {
            return;
        }
        let failed = execution.result.is_error;
        match execution.test_run {
            Some(passed) => self.task.failures.test_run(passed),
            None => self.task.failures.tool_call(failed),
        }
        if failed {
            let content = execution.result.content.as_str();
            let shown = crate::guard::unwrap_untrusted(content).unwrap_or(content);
            self.task.last_failure = preview(shown.trim_start());
        }
    }

    /// Adds a turn to the state's spend and reports it.
    fn record_turn(&mut self, state: State, turn: &Turn) {
        let spend = self.task.spend.entry(state).or_default();
        spend.turns += 1;
        spend.tokens = spend
            .tokens
            .saturating_add(turn.usage.map(|usage| usage.weighted()).unwrap_or(0));
        let model = self.model_for(state);
        let (model, role) = (model.name.clone(), model.role);
        self.task.model_at_work.clone_from(&model);
        self.events.emit(LoopEvent::TurnFinished {
            state,
            model,
            role,
            stop_reason: turn.stop_reason.clone(),
            usage: turn.usage,
            latency_ms: turn.latency_ms,
            retries: turn.retries,
        });
    }

    /// Whether the state has used its turn or token budget in this task.
    fn budget_exceeded(&self, state: State) -> Option<IncompleteReason> {
        let spend = self.task.spend.get(&state).copied().unwrap_or_default();
        let budget = state.budget(&self.config.limits);
        if spend.turns >= budget.max_turns {
            return Some(IncompleteReason::TurnBudget { state });
        }
        if spend.tokens >= budget.max_tokens {
            return Some(IncompleteReason::TokenBudget {
                state,
                used: spend.tokens,
                limit: budget.max_tokens,
            });
        }
        None
    }

    /// Maps a provider error to the outcome that ends the task, and
    /// reports a request Anvil itself refused to send.
    fn provider_failure(&self, error: ProviderError) -> StateOutcome {
        if let Some(detail) = error.refusal() {
            self.events.emit(LoopEvent::Refused {
                what: "a request to the model".to_owned(),
                reason: detail.to_owned(),
            });
        }
        match error {
            ProviderError::BudgetExceeded { used, limit } => {
                StateOutcome::Stop(IncompleteReason::SessionBudget { used, limit })
            }
            error => StateOutcome::ProviderFailed(error),
        }
    }

    /// Emits a warning event.
    fn warn(&self, message: String) {
        self.events.emit(LoopEvent::Warning(message));
    }
}

/// The tools a state has: the read tools while planning, every tool while
/// building.
fn phase_of(state: State) -> Phase {
    match state {
        State::Build => Phase::Build,
        State::Plan | State::Done => Phase::Plan,
    }
}

/// The changes of a finished call that are violations.
fn violations_of(execution: &Execution) -> Vec<CommandChange> {
    execution
        .command_changes
        .iter()
        .filter(|change| change.marker == Marker::Violation)
        .cloned()
        .collect()
}

/// The first line, cut to 120 characters.
fn preview(text: &str) -> String {
    excerpt(text.lines().next().unwrap_or(""), 120)
}

/// Cuts text to `max` characters with an ellipsis.
fn excerpt(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let cut: String = text.chars().take(max).collect();
    format!("{cut}...")
}

#[cfg(test)]
mod tests;
