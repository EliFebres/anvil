//! Test doubles that answer in a person's place, and the two helpers
//! that make file system links for boundary tests.
//!
//! This module is compiled only for anvil-core's own tests and with the
//! `test-support` feature, which the other crates turn on in their
//! dev-dependencies alone. The released binary is built without it, so no
//! code path in it can approve a plan or a tool call without a person.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::Mutex;

use anvil_types::policy::ModelPolicy;

use crate::agent::{PlanDecision, PlanGate};
use crate::provider::lock_or_recover;
use crate::tools::{DecisionSource, PermissionPrompt, PermissionRequest, PromptAnswer};

/// A policy `[model]` table for tests: the given endpoint, a model named
/// `m`, no key variable, no TLS files and no proxy.
///
/// # Arguments
///
/// * `endpoint` - The endpoint, such as a mock server's URL.
///
/// # Returns
///
/// The table.
pub fn model_policy(endpoint: &str) -> ModelPolicy {
    ModelPolicy {
        endpoint: endpoint.to_owned(),
        name: "m".to_owned(),
        context_window: 100_000,
        api_key_env: None,
        ca_bundle: None,
        client_cert: None,
        client_key: None,
        proxy: None,
    }
}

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

/// Makes `link` a directory junction to `target`. A junction needs no
/// privilege, unlike a symbolic link.
///
/// # Arguments
///
/// * `link` - The junction to create; it must not exist.
/// * `target` - The existing folder it points at, as an absolute path.
///
/// # Panics
///
/// When `cmd /C mklink /J` cannot be started or fails, or the junction
/// does not open its target.
pub fn junction(link: &Path, target: &Path) {
    // `mklink` misreads the `\\?\` form a canonical path has.
    let plain = |path: &Path| {
        let shown = path.display().to_string();
        shown.strip_prefix(r"\\?\").unwrap_or(&shown).to_owned()
    };
    let made = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(plain(link))
        .arg(plain(target))
        .env_clear()
        .envs(anvil_types::child_env::vars())
        .output()
        .expect("cmd runs");
    assert!(
        made.status.success(),
        "{}",
        String::from_utf8_lossy(&made.stderr)
    );
    assert!(
        std::fs::read_dir(link).is_ok(),
        "the junction {} does not open {}",
        link.display(),
        target.display()
    );
}

/// Makes `link` a symbolic link to the file `target`, when this user may.
///
/// # Arguments
///
/// * `link` - The link to create; it must not exist.
/// * `target` - The file it points at.
///
/// # Returns
///
/// `false` when Windows refuses: a symbolic link needs developer mode or
/// the privilege to create one, so a test asserts through a junction when
/// this is `false`.
pub fn file_symlink(link: &Path, target: &Path) -> bool {
    std::os::windows::fs::symlink_file(target, link).is_ok()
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
