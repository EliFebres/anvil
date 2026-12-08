//! The states of the agent loop and the pure transition table between them.
//!
//! ```text
//! Plan -> Build -> Done
//! ```
//!
//! Plan ends when the model answers without a plan, which ends the task,
//! or when a person approves the plan; Build ends when the model stops
//! calling tools. Every task starts in Plan.

use std::fmt;

use serde::{Deserialize, Serialize};

use super::summary::Outcome;
use crate::provider::ProviderError;

/// What one state may spend before the session ends as incomplete.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StateBudget {
    /// Model completions allowed in the state.
    pub max_turns: u32,
    /// Weighted tokens (input, output and a tenth of cached input) allowed
    /// in the state.
    pub max_tokens: u64,
}

impl Default for StateBudget {
    fn default() -> Self {
        Self {
            max_turns: 100,
            max_tokens: 1_000_000,
        }
    }
}

/// The budgets of a run, one per state. The policy's `[limits]
/// session_tokens` is enforced separately, on the provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Limits {
    /// Budget of the Plan state.
    pub plan: StateBudget,
    /// Budget of the Build state.
    pub build: StateBudget,
}

impl Limits {
    /// Budgets for a session that may use `session_tokens` in all: each
    /// state gets the default turn ceiling and may use the whole session
    /// budget, so the session ceiling is the one that binds.
    ///
    /// # Arguments
    ///
    /// * `session_tokens` - The policy's `[limits] session_tokens`.
    ///
    /// # Returns
    ///
    /// The budgets.
    pub fn for_session(session_tokens: u64) -> Self {
        let state = StateBudget {
            max_tokens: session_tokens,
            ..StateBudget::default()
        };
        Self {
            plan: state,
            build: state,
        }
    }
}

/// A state of the loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// Explore and write the plan.
    Plan,
    /// Implement the plan.
    Build,
    /// Terminal.
    Done,
}

impl State {
    /// The budget that applies to this state.
    ///
    /// # Arguments
    ///
    /// * `limits` - The run's budgets.
    ///
    /// # Returns
    ///
    /// The state's budget; `Done` has none and gets the default.
    pub fn budget(self, limits: &Limits) -> StateBudget {
        match self {
            State::Plan => limits.plan,
            State::Build => limits.build,
            State::Done => StateBudget::default(),
        }
    }

    /// The lowercase name used in prompts and logs.
    ///
    /// # Returns
    ///
    /// The name.
    pub fn name(self) -> &'static str {
        match self {
            State::Plan => "plan",
            State::Build => "build",
            State::Done => "done",
        }
    }
}

impl fmt::Display for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Why a run ended without finishing the task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "reason")]
pub enum IncompleteReason {
    /// A state used all of its turns.
    TurnBudget {
        /// The state.
        state: State,
    },
    /// A state used all of its weighted tokens.
    TokenBudget {
        /// The state.
        state: State,
        /// Weighted tokens the state used.
        used: u64,
        /// The state's limit.
        limit: u64,
    },
    /// The whole session used its weighted token budget.
    SessionBudget {
        /// Weighted tokens the session used.
        used: u64,
        /// The session's limit.
        limit: u64,
    },
    /// The user rejected the plan.
    PlanRejected,
    /// The user cancelled the turn.
    Cancelled,
    /// A command changed a file it must not touch and the user ended the
    /// task.
    Violation,
    /// The build was stuck and the user stopped the task.
    Stuck,
    /// The last turn in a state produced no usable result.
    Unexpected {
        /// What was wrong.
        detail: String,
    },
}

impl fmt::Display for IncompleteReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            IncompleteReason::TurnBudget { state } => {
                write!(f, "the {state} state used its turn budget")
            }
            IncompleteReason::TokenBudget { state, used, limit } => write!(
                f,
                "the {state} state used its token budget ({used} of {limit} weighted tokens)"
            ),
            IncompleteReason::SessionBudget { used, limit } => write!(
                f,
                "the session used its token budget ({used} of {limit} weighted tokens)"
            ),
            IncompleteReason::PlanRejected => f.write_str("the plan was rejected"),
            IncompleteReason::Cancelled => f.write_str("cancelled by the user"),
            IncompleteReason::Violation => f.write_str(
                "a command changed a file it must not touch and the user ended the task",
            ),
            IncompleteReason::Stuck => {
                f.write_str("the build was stuck and the user stopped the task")
            }
            IncompleteReason::Unexpected { detail } => f.write_str(detail),
        }
    }
}

/// How a run ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "status")]
pub enum Status {
    /// The model answered without a plan, or the approved plan was built.
    Done,
    /// The task was not finished.
    Incomplete {
        /// Why.
        reason: IncompleteReason,
    },
    /// A provider failed and the run stopped.
    ProviderError {
        /// The failure.
        error: ProviderError,
    },
}

impl Status {
    /// The one word the finish summary gives this status.
    ///
    /// # Returns
    ///
    /// Completed for a finished task; cancelled when the user rejected
    /// the plan or cancelled the turn; failed otherwise.
    pub fn outcome(&self) -> Outcome {
        match self {
            Status::Done => Outcome::Completed,
            Status::Incomplete {
                reason: IncompleteReason::PlanRejected | IncompleteReason::Cancelled,
            } => Outcome::Cancelled,
            Status::Incomplete { .. } | Status::ProviderError { .. } => Outcome::Failed,
        }
    }
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Status::Done => f.write_str("done"),
            Status::Incomplete { reason } => write!(f, "incomplete: {reason}"),
            Status::ProviderError { error } => write!(f, "provider error: {error}"),
        }
    }
}

/// What a state produced, which decides the next state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StateOutcome {
    /// The state finished its work.
    Finished,
    /// Plan ended with an answer that proposes no change; the task is over.
    Answered,
    /// The state ran out of budget, or the run must stop for another reason.
    Stop(IncompleteReason),
    /// A provider failed.
    ProviderFailed(ProviderError),
}

/// Where the loop goes next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Enter this state.
    Next(State),
    /// Stop with this status.
    Finish(Status),
}

/// The transition table.
///
/// # Arguments
///
/// * `state` - The state that just ran.
/// * `outcome` - What it produced.
///
/// # Returns
///
/// The next step.
pub fn transition(state: State, outcome: StateOutcome) -> Step {
    match (state, outcome) {
        (_, StateOutcome::Stop(reason)) => Step::Finish(Status::Incomplete { reason }),
        (_, StateOutcome::ProviderFailed(error)) => Step::Finish(Status::ProviderError { error }),
        (State::Plan, StateOutcome::Finished) => Step::Next(State::Build),
        (State::Plan, StateOutcome::Answered) => Step::Finish(Status::Done),
        (State::Build, StateOutcome::Finished) => Step::Finish(Status::Done),
        (State::Build | State::Done, StateOutcome::Answered)
        | (State::Done, StateOutcome::Finished) => {
            debug_assert!(false, "the Done state has no transition");
            Step::Finish(Status::Incomplete {
                reason: IncompleteReason::Unexpected {
                    detail: "the Done state has no transition".to_owned(),
                },
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn incomplete(reason: IncompleteReason) -> Step {
        Step::Finish(Status::Incomplete { reason })
    }

    #[test]
    fn happy_path() {
        assert_eq!(
            transition(State::Plan, StateOutcome::Finished),
            Step::Next(State::Build)
        );
        assert_eq!(
            transition(State::Build, StateOutcome::Finished),
            Step::Finish(Status::Done)
        );
        assert_eq!(
            transition(State::Plan, StateOutcome::Answered),
            Step::Finish(Status::Done),
            "an answer without a plan ends the task before anything is built"
        );
    }

    #[test]
    fn stops_and_provider_failures_end_from_any_state() {
        for state in [State::Plan, State::Build] {
            assert_eq!(
                transition(
                    state,
                    StateOutcome::Stop(IncompleteReason::TurnBudget { state })
                ),
                incomplete(IncompleteReason::TurnBudget { state })
            );
            assert_eq!(
                transition(
                    state,
                    StateOutcome::ProviderFailed(ProviderError::Timeout { after_s: 1 })
                ),
                Step::Finish(Status::ProviderError {
                    error: ProviderError::Timeout { after_s: 1 }
                })
            );
        }
    }

    #[test]
    fn the_states_are_plan_build_and_done_only() {
        for removed in ["review", "verify", "optimize"] {
            let json = format!("\"{removed}\"");
            assert!(
                serde_json::from_str::<State>(&json).is_err(),
                "{removed} is not a state"
            );
        }
        assert_eq!(State::Build.to_string(), "build");
    }

    #[test]
    fn outcomes_and_messages() {
        let incomplete = |reason| Status::Incomplete { reason };
        assert_eq!(Status::Done.outcome(), Outcome::Completed);
        assert_eq!(
            incomplete(IncompleteReason::PlanRejected).outcome(),
            Outcome::Cancelled
        );
        assert_eq!(
            incomplete(IncompleteReason::Cancelled).outcome(),
            Outcome::Cancelled
        );
        assert_eq!(
            incomplete(IncompleteReason::Violation).outcome(),
            Outcome::Failed
        );
        assert_eq!(
            incomplete(IncompleteReason::SessionBudget {
                used: 12,
                limit: 10
            })
            .outcome(),
            Outcome::Failed
        );
        assert_eq!(
            Status::ProviderError {
                error: ProviderError::Timeout { after_s: 1 }
            }
            .outcome(),
            Outcome::Failed
        );
        assert_eq!(
            incomplete(IncompleteReason::TurnBudget {
                state: State::Build
            })
            .to_string(),
            "incomplete: the build state used its turn budget"
        );
        assert_eq!(
            IncompleteReason::TokenBudget {
                state: State::Build,
                used: 3_000_100,
                limit: 3_000_000
            }
            .to_string(),
            "the build state used its token budget (3000100 of 3000000 weighted tokens)"
        );
        assert_eq!(
            IncompleteReason::SessionBudget {
                used: 12,
                limit: 10
            }
            .to_string(),
            "the session used its token budget (12 of 10 weighted tokens)"
        );
    }

    #[test]
    fn budgets_follow_the_session_ceiling() {
        let mut limits = Limits::default();
        limits.build.max_turns = 3;
        assert_eq!(State::Build.budget(&limits).max_turns, 3);
        assert_eq!(State::Plan.budget(&limits), StateBudget::default());
        let session = Limits::for_session(5_000_000);
        assert_eq!(State::Plan.budget(&session).max_tokens, 5_000_000);
        assert_eq!(State::Build.budget(&session).max_tokens, 5_000_000);
        assert_eq!(State::Build.budget(&session).max_turns, 100);
    }
}
