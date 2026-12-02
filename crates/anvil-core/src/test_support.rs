//! Test doubles that answer in a person's place.
//!
//! This module is compiled only for anvil-core's own tests and with the
//! `test-support` feature, which the other crates turn on in their
//! dev-dependencies alone. The released binary is built without it, so no
//! code path in it can approve a plan or a tool call without a person.

use std::collections::VecDeque;
use std::sync::Mutex;

use crate::agent::{PlanDecision, PlanGate};
use crate::provider::lock_or_recover;
use crate::tools::{DecisionSource, PermissionPrompt, PermissionRequest, PromptAnswer};

/// A prompt that gives every request the same answer.
#[derive(Debug, Clone, Copy)]
pub struct StaticPrompt(pub PromptAnswer);

impl PermissionPrompt for StaticPrompt {
    fn ask(&self, _request: &PermissionRequest) -> PromptAnswer {
        self.0
    }

    fn answer_source(&self) -> DecisionSource {
        match self.0 {
            PromptAnswer::No => DecisionSource::Unattended,
            PromptAnswer::Yes | PromptAnswer::Session => DecisionSource::Prompt,
        }
    }
}

/// A prompt that replays scripted answers and records the requests.
///
/// Once the script is exhausted it answers `No`.
#[derive(Debug)]
pub struct ScriptedPrompt {
    /// Answers not yet given.
    answers: Mutex<VecDeque<PromptAnswer>>,
    /// Every request seen.
    requests: Mutex<Vec<PermissionRequest>>,
}

impl ScriptedPrompt {
    /// Creates the prompt.
    ///
    /// # Arguments
    ///
    /// * `answers` - Answers in the order they will be given.
    ///
    /// # Returns
    ///
    /// The prompt.
    pub fn new(answers: Vec<PromptAnswer>) -> Self {
        Self {
            answers: Mutex::new(answers.into()),
            requests: Mutex::new(Vec::new()),
        }
    }

    /// Every request seen so far.
    ///
    /// # Returns
    ///
    /// Clones of the requests, oldest first.
    pub fn requests(&self) -> Vec<PermissionRequest> {
        lock_or_recover(&self.requests).clone()
    }
}

impl PermissionPrompt for ScriptedPrompt {
    fn ask(&self, request: &PermissionRequest) -> PromptAnswer {
        lock_or_recover(&self.requests).push(request.clone());
        lock_or_recover(&self.answers)
            .pop_front()
            .unwrap_or(PromptAnswer::No)
    }
}

/// A plan gate that replays scripted decisions and records the plans it
/// saw. It approves once the script is exhausted.
#[derive(Debug)]
pub struct ScriptedGate {
    /// Decisions not yet given.
    decisions: Mutex<VecDeque<PlanDecision>>,
    /// Every plan reviewed.
    plans: Mutex<Vec<String>>,
}

impl ScriptedGate {
    /// Creates the gate.
    ///
    /// # Arguments
    ///
    /// * `decisions` - Decisions in the order they will be given.
    ///
    /// # Returns
    ///
    /// The gate.
    pub fn new(decisions: Vec<PlanDecision>) -> Self {
        Self {
            decisions: Mutex::new(decisions.into()),
            plans: Mutex::new(Vec::new()),
        }
    }

    /// A gate that approves every plan it is shown.
    ///
    /// # Returns
    ///
    /// The gate.
    pub fn approving() -> Self {
        Self::new(Vec::new())
    }

    /// Every plan reviewed so far.
    ///
    /// # Returns
    ///
    /// Clones, oldest first.
    pub fn plans(&self) -> Vec<String> {
        lock_or_recover(&self.plans).clone()
    }
}

impl PlanGate for ScriptedGate {
    fn review(&self, plan: &str) -> PlanDecision {
        lock_or_recover(&self.plans).push(plan.to_owned());
        lock_or_recover(&self.decisions)
            .pop_front()
            .unwrap_or(PlanDecision::Approve)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripted_gate_replays_then_approves() {
        let gate = ScriptedGate::new(vec![PlanDecision::Revise("more".to_owned())]);
        assert_eq!(gate.review("v1"), PlanDecision::Revise("more".to_owned()));
        assert_eq!(gate.review("v2"), PlanDecision::Approve);
        assert_eq!(gate.plans(), vec!["v1".to_owned(), "v2".to_owned()]);
        assert_eq!(ScriptedGate::approving().review("x"), PlanDecision::Approve);
    }
}
