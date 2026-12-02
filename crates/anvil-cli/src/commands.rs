//! `anvil run`, and the compat reports `anvil doctor` prints.

use std::path::Path;
use std::sync::Arc;

use anvil_audit::{RecordKind, SessionMode};
use anvil_core::agent::{
    AgentLoop, IncompleteReason, LoopEvent, LoopResult, PlanGate, SUMMARY_FILE, State, Status, diff,
};
use anvil_core::context;
use anvil_core::tools::{PermissionPrompt, ToolHook};
use anyhow::bail;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::frontend::{Frontend, session_info};
use crate::memory;
use crate::session_lock::SessionLock;
use crate::tui::{Level, UiHandle, UiMsg, wait_cancel};
use crate::usage::SessionUsage;
use crate::wiring::Wiring;

/// What a cancelled run reports as its summary and its status detail.
const CANCELLED: &str = "cancelled by the user";

/// Runs a task through the loop and returns the process exit code.
///
/// # Arguments
///
/// * `wiring` - Providers and paths.
/// * `task` - The task.
///
/// # Returns
///
/// The exit code for the run's status.
///
/// # Errors
///
/// When providers, permissions or the front end cannot be set up.
pub async fn run_task(wiring: &Wiring, task: String) -> anyhow::Result<i32> {
    let (session_dir, id) = wiring.new_session_dir();
    eprintln!("session {id}");
    let wiring = wiring.with_session(&id, &session_dir);
    let task = wiring.expand_slash(&task).unwrap_or(task);
    // Held until the session ends, so retention pruning in another anvil
    // process leaves this folder alone.
    let _lock = SessionLock::take(&session_dir)
        .inspect_err(|error| tracing::warn!(%error, "the session lock is not held"))
        .ok();
    let result = run_session(&wiring, &id, session_dir, task).await?;
    Ok(result.status.exit_code())
}

/// The loop of one session with what `anvil run` wires around it.
struct Prepared {
    /// The loop, ready to run.
    agent: AgentLoop,
    /// The task that records and forwards the loop's events.
    tee: JoinHandle<()>,
    /// The session's hooks, for the Stop hooks.
    hooks: Option<Arc<anvil_compat::HookRunner>>,
}

/// Who answers for the person in a session: the UI's prompts in `anvil
/// run`, scripted answers in a test.
pub(crate) struct Answers {
    /// Answers each `ask` permission decision.
    pub prompt: Box<dyn PermissionPrompt>,
    /// Approves, revises or rejects the plan.
    pub gate: Box<dyn PlanGate>,
}

/// Builds the loop of a session: the registry with its recorded prompt,
/// the hooks, the loop settings and the audited plan gate.
///
/// # Arguments
///
/// * `wiring` - Providers and paths, bound to the session.
/// * `usage` - The session's records.
/// * `session_dir` - The session folder.
/// * `task` - The task.
/// * `answers` - Who answers the prompts and the plan.
/// * `frontend` - The UI that shows tool results and loop events, if any.
///
/// # Errors
///
/// When the registry, the loop settings or a provider cannot be built.
async fn prepare(
    wiring: &Wiring,
    usage: &SessionUsage,
    session_dir: &Path,
    task: String,
    answers: Answers,
    frontend: Option<(&Frontend, mpsc::UnboundedSender<LoopEvent>)>,
) -> anyhow::Result<Prepared> {
    usage.observe_permissions(wiring);
    let mut registry = wiring.registry(usage.recording(answers.prompt))?;
    let events = frontend.map(|(frontend, events)| {
        frontend.install_tool_hook(
            &mut registry,
            wiring
                .hook_runner()
                .map(|runner| runner as Arc<dyn ToolHook>),
        );
        events
    });
    usage.record_skill_requires(wiring, &registry);
    let mut config = wiring.loop_config(task, session_dir.to_path_buf(), &registry)?;
    let hooks = wiring.hook_runner();
    if let Some(hooks) = &hooks {
        config
            .extra_instructions
            .extend(wiring.session_start_instruction(hooks.session_start().await));
    }
    let (sink, tee) = usage.sink(events);
    let agent = AgentLoop::new(
        config,
        wiring.loop_providers()?,
        registry,
        wiring.tool_context(),
        usage.gate(answers.gate),
        sink,
    );
    Ok(Prepared { agent, tee, hooks })
}

/// Runs one fresh session to its end and returns how the loop ended.
async fn run_session(
    wiring: &Wiring,
    id: &str,
    session_dir: std::path::PathBuf,
    task: String,
) -> anyhow::Result<LoopResult> {
    let usage = SessionUsage::start(wiring, id, SessionMode::Run)?;
    usage.prompt(&task);
    let (frontend, events) = Frontend::start(session_info(wiring, State::Plan));
    let answers = Answers {
        prompt: frontend.prompt(),
        gate: frontend.gate(),
    };
    let prepared = prepare(
        wiring,
        &usage,
        &session_dir,
        task,
        answers,
        Some((&frontend, events)),
    )
    .await?;
    let ui = frontend.ui();
    let cancel = Some(frontend.cancel_watch());
    let result = finish_run(prepared, cancel, &session_dir, &ui, &usage).await;
    if let Err(error) = unaudited(&usage) {
        frontend.shutdown(true).await?;
        return Err(error);
    }
    remember(wiring, id, &frontend, &usage, &result).await;
    frontend.shutdown(true).await?;
    usage.finish_run(&result.status);
    Ok(result)
}

/// Runs one session the way [`run_task`] does, with `answers` in the
/// person's place and no UI, so a test can drive the loop `anvil run`
/// wires without a terminal.
///
/// # Arguments
///
/// * `wiring` - Providers and paths.
/// * `task` - The task.
/// * `answers` - The scripted prompt answers and plan decisions.
///
/// # Returns
///
/// How the loop ended, and the session folder.
///
/// # Errors
///
/// When the session cannot be set up, or a required audit log stopped it.
#[cfg(test)]
pub(crate) async fn run_scripted(
    wiring: &Wiring,
    task: &str,
    answers: Answers,
) -> anyhow::Result<(LoopResult, std::path::PathBuf)> {
    let (session_dir, id) = wiring.new_session_dir();
    let wiring = wiring.with_session(&id, &session_dir);
    let task = wiring.expand_slash(task).unwrap_or_else(|| task.to_owned());
    let usage = SessionUsage::start(&wiring, &id, SessionMode::Run)?;
    usage.prompt(&task);
    let prepared = prepare(&wiring, &usage, &session_dir, task, answers, None).await?;
    let ui = UiHandle::discarding();
    let result = finish_run(prepared, None, &session_dir, &ui, &usage).await;
    unaudited(&usage)?;
    usage.finish_run(&result.status);
    Ok((result, session_dir))
}

/// Runs the loop to its end, the user's cancel or a failed required audit
/// write, waits for every event to be recorded and shown, then runs the
/// Stop hooks unless the audit log stopped the session.
async fn finish_run(
    prepared: Prepared,
    cancel: Option<tokio::sync::watch::Receiver<u64>>,
    session_dir: &Path,
    ui: &UiHandle,
    usage: &SessionUsage,
) -> LoopResult {
    let result = drive(prepared.agent, cancel, session_dir, ui, usage).await;
    let _ = prepared.tee.await;
    if usage.audit_failure().is_none() {
        run_stop_hooks(prepared.hooks.as_deref(), &result, ui).await;
    }
    result
}

/// The error that ends the command when a required audit log stopped the
/// session, so nothing more (memory, summaries) runs unaudited. The caller
/// gives the terminal back first.
///
/// # Errors
///
/// When the audit log failed under `[audit] required = true`.
pub(crate) fn unaudited(usage: &SessionUsage) -> anyhow::Result<()> {
    match usage.audit_failure() {
        None => Ok(()),
        Some(detail) => bail!(
            "the session stopped: the managed policy's [audit] required = true and the audit log cannot be written: {detail}"
        ),
    }
}

/// Runs the loop until it ends, the user cancels it or a required audit
/// log fails. Dropping the loop mid-flight ends the provider stream and
/// kills any shell child.
pub(crate) async fn drive(
    agent: AgentLoop,
    mut cancel: Option<tokio::sync::watch::Receiver<u64>>,
    session_dir: &Path,
    ui: &UiHandle,
    usage: &SessionUsage,
) -> LoopResult {
    if let Some(cancel) = &mut cancel {
        cancel.mark_unchanged();
    }
    let run = agent.run();
    tokio::pin!(run);
    tokio::select! {
        result = &mut run => result,
        reason = usage.audit_stopped() => {
            ui.send(UiMsg::Busy(false));
            ui.notice(
                format!("stopped: the audit log cannot be written: {reason}"),
                Level::Error,
            );
            LoopResult {
                status: Status::Incomplete {
                    reason: IncompleteReason::Unexpected {
                        detail: format!("the audit log cannot be written: {reason}"),
                    },
                },
                summary: String::new(),
                summary_path: session_dir.join(SUMMARY_FILE),
                spend: Default::default(),
                role_spend: Default::default(),
            }
        }
        () = wait_cancel(cancel.as_mut()) => {
            ui.send(UiMsg::Busy(false));
            ui.notice(CANCELLED, Level::Warn);
            let summary_path = session_dir.join(SUMMARY_FILE);
            if let Err(error) = anvil_types::private_fs::write(&summary_path, CANCELLED) {
                tracing::warn!(%error, path = %summary_path.display(), "cannot write the summary");
            }
            LoopResult {
                status: Status::Incomplete {
                    reason: IncompleteReason::Unexpected {
                        detail: CANCELLED.to_owned(),
                    },
                },
                summary: CANCELLED.to_owned(),
                summary_path,
                spend: Default::default(),
                role_spend: Default::default(),
            }
        }
    }
}

/// Runs the memory extraction over the session log of a finished run,
/// unless the run gives it nothing to learn from.
async fn remember(
    wiring: &Wiring,
    id: &str,
    frontend: &Frontend,
    usage: &SessionUsage,
    result: &LoopResult,
) {
    let ui = frontend.ui();
    if let Some(reason) = memory::policy_skip_reason(wiring) {
        ui.notice(format!("memory: skipped ({reason})"), Level::Info);
        return;
    }
    match context::load_session(&wiring.sessions_root(), id) {
        Ok(snapshot) => {
            let diff_lines = match &snapshot.baseline {
                Some(baseline) => diff::diff_since(&wiring.cwd, &snapshot.dir, baseline)
                    .await
                    .map(|text| diff::changed_lines(&text)),
                None => None,
            };
            let always = wiring.config.memory.always_summarize;
            if let Some(reason) = memory::skip_reason(result, diff_lines, always) {
                ui.notice(
                    format!("memory: skipped ({})", memory::skip_text(reason)),
                    Level::Info,
                );
                usage.record(RecordKind::MemorySkipped { reason });
                return;
            }
            memory::finish_session(
                wiring,
                id,
                &snapshot.messages,
                frontend.decider(),
                &ui,
                Some(usage),
            )
            .await;
        }
        Err(error) => ui.notice(
            format!("warning: memory extraction skipped: {error}"),
            Level::Warn,
        ),
    }
}

/// Runs the Stop hooks after a loop finished. A hook that objects is
/// reported; the loop is not resumed.
async fn run_stop_hooks(
    hooks: Option<&anvil_compat::HookRunner>,
    result: &LoopResult,
    ui: &UiHandle,
) {
    if let Some(hooks) = hooks
        && let Some(reason) = hooks.stop(&result.summary, false).await
    {
        ui.notice(format!("a Stop hook objected: {reason}"), Level::Warn);
    }
}

/// The directory a skill came from.
fn source_label(skill: &anvil_compat::skills::Skill) -> String {
    use anvil_compat::Origin;
    match skill.source {
        Origin::Bundled => "bundled skills/".to_owned(),
        Origin::Managed => "policy skill folder".to_owned(),
        origin => format!("{origin}/skills"),
    }
}

/// Prints one line per skill, then unmet requirements and load errors.
pub(crate) fn report_skills(wiring: &Wiring) -> anyhow::Result<()> {
    let skills = &wiring.skills;
    println!("skills: {} loaded", skills.skills().len());
    for skill in skills.skills() {
        println!(
            "skill {}: {} ({})",
            skill.name(),
            source_label(skill),
            skill.dir.display()
        );
    }
    let registry = wiring.registry(Box::new(anvil_core::tools::RefusePrompt))?;
    for (skill, requirement) in skills.missing_requires(&registry.names()) {
        println!("skill {skill}: requires `{requirement}`, which is not available");
    }
    for error in skills.errors() {
        println!("skill error: {}", error.error);
    }
    Ok(())
}

/// Prints one line per slash command, then skipped files and load errors.
pub(crate) fn report_commands(wiring: &Wiring) {
    let commands = &wiring.commands;
    println!("commands: {} loaded", commands.commands().len());
    for command in commands.commands() {
        println!(
            "command /{}: {} ({})",
            command.name,
            command.origin,
            command.path.display()
        );
    }
    for path in commands.skipped() {
        println!(
            "command skipped: {} (only Markdown commands are read)",
            path.display()
        );
    }
    for error in commands.errors() {
        println!("command error: {}", error.error);
    }
}

/// Prints one line per subagent with the provider it resolves to.
pub(crate) fn report_agents(wiring: &Wiring) {
    let agents = &wiring.agents;
    println!("agents: {} loaded", agents.agents().len());
    for agent in agents.agents() {
        let (provider, warning) = wiring.resolve_model(agent.model.as_deref());
        println!(
            "agent {}: {} provider={provider} ({})",
            agent.name,
            agent.origin,
            agent.path.display()
        );
        if let Some(warning) = warning {
            println!("agent {}: {warning}", agent.name);
        }
    }
    for error in agents.errors() {
        println!("agent error: {}", error.error);
    }
}

/// Prints the hook summary, then entries anvil does not run and bad files.
pub(crate) fn report_hooks(wiring: &Wiring) {
    let hooks = &wiring.hooks;
    let events: Vec<String> = hooks.events().iter().map(ToString::to_string).collect();
    println!(
        "hooks: {} command(s) for {}",
        hooks.command_count(),
        if events.is_empty() {
            "no events".to_owned()
        } else {
            events.join(", ")
        }
    );
    for source in hooks.sources() {
        println!("hook settings: {}", source.display());
    }
    for (name, source) in hooks.unsupported() {
        println!(
            "hook unsupported: {name} in {} (anvil runs PreToolUse, PostToolUse, Stop and SessionStart command hooks)",
            source.display()
        );
    }
    for error in hooks.errors() {
        println!("hook error: {}", error.error);
    }
}
