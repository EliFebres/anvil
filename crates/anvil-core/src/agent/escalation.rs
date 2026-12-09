//! When the executor is stuck: counting failures and asking a person what
//! to do next.
//!
//! Security rule: the more capable model never takes over by itself. Two
//! failed tool calls in a row on one step, or two failed test runs in a
//! row, pause the task, and a person chooses: keep going, hand this one
//! step to the planner, or stop. Only the second answer moves the step to
//! the planner, and the executor has it back when the step is done. The
//! pause, the choice and the model that works next are events, so they
//! are in the session log.

use serde::{Deserialize, Serialize};

/// How many failures in a row pause the task.
pub const FAILURES_BEFORE_PAUSE: u32 = 2;

/// Why the task paused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StuckReason {
    /// Tool calls failed one after another on the same step.
    ToolCalls,
    /// The project's test command failed one run after another.
    TestRuns,
}

impl StuckReason {
    /// The reason as a sentence part, for the screen and the log.
    ///
    /// # Returns
    ///
    /// The words.
    pub fn in_words(self) -> &'static str {
        match self {
            Self::ToolCalls => "two tool calls in a row failed on the same step",
            Self::TestRuns => "the tests failed two runs in a row",
        }
    }
}

/// What a person is shown when the task pauses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StuckReport {
    /// Why the task paused.
    pub reason: StuckReason,
    /// The step of the plan that is open, as the plan words it.
    pub step: Option<String>,
    /// The first line of the last failure.
    pub last_failure: String,
    /// The model that is building.
    pub executor: String,
    /// The planner, when it is another model than the executor. `None`
    /// means there is no other model to hand the step to.
    pub planner: Option<String>,
}

/// What the person chose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StuckDecision {
    /// The executor goes on.
    KeepGoing,
    /// The planner works on this one step, then the executor goes on.
    PlannerForStep,
    /// The task ends.
    Stop,
}

impl StuckDecision {
    /// The decision in words, for the screen and the log.
    ///
    /// # Returns
    ///
    /// The words.
    pub fn in_words(self) -> &'static str {
        match self {
            Self::KeepGoing => "keep going",
            Self::PlannerForStep => "hand this step to the planner",
            Self::Stop => "stop the task",
        }
    }
}

/// Counts failures in a row. A success, a finished step or an answered
/// pause starts the count again.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FailureCounter {
    /// Failed tool calls since the last call that worked or step that was
    /// finished.
    tool_calls: u32,
    /// Failed test runs since the last run that passed.
    test_runs: u32,
}

impl FailureCounter {
    /// Books one finished tool call that was not a test run.
    ///
    /// # Arguments
    ///
    /// * `failed` - Whether the call ended in an error.
    pub fn tool_call(&mut self, failed: bool) {
        self.tool_calls = if failed { self.tool_calls + 1 } else { 0 };
    }

    /// Books one run of the project's test command.
    ///
    /// # Arguments
    ///
    /// * `passed` - Whether the tests passed.
    pub fn test_run(&mut self, passed: bool) {
        self.test_runs = if passed { 0 } else { self.test_runs + 1 };
    }

    /// A step of the plan was finished: the next step starts at zero.
    pub fn step_finished(&mut self) {
        self.tool_calls = 0;
    }

    /// Whether the task must pause now, and why. Failed test runs are
    /// named first: they say more about the state of the work.
    ///
    /// # Returns
    ///
    /// The reason, or `None` to go on.
    pub fn stuck(&self) -> Option<StuckReason> {
        if self.test_runs >= FAILURES_BEFORE_PAUSE {
            Some(StuckReason::TestRuns)
        } else if self.tool_calls >= FAILURES_BEFORE_PAUSE {
            Some(StuckReason::ToolCalls)
        } else {
            None
        }
    }

    /// Starts both counts again, after a person answered the pause.
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_failed_calls_in_a_row_pause_and_a_success_between_them_does_not() {
        let mut counter = FailureCounter::default();
        counter.tool_call(true);
        assert_eq!(counter.stuck(), None, "one failure is not a pause");
        counter.tool_call(false);
        counter.tool_call(true);
        assert_eq!(counter.stuck(), None, "a call that worked starts again");
        counter.tool_call(true);
        assert_eq!(counter.stuck(), Some(StuckReason::ToolCalls));
    }

    #[test]
    fn failures_on_two_different_steps_do_not_add_up() {
        let mut counter = FailureCounter::default();
        counter.tool_call(true);
        counter.step_finished();
        counter.tool_call(true);
        assert_eq!(counter.stuck(), None);
    }

    #[test]
    fn two_failed_test_runs_in_a_row_pause_whatever_else_worked_between() {
        let mut counter = FailureCounter::default();
        counter.test_run(false);
        counter.tool_call(false);
        counter.step_finished();
        assert_eq!(counter.stuck(), None);
        counter.test_run(false);
        assert_eq!(counter.stuck(), Some(StuckReason::TestRuns));
        counter.test_run(true);
        assert_eq!(counter.stuck(), None, "a passing run starts again");
    }

    #[test]
    fn an_answered_pause_starts_both_counts_again() {
        let mut counter = FailureCounter::default();
        counter.tool_call(true);
        counter.tool_call(true);
        counter.test_run(false);
        counter.test_run(false);
        assert_eq!(counter.stuck(), Some(StuckReason::TestRuns));
        counter.reset();
        assert_eq!(counter.stuck(), None);
        counter.tool_call(true);
        assert_eq!(counter.stuck(), None, "it takes two more to pause again");
    }
}
