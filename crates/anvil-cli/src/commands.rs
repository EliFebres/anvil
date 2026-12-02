//! `anvil run`: one session, in which a person sends requests and each
//! request is one task.
//!
//! A session is the loop of `anvil-core` with three things wired around
//! it: the full-screen UI that asks the person, the session log that
//! records what happened, and the gate that stops everything when the log
//! cannot be written. [`serve`] owns the request loop: wait for a request,
//! run it as one task (plan, approval, build, finish summary), wait again.
//! `/undo` is handled here too, between tasks; it is the person's own
//! action and never reaches the model.

use std::sync::Arc;

use anvil_core::agent::{
    AgentLoop, EventSink, EventTap, Interrupt, LoopEvent, PlanGate, TaskResult,
};
use anvil_core::provider::Provider;
use anvil_core::tools::{
    CallGate, Conflict, PermissionObserver, PermissionPrompt, ToolContext, UndoReport, UndoStack,
};
use anyhow::bail;
use tokio::sync::{mpsc, watch};

use crate::audit::SessionAudit;
use crate::frontend::{Frontend, session_info};
use crate::tui::{Level, UiHandle, UiMsg, UserInput, wait_cancel};
use crate::wiring::{Wiring, gated};

/// Runs a session until the person leaves, and returns the process exit
/// code.
///
/// The model is built first, so a missing key stops the command before
/// anything is written; then the session log is opened, so a log that
/// cannot be written stops it before the first request.
///
/// # Arguments
///
/// * `wiring` - What the policy allows.
/// * `first` - A request given on the command line, run as the first task.
///
/// # Returns
///
/// 0 when the session ended because the person left.
///
/// # Errors
///
/// When the model, the session log or the front end cannot be set up, or
/// the log stopped the session.
pub async fn run_session(wiring: &Wiring, first: Option<String>) -> anyhow::Result<i32> {
    let provider = wiring.provider()?;
    let audit = open_log(wiring)?;
    audit.start(wiring);
    eprintln!("session log: {}", audit.path().display());
    let (frontend, events, mut inputs) = Frontend::start(session_info(wiring));
    let answers = Answers {
        prompt: frontend.prompt(),
        gate: frontend.gate(),
        overwrite: frontend.overwrite(),
    };
    let mut session = Session::new(wiring, &audit, provider, answers, Some(events));
    if let Some(first) = first {
        frontend.ui().send(UiMsg::Submitted(first.clone()));
        session.queue(UserInput::Request(first));
    }
    let ui = frontend.ui();
    let served = serve(
        &mut session,
        &mut inputs,
        Some(frontend.cancel_watch()),
        &ui,
        &audit,
    )
    .await;
    // The UI ends once the loop's event sender is gone.
    drop(session);
    frontend.shutdown(audit.failure().is_some()).await?;
    finish(&audit, &served)?;
    Ok(0)
}

/// Opens the log of a new session.
fn open_log(wiring: &Wiring) -> anyhow::Result<Arc<SessionAudit>> {
    let id = ulid::Ulid::generate().to_string();
    Ok(Arc::new(SessionAudit::open(
        wiring,
        &id,
        chrono::Local::now(),
    )?))
}

/// Records how the session ended, and fails when the log stopped it.
fn finish(audit: &SessionAudit, served: &Served) -> anyhow::Result<()> {
    audit.end(served.tasks.last().map(|task| &task.status));
    match audit.failure() {
        None => Ok(()),
        Some(detail) => bail!("the session stopped: its log cannot be written: {detail}"),
    }
}

/// Who answers for the person in a session: the UI's prompts in `anvil
/// run`, scripted answers in a test.
pub(crate) struct Answers {
    /// Answers the question about a file change or a command.
    pub prompt: Box<dyn PermissionPrompt>,
    /// Approves, sends back or rejects each plan, and decides after a
    /// violation.
    pub gate: Box<dyn PlanGate>,
    /// Asked by `/undo` before it overwrites a file that changed since
    /// the task ended.
    pub overwrite: Box<dyn FnMut(&Conflict) -> bool + Send>,
}

/// Sends every loop event to the session log the moment it is emitted.
struct LogTap(Arc<SessionAudit>);

impl EventTap for LogTap {
    fn seen(&self, event: &LoopEvent) {
        self.0.event(event);
    }
}

/// What a session keeps between requests.
pub(crate) struct Session {
    /// The loop, with the conversation that carries over.
    agent: AgentLoop,
    /// The tool context the loop's tools run in; it holds what the
    /// running task changed.
    ctx: ToolContext,
    /// The finished and cancelled tasks that can still be undone. In
    /// memory only; gone when the session ends.
    undo: UndoStack,
    /// Where the session's own events go: the same sink as the loop's.
    events: EventSink,
    /// Asked before `/undo` overwrites a file changed since.
    overwrite: Box<dyn FnMut(&Conflict) -> bool + Send>,
    /// Input to handle before waiting for more.
    queued: Vec<UserInput>,
}

impl Session {
    /// Builds the loop of a session: the registry that asks through
    /// `answers`, and the session log attached to every place that acts:
    /// tools, the model and the event stream.
    ///
    /// # Arguments
    ///
    /// * `wiring` - What the policy allows.
    /// * `audit` - The session log.
    /// * `provider` - The model.
    /// * `answers` - Who answers the prompts, the plan and `/undo`.
    /// * `events` - Where loop events go besides the log, if anywhere.
    ///
    /// # Returns
    ///
    /// The session, waiting for its first request.
    pub(crate) fn new(
        wiring: &Wiring,
        audit: &Arc<SessionAudit>,
        provider: Arc<dyn Provider>,
        answers: Answers,
        events: Option<mpsc::UnboundedSender<LoopEvent>>,
    ) -> Self {
        let mut registry = wiring.registry(answers.prompt);
        registry.set_observer(Arc::clone(audit) as Arc<dyn PermissionObserver>);
        registry.set_gate(Arc::clone(audit) as Arc<dyn CallGate>);
        let provider = gated(provider, Arc::clone(audit) as Arc<dyn CallGate>);
        let sink = events
            .map_or_else(EventSink::discard, EventSink::new)
            .with_tap(Arc::new(LogTap(Arc::clone(audit))));
        let mut ctx = wiring.tool_context();
        ctx.workspace.session_log = Some(audit.path().to_path_buf());
        let agent = AgentLoop::new(
            wiring.loop_config(),
            provider,
            registry,
            ctx.clone(),
            answers.gate,
            sink.clone(),
        );
        Self {
            agent,
            ctx,
            undo: UndoStack::default(),
            events: sink,
            overwrite: answers.overwrite,
            queued: Vec::new(),
        }
    }

    /// Puts an input ahead of whatever the person sends next.
    pub(crate) fn queue(&mut self, input: UserInput) {
        self.queued.push(input);
    }

    /// Runs one request as one task, and keeps what it changed for `/undo`.
    async fn run_request(
        &mut self,
        request: String,
        cancel: Option<&mut watch::Receiver<u64>>,
        audit: &SessionAudit,
    ) -> TaskResult {
        audit.prompt(&request);
        let interrupt = async {
            tokio::select! {
                reason = audit.stopped() => {
                    Interrupt::Failed(format!("the session log cannot be written: {reason}"))
                }
                () = wait_cancel(cancel) => Interrupt::Cancelled,
            }
        };
        let result = self.agent.run_task(request, interrupt).await;
        self.undo.push(result.summary.task, self.ctx.changes.take());
        result
    }

    /// Takes back what the newest task that can be undone changed through
    /// the file tools, and reports it as an event.
    ///
    /// # Returns
    ///
    /// What was done, or `None` when nothing is left to undo.
    fn undo_last(&mut self) -> Option<UndoReport> {
        let report = self.undo.undo_last(&self.ctx, &mut *self.overwrite)?;
        self.events.emit(LoopEvent::Undone {
            report: report.clone(),
        });
        Some(report)
    }
}

/// What a session did, in order.
#[derive(Debug, Default)]
pub(crate) struct Served {
    /// Every task that ran.
    pub tasks: Vec<TaskResult>,
    /// Every `/undo` that took something back.
    pub undone: Vec<UndoReport>,
}

/// The request loop of a session: waits for the person's next input, runs
/// a request as one task, handles `/undo`, and waits again. It ends when
/// the person leaves (the UI closes, which closes the input channel) or
/// the session log can no longer be written.
///
/// Cancelling a turn from the keyboard ends the running task as cancelled
/// and comes back here; it does not end the session.
///
/// # Arguments
///
/// * `session` - The loop and what it keeps between requests.
/// * `inputs` - What the person sends.
/// * `cancel` - The signal a cancelled turn raises, if a UI is attached.
/// * `ui` - Where the session's own lines go.
/// * `audit` - The session log.
///
/// # Returns
///
/// The tasks that ran and the undos that were made.
pub(crate) async fn serve(
    session: &mut Session,
    inputs: &mut mpsc::UnboundedReceiver<UserInput>,
    mut cancel: Option<watch::Receiver<u64>>,
    ui: &UiHandle,
    audit: &SessionAudit,
) -> Served {
    let mut served = Served::default();
    loop {
        let input = if session.queued.is_empty() {
            match inputs.recv().await {
                Some(input) => input,
                None => break,
            }
        } else {
            session.queued.remove(0)
        };
        match input {
            UserInput::Request(request) => {
                if let Some(cancel) = &mut cancel {
                    cancel.mark_unchanged();
                }
                ui.send(UiMsg::Busy(true));
                let result = session.run_request(request, cancel.as_mut(), audit).await;
                ui.send(UiMsg::Busy(false));
                served.tasks.push(result);
                if let Some(reason) = audit.failure() {
                    ui.notice(
                        format!("stopped: the session log cannot be written: {reason}"),
                        Level::Error,
                    );
                    break;
                }
            }
            UserInput::Undo => match session.undo_last() {
                Some(report) => served.undone.push(report),
                None => ui.notice("nothing to undo in this session", Level::Warn),
            },
        }
    }
    served
}

/// Runs one session the way [`run_session`] does, with a given model and
/// with `answers` in the person's place and no UI, so a test can drive
/// the loop `anvil run` wires without a terminal or a server.
///
/// # Arguments
///
/// * `wiring` - What the policy allows.
/// * `provider` - The model, usually a scripted one.
/// * `inputs` - What the person sends, in order; the session ends after
///   the last one.
/// * `answers` - The scripted prompt answers and plan decisions.
///
/// # Returns
///
/// What the session did, every event it emitted, and its log file.
///
/// # Errors
///
/// When the session log cannot be opened, or stopped the session.
#[cfg(test)]
pub(crate) async fn run_scripted(
    wiring: &Wiring,
    provider: Arc<dyn Provider>,
    inputs: Vec<UserInput>,
    answers: Answers,
) -> anyhow::Result<(Served, Vec<LoopEvent>, std::path::PathBuf)> {
    let audit = open_log(wiring)?;
    let (served, events) = run_scripted_with_log(wiring, provider, inputs, answers, &audit).await;
    finish(&audit, &served)?;
    Ok((served, events, audit.path().to_path_buf()))
}

/// [`run_scripted`] over a session log the test built, so it can make a
/// write fail. Returns what ran without failing on a stopped log.
#[cfg(test)]
pub(crate) async fn run_scripted_with_log(
    wiring: &Wiring,
    provider: Arc<dyn Provider>,
    inputs: Vec<UserInput>,
    answers: Answers,
    audit: &Arc<SessionAudit>,
) -> (Served, Vec<LoopEvent>) {
    audit.start(wiring);
    let (events_tx, mut events_rx) = mpsc::unbounded_channel();
    let mut session = Session::new(wiring, audit, provider, answers, Some(events_tx));
    let (tx, mut rx) = mpsc::unbounded_channel();
    for input in inputs {
        let _ = tx.send(input);
    }
    drop(tx);
    let served = serve(&mut session, &mut rx, None, &UiHandle::discarding(), audit).await;
    drop(session);
    let mut events = Vec::new();
    while let Ok(event) = events_rx.try_recv() {
        events.push(event);
    }
    (served, events)
}
