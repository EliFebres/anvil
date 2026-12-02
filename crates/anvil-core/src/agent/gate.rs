//! The plan approval hook. The CLI shows the plan and asks; nothing approves
//! a plan but a person's answer.

/// What the user said about the plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanDecision {
    /// Go ahead.
    Approve,
    /// Plan again with this feedback.
    Revise(String),
    /// Stop the run.
    Abort,
}

/// Decides whether a plan may be built.
pub trait PlanGate: Send + Sync {
    /// Reviews one plan.
    ///
    /// # Arguments
    ///
    /// * `plan` - The plan text.
    ///
    /// # Returns
    ///
    /// The decision.
    fn review(&self, plan: &str) -> PlanDecision;
}
