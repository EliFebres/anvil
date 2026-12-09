//! How the session reaches the UI: a cloneable handle over the message
//! channel, the prompt and gate that ask through it, and the cancel signal
//! that comes back.

use anvil_core::agent::{
    Plan, PlanDecision, PlanGate, StuckDecision, StuckReport, ViolationDecision,
};
use anvil_core::tools::{CommandChange, PermissionPrompt, PermissionRequest, PromptAnswer};
use tokio::sync::{mpsc, oneshot, watch};

use super::{Level, UiMsg, UiRequest};

/// A sender into the UI. Dropping every handle closes the UI.
#[derive(Debug, Clone)]
pub struct UiHandle {
    tx: mpsc::UnboundedSender<UiMsg>,
}

impl UiHandle {
    /// A handle over a channel.
    ///
    /// # Arguments
    ///
    /// * `tx` - The sender the UI task reads from.
    ///
    /// # Returns
    ///
    /// The handle.
    pub fn new(tx: mpsc::UnboundedSender<UiMsg>) -> Self {
        Self { tx }
    }

    /// Sends a message; a closed UI drops it silently.
    ///
    /// # Arguments
    ///
    /// * `msg` - The message.
    pub fn send(&self, msg: UiMsg) {
        let _ = self.tx.send(msg);
    }

    /// A handle whose messages go nowhere, for tests that need no UI.
    ///
    /// # Returns
    ///
    /// The handle.
    #[cfg(test)]
    pub fn discarding() -> Self {
        Self::new(mpsc::unbounded_channel().0)
    }

    /// Shows a line at a level.
    ///
    /// # Arguments
    ///
    /// * `text` - The text.
    /// * `level` - How loud.
    pub fn notice(&self, text: impl Into<String>, level: Level) {
        self.send(UiMsg::Notice {
            text: text.into(),
            level,
        });
    }

    /// Asks the person a yes-or-no question and waits for the answer.
    ///
    /// # Arguments
    ///
    /// * `question` - The question.
    ///
    /// # Returns
    ///
    /// The answer; `false` when the UI went away without one.
    pub fn confirm(&self, question: impl Into<String>) -> bool {
        let (reply, answer) = oneshot::channel();
        self.send(UiMsg::Request(UiRequest::Confirm {
            question: question.into(),
            reply,
        }));
        block_on_reply(answer).unwrap_or(false)
    }
}

/// Waits for the UI's answer from the session's thread.
///
/// The prompt hooks are synchronous and run on the thread that drives the
/// session, inside the runtime, so this steps out of the runtime for the
/// wait. It needs the multi-thread runtime; a current-thread runtime
/// panics here.
///
/// # Arguments
///
/// * `reply` - The channel the UI answers on.
///
/// # Returns
///
/// The answer, or `None` when the UI went away without one.
fn block_on_reply<T>(reply: oneshot::Receiver<T>) -> Option<T> {
    tokio::task::block_in_place(|| reply.blocking_recv().ok())
}

/// Resolves when the user cancels the current turn or closes the UI, and
/// never when there is no cancel signal.
///
/// # Arguments
///
/// * `cancel` - The cancel signal, or `None` for a run nobody can cancel.
pub async fn wait_cancel(cancel: Option<&mut watch::Receiver<u64>>) {
    if let Some(cancel) = cancel
        && cancel.changed().await.is_ok()
    {
        return;
    }
    std::future::pending::<()>().await;
}

/// Asks about a file change or a command through the UI's modal. A closed
/// UI declines.
#[derive(Debug, Clone)]
pub struct TuiPrompt {
    ui: UiHandle,
}

impl TuiPrompt {
    /// A prompt over a UI handle.
    ///
    /// # Arguments
    ///
    /// * `ui` - The UI.
    ///
    /// # Returns
    ///
    /// The prompt.
    pub fn new(ui: UiHandle) -> Self {
        Self { ui }
    }
}

impl PermissionPrompt for TuiPrompt {
    fn ask(&self, request: &PermissionRequest) -> PromptAnswer {
        let (reply, answer) = oneshot::channel();
        self.ui.send(UiMsg::Request(UiRequest::Permission {
            request: request.clone(),
            reply,
        }));
        block_on_reply(answer).unwrap_or(PromptAnswer::No)
    }
}

/// Puts each plan, and each violation a command made, to the person
/// through the UI. A closed UI rejects the plan and ends the task. This
/// is the one plan gate outside tests.
#[derive(Debug, Clone)]
pub struct TuiGate {
    ui: UiHandle,
}

impl TuiGate {
    /// A gate over a UI handle.
    ///
    /// # Arguments
    ///
    /// * `ui` - The UI.
    ///
    /// # Returns
    ///
    /// The gate.
    pub fn new(ui: UiHandle) -> Self {
        Self { ui }
    }
}

impl PlanGate for TuiGate {
    fn review(&self, plan: &Plan) -> PlanDecision {
        let (reply, decision) = oneshot::channel();
        self.ui.send(UiMsg::Request(UiRequest::Plan {
            plan: plan.clone(),
            reply,
        }));
        block_on_reply(decision).unwrap_or(PlanDecision::Abort)
    }

    fn violation(&self, changes: &[CommandChange]) -> ViolationDecision {
        let (reply, decision) = oneshot::channel();
        self.ui.send(UiMsg::Request(UiRequest::Violation {
            changes: changes.to_vec(),
            reply,
        }));
        block_on_reply(decision).unwrap_or(ViolationDecision::End)
    }

    fn stuck(&self, report: &StuckReport) -> StuckDecision {
        let (reply, decision) = oneshot::channel();
        self.ui.send(UiMsg::Request(UiRequest::Stuck {
            report: report.clone(),
            reply,
        }));
        // A UI that is gone cannot choose a model: the task stops.
        block_on_reply(decision).unwrap_or(StuckDecision::Stop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anvil_core::tools::{ChangeKind, Marker};

    fn plan() -> Plan {
        Plan::parse("# Plan\n1. [ ] a\n## Files\nNone\n## Commands\nNone\n")
            .expect("shape")
            .expect("a plan")
    }

    fn violation() -> Vec<CommandChange> {
        vec![CommandChange {
            path: ".env".to_owned(),
            kind: ChangeKind::Changed,
            marker: Marker::Violation,
        }]
    }

    fn stuck() -> StuckReport {
        StuckReport {
            reason: anvil_core::agent::StuckReason::ToolCalls,
            step: Some("a".to_owned()),
            last_failure: "no such file".to_owned(),
            executor: "small".to_owned(),
            planner: Some("big".to_owned()),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn prompt_and_gate_round_trip_through_the_ui() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let ui = UiHandle::new(tx);
        let answering = tokio::spawn(async move {
            let mut seen = Vec::new();
            while let Some(msg) = rx.recv().await {
                match msg {
                    UiMsg::Request(UiRequest::Permission { request, reply }) => {
                        seen.push(request.tool);
                        let _ = reply.send(PromptAnswer::Task);
                    }
                    UiMsg::Request(UiRequest::Plan { plan, reply }) => {
                        seen.push(plan.steps[0].text.clone());
                        let _ = reply.send(PlanDecision::Revise("shorter".to_owned()));
                    }
                    UiMsg::Request(UiRequest::Violation { changes, reply }) => {
                        seen.push(changes[0].path.clone());
                        let _ = reply.send(ViolationDecision::Continue);
                    }
                    UiMsg::Request(UiRequest::Stuck { report, reply }) => {
                        seen.push(report.last_failure);
                        let _ = reply.send(StuckDecision::PlannerForStep);
                    }
                    UiMsg::Request(UiRequest::Confirm { question, reply }) => {
                        seen.push(question);
                        let _ = reply.send(true);
                    }
                    other => panic!("unexpected message: {other:?}"),
                }
            }
            seen
        });
        let request = PermissionRequest {
            call_id: "c1".to_owned(),
            tool: "shell".to_owned(),
            target: Some("ls".to_owned()),
            arguments: serde_json::Value::Null,
        };
        assert_eq!(TuiPrompt::new(ui.clone()).ask(&request), PromptAnswer::Task);
        let gate = TuiGate::new(ui.clone());
        assert_eq!(
            gate.review(&plan()),
            PlanDecision::Revise("shorter".to_owned())
        );
        assert_eq!(gate.violation(&violation()), ViolationDecision::Continue);
        assert_eq!(gate.stuck(&stuck()), StuckDecision::PlannerForStep);
        assert!(ui.confirm("overwrite a.txt?"));
        drop(gate);
        drop(ui);
        assert_eq!(
            answering.await.expect("answering task"),
            ["shell", "a", ".env", "no such file", "overwrite a.txt?"]
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_closed_ui_gives_the_safe_answers() {
        let (tx, rx) = mpsc::unbounded_channel();
        drop(rx);
        let ui = UiHandle::new(tx);
        let request = PermissionRequest {
            call_id: "c1".to_owned(),
            tool: "shell".to_owned(),
            target: None,
            arguments: serde_json::Value::Null,
        };
        assert_eq!(TuiPrompt::new(ui.clone()).ask(&request), PromptAnswer::No);
        let gate = TuiGate::new(ui.clone());
        assert_eq!(gate.review(&plan()), PlanDecision::Abort);
        assert_eq!(gate.violation(&violation()), ViolationDecision::End);
        assert_eq!(
            gate.stuck(&stuck()),
            StuckDecision::Stop,
            "with nobody to ask, no model takes over and the task stops"
        );
        assert!(!ui.confirm("overwrite?"));
    }

    #[tokio::test]
    async fn wait_cancel_resolves_on_a_bump_and_never_without_a_ui() {
        let (tx, mut rx) = watch::channel(0u64);
        let waited =
            tokio::time::timeout(std::time::Duration::from_millis(50), wait_cancel(None)).await;
        assert!(waited.is_err(), "without a signal nothing cancels");
        tx.send_modify(|n| *n += 1);
        tokio::time::timeout(
            std::time::Duration::from_secs(1),
            wait_cancel(Some(&mut rx)),
        )
        .await
        .expect("a bump cancels");
        drop(tx);
        let gone = tokio::time::timeout(
            std::time::Duration::from_millis(50),
            wait_cancel(Some(&mut rx)),
        )
        .await;
        assert!(gone.is_err(), "a gone UI never cancels");
    }
}
