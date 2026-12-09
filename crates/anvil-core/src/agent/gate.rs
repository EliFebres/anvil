//! The questions the loop itself puts to a person: whether a plan may be
//! built, whether a task goes on after a command changed a file it must
//! not touch, and what happens when the build is stuck. The CLI's UI shows each and asks; nothing answers them
//! but a person, and no flag, variable, file or policy value does so in
//! their place.

use super::escalation::{StuckDecision, StuckReport};
use super::plan::Plan;
use crate::tools::CommandChange;

/// What the user said about the plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanDecision {
    /// Go ahead.
    Approve,
    /// Plan again with this feedback.
    Revise(String),
    /// Reject the plan; the task ends.
    Abort,
}

/// What the user said after a command changed a secret file, a git
/// directory, the policy file or the log folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViolationDecision {
    /// Go on with the task.
    Continue,
    /// End the task.
    End,
}

/// Asks a person the loop's own questions. Its one implementation outside
/// tests is the UI.
pub trait PlanGate: Send + Sync {
    /// Reviews one plan.
    ///
    /// # Arguments
    ///
    /// * `plan` - The plan: its steps, files and commands.
    ///
    /// # Returns
    ///
    /// The decision.
    fn review(&self, plan: &Plan) -> PlanDecision;

    /// Shows what a command changed that it must not touch, and asks
    /// whether the task goes on. Nothing else runs until this returns.
    ///
    /// # Arguments
    ///
    /// * `changes` - The violations: each file and what happened to it.
    ///
    /// # Returns
    ///
    /// The decision.
    fn violation(&self, changes: &[CommandChange]) -> ViolationDecision;

    /// Shows that the build is stuck and asks what happens next: the
    /// executor keeps going, the planner takes this one step, or the task
    /// stops. Nothing else runs until this returns, and no model is
    /// swapped without the answer.
    ///
    /// # Arguments
    ///
    /// * `report` - Why the task paused and which models there are.
    ///
    /// # Returns
    ///
    /// The decision.
    fn stuck(&self, report: &StuckReport) -> StuckDecision;
}
