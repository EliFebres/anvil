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
    AgentLoop, EventSink, EventTap, Interrupt, LoopEvent, Models, PlanGate, TaskResult,
};
#[cfg(test)]
use anvil_core::provider::Provider;
use anvil_core::tools::{CallGate, Conflict, PermissionPrompt, ToolContext, UndoReport, UndoStack};
use anyhow::bail;
use tokio::sync::{mpsc, watch};

use crate::frontend::{Frontend, session_info};
use crate::log::Recorder;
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
    let sign_in = wiring.sign_in().await?;
    let models = wiring.models(sign_in.as_ref())?;
    let log = open_log(wiring)?;
    log.start(wiring);
    eprintln!("session log: {}", log.path().display());
    let (frontend, events, mut inputs) = Frontend::start(session_info(wiring, log.path()));
    let answers = Answers {
        prompt: frontend.prompt(),
        gate: frontend.gate(),
        overwrite: frontend.overwrite(),
    };
    let mut session = Session::new(wiring, &log, models, answers, Some(events));
    if let Some(first) = first {
        frontend.ui().send(UiMsg::Submitted(first.clone()));
        session.queue(UserInput::Request(first));
    }
    let ui = frontend.ui();
    serve(
        wiring,
        &mut session,
        &mut inputs,
        Some(frontend.cancel_watch()),
        &ui,
        &log,
    )
    .await;
    // The UI ends once the loop's event sender is gone.
    drop(session);
    // A session that stopped by itself waits for a key, so the reason
    // stays on screen until it was read.
    let stopped = log.failure().is_some() || log.at_token_limit();
    let closed = frontend.shutdown(stopped).await;
    finish(&log, closed)?;
    Ok(0)
}

/// Opens the log of a new session.
fn open_log(wiring: &Wiring) -> anyhow::Result<Arc<Recorder>> {
    let id = ulid::Ulid::generate().to_string();
    Ok(Arc::new(Recorder::open(wiring, &id, chrono::Local::now())?))
}

/// Writes the session's last line, and fails when the log or the front
/// end stopped the session.
fn finish(log: &Recorder, closed: anyhow::Result<()>) -> anyhow::Result<()> {
    log.end(
        closed
            .as_ref()
            .err()
            .map(|error| format!("{error:#}"))
            .as_deref(),
    );
    if let Some(detail) = log.failure() {
        bail!("the session stopped: its log cannot be written: {detail}");
    }
    closed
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
struct LogTap(Arc<Recorder>);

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
    /// * `log` - The session log.
    /// * `models` - The planner and the executor.
    /// * `answers` - Who answers the prompts, the plan and `/undo`.
    /// * `events` - Where loop events go besides the log, if anywhere.
    ///
    /// # Returns
    ///
    /// The session, waiting for its first request.
    pub(crate) fn new(
        wiring: &Wiring,
        log: &Arc<Recorder>,
        mut models: Models,
        answers: Answers,
        events: Option<mpsc::UnboundedSender<LoopEvent>>,
    ) -> Self {
        let mut registry = wiring.registry(answers.prompt);
        registry.set_gate(Arc::clone(log) as Arc<dyn CallGate>);
        // Both models stop asking once the log can no longer be written.
        for model in [&mut models.planner, &mut models.executor] {
            let inner = Arc::clone(&model.provider);
            model.provider = gated(inner, Arc::clone(log) as Arc<dyn CallGate>);
        }
        let sink = events
            .map_or_else(EventSink::discard, EventSink::new)
            .with_tap(Arc::new(LogTap(Arc::clone(log))));
        let mut ctx = wiring.tool_context();
        ctx.workspace.session_log = Some(log.path().to_path_buf());
        let agent = AgentLoop::new(
            wiring.loop_config(),
            models,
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
        log: &Recorder,
    ) -> TaskResult {
        let interrupt = async {
            tokio::select! {
                reason = log.stopped() => {
                    Interrupt::Failed(format!("the session log cannot be written: {reason}"))
                }
                () = wait_cancel(cancel) => Interrupt::Cancelled,
            }
        };
        let result = self.agent.run_task(request.clone(), interrupt).await;
        self.undo
            .push(result.summary.task, &request, self.ctx.changes.take());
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
/// the person leaves (the UI closes, which closes the input channel), the
/// session log can no longer be written, or the session has used the
/// tokens the policy gives it.
///
/// Security rule: the token limit is the policy's and nothing else's. A
/// task that reaches it ends after the request that was running, and no
/// further request starts in this session.
///
/// Cancelling a turn from the keyboard ends the running task as cancelled
/// and comes back here; it does not end the session.
///
/// # Arguments
///
/// * `wiring` - The session's wiring, which holds the token limit.
/// * `session` - The loop and what it keeps between requests.
/// * `inputs` - What the person sends.
/// * `cancel` - The signal a cancelled turn raises, if a UI is attached.
/// * `ui` - Where the session's own lines go.
/// * `log` - The session log.
///
/// # Returns
///
/// The tasks that ran and the undos that were made.
pub(crate) async fn serve(
    wiring: &Wiring,
    session: &mut Session,
    inputs: &mut mpsc::UnboundedReceiver<UserInput>,
    mut cancel: Option<watch::Receiver<u64>>,
    ui: &UiHandle,
    log: &Recorder,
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
                let result = session.run_request(request, cancel.as_mut(), log).await;
                ui.send(UiMsg::Busy(false));
                served.tasks.push(result);
                if let Some(reason) = log.failure() {
                    ui.notice(
                        format!("stopped: the session log cannot be written: {reason}"),
                        Level::Error,
                    );
                    break;
                }
                if let Some((used, limit)) = wiring.token_limit_reached() {
                    let detail = format!(
                        "the session used {used} tokens of the {limit} that the policy's [limits] session_tokens gives one session"
                    );
                    ui.notice(
                        format!(
                            "stopped: {detail}. Start a new session to go on. Only an administrator can change the limit, in the policy file"
                        ),
                        Level::Error,
                    );
                    log.token_limit_reached(detail);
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
    let log = open_log(wiring)?;
    let (served, events) = run_scripted_with_log(wiring, provider, inputs, answers, &log).await;
    finish(&log, Ok(()))?;
    Ok((served, events, log.path().to_path_buf()))
}

/// [`run_scripted`] over a session log the test built, so it can make a
/// write fail. Returns what ran without failing on a stopped log.
#[cfg(test)]
pub(crate) async fn run_scripted_with_log(
    wiring: &Wiring,
    provider: Arc<dyn Provider>,
    inputs: Vec<UserInput>,
    answers: Answers,
    log: &Arc<Recorder>,
) -> (Served, Vec<LoopEvent>) {
    serve_scripted(wiring, wiring.one_model(provider), inputs, answers, log).await
}

/// [`run_scripted`] with the session's own models, the way
/// [`Wiring::models`] builds them, so a test can run the real providers
/// against a local server.
///
/// # Errors
///
/// When the session log cannot be opened, or stopped the session.
#[cfg(test)]
pub(crate) async fn run_with_models(
    wiring: &Wiring,
    models: Models,
    inputs: Vec<UserInput>,
    answers: Answers,
) -> anyhow::Result<(Served, Vec<LoopEvent>, std::path::PathBuf)> {
    let log = open_log(wiring)?;
    let (served, events) = serve_scripted(wiring, models, inputs, answers, &log).await;
    finish(&log, Ok(()))?;
    Ok((served, events, log.path().to_path_buf()))
}

/// Runs the request loop over `inputs` without a UI and collects what it
/// emitted.
#[cfg(test)]
async fn serve_scripted(
    wiring: &Wiring,
    models: Models,
    inputs: Vec<UserInput>,
    answers: Answers,
    log: &Arc<Recorder>,
) -> (Served, Vec<LoopEvent>) {
    log.start(wiring);
    let (events_tx, mut events_rx) = mpsc::unbounded_channel();
    let mut session = Session::new(wiring, log, models, answers, Some(events_tx));
    let (tx, mut rx) = mpsc::unbounded_channel();
    for input in inputs {
        let _ = tx.send(input);
    }
    drop(tx);
    let served = serve(
        wiring,
        &mut session,
        &mut rx,
        None,
        &UiHandle::discarding(),
        log,
    )
    .await;
    drop(session);
    let mut events = Vec::new();
    while let Ok(event) = events_rx.try_recv() {
        events.push(event);
    }
    (served, events)
}
