//! `anvil run`: one session from task to summary.
//!
//! A session is the loop of `anvil-core` with three things wired around
//! it: the full-screen UI that asks the person, the session log that
//! records what happened, and the gate that stops everything when the log
//! cannot be written.

use std::sync::Arc;

use anvil_core::agent::{
    AgentLoop, EventSink, EventTap, IncompleteReason, LoopEvent, LoopResult, PlanDecision,
    PlanGate, State, Status,
};
use anvil_core::provider::Provider;
use anvil_core::tools::{CallGate, PermissionObserver, PermissionPrompt};
use anyhow::bail;
use tokio::sync::mpsc;

use crate::audit::SessionAudit;
use crate::frontend::{Frontend, session_info};
use crate::tui::{Level, UiHandle, UiMsg, wait_cancel};
use crate::wiring::{Wiring, gated};

/// What a cancelled run reports as its summary and its status detail.
const CANCELLED: &str = "cancelled by the user";

/// Runs a task through the loop and returns the process exit code.
///
/// The model is built first, so a missing key stops the command before
/// anything is written; then the session log is opened, so a log that
/// cannot be written stops it before the first request.
///
/// # Arguments
///
/// * `wiring` - What the policy allows.
/// * `task` - The task.
///
/// # Returns
///
/// The exit code for the run's status.
///
/// # Errors
///
/// When the model, the session log or the front end cannot be set up, or
/// the log stopped the session.
pub async fn run_task(wiring: &Wiring, task: String) -> anyhow::Result<i32> {
    let provider = wiring.provider()?;
    let audit = open_log(wiring, &task)?;
    eprintln!("session log: {}", audit.path().display());
    let (frontend, events) = Frontend::start(session_info(wiring, State::Plan));
    let answers = Answers {
        prompt: frontend.prompt(),
        gate: frontend.gate(),
    };
    let agent = prepare(wiring, &audit, provider, task, answers, Some(events));
    let ui = frontend.ui();
    let result = drive(agent, Some(frontend.cancel_watch()), &ui, &audit).await;
    frontend.shutdown(true).await?;
    finish(&audit, &result)?;
    Ok(result.status.exit_code())
}

/// Opens the log of a new session and records its start and its task.
fn open_log(wiring: &Wiring, task: &str) -> anyhow::Result<Arc<SessionAudit>> {
    let id = ulid::Ulid::generate().to_string();
    let audit = Arc::new(SessionAudit::open(wiring, &id, chrono::Local::now())?);
    audit.start(wiring);
    audit.prompt(task);
    Ok(audit)
}

/// Records how the session ended, and fails when the log stopped it.
fn finish(audit: &SessionAudit, result: &LoopResult) -> anyhow::Result<()> {
    audit.end(&result.status);
    match audit.failure() {
        None => Ok(()),
        Some(detail) => bail!("the session stopped: its log cannot be written: {detail}"),
    }
}

/// Who answers for the person in a session: the UI's prompts in `anvil
/// run`, scripted answers in a test.
pub(crate) struct Answers {
    /// Answers the question before each file change and command.
    pub prompt: Box<dyn PermissionPrompt>,
    /// Approves, revises or rejects the plan.
    pub gate: Box<dyn PlanGate>,
}

/// Sends every loop event to the session log the moment it is emitted.
struct LogTap(Arc<SessionAudit>);

impl EventTap for LogTap {
    fn seen(&self, event: &LoopEvent) {
        self.0.event(event);
    }
}

/// A plan gate that records every answer in the session log.
struct LoggedGate {
    inner: Box<dyn PlanGate>,
    audit: Arc<SessionAudit>,
}

impl PlanGate for LoggedGate {
    fn review(&self, plan: &str) -> PlanDecision {
        let decision = self.inner.review(plan);
        self.audit.plan(&decision);
        decision
    }
}

/// Builds the loop of a session: the registry that asks through
/// `answers`, the logged plan gate, and the session log attached to every
/// place that acts: tools, the model and the event stream.
///
/// # Arguments
///
/// * `wiring` - What the policy allows.
/// * `audit` - The session log.
/// * `provider` - The model.
/// * `task` - The task.
/// * `answers` - Who answers the prompts and the plan.
/// * `events` - Where loop events go besides the log, if anywhere.
///
/// # Returns
///
/// The loop, ready to run.
fn prepare(
    wiring: &Wiring,
    audit: &Arc<SessionAudit>,
    provider: Arc<dyn Provider>,
    task: String,
    answers: Answers,
    events: Option<mpsc::UnboundedSender<LoopEvent>>,
) -> AgentLoop {
    let mut registry = wiring.registry(answers.prompt);
    registry.set_observer(Arc::clone(audit) as Arc<dyn PermissionObserver>);
    registry.set_gate(Arc::clone(audit) as Arc<dyn CallGate>);
    let provider = gated(provider, Arc::clone(audit) as Arc<dyn CallGate>);
    let sink = events
        .map_or_else(EventSink::discard, EventSink::new)
        .with_tap(Arc::new(LogTap(Arc::clone(audit))));
    AgentLoop::new(
        wiring.loop_config(task),
        provider,
        registry,
        wiring.tool_context(),
        Box::new(LoggedGate {
            inner: answers.gate,
            audit: Arc::clone(audit),
        }),
        sink,
    )
}

/// Runs one session the way [`run_task`] does, with a given model and
/// with `answers` in the person's place and no UI, so a test can drive
/// the loop `anvil run` wires without a terminal or a server.
///
/// # Arguments
///
/// * `wiring` - What the policy allows.
/// * `provider` - The model, usually a scripted one.
/// * `task` - The task.
/// * `answers` - The scripted prompt answers and plan decisions.
///
/// # Returns
///
/// How the loop ended, and the session's log file.
///
/// # Errors
///
/// When the session log cannot be opened, or stopped the session.
#[cfg(test)]
pub(crate) async fn run_scripted(
    wiring: &Wiring,
    provider: Arc<dyn Provider>,
    task: &str,
    answers: Answers,
) -> anyhow::Result<(LoopResult, std::path::PathBuf)> {
    let audit = open_log(wiring, task)?;
    let agent = prepare(wiring, &audit, provider, task.to_owned(), answers, None);
    let result = drive(agent, None, &UiHandle::discarding(), &audit).await;
    finish(&audit, &result)?;
    Ok((result, audit.path().to_path_buf()))
}

/// [`run_scripted`] over a session log the test built, so it can make a
/// write fail. Returns the result without failing on a stopped log.
#[cfg(test)]
pub(crate) async fn run_scripted_with_log(
    wiring: &Wiring,
    provider: Arc<dyn Provider>,
    task: &str,
    answers: Answers,
    audit: &Arc<SessionAudit>,
) -> LoopResult {
    audit.start(wiring);
    audit.prompt(task);
    let agent = prepare(wiring, audit, provider, task.to_owned(), answers, None);
    drive(agent, None, &UiHandle::discarding(), audit).await
}

/// Runs the loop until it ends, the user cancels it or the session log
/// fails. Dropping the loop mid-flight ends the model's stream and kills
/// any running command.
async fn drive(
    agent: AgentLoop,
    mut cancel: Option<tokio::sync::watch::Receiver<u64>>,
    ui: &UiHandle,
    audit: &SessionAudit,
) -> LoopResult {
    if let Some(cancel) = &mut cancel {
        cancel.mark_unchanged();
    }
    let stopped = |detail: String, summary: String| LoopResult {
        status: Status::Incomplete {
            reason: IncompleteReason::Unexpected { detail },
        },
        summary,
        spend: Default::default(),
    };
    let run = agent.run();
    tokio::pin!(run);
    tokio::select! {
        result = &mut run => result,
        reason = audit.stopped() => {
            ui.send(UiMsg::Busy(false));
            ui.notice(
                format!("stopped: the session log cannot be written: {reason}"),
                Level::Error,
            );
            stopped(
                format!("the session log cannot be written: {reason}"),
                String::new(),
            )
        }
        () = wait_cancel(cancel.as_mut()) => {
            ui.send(UiMsg::Busy(false));
            ui.notice(CANCELLED, Level::Warn);
            stopped(CANCELLED.to_owned(), CANCELLED.to_owned())
        }
    }
}
