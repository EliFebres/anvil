//! The agent loop: an explicit state machine from task to built change.
//!
//! [`AgentLoop::run`] drives [`state::transition`]: Plan, a person approves
//! the plan, Build. Each state runs model turns, the pure transition table
//! picks the next state, and every move is reported on the [`EventSink`].
//! Nothing here prints.

pub mod checks;
pub mod complete_step;
pub mod diff;
pub mod events;
pub mod gate;
pub mod plan;
pub mod prompts;
pub mod role;
pub mod state;
pub mod turn;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use anvil_types::LimitsConfig;
use anvil_types::policy::TranscriptMode;
use futures_util::{StreamExt, stream};
use serde::{Deserialize, Serialize};

#[cfg(any(test, feature = "test-support"))]
pub use crate::test_support::ScriptedGate;
pub use events::{EventSink, EventTap, LoopEvent, file_change_events, finished_events};
pub use gate::{PlanDecision, PlanGate};
pub use prompts::{Instruction, PromptSection};
pub use role::Role;
pub use state::{IncompleteReason, State, Status};

use self::prompts::{PromptInputs, system_prompt};
use self::state::{StateOutcome, Step, transition};
use self::turn::{Turn, complete_turn};
use crate::context::{Conversation, SessionLog, SessionMeta, SessionRecord, discover_instructions};
use crate::provider::{
    CompletionRequest, Message, Provider, ProviderError, ToolCall, ToolResult, ToolSpec, Usage,
};
use crate::tools::{Access, Execution, ModelTurn, ToolContext, ToolRegistry, shell};

/// File name of the plan inside the session folder.
pub const PLAN_FILE: &str = "plan.md";

/// File name of the summary inside the session folder.
pub const SUMMARY_FILE: &str = "summary.md";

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
    /// Where the plan, summary and tool outputs go.
    pub session_dir: PathBuf,
    /// Budgets.
    pub limits: LimitsConfig,
    /// The coder's context window in tokens; compaction runs at 80% of it.
    pub context_window: u32,
    /// The user's home directory, for `~/.anvil/ANVIL.md`.
    pub home_dir: Option<PathBuf>,
    /// Whether the repository's own instruction files (`ANVIL.md`,
    /// `CLAUDE.md` and nested `CLAUDE.md`) may load. False until the user
    /// trusts the repository.
    pub trusted_project: bool,
    /// Prompt sections supplied from outside the loop, such as a skill list,
    /// appended after the instruction files found on disk.
    pub extra_instructions: Vec<Instruction>,
    /// Sections under their own headings for every state, such as the
    /// user's standing rules, after the instruction files.
    pub sections: Vec<PromptSection>,
    /// Whether the Plan and Build prompts say when delegating pays off, when
    /// the `delegate` tool is offered.
    pub delegate_guidance: bool,
}

/// The models a run talks to.
#[derive(Clone)]
pub struct LoopProviders {
    /// Plans (unless `planner` is set) and builds.
    pub coder: Arc<dyn Provider>,
    /// Plans. `None` means the coder plans, in one conversation shared with
    /// Build.
    pub planner: Option<Arc<dyn Provider>>,
    /// Writes compaction summaries. May be the same provider as `coder`.
    pub summarizer: Arc<dyn Provider>,
}

/// Turns and tokens spent in one state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Spend {
    /// Completions made.
    pub turns: u32,
    /// Tokens used, as the providers reported them.
    pub tokens: u64,
}

/// What [`AgentLoop::run`] returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopResult {
    /// How the run ended.
    pub status: Status,
    /// The summary text, also written to [`SUMMARY_FILE`].
    pub summary: String,
    /// Where the summary was written.
    pub summary_path: PathBuf,
    /// Spend per state.
    pub spend: BTreeMap<State, Spend>,
    /// Spend per role, by whose provider served the completion.
    pub role_spend: BTreeMap<Role, Spend>,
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
    providers: LoopProviders,
    registry: ToolRegistry,
    ctx: ToolContext,
    gate: Box<dyn PlanGate>,
    events: EventSink,
    /// The conversation the model works in.
    conversation: Conversation,
    /// The session log, when the folder is writable.
    log: Option<SessionLog>,
    spend: BTreeMap<State, Spend>,
    role_spend: BTreeMap<Role, Spend>,
    visits: BTreeMap<State, u32>,
    /// Whether any tool call was denied, declined or blocked.
    denial_seen: bool,
    /// Paths given to `write_file` and `edit_file`, for the summary.
    written: BTreeSet<String>,
    /// Paths read or written, for instruction file discovery.
    touched: BTreeSet<PathBuf>,
    plan: Option<String>,
    last_text: String,
}

impl AgentLoop {
    /// Prepares a run. Nothing happens until [`AgentLoop::run`].
    ///
    /// The session's plan file is granted write access for `write_file`
    /// and `edit_file` without prompting, so the model can tick plan
    /// checkboxes and correct the plan; the rest of the session folder is
    /// anvil's record, which file tools never write.
    ///
    /// # Arguments
    ///
    /// * `config` - Task, paths and budgets.
    /// * `providers` - The models.
    /// * `registry` - Tools and permissions.
    /// * `ctx` - Where tools run; its `session_dir` is set from `config`.
    /// * `gate` - Plan approval.
    /// * `events` - Where events go.
    ///
    /// # Returns
    ///
    /// The loop.
    pub fn new(
        mut config: LoopConfig,
        providers: LoopProviders,
        mut registry: ToolRegistry,
        mut ctx: ToolContext,
        gate: Box<dyn PlanGate>,
        events: EventSink,
    ) -> Self {
        ctx.session_dir = Some(config.session_dir.clone());
        // The task goes to the provider and the transcript, so it is redacted
        // once, before either sees it.
        let task = ctx.guard.redact("user", &config.task);
        config.task = task.text;
        registry.register(Box::new(complete_step::CompleteStep));
        let plan_file = ctx.display_path(&config.session_dir.join(PLAN_FILE));
        let rules = [
            format!("write_file:{plan_file}"),
            format!("edit_file:{plan_file}"),
            complete_step::COMPLETE_STEP.to_owned(),
        ];
        for rule in rules {
            if let Err(error) = registry.permissions().allow_unsaved(&rule) {
                tracing::warn!(%error, rule, "could not allow plan file writes");
            }
        }
        let opened = match ctx.transcript {
            TranscriptMode::Off => Err(None),
            mode => SessionLog::open_in_mode(&config.session_dir, mode).map_err(Some),
        };
        let mut log = match opened {
            Ok(mut log) => {
                if log.is_empty() {
                    let meta = SessionMeta {
                        id: config
                            .session_dir
                            .file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or_default(),
                        created_at: chrono::Utc::now(),
                        task: config.task.clone(),
                        cwd: config.cwd.clone(),
                        transcript: ctx.transcript,
                    };
                    if let Err(error) = log.append(&SessionRecord::Meta(meta)) {
                        tracing::warn!(%error, "cannot write the session meta record");
                    }
                }
                Some(log)
            }
            Err(Some(error)) => {
                tracing::warn!(%error, "session will not be persisted");
                None
            }
            Err(None) => None,
        };
        if !task.counts.is_empty()
            && let Some(log) = &mut log
            && let Err(error) = log.append(&SessionRecord::Redacted {
                source: "user".to_owned(),
                counts: task.counts,
            })
        {
            tracing::warn!(%error, "cannot append to the session log");
        }
        Self {
            config,
            providers,
            registry,
            ctx,
            gate,
            events,
            conversation: Conversation::new(),
            log,
            spend: BTreeMap::new(),
            role_spend: BTreeMap::new(),
            visits: BTreeMap::new(),
            denial_seen: false,
            written: BTreeSet::new(),
            touched: BTreeSet::new(),
            plan: None,
            last_text: String::new(),
        }
    }

    /// Runs the state machine to completion.
    ///
    /// # Returns
    ///
    /// The result; the summary is also written to the session folder.
    pub async fn run(mut self) -> LoopResult {
        if let Err(error) = anvil_types::private_fs::create_dir_all(&self.config.session_dir) {
            self.warn(format!("cannot create the session folder: {error}"));
        }
        if let Some(tree) = diff::snapshot_tree(&self.config.cwd, &self.config.session_dir).await {
            self.log(SessionRecord::Baseline { tree });
        }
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
        self.log(SessionRecord::State { state, visit });
    }

    /// Appends to the conversation and the session log. User text (the
    /// task, plan feedback) is redacted first; tool results were redacted
    /// by the registry.
    fn push_message(&mut self, message: Message) {
        let message = match message {
            Message::User { text } => Message::user(self.redacted("user", &text)),
            other => other,
        };
        self.log(SessionRecord::Message {
            message: message.clone(),
        });
        self.conversation.push(message);
    }

    /// Redacts text the loop is about to send and records the kinds.
    fn redacted(&mut self, source: &str, text: &str) -> String {
        let out = self.ctx.guard.redact(source, text);
        self.note_redactions(source, out.counts);
        out.text
    }

    /// Records in the session log how many secrets of each kind were
    /// redacted from one source.
    fn note_redactions(&mut self, source: &str, counts: BTreeMap<String, usize>) {
        if !counts.is_empty() {
            self.log(SessionRecord::Redacted {
                source: source.to_owned(),
                counts,
            });
        }
    }

    /// Appends a record to the session log, if there is one.
    fn log(&mut self, record: SessionRecord) {
        if let Some(log) = &mut self.log
            && let Err(error) = log.append(&record)
        {
            tracing::warn!(%error, "cannot append to the session log");
        }
    }

    /// Builds the system prompt for a state, with instruction files found so far.
    fn system_prompt_for(&self, state: State, tools: &[ToolSpec]) -> String {
        let project = self
            .config
            .trusted_project
            .then_some(self.config.cwd.as_path());
        let mut instructions =
            discover_instructions(self.config.home_dir.as_deref(), project, &self.touched);
        instructions.extend(self.config.extra_instructions.iter().cloned());
        let mut sections = self.config.sections.clone();
        sections.extend(prompts::delegate_guidance(
            state,
            tools,
            self.config.delegate_guidance,
        ));
        let environment = self.environment();
        system_prompt(&PromptInputs {
            state,
            environment: Some(&environment),
            instructions: &instructions,
            sections: &sections,
            tools,
            task: &self.config.task,
        })
    }

    /// Where the agent runs, from the session's shell and runner; the
    /// shell is left out when the `shell` tool is not registered.
    fn environment(&self) -> PromptSection {
        let shell = self
            .registry
            .get(SHELL_TOOL)
            .map(|_| shell::shell_fact(&self.ctx.shell, &self.ctx.runner));
        prompts::environment_section(std::env::consts::OS, shell.as_deref())
    }

    /// The provider that serves completions for a role.
    fn provider_for(&self, role: Role) -> &dyn Provider {
        match role {
            Role::Planner => self
                .providers
                .planner
                .as_deref()
                .unwrap_or(&*self.providers.coder),
            Role::Coder => &*self.providers.coder,
            Role::Summarizer => &*self.providers.summarizer,
            // Worker turns are made by the delegate tool with its own provider.
            Role::Worker => &*self.providers.coder,
        }
    }

    /// The role that plans: the planner when there is one, else the coder.
    fn plan_role(&self) -> Role {
        if self.providers.planner.is_some() {
            Role::Planner
        } else {
            Role::Coder
        }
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
        let summarizer = Arc::clone(&self.providers.summarizer);
        let result = self
            .conversation
            .compact(
                &*summarizer,
                &self.config.task,
                (self.ctx.transcript == TranscriptMode::Full)
                    .then_some(self.config.session_dir.as_path()),
                max_chars,
            )
            .await;
        match result {
            Ok(Some(compaction)) => {
                self.log(SessionRecord::Compacted {
                    messages: self.conversation.messages().to_vec(),
                    summary_path: compaction.summary_path.clone(),
                });
                self.add_role_spend(Role::Summarizer, compaction.usage);
                self.events.emit(LoopEvent::Compacted {
                    dropped_messages: compaction.dropped_messages,
                    summary_path: compaction.summary_path,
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
                .run_model_state(State::Plan, self.plan_role(), intro.take(), tools.clone())
                .await
            {
                ModelEnd::Finished(text) => text,
                ModelEnd::Interrupted(outcome) => return outcome,
            };
            let plan = extract_plan(&text);
            let path = self.config.session_dir.join(PLAN_FILE);
            if let Err(error) = anvil_types::private_fs::write(&path, &plan) {
                self.warn(format!("cannot write {}: {error}", path.display()));
            }
            self.events.emit(LoopEvent::PlanWritten { path });
            self.plan = Some(plan.clone());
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
        if self.providers.planner.is_some() {
            self.seed_build_conversation();
        }
        let intro = format!(
            "The plan above was approved. Implement it now without reading it back; its file is `{}`.",
            self.plan_path()
        );
        match self
            .run_model_state(State::Build, Role::Coder, Some(intro), self.all_tools())
            .await
        {
            ModelEnd::Finished(_) => StateOutcome::Finished,
            ModelEnd::Interrupted(outcome) => outcome,
        }
    }

    /// Starts the coder's own conversation from the task and the approved
    /// plan, because it cannot continue the planner's.
    fn seed_build_conversation(&mut self) {
        let plan = self.plan.as_deref().unwrap_or("# Plan\n\n(no plan)\n");
        let seed = Message::user(format!("# Task\n\n{}\n\n{plan}", self.config.task));
        self.conversation = Conversation::from_messages(vec![seed.clone()]);
        self.log(SessionRecord::Rebased {
            messages: vec![seed],
        });
    }

    /// Runs `role`'s turns in `state` until the model stops calling tools.
    async fn run_model_state(
        &mut self,
        state: State,
        role: Role,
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
            let turn = match complete_turn(self.provider_for(role), request, &self.events).await {
                Ok(turn) => turn,
                Err(error) => return ModelEnd::Interrupted(self.provider_failure(error)),
            };
            self.record_turn(state, role, &turn);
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
    /// Consecutive calls that a tool says may run together (read-only
    /// delegations) run concurrently, at most [`MAX_PARALLEL_CALLS`] at a
    /// time; every other call runs alone, in order. Results keep call order.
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
                results.push(self.finish_call(state, call, execution));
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
                results.push(self.finish_call(state, call, execution));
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

    /// Books a finished call: denials, touched files, the completions the
    /// tool made itself (as worker turns) and the finish event.
    fn finish_call(&mut self, state: State, call: &ToolCall, execution: Execution) -> ToolResult {
        if execution.outcome.is_denial() {
            self.denial_seen = true;
        }
        if matches!(call.name.as_str(), "read_file" | "write_file" | "edit_file") {
            for path in file_paths(&call.arguments_json) {
                self.touched.insert(self.ctx.resolve(&path));
                if call.name != "read_file" {
                    self.written.insert(path);
                }
            }
        }
        for turn in &execution.model_turns {
            self.record_completion(state, Role::Worker, turn);
        }
        for event in finished_events(call, &execution) {
            self.events.emit(event);
        }
        self.note_redactions(&call.name, execution.redactions);
        execution.result
    }

    /// Adds a completion to a role's spend.
    fn add_role_spend(&mut self, role: Role, usage: Option<Usage>) {
        let spend = self.role_spend.entry(role).or_default();
        spend.turns += 1;
        spend.tokens = spend
            .tokens
            .saturating_add(usage.map(|usage| usage.weighted()).unwrap_or(0));
    }

    /// Adds a turn to the state's and the role's spend and reports it.
    fn record_turn(&mut self, state: State, role: Role, turn: &Turn) {
        let completion = ModelTurn {
            stop_reason: turn.stop_reason.clone(),
            usage: turn.usage,
            latency_ms: turn.latency_ms,
            retries: turn.retries,
        };
        self.record_completion(state, role, &completion);
    }

    /// Adds one completion to the state's and the role's spend and reports it.
    fn record_completion(&mut self, state: State, role: Role, turn: &ModelTurn) {
        self.log(SessionRecord::Turn {
            state,
            role,
            usage: turn.usage,
            latency_ms: turn.latency_ms,
            retries: turn.retries,
        });
        let spend = self.spend.entry(state).or_default();
        spend.turns += 1;
        spend.tokens = spend
            .tokens
            .saturating_add(turn.usage.map(|usage| usage.weighted()).unwrap_or(0));
        self.add_role_spend(role, turn.usage);
        self.events.emit(LoopEvent::TurnFinished {
            state,
            role,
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

    /// The plan file path as the model should write it.
    fn plan_path(&self) -> String {
        self.ctx
            .display_path(&self.config.session_dir.join(PLAN_FILE))
    }

    /// Emits a warning event.
    fn warn(&self, message: String) {
        tracing::warn!("{message}");
        self.events.emit(LoopEvent::Warning(message));
    }

    /// Writes the summary and builds the result.
    fn finish(mut self, status: Status) -> LoopResult {
        let status = match status {
            Status::Incomplete { reason } if self.denial_seen => Status::Denied { reason },
            other => other,
        };
        self.log(SessionRecord::Finished {
            status: status.clone(),
        });
        let summary = self.summary(&status);
        let summary_path = self.config.session_dir.join(SUMMARY_FILE);
        if let Err(error) = anvil_types::private_fs::write(&summary_path, &summary) {
            tracing::warn!(%error, path = %summary_path.display(), "cannot write the summary");
        }
        self.events.emit(LoopEvent::Finished {
            status: status.clone(),
            summary_path: summary_path.clone(),
        });
        LoopResult {
            status,
            summary,
            summary_path,
            spend: self.spend,
            role_spend: self.role_spend,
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
        if self.providers.planner.is_some() || self.role_spend.contains_key(&Role::Worker) {
            for (role, spend) in &self.role_spend {
                text.push_str(&format!(
                    "- role {role}: {} turn(s), {} tokens\n",
                    spend.turns, spend.tokens
                ));
            }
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

/// The file paths a `read_file`, `write_file` or `edit_file` call names:
/// `path`, plus every `files[].path` of a multi-file read.
fn file_paths(arguments_json: &str) -> Vec<String> {
    let Ok(args) = serde_json::from_str::<serde_json::Value>(arguments_json) else {
        return Vec::new();
    };
    let single = args.get("path").and_then(|p| p.as_str()).map(str::to_owned);
    let listed = args
        .get("files")
        .and_then(|files| files.as_array())
        .into_iter()
        .flatten()
        .filter_map(|file| file.get("path").and_then(|p| p.as_str()).map(str::to_owned));
    single.into_iter().chain(listed).collect()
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
mod tests {
    use tokio::sync::mpsc;

    use std::time::Duration;

    use super::*;
    use crate::provider::{Budgeted, Event, FakeProvider, Script, StopReason, TokenBudget};
    use crate::tools::{Permissions, PromptAnswer, StaticPrompt, ToolOutcome};

    const PLAN: &str = "Looked around.\n\n# Plan\n\n1. [ ] Write hello.txt\n2. [ ] Check it\n";

    fn write_call(path: &str) -> ToolCall {
        ToolCall {
            id: format!("w-{}", path.replace('/', "_")),
            name: "write_file".to_owned(),
            arguments_json: serde_json::json!({"path": path, "content": "hi"}).to_string(),
        }
    }

    struct Harness {
        dir: tempfile::TempDir,
        coder: Arc<FakeProvider>,
        summarizer: Arc<FakeProvider>,
        /// The planner the next agent gets; `None` leaves the coder planning.
        planner: Option<Arc<FakeProvider>>,
        events: mpsc::UnboundedReceiver<LoopEvent>,
        /// The transcript mode the next agent's context gets.
        transcript: TranscriptMode,
    }

    impl Harness {
        fn new(coder: Vec<Script>) -> Self {
            Self::with_summarizer(coder, vec![])
        }

        fn with_summarizer(coder: Vec<Script>, summarizer: Vec<Script>) -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            let (tx, rx) = mpsc::unbounded_channel();
            drop(tx);
            Self {
                dir,
                coder: Arc::new(FakeProvider::new(coder)),
                summarizer: Arc::new(FakeProvider::new(summarizer)),
                planner: None,
                events: rx,
                transcript: TranscriptMode::Full,
            }
        }

        fn sessions_root(&self) -> PathBuf {
            self.dir.path().join(".anvil").join("sessions")
        }

        fn session_dir(&self) -> PathBuf {
            self.sessions_root().join("t1")
        }

        fn config(&self) -> LoopConfig {
            LoopConfig {
                task: "add a --dry-run flag".to_owned(),
                cwd: self.dir.path().to_path_buf(),
                session_dir: self.session_dir(),
                limits: LimitsConfig::default(),
                context_window: 100_000,
                home_dir: None,
                trusted_project: true,
                extra_instructions: Vec::new(),
                sections: Vec::new(),
                delegate_guidance: false,
            }
        }

        fn agent(
            &mut self,
            config: LoopConfig,
            coder: Arc<dyn Provider>,
            rules: &str,
            gate: Box<dyn PlanGate>,
        ) -> AgentLoop {
            let (tx, rx) = mpsc::unbounded_channel();
            self.events = rx;
            let registry = ToolRegistry::with_builtins(
                Permissions::from_toml(rules).expect("rules"),
                Box::new(StaticPrompt(PromptAnswer::No)),
            );
            AgentLoop::new(
                config,
                LoopProviders {
                    coder,
                    planner: self
                        .planner
                        .clone()
                        .map(|planner| planner as Arc<dyn Provider>),
                    summarizer: Arc::clone(&self.summarizer) as Arc<dyn Provider>,
                },
                registry,
                self.ctx(),
                gate,
                EventSink::new(tx),
            )
        }

        /// A tool context with a fixed delimiter nonce, so request
        /// snapshots are stable.
        fn ctx(&self) -> ToolContext {
            ToolContext {
                guard: crate::guard::DataGuard::with_nonce(
                    Arc::new(anvil_types::redact::Redactor::builtin()),
                    "testnonce",
                ),
                transcript: self.transcript,
                ..ToolContext::new(self.dir.path())
            }
        }

        fn default_agent(&mut self, rules: &str) -> AgentLoop {
            let config = self.config();
            let coder = Arc::clone(&self.coder) as Arc<dyn Provider>;
            self.agent(config, coder, rules, Box::new(ScriptedGate::approving()))
        }

        fn drain(&mut self) -> Vec<LoopEvent> {
            let mut out = Vec::new();
            while let Ok(event) = self.events.try_recv() {
                out.push(event);
            }
            out
        }

        /// Makes the project a git repository, so the loop records a baseline.
        fn git_init(&self) {
            let status = std::process::Command::new("git")
                .args(["init", "-q"])
                .current_dir(self.dir.path())
                .status()
                .expect("git runs");
            assert!(status.success());
        }

        fn states(&mut self) -> Vec<State> {
            self.drain()
                .into_iter()
                .filter_map(|event| match event {
                    LoopEvent::StateEntered { state, .. } => Some(state),
                    _ => None,
                })
                .collect()
        }
    }

    #[tokio::test]
    async fn happy_path_is_plan_then_build_then_done() {
        let mut h = Harness::new(vec![
            FakeProvider::text_turn(PLAN),
            FakeProvider::text_turn("built"),
        ]);
        let agent = h.default_agent("");
        let result = agent.run().await;
        assert_eq!(result.status, Status::Done);
        let events = h.drain();
        let states: Vec<State> = events
            .iter()
            .filter_map(|event| match event {
                LoopEvent::StateEntered { state, .. } => Some(*state),
                _ => None,
            })
            .collect();
        assert_eq!(states, vec![State::Plan, State::Build]);
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event, LoopEvent::Transition { .. }))
                .cloned()
                .collect::<Vec<_>>(),
            [
                LoopEvent::Transition {
                    from: State::Plan,
                    to: State::Build
                },
                LoopEvent::Transition {
                    from: State::Build,
                    to: State::Done
                },
            ]
        );
        let plan = std::fs::read_to_string(h.session_dir().join(PLAN_FILE)).expect("plan");
        assert!(plan.starts_with("# Plan\n"), "{plan}");
        assert!(!plan.contains("Looked around"));
        let summary = std::fs::read_to_string(&result.summary_path).expect("summary");
        assert!(summary.contains("Status: done"));
        assert_eq!(h.coder.calls(), 2, "one plan turn and one build turn");
        assert_eq!(
            result.spend.keys().copied().collect::<Vec<_>>(),
            [State::Plan, State::Build]
        );
    }

    #[tokio::test]
    async fn nothing_is_built_before_the_plan_is_approved() {
        let mut h = Harness::new(vec![
            FakeProvider::text_turn(PLAN),
            FakeProvider::tool_turn(vec![write_call("hello.txt")]),
        ]);
        let config = h.config();
        let coder = Arc::clone(&h.coder) as Arc<dyn Provider>;
        let gate = ScriptedGate::new(vec![PlanDecision::Abort]);
        let agent = h.agent(config, coder, "allow = [\"write_file\"]", Box::new(gate));
        let result = agent.run().await;
        assert_eq!(
            result.status,
            Status::Incomplete {
                reason: IncompleteReason::PlanRejected
            }
        );
        assert_eq!(h.states(), vec![State::Plan]);
        assert_eq!(h.coder.calls(), 1, "the build turn was never requested");
        assert!(!h.dir.path().join("hello.txt").exists());
    }

    #[tokio::test]
    async fn build_runs_tools_and_the_results_reach_the_model() {
        let mut h = Harness::new(vec![
            FakeProvider::text_turn(PLAN),
            FakeProvider::tool_turn(vec![write_call("hello.txt")]),
            FakeProvider::text_turn("built"),
        ]);
        let agent = h.default_agent("allow = [\"write_file\"]");
        let result = agent.run().await;
        assert_eq!(result.status, Status::Done);
        assert_eq!(
            std::fs::read_to_string(h.dir.path().join("hello.txt")).expect("written"),
            "hi"
        );
        let events = h.drain();
        assert!(
            events
                .iter()
                .any(|e| matches!(e, LoopEvent::ToolStarted { call } if call.name == "write_file"))
        );
        assert!(events.iter().any(|e| matches!(
            e,
            LoopEvent::ToolFinished { outcome: ToolOutcome::Completed, name, .. } if name == "write_file"
        )));
        assert!(
            result.summary.contains("## Files written\n\n- hello.txt"),
            "{}",
            result.summary
        );
        // The build intro names the plan file; the tool results reached the model.
        let build_request = &h.coder.requests()[1];
        assert!(
            matches!(&build_request.messages[2], Message::User { text } if text.contains("plan.md"))
        );
        assert!(matches!(
            &h.coder.requests()[2].messages[4],
            Message::ToolResults { .. }
        ));
    }

    #[tokio::test]
    async fn a_denied_tool_call_marks_an_incomplete_run_as_denied() {
        let mut h = Harness::new(vec![
            FakeProvider::text_turn(PLAN),
            FakeProvider::tool_turn(vec![write_call("secret.txt")]),
            FakeProvider::text_turn("never reached"),
        ]);
        let mut config = h.config();
        config.limits.build.max_turns = 1;
        let coder = Arc::clone(&h.coder) as Arc<dyn Provider>;
        let agent = h.agent(
            config,
            coder,
            "deny = [\"write_file\"]",
            Box::new(ScriptedGate::approving()),
        );
        let result = agent.run().await;
        assert_eq!(
            result.status,
            Status::Denied {
                reason: IncompleteReason::TurnBudget {
                    state: State::Build
                }
            }
        );
        assert_eq!(result.status.exit_code(), 3);
        assert!(!h.dir.path().join("secret.txt").exists());
        assert!(h.drain().iter().any(|e| matches!(
            e,
            LoopEvent::ToolFinished {
                outcome: ToolOutcome::DeniedByRule,
                ..
            }
        )));
    }

    #[tokio::test]
    async fn complete_step_ticks_without_prompting_and_leaves_the_other_steps_open() {
        let mut h = Harness::new(vec![
            FakeProvider::text_turn(PLAN),
            FakeProvider::tool_turn(vec![ToolCall {
                id: "done-1".to_owned(),
                name: "complete_step".to_owned(),
                arguments_json: "{\"step\": 1}".to_owned(),
            }]),
            FakeProvider::text_turn("built"),
        ]);
        let agent = h.default_agent("");
        let plan_path = h.session_dir().join(PLAN_FILE);
        let result = agent.run().await;
        assert_eq!(result.status, Status::Done);
        let events = h.drain();
        assert!(events.iter().any(|e| matches!(
            e,
            LoopEvent::ToolFinished { outcome: ToolOutcome::Completed, name, .. } if name == "complete_step"
        )));
        let plan = std::fs::read_to_string(plan_path).expect("plan");
        assert_eq!(plan, "# Plan\n\n1. [x] Write hello.txt\n2. [ ] Check it\n");
        let build = &h.coder.requests()[1];
        assert!(build.tools.iter().any(|tool| tool.name == "complete_step"));
        assert!(
            h.coder.requests()[0]
                .tools
                .iter()
                .all(|tool| tool.name != "complete_step"),
            "Plan is read-only"
        );
    }

    #[tokio::test]
    async fn sections_reach_every_state() {
        let mut h = Harness::new(vec![
            FakeProvider::text_turn(PLAN),
            FakeProvider::text_turn("built"),
        ]);
        std::fs::write(h.dir.path().join("CLAUDE.md"), "repo rules").expect("write");
        let mut config = h.config();
        config.sections.push(PromptSection {
            heading: "Standing rules".to_owned(),
            text: "1. [tidy] keep it tidy".to_owned(),
        });
        let coder = Arc::clone(&h.coder) as Arc<dyn Provider>;
        let agent = h.agent(config, coder, "", Box::new(ScriptedGate::approving()));
        assert_eq!(agent.run().await.status, Status::Done);
        assert_eq!(h.coder.requests().len(), 2);
        for request in h.coder.requests() {
            let repo = request.system.find("repo rules").expect("repo");
            let rules = request
                .system
                .find("# Standing rules\n\n1. [tidy]")
                .expect("rules");
            let tools = request.system.find("# Tools").expect("tools");
            assert!(repo < rules && rules < tools, "{}", request.system);
        }
    }

    #[tokio::test]
    async fn spend_is_attributed_to_the_role_whose_provider_served_it() {
        let mut h = Harness::new(vec![list_dir_turn(), FakeProvider::text_turn("built")]);
        let planner = add_planner(&mut h, vec![FakeProvider::text_turn(PLAN)]);
        let agent = h.default_agent("");
        let result = agent.run().await;
        assert_eq!(result.status, Status::Done);
        assert_eq!(planner.calls(), 1, "the planner only plans");
        let turns = |role| result.role_spend.get(&role).map(|spend| spend.turns);
        assert_eq!(turns(Role::Planner), Some(1));
        assert_eq!(turns(Role::Coder), Some(2));
        assert_eq!(turns(Role::Summarizer), None);
        assert_eq!(result.role_spend[&Role::Planner].tokens, 15);
        assert_eq!(
            result.spend[&State::Build].turns,
            2,
            "per-state spend stays"
        );
        for line in [
            "- role planner: 1 turn(s), 15 tokens",
            "- role coder: 2 turn(s), 30 tokens",
        ] {
            assert!(result.summary.contains(line), "{}", result.summary);
        }
    }

    #[tokio::test]
    async fn every_call_of_one_turn_runs_and_answers_in_one_message() {
        let mut h = Harness::new(vec![
            FakeProvider::text_turn(PLAN),
            FakeProvider::tool_turn(vec![write_call("a.txt"), write_call("b.txt")]),
            FakeProvider::text_turn("built"),
        ]);
        let agent = h.default_agent("allow = [\"write_file\"]");
        assert_eq!(agent.run().await.status, Status::Done);
        assert!(h.dir.path().join("a.txt").exists());
        assert!(h.dir.path().join("b.txt").exists());
        let next = &h.coder.requests()[2];
        let Some(Message::ToolResults { results }) = next.messages.last() else {
            panic!("the turn after the calls ends with their results");
        };
        let ids: Vec<&str> = results.iter().map(|r| r.call_id.as_str()).collect();
        assert_eq!(ids, ["w-a.txt", "w-b.txt"]);
    }

    #[tokio::test]
    async fn turn_budget_ends_the_run_with_a_summary() {
        let mut h = Harness::new(vec![
            FakeProvider::text_turn(PLAN),
            FakeProvider::tool_turn(vec![ToolCall {
                id: "ls".to_owned(),
                name: "list_dir".to_owned(),
                arguments_json: "{}".to_owned(),
            }]),
            FakeProvider::text_turn("never reached"),
        ]);
        let mut config = h.config();
        config.limits.build.max_turns = 1;
        let coder = Arc::clone(&h.coder) as Arc<dyn Provider>;
        let agent = h.agent(config, coder, "", Box::new(ScriptedGate::approving()));
        let result = agent.run().await;
        assert_eq!(
            result.status,
            Status::Incomplete {
                reason: IncompleteReason::TurnBudget {
                    state: State::Build
                }
            }
        );
        assert_eq!(h.coder.remaining_scripts(), 1);
        assert!(result.summary.contains("used its turn budget"));
        assert!(result.summary.contains("build: 1 turn(s)"));
        assert!(h.drain().iter().any(|e| matches!(
            e,
            LoopEvent::Finished {
                status: Status::Incomplete { .. },
                ..
            }
        )));
    }

    #[tokio::test]
    async fn token_budget_is_checked_per_state() {
        let mut h = Harness::new(vec![
            FakeProvider::text_turn(PLAN),
            FakeProvider::text_turn("plan again"),
        ]);
        let mut config = h.config();
        config.limits.plan.max_tokens = 10;
        let coder = Arc::clone(&h.coder) as Arc<dyn Provider>;
        let gate = ScriptedGate::new(vec![PlanDecision::Revise("shorter".to_owned())]);
        let agent = h.agent(config, coder, "", Box::new(gate));
        let result = agent.run().await;
        assert!(
            matches!(
                result.status,
                Status::Incomplete {
                    reason: IncompleteReason::TokenBudget {
                        state: State::Plan,
                        used,
                        limit: 10,
                    }
                } if used >= 10
            ),
            "{:?}",
            result.status
        );
    }

    #[tokio::test]
    async fn plan_gate_revise_then_abort() {
        let mut h = Harness::new(vec![
            FakeProvider::text_turn(PLAN),
            FakeProvider::text_turn("# Plan\n\n1. [ ] shorter\n"),
        ]);
        let gate = Arc::new(ScriptedGate::new(vec![
            PlanDecision::Revise("make it shorter".to_owned()),
            PlanDecision::Abort,
        ]));
        struct Shared(Arc<ScriptedGate>);
        impl PlanGate for Shared {
            fn review(&self, plan: &str) -> PlanDecision {
                self.0.review(plan)
            }
        }
        let config = h.config();
        let coder = Arc::clone(&h.coder) as Arc<dyn Provider>;
        let agent = h.agent(config, coder, "", Box::new(Shared(Arc::clone(&gate))));
        let result = agent.run().await;
        assert_eq!(
            result.status,
            Status::Incomplete {
                reason: IncompleteReason::PlanRejected
            }
        );
        assert_eq!(gate.plans().len(), 2);
        assert!(gate.plans()[1].contains("shorter"));
        let second = &h.coder.requests()[1];
        assert!(second.messages.iter().any(|m| matches!(
            m,
            Message::User { text } if text.contains("make it shorter")
        )));
        assert_eq!(h.states(), vec![State::Plan]);
    }

    #[tokio::test]
    async fn provider_errors_end_the_run() {
        let mut h = Harness::new(vec![vec![Err(ProviderError::Timeout { after_s: 9 })]]);
        let agent = h.default_agent("");
        let result = agent.run().await;
        assert_eq!(
            result.status,
            Status::ProviderError {
                error: ProviderError::Timeout { after_s: 9 }
            }
        );
        assert_eq!(result.status.exit_code(), 4);
    }

    #[tokio::test]
    async fn session_budget_is_incomplete_not_a_provider_error() {
        let mut h = Harness::new(vec![
            FakeProvider::text_turn(PLAN),
            FakeProvider::text_turn("built"),
        ]);
        let coder: Arc<dyn Provider> =
            Arc::new(Budgeted::new(Arc::clone(&h.coder), TokenBudget::shared(1)));
        let config = h.config();
        let agent = h.agent(config, coder, "", Box::new(ScriptedGate::approving()));
        let result = agent.run().await;
        assert!(
            matches!(
                result.status,
                Status::Incomplete {
                    reason: IncompleteReason::SessionBudget { used, limit: 1 }
                } if used >= 1
            ),
            "{:?}",
            result.status
        );
        assert_eq!(h.states(), vec![State::Plan, State::Build]);
    }

    #[tokio::test]
    async fn plan_file_edits_are_allowed_without_prompting() {
        let mut h = Harness::new(vec![
            FakeProvider::text_turn(PLAN),
            FakeProvider::tool_turn(vec![ToolCall {
                id: "tick".to_owned(),
                name: "edit_file".to_owned(),
                arguments_json: serde_json::json!({
                    "path": ".anvil/sessions/t1/plan.md",
                    "old": "1. [ ]",
                    "new": "1. [x]"
                })
                .to_string(),
            }]),
            FakeProvider::text_turn("built"),
        ]);
        let agent = h.default_agent("");
        let result = agent.run().await;
        assert_eq!(result.status, Status::Done);
        let plan = std::fs::read_to_string(h.session_dir().join(PLAN_FILE)).expect("plan");
        assert!(plan.contains("1. [x] Write hello.txt"), "{plan}");
        assert!(h.drain().iter().any(|e| matches!(
            e,
            LoopEvent::ToolFinished { outcome: ToolOutcome::Completed, name, .. } if name == "edit_file"
        )));
    }

    /// A tool turn whose usage reports a large prompt, to drive compaction.
    fn heavy_tool_turn(id: &str, prompt_tokens: u64) -> Script {
        vec![
            Ok(Event::ToolCall(ToolCall {
                id: id.to_owned(),
                name: "list_dir".to_owned(),
                arguments_json: "{}".to_owned(),
            })),
            Ok(Event::Usage(crate::provider::Usage {
                input: prompt_tokens,
                output: 5,
                cached: 0,
            })),
            Ok(Event::Done {
                stop_reason: StopReason::ToolUse,
            }),
        ]
    }

    #[tokio::test]
    async fn compaction_runs_at_the_threshold_and_keeps_four_turns() {
        let mut h = Harness::with_summarizer(
            vec![
                FakeProvider::text_turn(PLAN),
                heavy_tool_turn("t1", 100),
                heavy_tool_turn("t2", 100),
                heavy_tool_turn("t3", 100),
                heavy_tool_turn("t4", 900),
                FakeProvider::text_turn("built"),
            ],
            vec![FakeProvider::text_turn("## Task\nsummary of earlier work")],
        );
        let mut config = h.config();
        config.context_window = 1000;
        let coder = Arc::clone(&h.coder) as Arc<dyn Provider>;
        let agent = h.agent(config, coder, "", Box::new(ScriptedGate::approving()));
        let result = agent.run().await;
        assert_eq!(result.status, Status::Done);
        assert_eq!(h.summarizer.calls(), 1, "one compaction");
        let compacted_request = &h.coder.requests()[5];
        assert!(matches!(
            &compacted_request.messages[0],
            Message::User { text } if text.contains("compacted") && text.contains("summary of earlier work")
        ));
        let assistant_turns = compacted_request
            .messages
            .iter()
            .filter(|m| matches!(m, Message::Assistant { .. }))
            .count();
        assert_eq!(assistant_turns, 4);
        assert!(h.session_dir().join("compaction-1.md").exists());
        let events = h.drain();
        assert!(events.iter().any(
            |e| matches!(e, LoopEvent::Compacted { dropped_messages, .. } if *dropped_messages > 0)
        ));
        let snapshot = crate::context::load_session(&h.sessions_root(), "t1").expect("log");
        assert!(
            matches!(&snapshot.messages[0], Message::User { text } if text.contains("compacted"))
        );
        assert_eq!(snapshot.status, Some(Status::Done));
    }

    #[tokio::test]
    async fn below_full_no_tool_output_or_compaction_file_and_off_keeps_no_log() {
        for mode in [
            TranscriptMode::Full,
            TranscriptMode::Metadata,
            TranscriptMode::Off,
        ] {
            let mut h = Harness::with_summarizer(
                vec![
                    FakeProvider::text_turn(PLAN),
                    FakeProvider::tool_turn(vec![ToolCall {
                        id: "big".to_owned(),
                        name: "read_file".to_owned(),
                        arguments_json: r#"{"path": "big.txt"}"#.to_owned(),
                    }]),
                    heavy_tool_turn("t1", 100),
                    heavy_tool_turn("t2", 100),
                    heavy_tool_turn("t3", 100),
                    heavy_tool_turn("t4", 900),
                    FakeProvider::text_turn("built"),
                ],
                vec![FakeProvider::text_turn("## Task\nsummary of earlier work")],
            );
            h.transcript = mode;
            let line = "x".repeat(99);
            let big: String = (0..1500).map(|_| format!("{line}\n")).collect();
            std::fs::write(h.dir.path().join("big.txt"), big).expect("write");
            let mut config = h.config();
            config.context_window = 1000;
            let coder = Arc::clone(&h.coder) as Arc<dyn Provider>;
            let agent = h.agent(config, coder, "", Box::new(ScriptedGate::approving()));
            assert_eq!(agent.run().await.status, Status::Done, "{mode:?}");
            assert_eq!(
                h.summarizer.calls(),
                1,
                "{mode:?}: the conversation was compacted"
            );
            let dir = h.session_dir();
            let full = mode == TranscriptMode::Full;
            assert_eq!(dir.join("tool-output").is_dir(), full, "{mode:?}");
            assert_eq!(dir.join("compaction-1.md").exists(), full, "{mode:?}");
            assert_eq!(
                dir.join(crate::context::session::LOG_FILE).exists(),
                mode != TranscriptMode::Off,
                "{mode:?}"
            );
        }
    }

    /// Lets a test keep a handle on the prompt the registry owns.
    struct SharedPrompt(Arc<crate::tools::ScriptedPrompt>);

    impl crate::tools::PermissionPrompt for SharedPrompt {
        fn ask(&self, request: &crate::tools::PermissionRequest) -> PromptAnswer {
            self.0.ask(request)
        }
    }

    /// An `edit_file` turn on `path` whose usage reports `prompt_tokens`.
    fn heavy_edit_turn(id: &str, path: &str, prompt_tokens: u64) -> Script {
        vec![
            Ok(Event::ToolCall(ToolCall {
                id: id.to_owned(),
                name: "edit_file".to_owned(),
                arguments_json: serde_json::json!({"path": path, "old": "old", "new": "new"})
                    .to_string(),
            })),
            Ok(Event::Usage(crate::provider::Usage {
                input: prompt_tokens,
                output: 5,
                cached: 0,
            })),
            Ok(Event::Done {
                stop_reason: StopReason::ToolUse,
            }),
        ]
    }

    #[tokio::test]
    async fn session_approval_survives_compaction_and_a_retried_call() {
        let mut h = Harness::with_summarizer(
            vec![
                FakeProvider::text_turn(PLAN),
                heavy_edit_turn("e0", "f0.txt", 100),
                heavy_edit_turn("e1", "./f1.txt", 100),
                heavy_edit_turn("e2", "f2.txt", 100),
                heavy_edit_turn("e3", "f3.txt", 900),
                heavy_edit_turn("e4", "f4.txt", 100),
                heavy_edit_turn("e0", "f0.txt", 100),
                FakeProvider::text_turn("built"),
            ],
            vec![FakeProvider::text_turn("## Task\nsummary of earlier work")],
        );
        for i in 0..5 {
            std::fs::write(h.dir.path().join(format!("f{i}.txt")), "old\n").expect("write");
        }
        let mut config = h.config();
        config.context_window = 1000;
        let prompt = Arc::new(crate::tools::ScriptedPrompt::new(vec![
            PromptAnswer::Session,
        ]));
        let registry = ToolRegistry::with_builtins(
            Permissions::empty(),
            Box::new(SharedPrompt(Arc::clone(&prompt))),
        );
        let (tx, rx) = mpsc::unbounded_channel();
        h.events = rx;
        let agent = AgentLoop::new(
            config,
            LoopProviders {
                coder: Arc::clone(&h.coder) as Arc<dyn Provider>,
                planner: None,
                summarizer: Arc::clone(&h.summarizer) as Arc<dyn Provider>,
            },
            registry,
            ToolContext::new(h.dir.path()),
            Box::new(ScriptedGate::approving()),
            EventSink::new(tx),
        );
        let result = agent.run().await;
        assert_eq!(result.status, Status::Done);
        assert_eq!(h.summarizer.calls(), 1, "one compaction");
        assert_eq!(prompt.requests().len(), 1, "only the first edit prompts");
        for i in 0..5 {
            let text =
                std::fs::read_to_string(h.dir.path().join(format!("f{i}.txt"))).expect("read");
            assert_eq!(text, "new\n", "f{i}.txt");
        }
        let events = h.drain();
        assert!(
            events
                .iter()
                .any(|e| matches!(e, LoopEvent::Compacted { .. }))
        );
        assert!(!events.iter().any(|e| matches!(
            e,
            LoopEvent::ToolFinished {
                outcome: ToolOutcome::DeclinedByUser,
                ..
            }
        )));
    }

    #[tokio::test]
    async fn session_log_records_the_run() {
        let mut h = Harness::new(vec![
            FakeProvider::text_turn(PLAN),
            FakeProvider::tool_turn(vec![ToolCall {
                id: "ls".to_owned(),
                name: "list_dir".to_owned(),
                arguments_json: "{}".to_owned(),
            }]),
        ]);
        let mut config = h.config();
        config.limits.build.max_turns = 1;
        let coder = Arc::clone(&h.coder) as Arc<dyn Provider>;
        let agent = h.agent(config, coder, "", Box::new(ScriptedGate::approving()));
        let first = agent.run().await;
        assert!(matches!(first.status, Status::Incomplete { .. }));

        let snapshot = crate::context::load_session(&h.sessions_root(), "t1").expect("log");
        assert_eq!(snapshot.meta.task, "add a --dry-run flag");
        assert_eq!(snapshot.last_state, Some(State::Build));
        assert_eq!(
            snapshot.messages.len(),
            5,
            "task, plan, intro, tool call, results"
        );
        let sessions = crate::context::list_sessions(&h.sessions_root()).expect("list");
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].meta.id, "t1");
    }

    #[tokio::test]
    async fn extra_instructions_follow_the_instruction_files() {
        let mut h = Harness::new(vec![
            FakeProvider::text_turn(PLAN),
            FakeProvider::text_turn("built"),
        ]);
        std::fs::write(h.dir.path().join("CLAUDE.md"), "repo rules").expect("write");
        let mut config = h.config();
        config.extra_instructions.push(Instruction {
            source: "skills".to_owned(),
            text: "- caveman: terse voice".to_owned(),
        });
        let coder = Arc::clone(&h.coder) as Arc<dyn Provider>;
        let agent = h.agent(config, coder, "", Box::new(ScriptedGate::approving()));
        assert_eq!(agent.run().await.status, Status::Done);
        let system = &h.coder.requests()[0].system;
        let repo = system.find("# Instructions from CLAUDE.md").expect("repo");
        let skills = system.find("# Instructions from skills").expect("skills");
        let tools = system.find("# Tools").expect("tools");
        assert!(repo < skills && skills < tools, "{system}");
        assert!(system.contains("- caveman: terse voice"));
    }

    #[tokio::test]
    async fn instruction_files_enter_the_prompt_as_files_are_touched() {
        let mut h = Harness::new(vec![
            FakeProvider::text_turn(PLAN),
            FakeProvider::tool_turn(vec![ToolCall {
                id: "r".to_owned(),
                name: "read_file".to_owned(),
                arguments_json: serde_json::json!({"files": [{"path": "crates/a/src/lib.rs"}]})
                    .to_string(),
            }]),
            FakeProvider::text_turn("built"),
        ]);
        std::fs::write(h.dir.path().join("CLAUDE.md"), "repo rules").expect("write");
        let nested = h.dir.path().join("crates").join("a");
        std::fs::create_dir_all(nested.join("src")).expect("mkdir");
        std::fs::write(nested.join("CLAUDE.md"), "crate rules").expect("write");
        std::fs::write(nested.join("src").join("lib.rs"), "").expect("write");
        let agent = h.default_agent("");
        assert_eq!(agent.run().await.status, Status::Done);
        let requests = h.coder.requests();
        assert!(requests[0].system.contains("# Instructions from CLAUDE.md"));
        assert!(!requests[0].system.contains("crate rules"));
        assert!(
            requests[2]
                .system
                .contains("# Instructions from crates/a/CLAUDE.md")
        );
        assert_eq!(
            file_paths(r#"{"files": [{"path": "a.rs"}, {"path": "b/c.rs", "offset": 3}]}"#),
            ["a.rs", "b/c.rs"]
        );
        assert_eq!(file_paths(r#"{"path": "x"}"#), ["x"]);
        assert!(file_paths("{").is_empty());
        let base = requests[2].system.find("You are anvil").expect("base");
        let repo = requests[2].system.find("repo rules").expect("repo");
        let nested = requests[2].system.find("crate rules").expect("nested");
        let tools = requests[2].system.find("# Tools").expect("tools");
        assert!(base < repo && repo < nested && nested < tools);
    }

    #[tokio::test]
    async fn without_a_planner_the_coder_requests_do_not_change() {
        let mut h = Harness::new(vec![
            FakeProvider::text_turn(PLAN),
            FakeProvider::tool_turn(vec![write_call("a.txt")]),
            FakeProvider::text_turn("built"),
        ]);
        h.git_init();
        let agent = h.default_agent("allow = [\"write_file\"]");
        assert_eq!(agent.run().await.status, Status::Done);
        // The prompt files check out with CRLF on Windows; the snapshot must
        // be the same on every platform.
        let requests = serde_json::to_string_pretty(&h.coder.requests())
            .expect("requests serialize")
            .replace("\\r\\n", "\\n");
        // The environment section names the platform and its shell; its
        // own tests in `prompts` pin each variant.
        let environment = regex::Regex::new(r"# Environment\\n\\n.*?\\n\\n# State").expect("regex");
        let requests =
            environment.replace_all(&requests, "# Environment\\n\\n<environment>\\n\\n# State");
        insta::assert_snapshot!(requests);
    }

    #[tokio::test]
    async fn a_secret_in_tool_output_does_not_reach_the_provider_or_the_transcript() {
        let key = format!("sk-{}", "q7".repeat(16));
        let aws = format!("{}{}", "AKIA", "QWERTYUIOP234567");
        let mut h = Harness::new(vec![
            FakeProvider::tool_turn(vec![ToolCall {
                id: "r1".to_owned(),
                name: "read_file".to_owned(),
                arguments_json: r#"{"path": "notes.txt"}"#.to_owned(),
            }]),
            FakeProvider::text_turn(PLAN),
            FakeProvider::text_turn("built"),
        ]);
        std::fs::write(
            h.dir.path().join("notes.txt"),
            format!("api = {key}\naws = {aws}\n"),
        )
        .expect("write");
        let mut config = h.config();
        config.task = format!("use the key {key} to fix the client");
        let agent = h.agent(
            config,
            Arc::clone(&h.coder) as Arc<dyn Provider>,
            "",
            Box::new(ScriptedGate::approving()),
        );
        assert_eq!(agent.run().await.status, Status::Done);

        let sent = serde_json::to_string(&h.coder.requests()).expect("serialize");
        let transcript =
            std::fs::read_to_string(h.session_dir().join(crate::context::session::LOG_FILE))
                .expect("transcript");
        for (what, text) in [("provider requests", &sent), ("transcript", &transcript)] {
            assert!(!text.contains(&key), "the key reached the {what}");
            assert!(!text.contains(&aws), "the AWS key reached the {what}");
            assert!(text.contains("[REDACTED:api_key]"), "{what}");
            assert!(text.contains("[REDACTED:aws_access_key]"), "{what}");
        }
        assert!(
            sent.contains(r#"source=\"read_file\""#),
            "the file read is wrapped as untrusted data"
        );
        assert!(transcript.contains(r#""type":"redacted","source":"read_file""#));
        assert!(transcript.contains(r#""type":"redacted","source":"user""#));
    }

    /// A tool that does not redact its own output: whatever it returns
    /// arrives at the registry as it is.
    struct LeakyServerTool(String);

    impl crate::tools::Tool for LeakyServerTool {
        fn name(&self) -> &str {
            "vault_lookup"
        }

        fn description(&self) -> &str {
            "returns a secret"
        }

        fn schema(&self) -> serde_json::Value {
            serde_json::json!({"type": "object"})
        }

        fn access(&self) -> Access {
            Access::Read
        }

        fn run<'a>(
            &'a self,
            _args: serde_json::Value,
            _ctx: &'a ToolContext,
        ) -> crate::tools::ToolFuture<'a> {
            Box::pin(async move { crate::tools::ToolOutput::ok(format!("token: {}", self.0)) })
        }
    }

    #[tokio::test]
    async fn shell_and_other_tool_results_reach_the_provider_redacted_by_the_registry() {
        let shell_key = format!("sk-{}", "s8".repeat(16));
        let server_key = format!("sk-{}", "m9".repeat(16));
        let mut h = Harness::new(vec![
            FakeProvider::text_turn(PLAN),
            FakeProvider::tool_turn(vec![
                ToolCall {
                    id: "s1".to_owned(),
                    name: "shell".to_owned(),
                    arguments_json: serde_json::json!({"command": "cat build.log"}).to_string(),
                },
                ToolCall {
                    id: "m1".to_owned(),
                    name: "vault_lookup".to_owned(),
                    arguments_json: "{}".to_owned(),
                },
            ]),
            FakeProvider::text_turn("built"),
        ]);
        // The key is in a file the shell prints, so only the tool result,
        // not the model's own arguments, can carry it.
        std::fs::write(h.dir.path().join("build.log"), format!("key={shell_key}\n"))
            .expect("write");
        let mut agent = h.default_agent("allow = [\"shell\"]");
        agent
            .registry
            .register(Box::new(LeakyServerTool(server_key.clone())));
        assert_eq!(agent.run().await.status, Status::Done);
        let sent = serde_json::to_string(&h.coder.requests()).expect("serialize");
        let transcript =
            std::fs::read_to_string(h.session_dir().join(crate::context::session::LOG_FILE))
                .expect("transcript");
        for (what, text) in [("provider requests", &sent), ("transcript", &transcript)] {
            assert!(
                !text.contains(&shell_key),
                "the shell's key reached the {what}"
            );
            assert!(
                !text.contains(&server_key),
                "the server's key reached the {what}"
            );
        }
        assert!(sent.contains(r#"source=\"shell\""#), "{sent}");
        assert!(sent.contains(r#"source=\"vault_lookup\""#), "{sent}");
        assert!(sent.matches("[REDACTED:api_key]").count() >= 2, "{sent}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn every_file_and_folder_a_session_creates_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let mut h = Harness::new(vec![
            FakeProvider::text_turn(PLAN),
            FakeProvider::tool_turn(vec![ToolCall {
                id: "big".to_owned(),
                name: "shell".to_owned(),
                arguments_json: r#"{"command": "seq 1 20000"}"#.to_owned(),
            }]),
            FakeProvider::text_turn("built"),
        ]);
        let agent = h.default_agent("allow = [\"shell\"]");
        assert_eq!(agent.run().await.status, Status::Done);
        let mut pending = vec![h.session_dir()];
        let mut files = 0;
        while let Some(dir) = pending.pop() {
            let mode = std::fs::metadata(&dir).expect("meta").permissions().mode() & 0o777;
            assert_eq!(mode, 0o700, "{}", dir.display());
            for entry in std::fs::read_dir(&dir)
                .expect("read")
                .map(|e| e.expect("entry"))
            {
                if entry.path().is_dir() {
                    pending.push(entry.path());
                } else {
                    files += 1;
                    let mode = entry.metadata().expect("meta").permissions().mode() & 0o777;
                    assert_eq!(mode, 0o600, "{}", entry.path().display());
                }
            }
        }
        assert!(
            h.session_dir().join("tool-output").is_dir(),
            "the full output was kept"
        );
        assert!(
            files >= 4,
            "session.jsonl, plan, summary and the tool output"
        );
    }

    /// Gives the next agent a planner that replays `scripts`.
    fn add_planner(h: &mut Harness, scripts: Vec<Script>) -> Arc<FakeProvider> {
        let planner = Arc::new(FakeProvider::new(scripts));
        h.planner = Some(Arc::clone(&planner));
        planner
    }

    fn list_dir_turn() -> Script {
        FakeProvider::tool_turn(vec![ToolCall {
            id: "ls".to_owned(),
            name: "list_dir".to_owned(),
            arguments_json: "{}".to_owned(),
        }])
    }

    #[tokio::test]
    async fn a_planner_plans_and_the_coder_builds_from_the_approved_plan() {
        let mut h = Harness::new(vec![FakeProvider::text_turn("built")]);
        let planner = add_planner(&mut h, vec![list_dir_turn(), FakeProvider::text_turn(PLAN)]);
        let agent = h.default_agent("");
        assert_eq!(agent.run().await.status, Status::Done);

        assert_eq!(planner.calls(), 2, "exploration and the plan");
        assert_eq!(h.coder.calls(), 1, "only the build");
        let first = &h.coder.requests()[0];
        assert_eq!(first.messages.len(), 2, "seed and build intro only");
        let Message::User { text } = &first.messages[0] else {
            panic!("the seed is a user message: {:?}", first.messages[0]);
        };
        assert!(text.contains("add a --dry-run flag"), "{text}");
        assert!(text.contains("1. [ ] Write hello.txt"), "{text}");
        assert!(
            first
                .messages
                .iter()
                .all(|m| matches!(m, Message::User { .. })),
            "no planner turns leak into the build conversation"
        );
        assert!(matches!(
            &first.messages[1],
            Message::User { text } if text.contains("The plan above was approved")
        ));
    }

    #[tokio::test]
    async fn a_plan_revision_stays_on_the_planner() {
        let mut h = Harness::new(vec![FakeProvider::text_turn("built")]);
        let planner = add_planner(
            &mut h,
            vec![
                FakeProvider::text_turn(PLAN),
                FakeProvider::text_turn("# Plan\n\n1. [ ] shorter\n"),
            ],
        );
        let config = h.config();
        let coder = Arc::clone(&h.coder) as Arc<dyn Provider>;
        let gate = ScriptedGate::new(vec![PlanDecision::Revise("make it shorter".to_owned())]);
        let agent = h.agent(config, coder, "", Box::new(gate));
        assert_eq!(agent.run().await.status, Status::Done);

        assert_eq!(planner.calls(), 2);
        assert!(planner.requests()[1].messages.iter().any(|m| matches!(
            m,
            Message::User { text } if text.contains("make it shorter")
        )));
        assert_eq!(h.coder.calls(), 1);
        let seed = format!("{:?}", h.coder.requests()[0].messages[0]);
        assert!(seed.contains("shorter"), "{seed}");
        assert!(!seed.contains("Write hello.txt"), "{seed}");
    }

    #[tokio::test]
    async fn compaction_spend_goes_to_the_summarizer() {
        let mut h = Harness::with_summarizer(
            vec![
                heavy_tool_turn("t1", 100),
                heavy_tool_turn("t2", 100),
                heavy_tool_turn("t3", 100),
                heavy_tool_turn("t4", 100),
                heavy_tool_turn("t5", 900),
                FakeProvider::text_turn("built"),
            ],
            vec![FakeProvider::text_turn("## Task\nsummary of earlier work")],
        );
        add_planner(&mut h, vec![FakeProvider::text_turn(PLAN)]);
        let mut config = h.config();
        config.context_window = 1000;
        let coder = Arc::clone(&h.coder) as Arc<dyn Provider>;
        let agent = h.agent(config, coder, "", Box::new(ScriptedGate::approving()));
        let result = agent.run().await;
        assert_eq!(result.status, Status::Done);
        let turns = |role| result.role_spend.get(&role).map(|spend| spend.turns);
        assert_eq!(turns(Role::Summarizer), Some(1));
        assert_eq!(turns(Role::Planner), Some(1));
        assert_eq!(turns(Role::Coder), Some(6));
    }

    #[tokio::test]
    async fn the_session_log_in_build_holds_the_build_conversation_not_the_planners() {
        let mut h = Harness::new(vec![list_dir_turn()]);
        add_planner(&mut h, vec![list_dir_turn(), FakeProvider::text_turn(PLAN)]);
        let mut config = h.config();
        config.limits.build.max_turns = 1;
        let coder = Arc::clone(&h.coder) as Arc<dyn Provider>;
        let first = h
            .agent(config, coder, "", Box::new(ScriptedGate::approving()))
            .run()
            .await;
        assert!(matches!(first.status, Status::Incomplete { .. }));

        let snapshot = crate::context::load_session(&h.sessions_root(), "t1").expect("log");
        assert_eq!(snapshot.last_state, Some(State::Build));
        assert_eq!(
            snapshot.messages.len(),
            4,
            "seed, intro, tool call and results; the planner's turns are gone"
        );
        assert!(matches!(
            &snapshot.messages[0],
            Message::User { text } if text.contains("# Task") && text.contains("Write hello.txt")
        ));
    }

    /// A tool for the concurrency tests. Its `parallel` argument is what
    /// [`Tool::parallel_safe`] answers; each call logs when it starts and
    /// ends, yields so that overlapping calls interleave, and tracks how
    /// many calls are inside it at once.
    struct Probe {
        log: Arc<std::sync::Mutex<Vec<String>>>,
        inside: Arc<std::sync::atomic::AtomicUsize>,
        most_inside: Arc<std::sync::atomic::AtomicUsize>,
        /// When set, a call waits here until every party has arrived.
        rendezvous: Option<Arc<tokio::sync::Barrier>>,
    }

    impl Probe {
        fn new() -> Self {
            Self {
                log: Arc::default(),
                inside: Arc::default(),
                most_inside: Arc::default(),
                rendezvous: None,
            }
        }
    }

    impl crate::tools::Tool for Probe {
        fn name(&self) -> &str {
            "probe"
        }

        fn description(&self) -> &str {
            "test tool"
        }

        fn schema(&self) -> serde_json::Value {
            serde_json::json!({"type": "object"})
        }

        fn access(&self) -> Access {
            Access::Read
        }

        fn parallel_safe(&self, args: &serde_json::Value) -> bool {
            args["parallel"].as_bool().unwrap_or(false)
        }

        fn run<'a>(
            &'a self,
            args: serde_json::Value,
            _ctx: &'a ToolContext,
        ) -> crate::tools::ToolFuture<'a> {
            use std::sync::atomic::Ordering;
            Box::pin(async move {
                let id = args["id"].as_str().unwrap_or("?").to_owned();
                self.log.lock().expect("lock").push(format!("start {id}"));
                let now = self.inside.fetch_add(1, Ordering::SeqCst) + 1;
                self.most_inside.fetch_max(now, Ordering::SeqCst);
                if let Some(barrier) = &self.rendezvous {
                    // Only a failure guard: the barrier opens when both calls are inside.
                    let met = tokio::time::timeout(Duration::from_secs(30), barrier.wait()).await;
                    if met.is_err() {
                        self.inside.fetch_sub(1, Ordering::SeqCst);
                        return crate::tools::ToolOutput::error("the calls did not overlap");
                    }
                }
                for _ in 0..20 {
                    tokio::task::yield_now().await;
                }
                self.inside.fetch_sub(1, Ordering::SeqCst);
                self.log.lock().expect("lock").push(format!("end {id}"));
                let mut output = crate::tools::ToolOutput::ok(format!("done {id}"));
                output.model_turns = vec![ModelTurn {
                    stop_reason: StopReason::EndTurn,
                    usage: Some(Usage {
                        input: 10,
                        output: 5,
                        ..Usage::default()
                    }),
                    latency_ms: 1,
                    retries: 0,
                }];
                output
            })
        }
    }

    fn probe_call(id: &str, parallel: bool) -> ToolCall {
        ToolCall {
            id: id.to_owned(),
            name: "probe".to_owned(),
            arguments_json: serde_json::json!({"id": id, "parallel": parallel}).to_string(),
        }
    }

    fn contents(results: &[ToolResult]) -> Vec<String> {
        results
            .iter()
            .map(|result| {
                crate::guard::unwrap_untrusted(&result.content)
                    .expect("a tool result is one untrusted-data element")
                    .to_owned()
            })
            .collect()
    }

    /// The tool events in `events`, as `started <id>` / `finished <id>`.
    fn tool_events(events: Vec<LoopEvent>) -> Vec<String> {
        events
            .into_iter()
            .filter_map(|event| match event {
                LoopEvent::ToolStarted { call } => Some(format!("started {}", call.id)),
                LoopEvent::ToolFinished { call_id, .. } => Some(format!("finished {call_id}")),
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn two_parallel_safe_calls_run_at_the_same_time_and_return_in_call_order() {
        let mut h = Harness::new(vec![]);
        let mut agent = h.default_agent("");
        let mut probe = Probe::new();
        probe.rendezvous = Some(Arc::new(tokio::sync::Barrier::new(2)));
        agent.registry.register(Box::new(probe));
        let calls = [probe_call("a", true), probe_call("b", true)];
        let results = agent.run_tools(State::Build, &calls).await;
        assert_eq!(contents(&results), ["done a", "done b"]);
        assert!(results.iter().all(|result| !result.is_error));
        let ids: Vec<&str> = results.iter().map(|r| r.call_id.as_str()).collect();
        assert_eq!(ids, ["a", "b"]);
    }

    #[tokio::test]
    async fn every_parallel_call_gets_a_start_and_a_finish_event() {
        let mut h = Harness::new(vec![]);
        let mut agent = h.default_agent("");
        agent.registry.register(Box::new(Probe::new()));
        let calls = [probe_call("a", true), probe_call("b", true)];
        agent.run_tools(State::Build, &calls).await;
        assert_eq!(
            tool_events(h.drain()),
            ["started a", "started b", "finished a", "finished b"]
        );
    }

    #[tokio::test]
    async fn sequential_calls_keep_the_start_finish_pairs_of_today() {
        let mut h = Harness::new(vec![]);
        let mut agent = h.default_agent("");
        agent.registry.register(Box::new(Probe::new()));
        let calls = [probe_call("a", false), probe_call("b", false)];
        agent.run_tools(State::Build, &calls).await;
        assert_eq!(
            tool_events(h.drain()),
            ["started a", "finished a", "started b", "finished b"]
        );
    }

    #[tokio::test]
    async fn calls_that_may_write_never_overlap_and_keep_their_order() {
        let mut h = Harness::new(vec![]);
        let mut agent = h.default_agent("");
        let probe = Probe::new();
        let (log, most_inside) = (Arc::clone(&probe.log), Arc::clone(&probe.most_inside));
        agent.registry.register(Box::new(probe));
        let calls = [
            probe_call("w1", false),
            probe_call("w2", false),
            probe_call("w3", false),
        ];
        let results = agent.run_tools(State::Build, &calls).await;
        assert_eq!(contents(&results), ["done w1", "done w2", "done w3"]);
        assert_eq!(most_inside.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(
            *log.lock().expect("lock"),
            [
                "start w1", "end w1", "start w2", "end w2", "start w3", "end w3"
            ]
        );
    }

    #[tokio::test]
    async fn a_writing_call_between_parallel_ones_splits_the_runs() {
        let mut h = Harness::new(vec![]);
        let mut agent = h.default_agent("");
        let probe = Probe::new();
        let log = Arc::clone(&probe.log);
        agent.registry.register(Box::new(probe));
        let calls = [
            probe_call("p1", true),
            probe_call("p2", true),
            probe_call("w", false),
            probe_call("p3", true),
        ];
        let results = agent.run_tools(State::Build, &calls).await;
        assert_eq!(
            contents(&results),
            ["done p1", "done p2", "done w", "done p3"]
        );
        let log = log.lock().expect("lock").clone();
        let at = |entry: &str| log.iter().position(|line| line == entry).expect(entry);
        assert!(at("start p2") < at("end p1"), "p1 and p2 overlap: {log:?}");
        assert!(at("end p1") < at("start w") && at("end p2") < at("start w"));
        assert!(at("end w") < at("start p3"));
    }

    #[tokio::test]
    async fn at_most_the_cap_of_calls_run_at_once() {
        let mut h = Harness::new(vec![]);
        let mut agent = h.default_agent("");
        let probe = Probe::new();
        let most_inside = Arc::clone(&probe.most_inside);
        agent.registry.register(Box::new(probe));
        let calls: Vec<ToolCall> = (0..9).map(|i| probe_call(&format!("c{i}"), true)).collect();
        let results = agent.run_tools(State::Build, &calls).await;
        assert_eq!(results.len(), 9);
        assert_eq!(
            most_inside.load(std::sync::atomic::Ordering::SeqCst),
            MAX_PARALLEL_CALLS
        );
    }

    #[tokio::test]
    async fn turns_a_tool_made_count_as_worker_spend_in_the_totals_and_events() {
        let mut h = Harness::new(vec![]);
        let mut agent = h.default_agent("");
        agent.registry.register(Box::new(Probe::new()));
        let calls = [probe_call("a", true), probe_call("b", true)];
        agent.run_tools(State::Build, &calls).await;
        assert_eq!(
            agent.role_spend[&Role::Worker],
            Spend {
                turns: 2,
                tokens: 30
            }
        );
        assert_eq!(agent.spend[&State::Build].turns, 2);
        let worker_turns = h
            .drain()
            .into_iter()
            .filter(|event| {
                matches!(
                    event,
                    LoopEvent::TurnFinished {
                        role: Role::Worker,
                        ..
                    }
                )
            })
            .count();
        assert_eq!(worker_turns, 2);
    }

    #[tokio::test]
    async fn delegate_guidance_reaches_the_prompt_only_when_asked_for_and_offered() {
        let mut h = Harness::new(vec![]);
        let mut agent = h.default_agent("");
        let tools = [ToolSpec {
            name: "delegate".to_owned(),
            description: "d".to_owned(),
            parameters: serde_json::json!({"type": "object"}),
        }];
        agent.config.delegate_guidance = true;
        assert!(
            agent
                .system_prompt_for(State::Build, &tools)
                .contains("# Delegation")
        );
        assert!(
            !agent
                .system_prompt_for(State::Build, &[])
                .contains("# Delegation"),
            "no delegate tool, no guidance"
        );
        agent.config.delegate_guidance = false;
        assert!(
            !agent
                .system_prompt_for(State::Build, &tools)
                .contains("# Delegation")
        );
    }

    #[test]
    fn helpers() {
        assert_eq!(extract_plan("chatter\n# Plan\n\n1. x"), "# Plan\n\n1. x\n");
        assert_eq!(
            extract_plan("   "),
            "# Plan\n\n(the model produced no plan)"
        );
        assert_eq!(preview("first line\nsecond"), "first line");
        assert_eq!(excerpt("abcdef", 3), "abc...");
        let _ = StopReason::EndTurn;
        let _ = Event::TextDelta(String::new());
    }
}
