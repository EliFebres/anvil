//! The agent loop: an explicit state machine from task to built change.
//!
//! [`AgentLoop::run`] drives [`state::transition`]: Plan, a person approves
//! the plan, Build. Each state runs model turns, the pure transition table
//! picks the next state, and every move is reported on the [`EventSink`].
//! One model does every job, compaction included. Nothing here prints and
//! nothing here writes a file: the plan and the conversation live in
//! memory, and the only things the loop changes on disk are the files the
//! model's tool calls write after a person agreed.

pub mod checks;
pub mod complete_step;
pub mod events;
pub mod gate;
pub mod plan;
pub mod prompts;
pub mod state;
pub mod turn;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use futures_util::{StreamExt, stream};

#[cfg(any(test, feature = "test-support"))]
pub use crate::test_support::ScriptedGate;
pub use complete_step::SharedPlan;
pub use events::{EventSink, EventTap, LoopEvent, file_change_events, finished_events};
pub use gate::{PlanDecision, PlanGate};
pub use prompts::{Instruction, PromptSection};
pub use state::{IncompleteReason, Limits, State, StateBudget, Status};

use self::prompts::{PromptInputs, system_prompt};
use self::state::{StateOutcome, Step, transition};
use self::turn::{Turn, complete_turn};
use crate::context::{Conversation, project_instruction};
use crate::provider::{
    CompletionRequest, Message, Provider, ProviderError, ToolCall, ToolResult, ToolSpec,
    lock_or_recover,
};
use crate::tools::{Access, Execution, ToolContext, ToolOutcome, ToolRegistry, shell};

/// Most tool calls of one model turn that run at the same time.
const MAX_PARALLEL_CALLS: usize = 4;

/// The tool whose presence puts the shell into the environment section.
const SHELL_TOOL: &str = shell::SHELL_TOOL_NAME;

/// Settings for one run.
#[derive(Debug, Clone)]
pub struct LoopConfig {
    /// What the user asked for.
    pub task: String,
    /// The project root.
    pub cwd: PathBuf,
    /// Budgets per state.
    pub limits: Limits,
    /// The model's context window in tokens; compaction runs at 80% of it.
    pub context_window: u32,
}

/// Turns and tokens spent in one state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Spend {
    /// Completions made.
    pub turns: u32,
    /// Tokens used, as the provider reported them.
    pub tokens: u64,
}

/// What [`AgentLoop::run`] returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopResult {
    /// How the run ended.
    pub status: Status,
    /// The summary text: status, spend, files written and the model's last
    /// message.
    pub summary: String,
    /// Spend per state.
    pub spend: BTreeMap<State, Spend>,
}

/// How a run of model turns in one state ended.
enum ModelEnd {
    /// The model ended its turn without tool calls; here is its text.
    Finished(String),
    /// Something stopped the state before the model finished.
    Interrupted(StateOutcome),
}

/// One run of the loop.
pub struct AgentLoop {
    config: LoopConfig,
    provider: Arc<dyn Provider>,
    registry: ToolRegistry,
    ctx: ToolContext,
    gate: Box<dyn PlanGate>,
    events: EventSink,
    /// The conversation the model works in.
    conversation: Conversation,
    /// The project's guidance file, read once and already wrapped as
    /// untrusted data.
    instructions: Vec<Instruction>,
    spend: BTreeMap<State, Spend>,
    visits: BTreeMap<State, u32>,
    /// Whether any tool call was declined or blocked.
    denial_seen: bool,
    /// Paths given to `write_file` and `edit_file`, for the summary.
    written: BTreeSet<String>,
    /// The plan, shared with the `complete_step` tool. In memory only.
    plan: SharedPlan,
    last_text: String,
}

impl AgentLoop {
    /// Prepares a run. Nothing happens until [`AgentLoop::run`].
    ///
    /// The task is redacted before anything sees it. The project's
    /// guidance file (`CLAUDE.md`, or `AGENTS.md` when there is none) is
    /// read once here, redacted and wrapped as untrusted data; a file that
    /// changes during the session does not change the prompt.
    ///
    /// # Arguments
    ///
    /// * `config` - Task, project root and budgets.
    /// * `provider` - The model.
    /// * `registry` - Tools and who is asked about them.
    /// * `ctx` - Where tools run.
    /// * `gate` - Plan approval.
    /// * `events` - Where events go.
    ///
    /// # Returns
    ///
    /// The loop.
    pub fn new(
        mut config: LoopConfig,
        provider: Arc<dyn Provider>,
        mut registry: ToolRegistry,
        ctx: ToolContext,
        gate: Box<dyn PlanGate>,
        events: EventSink,
    ) -> Self {
        // The task goes to the provider, so it is redacted once, before
        // anything sees it.
        config.task = ctx.guard.redact("user", &config.task).text;
        let plan: SharedPlan = Arc::new(Mutex::new(None));
        registry.register(Box::new(complete_step::CompleteStep::new(Arc::clone(
            &plan,
        ))));
        let instructions = project_instruction(&config.cwd)
            .map(|file| Instruction {
                text: ctx.guard.guard("instructions", &file.text).0,
                source: file.source,
            })
            .into_iter()
            .collect();
        Self {
            config,
            provider,
            registry,
            ctx,
            gate,
            events,
            conversation: Conversation::new(),
            instructions,
            spend: BTreeMap::new(),
            visits: BTreeMap::new(),
            denial_seen: false,
            written: BTreeSet::new(),
            plan,
            last_text: String::new(),
        }
    }

    /// Runs the state machine to completion.
    ///
    /// # Returns
    ///
    /// The result, with the summary.
    pub async fn run(mut self) -> LoopResult {
        if self.conversation.is_empty() {
            self.push_message(Message::user(self.config.task.clone()));
        }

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
                    return self.finish(status);
                }
            }
        }
    }

    /// Records a state entry.
    fn enter(&mut self, state: State) {
        let visit = self.visits.entry(state).or_insert(0);
        *visit += 1;
        let visit = *visit;
        self.events.emit(LoopEvent::StateEntered { state, visit });
    }

    /// Appends to the conversation. User text (the task, plan feedback) is
    /// redacted first; tool results were redacted by the registry.
    fn push_message(&mut self, message: Message) {
        let message = match message {
            Message::User { text } => Message::user(self.ctx.guard.redact("user", &text).text),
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
            task: &self.config.task,
        })
    }

    /// Where the agent runs; how commands start is left out when the
    /// `shell` tool is not registered.
    fn environment(&self) -> PromptSection {
        let shell = self.registry.get(SHELL_TOOL).map(|_| shell::SHELL_FACT);
        prompts::environment_section(shell)
    }

    /// Compacts the conversation when the next request would be too large.
    async fn compact_if_needed(&mut self, system: &str) {
        if !self
            .conversation
            .needs_compaction(system, self.config.context_window)
        {
            return;
        }
        let max_chars = usize::try_from(self.config.context_window)
            .unwrap_or(usize::MAX)
            .saturating_mul(2);
        let provider = Arc::clone(&self.provider);
        let result = self
            .conversation
            .compact(&*provider, &self.config.task, max_chars)
            .await;
        match result {
            Ok(Some(compaction)) => {
                self.events.emit(LoopEvent::Compacted {
                    dropped_messages: compaction.dropped_messages,
                    usage: compaction.usage,
                });
            }
            Ok(None) => tracing::debug!("context is large but there are too few turns to compact"),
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

    /// Plan: explore read-only, write the plan, get it approved.
    async fn run_plan(&mut self) -> StateOutcome {
        let tools = self.read_only_tools();
        let mut intro = None;
        loop {
            let text = match self
                .run_model_state(State::Plan, intro.take(), tools.clone())
                .await
            {
                ModelEnd::Finished(text) => text,
                ModelEnd::Interrupted(outcome) => return outcome,
            };
            let plan = extract_plan(&text);
            *lock_or_recover(&self.plan) = Some(plan.clone());
            self.events
                .emit(LoopEvent::PlanUpdated { plan: plan.clone() });
            match self.gate.review(&plan) {
                PlanDecision::Approve => return StateOutcome::Finished,
                PlanDecision::Revise(feedback) => {
                    intro = Some(format!(
                        "The user wants the plan revised:\n{feedback}\n\nEnd your turn with the full revised plan."
                    ));
                }
                PlanDecision::Abort => return StateOutcome::Stop(IncompleteReason::PlanRejected),
            }
        }
    }

    /// Build: implement the approved plan.
    async fn run_build(&mut self) -> StateOutcome {
        let intro = "The plan above was approved. Implement it now.".to_owned();
        match self
            .run_model_state(State::Build, Some(intro), self.all_tools())
            .await
        {
            ModelEnd::Finished(_) => StateOutcome::Finished,
            ModelEnd::Interrupted(outcome) => outcome,
        }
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
        loop {
            if let Some(reason) = self.budget_exceeded(state) {
                return ModelEnd::Interrupted(StateOutcome::Stop(reason));
            }
            let system = self.system_prompt_for(state, &tools);
            self.compact_if_needed(&system).await;
            let request_len = self.conversation.messages().len();
            let request = CompletionRequest {
                system,
                messages: self.conversation.messages().to_vec(),
                tools: tools.clone(),
                max_output_tokens: None,
            };
            let turn = match complete_turn(&*self.provider, request, &self.events).await {
                Ok(turn) => turn,
                Err(error) => return ModelEnd::Interrupted(self.provider_failure(error)),
            };
            self.record_turn(state, &turn);
            if let Some(usage) = turn.usage {
                self.conversation.record_usage(request_len, usage);
            }
            self.push_message(turn.message());
            self.last_text = turn.text.clone();
            if turn.tool_calls.is_empty() {
                return ModelEnd::Finished(turn.text);
            }
            let results = self.run_tools(state, &turn.tool_calls).await;
            self.push_message(Message::ToolResults { results });
        }
    }

    /// Executes each call through the registry and reports it.
    ///
    /// Consecutive calls that a tool says may run together run
    /// concurrently, at most [`MAX_PARALLEL_CALLS`] at a time; every other
    /// call runs alone, in order. Results keep call order.
    async fn run_tools(&mut self, state: State, calls: &[ToolCall]) -> Vec<ToolResult> {
        let mut results = Vec::with_capacity(calls.len());
        let mut next = 0;
        while next < calls.len() {
            let together = calls[next..]
                .iter()
                .take_while(|call| self.registry.runs_in_parallel(call))
                .count();
            if together < 2 {
                let call = &calls[next];
                self.announce(call);
                let execution = if state == State::Plan && self.registry.may_write(call) {
                    Execution::not_run(
                        call,
                        format!(
                            "`{}` may change files, so it is not available while planning; put this step in the plan instead",
                            call.name
                        ),
                    )
                } else {
                    self.registry.execute(call, &self.ctx).await
                };
                results.push(self.finish_call(call, execution));
                next += 1;
                continue;
            }
            let batch = &calls[next..next + together];
            for call in batch {
                self.announce(call);
            }
            let executions: Vec<Execution> = {
                let (registry, ctx) = (&self.registry, &self.ctx);
                stream::iter(batch)
                    .map(|call| registry.execute(call, ctx))
                    .buffered(MAX_PARALLEL_CALLS)
                    .collect()
                    .await
            };
            for (call, execution) in batch.iter().zip(executions) {
                results.push(self.finish_call(call, execution));
            }
            next += together;
        }
        results
    }

    /// Reports that a call is about to run.
    fn announce(&self, call: &ToolCall) {
        self.events
            .emit(LoopEvent::ToolStarted { call: call.clone() });
        if let Some(edit) = crate::tools::preview::proposed_edit(call, &self.ctx) {
            self.events.emit(edit);
        }
    }

    /// Books a finished call: denials, written files, the finish event,
    /// and the plan when a step was ticked.
    fn finish_call(&mut self, call: &ToolCall, execution: Execution) -> ToolResult {
        if execution.outcome.is_denial() {
            self.denial_seen = true;
        }
        if matches!(call.name.as_str(), "write_file" | "edit_file") {
            self.written.extend(file_paths(&call.arguments_json));
        }
        for event in finished_events(call, &execution) {
            self.events.emit(event);
        }
        if call.name == complete_step::COMPLETE_STEP
            && execution.outcome == ToolOutcome::Completed
            && let Some(plan) = lock_or_recover(&self.plan).clone()
        {
            self.events.emit(LoopEvent::PlanUpdated { plan });
        }
        execution.result
    }

    /// Adds a turn to the state's spend and reports it.
    fn record_turn(&mut self, state: State, turn: &Turn) {
        let spend = self.spend.entry(state).or_default();
        spend.turns += 1;
        spend.tokens = spend
            .tokens
            .saturating_add(turn.usage.map(|usage| usage.weighted()).unwrap_or(0));
        self.events.emit(LoopEvent::TurnFinished {
            state,
            stop_reason: turn.stop_reason.clone(),
            usage: turn.usage,
            latency_ms: turn.latency_ms,
            retries: turn.retries,
        });
    }

    /// Whether the state has used its turn or token budget.
    fn budget_exceeded(&self, state: State) -> Option<IncompleteReason> {
        let spend = self.spend.get(&state).copied().unwrap_or_default();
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

    /// Maps a provider error to the outcome that ends the run.
    fn provider_failure(&self, error: ProviderError) -> StateOutcome {
        match error {
            ProviderError::BudgetExceeded { used, limit } => {
                StateOutcome::Stop(IncompleteReason::SessionBudget { used, limit })
            }
            error => StateOutcome::ProviderFailed(error),
        }
    }

    /// Every registered tool.
    fn all_tools(&self) -> Vec<ToolSpec> {
        self.registry.specs()
    }

    /// Tools whose access is read-only.
    fn read_only_tools(&self) -> Vec<ToolSpec> {
        self.registry
            .specs()
            .into_iter()
            .filter(|spec| {
                self.registry
                    .get(&spec.name)
                    .is_some_and(|tool| tool.access() == Access::Read)
            })
            .collect()
    }

    /// Emits a warning event.
    fn warn(&self, message: String) {
        tracing::warn!("{message}");
        self.events.emit(LoopEvent::Warning(message));
    }

    /// Builds the summary and the result.
    fn finish(self, status: Status) -> LoopResult {
        let status = match status {
            Status::Incomplete { reason } if self.denial_seen => Status::Denied { reason },
            other => other,
        };
        let summary = self.summary(&status);
        self.events.emit(LoopEvent::Finished {
            status: status.clone(),
            summary: summary.clone(),
        });
        LoopResult {
            status,
            summary,
            spend: self.spend,
        }
    }

    /// Renders the summary.
    fn summary(&self, status: &Status) -> String {
        let mut text = format!(
            "# anvil session summary\n\nStatus: {status}\n\nTask: {}\n\n## Spend\n\n",
            self.config.task
        );
        for (state, spend) in &self.spend {
            text.push_str(&format!(
                "- {state}: {} turn(s), {} tokens\n",
                spend.turns, spend.tokens
            ));
        }
        if !self.written.is_empty() {
            text.push_str("\n## Files written\n\n");
            for path in &self.written {
                text.push_str(&format!("- {path}\n"));
            }
        }
        if !self.last_text.trim().is_empty() {
            text.push_str("\n## Last model message\n\n");
            text.push_str(&excerpt(&self.last_text, 2000));
            text.push('\n');
        }
        text
    }
}

/// Keeps the plan from the `# Plan` heading on, or the whole text.
fn extract_plan(text: &str) -> String {
    let start = text.find("# Plan").unwrap_or(0);
    let plan = text[start..].trim();
    if plan.is_empty() {
        "# Plan\n\n(the model produced no plan)".to_owned()
    } else {
        format!("{plan}\n")
    }
}

/// The file path a `write_file` or `edit_file` call names.
fn file_paths(arguments_json: &str) -> Vec<String> {
    let Ok(args) = serde_json::from_str::<serde_json::Value>(arguments_json) else {
        return Vec::new();
    };
    args.get("path")
        .and_then(|p| p.as_str())
        .map(str::to_owned)
        .into_iter()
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
