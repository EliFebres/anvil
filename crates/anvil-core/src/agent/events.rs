//! Events the loop emits. The CLI renders them and derives the session
//! log's records from them.

use std::path::PathBuf;
use std::sync::Arc;

use tokio::sync::mpsc;

use anvil_types::policy::Role;

use super::escalation::{StuckDecision, StuckReport};
use super::gate::{PlanDecision, ViolationDecision};
use super::plan::Plan;
use super::state::{State, Status};
use super::summary::TaskSummary;
use crate::provider::{StopReason, ToolCall, Usage};
use crate::tools::{
    CommandChange, Decision, Execution, FileChange, OutputStats, ToolOutcome, UndoReport,
};

/// Something the loop did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoopEvent {
    /// A task began: the user sent a request.
    TaskStarted {
        /// The task's number in the session, counting from 1.
        task: u32,
        /// The request, redacted, in full.
        request: String,
    },
    /// The loop moved from one state to another.
    Transition {
        /// Where it was.
        from: State,
        /// Where it goes.
        to: State,
    },
    /// A state started running.
    StateEntered {
        /// The state.
        state: State,
        /// How many times this state has been entered, starting at 1.
        visit: u32,
    },
    /// A fragment of model text.
    TextDelta(String),
    /// A fragment of model reasoning.
    ReasoningDelta(String),
    /// One model completion ended.
    TurnFinished {
        /// The state it ran in.
        state: State,
        /// The model or deployment that answered.
        model: String,
        /// Whether that model is the policy's planner or its executor.
        role: Role,
        /// Why the model stopped.
        stop_reason: StopReason,
        /// Tokens it used, when the provider reported them.
        usage: Option<Usage>,
        /// Wall-clock milliseconds the completion took.
        latency_ms: u64,
        /// Retries before the request got through.
        retries: u32,
    },
    /// A tool call is about to run.
    ToolStarted {
        /// The call.
        call: ToolCall,
    },
    /// A tool call finished.
    ToolFinished {
        /// The call id.
        call_id: String,
        /// The tool name.
        name: String,
        /// The model that made the call.
        model: String,
        /// The arguments as the model wrote them.
        arguments_json: String,
        /// How it ended.
        outcome: ToolOutcome,
        /// How the call was decided; `None` when it reached no decision.
        decision: Option<Decision>,
        /// The first line of the result.
        preview: String,
        /// The size of the full result, whether the model saw all of it,
        /// and the exit code of a command.
        stats: OutputStats,
        /// The result as the model was given it, redacted and capped,
        /// without the untrusted-data delimiters, for a front end to show.
        text: String,
        /// Whether the model was told the call failed.
        is_error: bool,
        /// Wall-clock milliseconds the tool ran; 0 when it did not run.
        duration_ms: u64,
        /// Every file the command the call ran created, changed or
        /// deleted in the project, each marked against the approved plan.
        command_changes: Vec<CommandChange>,
    },
    /// A file tool wrote or deleted a file; follows the call's
    /// `ToolFinished`.
    FileChanged {
        /// The call id.
        call_id: String,
        /// The file, its digests before and after, and the lines changed.
        change: FileChange,
    },
    /// A plan passed the checks and is about to be put to a person.
    PlanProposed {
        /// The model's reply that holds the plan, in full.
        text: String,
        /// The plan read out of it.
        plan: Plan,
    },
    /// Anvil refused something that is not a tool call: a plan that
    /// cannot be used, more runs of the test command, a request the
    /// egress check stopped.
    Refused {
        /// What was refused.
        what: String,
        /// Why.
        reason: String,
    },
    /// The plan was written or one of its steps was ticked. The plan
    /// lives in memory only; this event carries all of it.
    PlanUpdated {
        /// The plan as it now stands.
        plan: Plan,
    },
    /// A person answered the plan.
    PlanReviewed {
        /// The answer.
        decision: PlanDecision,
    },
    /// A command changed a file it must not touch, the build stopped, and
    /// a person decided whether the task goes on.
    ViolationReviewed {
        /// The violations.
        changes: Vec<CommandChange>,
        /// The answer.
        decision: ViolationDecision,
    },
    /// The build was stuck, the task paused, and a person decided what
    /// happens next.
    StuckReviewed {
        /// What the person was shown.
        report: StuckReport,
        /// The answer.
        decision: StuckDecision,
        /// The model that works next.
        model: String,
    },
    /// Older turns were replaced by a summary.
    Compacted {
        /// How many messages the summary replaced.
        dropped_messages: usize,
        /// The model that wrote the summary.
        model: String,
        /// Whether that model is the policy's planner or its executor.
        role: Role,
        /// Tokens the summary used, when reported.
        usage: Option<Usage>,
        /// Wall-clock milliseconds the summary request took.
        latency_ms: u64,
    },
    /// Something non-fatal worth telling the user.
    Warning(String),
    /// What a `replace_lines`, `write_file` or `delete_file` call is about
    /// to do, emitted before the call runs so the change can be shown and
    /// judged.
    ProposedEdit {
        /// The id of the call that will make the change.
        call_id: String,
        /// The file.
        path: PathBuf,
        /// The file before the call; empty when it does not exist yet.
        old: String,
        /// The file after the call; empty when the call deletes it.
        new: String,
    },
    /// A `replace_lines`, `write_file` or `delete_file` call is about to
    /// change a file and no diff can be computed for it. Emitted in place
    /// of [`LoopEvent::ProposedEdit`], so whoever is asked sees that
    /// there is none and what the call does instead.
    EditNotShown {
        /// The id of the call that will make the change.
        call_id: String,
        /// The file.
        path: PathBuf,
        /// Why there is no diff: the file is too large or is not text.
        reason: String,
        /// What the call does to the file as a whole, with its size.
        effect: String,
    },
    /// A task ended. The session waits for the next request.
    TaskFinished {
        /// How it ended, in detail.
        status: Status,
        /// The finish summary.
        summary: TaskSummary,
    },
    /// The user took back what a task changed. The session emits this,
    /// not the loop: undo is not something the model can ask for.
    Undone {
        /// Which task was undone and every file restored, deleted or
        /// brought back.
        report: UndoReport,
    },
}

/// The events that report a finished call: its `ToolFinished`, then one
/// `FileChanged` per file it wrote.
///
/// # Arguments
///
/// * `call` - The call.
/// * `execution` - How it ran.
/// * `model` - The model that made the call.
///
/// # Returns
///
/// The events, in order.
pub fn finished_events(call: &ToolCall, execution: &Execution, model: &str) -> Vec<LoopEvent> {
    let content = execution.result.content.as_str();
    // Anvil's own note follows the element; the data is what is inside it.
    let data = execution
        .note
        .as_deref()
        .and_then(|note| content.strip_suffix(note))
        .map_or(content, str::trim_end);
    let mut text = crate::guard::unwrap_untrusted(data)
        .unwrap_or(data)
        .to_owned();
    if let Some(note) = &execution.note {
        text.push_str("\n\n");
        text.push_str(note);
    }
    let mut events = vec![LoopEvent::ToolFinished {
        call_id: call.id.clone(),
        name: call.name.clone(),
        model: model.to_owned(),
        arguments_json: call.arguments_json.clone(),
        outcome: execution.outcome,
        decision: execution.decision,
        preview: super::preview(&text),
        stats: execution.stats,
        text,
        is_error: execution.result.is_error,
        duration_ms: execution.duration_ms,
        command_changes: execution.command_changes.clone(),
    }];
    events.extend(file_change_events(call, execution));
    events
}

/// One `FileChanged` per file a finished call wrote, for a front end that
/// reports the `ToolFinished` itself.
///
/// # Arguments
///
/// * `call` - The call.
/// * `execution` - How it ran.
///
/// # Returns
///
/// The events, in the order the tool wrote the files.
pub fn file_change_events(call: &ToolCall, execution: &Execution) -> Vec<LoopEvent> {
    execution
        .changes
        .iter()
        .map(|change| LoopEvent::FileChanged {
            call_id: call.id.clone(),
            change: change.clone(),
        })
        .collect()
}

/// Sees every event the moment it is emitted, on the emitting thread,
/// before it is queued for the channel. The session log uses it so its
/// records keep the order things happened in, interleaved correctly with
/// the permission decisions made while a call runs.
pub trait EventTap: Send + Sync {
    /// Called once per emitted event.
    ///
    /// # Arguments
    ///
    /// * `event` - The event.
    fn seen(&self, event: &LoopEvent);
}

/// Where events go. Sending never blocks and never fails the loop.
#[derive(Clone)]
pub struct EventSink {
    /// The channel, if anyone is listening.
    sender: Option<mpsc::UnboundedSender<LoopEvent>>,
    /// Told of each event synchronously, if set.
    tap: Option<Arc<dyn EventTap>>,
}

impl std::fmt::Debug for EventSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventSink")
            .field("sender", &self.sender)
            .field("tap", &self.tap.is_some())
            .finish()
    }
}

impl EventSink {
    /// A sink over a channel.
    ///
    /// # Arguments
    ///
    /// * `sender` - The channel.
    ///
    /// # Returns
    ///
    /// The sink.
    pub fn new(sender: mpsc::UnboundedSender<LoopEvent>) -> Self {
        Self {
            sender: Some(sender),
            tap: None,
        }
    }

    /// A sink that drops everything.
    ///
    /// # Returns
    ///
    /// The sink.
    pub fn discard() -> Self {
        Self {
            sender: None,
            tap: None,
        }
    }

    /// The sink with a tap that sees each event before it is queued.
    ///
    /// # Arguments
    ///
    /// * `tap` - The tap.
    ///
    /// # Returns
    ///
    /// The sink.
    pub fn with_tap(mut self, tap: Arc<dyn EventTap>) -> Self {
        self.tap = Some(tap);
        self
    }

    /// Emits one event; a closed channel is ignored.
    ///
    /// # Arguments
    ///
    /// * `event` - The event.
    pub fn emit(&self, event: LoopEvent) {
        if let Some(tap) = &self.tap {
            tap.seen(&event);
        }
        if let Some(sender) = &self.sender {
            let _ = sender.send(event);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sink_delivers_and_tolerates_closed_channels() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let sink = EventSink::new(tx);
        sink.emit(LoopEvent::Warning("hi".to_owned()));
        assert_eq!(rx.try_recv(), Ok(LoopEvent::Warning("hi".to_owned())));
        drop(rx);
        sink.emit(LoopEvent::Warning("lost".to_owned()));
        EventSink::discard().emit(LoopEvent::Warning("lost".to_owned()));
    }

    #[test]
    fn a_tap_sees_each_event_even_without_a_channel() {
        struct Count(std::sync::Mutex<Vec<LoopEvent>>);
        impl EventTap for Count {
            fn seen(&self, event: &LoopEvent) {
                self.0.lock().expect("lock").push(event.clone());
            }
        }
        let count = Arc::new(Count(std::sync::Mutex::new(Vec::new())));
        let sink = EventSink::discard().with_tap(Arc::clone(&count) as Arc<dyn EventTap>);
        sink.emit(LoopEvent::Warning("a".to_owned()));
        sink.clone().emit(LoopEvent::Warning("b".to_owned()));
        assert_eq!(count.0.lock().expect("lock").len(), 2);
    }
}
