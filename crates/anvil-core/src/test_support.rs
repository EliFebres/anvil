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

use crate::agent::{Plan, PlanDecision, PlanGate, StuckDecision, StuckReport, ViolationDecision};
use crate::provider::lock_or_recover;
use crate::tools::{CommandChange, PermissionPrompt, PermissionRequest, PromptAnswer};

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
    ModelPolicy::openai_compatible(endpoint, "m", 100_000)
}

/// A prompt that gives every request the same answer.
#[derive(Debug, Clone, Copy)]
pub struct StaticPrompt(pub PromptAnswer);

impl PermissionPrompt for StaticPrompt {
    fn ask(&self, _request: &PermissionRequest) -> PromptAnswer {
        self.0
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

/// A plan gate that replays scripted decisions and records what it was
/// shown. It approves a plan once the script is exhausted, and it ends
/// the task at a violation unless told otherwise.
#[derive(Debug)]
pub struct ScriptedGate {
    /// Plan decisions not yet given.
    decisions: Mutex<VecDeque<PlanDecision>>,
    /// Every plan reviewed.
    plans: Mutex<Vec<Plan>>,
    /// Violation answers not yet given.
    violation_answers: Mutex<VecDeque<ViolationDecision>>,
    /// Every set of violations shown.
    violations: Mutex<Vec<Vec<CommandChange>>>,
    /// Answers to a stuck build not yet given.
    stuck_answers: Mutex<VecDeque<StuckDecision>>,
    /// Every stuck report shown.
    stuck_reports: Mutex<Vec<StuckReport>>,
}

impl ScriptedGate {
    /// Creates the gate.
    ///
    /// # Arguments
    ///
    /// * `decisions` - Plan decisions in the order they will be given.
    ///
    /// # Returns
    ///
    /// The gate.
    pub fn new(decisions: Vec<PlanDecision>) -> Self {
        Self {
            decisions: Mutex::new(decisions.into()),
            plans: Mutex::new(Vec::new()),
            violation_answers: Mutex::new(VecDeque::new()),
            violations: Mutex::new(Vec::new()),
            stuck_answers: Mutex::new(VecDeque::new()),
            stuck_reports: Mutex::new(Vec::new()),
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

    /// The gate with scripted answers to violations.
    ///
    /// # Arguments
    ///
    /// * `answers` - Answers in the order they will be given; after them
    ///   the gate ends the task.
    ///
    /// # Returns
    ///
    /// The gate.
    pub fn answering_violations(self, answers: Vec<ViolationDecision>) -> Self {
        *lock_or_recover(&self.violation_answers) = answers.into();
        self
    }

    /// The gate with scripted answers to a stuck build.
    ///
    /// # Arguments
    ///
    /// * `answers` - Answers in the order they will be given; after them
    ///   the gate says to keep going.
    ///
    /// # Returns
    ///
    /// The gate.
    pub fn answering_stuck(self, answers: Vec<StuckDecision>) -> Self {
        *lock_or_recover(&self.stuck_answers) = answers.into();
        self
    }

    /// Every stuck report shown so far.
    ///
    /// # Returns
    ///
    /// Clones, oldest first.
    pub fn stuck_reports(&self) -> Vec<StuckReport> {
        lock_or_recover(&self.stuck_reports).clone()
    }

    /// Every plan reviewed so far.
    ///
    /// # Returns
    ///
    /// Clones, oldest first.
    pub fn plans(&self) -> Vec<Plan> {
        lock_or_recover(&self.plans).clone()
    }

    /// Every set of violations shown so far.
    ///
    /// # Returns
    ///
    /// Clones, oldest first.
    pub fn violations(&self) -> Vec<Vec<CommandChange>> {
        lock_or_recover(&self.violations).clone()
    }
}

impl PlanGate for ScriptedGate {
    fn review(&self, plan: &Plan) -> PlanDecision {
        lock_or_recover(&self.plans).push(plan.clone());
        lock_or_recover(&self.decisions)
            .pop_front()
            .unwrap_or(PlanDecision::Approve)
    }

    fn violation(&self, changes: &[CommandChange]) -> ViolationDecision {
        lock_or_recover(&self.violations).push(changes.to_vec());
        lock_or_recover(&self.violation_answers)
            .pop_front()
            .unwrap_or(ViolationDecision::End)
    }

    fn stuck(&self, report: &StuckReport) -> StuckDecision {
        lock_or_recover(&self.stuck_reports).push(report.clone());
        lock_or_recover(&self.stuck_answers)
            .pop_front()
            .unwrap_or(StuckDecision::KeepGoing)
    }
}

impl<G: PlanGate + ?Sized> PlanGate for std::sync::Arc<G> {
    fn review(&self, plan: &Plan) -> PlanDecision {
        (**self).review(plan)
    }

    fn violation(&self, changes: &[CommandChange]) -> ViolationDecision {
        (**self).violation(changes)
    }

    fn stuck(&self, report: &StuckReport) -> StuckDecision {
        (**self).stuck(report)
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

/// Makes `link` a symbolic link to the folder `target`, when this user may.
///
/// # Arguments
///
/// * `link` - The link to create; it must not exist.
/// * `target` - The folder it points at.
///
/// # Returns
///
/// `false` when Windows refuses, as for [`file_symlink`].
pub fn dir_symlink(link: &Path, target: &Path) -> bool {
    std::os::windows::fs::symlink_dir(target, link).is_ok()
}

/// Whether the halves of a boundary test that need a symbolic link or an
/// 8.3 short name must run here: on CI (the `CI` variable is set), where
/// the runner can create both. Elsewhere such a half may be skipped, and
/// the test prints a line saying so.
///
/// # Returns
///
/// `true` on CI.
pub fn links_must_work() -> bool {
    std::env::var_os("CI").is_some()
}

/// The 8.3 short form of an existing path, as Windows reports it.
///
/// # Arguments
///
/// * `path` - An existing file or folder.
///
/// # Returns
///
/// The short path, or `None` when the volume keeps no short name for it
/// (the answer equals the long path) or Windows could not be asked.
pub fn short_path(path: &Path) -> Option<std::path::PathBuf> {
    use std::os::windows::process::CommandExt as _;
    let shown = path.display().to_string();
    let plain = shown.strip_prefix(r"\\?\").unwrap_or(&shown).to_owned();
    // cmd reads its own quoting, so the line is passed as written.
    let output = std::process::Command::new(r"C:\Windows\System32\cmd.exe")
        .raw_arg(format!("/d /c for %I in (\"{plain}\") do @echo %~sI"))
        .env_clear()
        .envs(anvil_types::child_env::vars())
        .output()
        .ok()?;
    let short = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!short.is_empty() && !short.eq_ignore_ascii_case(&plain))
        .then(|| std::path::PathBuf::from(short))
}

/// The allowlist the tests of the process runner use: `cmd /d /c` (and
/// `cmd /c`) with any arguments. A policy cannot hold this pattern; the tests need a program
/// that is on every Windows machine, starts fast, echoes, sets an exit
/// code, writes a file and starts another process.
///
/// # Returns
///
/// The allowlist, built without the rules a policy's patterns pass.
pub fn cmd_allowlist() -> crate::tools::ShellAllowlist {
    crate::tools::ShellAllowlist::unvalidated(&["cmd /d /c *", "cmd /c *"])
}

/// A command line that runs one `cmd.exe` built-in or program.
///
/// # Arguments
///
/// * `script` - Such as `echo hello`, `exit 3` or `copy NUL made.txt`; it
///   may hold no shell metacharacter.
///
/// # Returns
///
/// `cmd /d /c <script>`.
pub fn cmd(script: &str) -> String {
    format!("cmd /d /c {script}")
}

/// Writes a batch file into a project and returns the command line that
/// runs it, for a command that needs redirection or names a file the
/// argument check refuses.
///
/// # Arguments
///
/// * `project` - The project root.
/// * `name` - The file name, such as `write.cmd`.
/// * `lines` - The lines of the batch file.
///
/// # Returns
///
/// `cmd /d /c <name>`.
///
/// # Panics
///
/// When the file cannot be written.
pub fn cmd_script(project: &Path, name: &str, lines: &[&str]) -> String {
    let mut body = String::from("@echo off\r\n");
    for line in lines {
        body.push_str(line);
        body.push_str("\r\n");
    }
    std::fs::write(project.join(name), body).expect("write the batch file");
    cmd(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(step: &str) -> Plan {
        Plan::parse(&format!(
            "# Plan\n1. [ ] {step}\n## Files\nNone\n## Commands\nNone\n"
        ))
        .expect("shape")
        .expect("a plan")
    }

    #[test]
    fn scripted_gate_replays_then_approves_and_ends_at_a_violation() {
        let gate = ScriptedGate::new(vec![PlanDecision::Revise("more".to_owned())])
            .answering_violations(vec![ViolationDecision::Continue]);
        assert_eq!(
            gate.review(&plan("v1")),
            PlanDecision::Revise("more".to_owned())
        );
        assert_eq!(gate.review(&plan("v2")), PlanDecision::Approve);
        assert_eq!(gate.plans(), vec![plan("v1"), plan("v2")]);
        assert_eq!(
            ScriptedGate::approving().review(&plan("x")),
            PlanDecision::Approve
        );
        assert_eq!(gate.violation(&[]), ViolationDecision::Continue);
        assert_eq!(gate.violation(&[]), ViolationDecision::End);
        assert_eq!(gate.violations().len(), 2);
    }
}
