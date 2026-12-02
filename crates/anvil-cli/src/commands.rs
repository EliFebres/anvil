//! `anvil run`, and the compat reports `anvil doctor` prints.

use std::path::Path;
use std::time::Instant;

use std::sync::Arc;

use anvil_audit::{RecordKind, SessionMode};
use anvil_core::agent::{
    AgentLoop, IncompleteReason, LoopResult, SUMMARY_FILE, State, Status, diff,
};
use anvil_core::context;
use anvil_core::tools::ToolHook;
use anyhow::bail;
use tokio::task::JoinHandle;

use crate::console::Console;
use crate::frontend::{Frontend, UiKind, session_info};
use crate::memory;
use crate::session_lock::SessionLock;
use crate::tui::{UiMsg, wait_cancel};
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
/// * `yes` - Skip plan approval.
/// * `ui` - Which front end to use.
///
/// # Returns
///
/// The exit code for the run's status.
///
/// # Errors
///
/// When providers, permissions or the front end cannot be set up.
pub async fn run_task(wiring: &Wiring, task: String, yes: bool, ui: UiKind) -> anyhow::Result<i32> {
    let (session_dir, id) = wiring.new_session_dir();
    eprintln!("session {id}");
    let wiring = wiring.with_session(&id, &session_dir);
    let task = wiring.expand_slash(&task).unwrap_or(task);
    // Held until the session ends, so retention pruning in another anvil
    // process leaves this folder alone.
    let _lock = SessionLock::take(&session_dir)
        .inspect_err(|error| tracing::warn!(%error, "the session lock is not held"))
        .ok();
    let result = run_session(&wiring, &id, session_dir, task, yes, ui).await?;
    Ok(result.status.exit_code())
}

/// Runs one fresh session to its end and returns how the loop ended.
async fn run_session(
    wiring: &Wiring,
    id: &str,
    session_dir: std::path::PathBuf,
    task: String,
    yes: bool,
    ui: UiKind,
) -> anyhow::Result<LoopResult> {
    let plan_yes = yes && !wiring.plans_need_a_person();
    let usage = SessionUsage::start(wiring, id, SessionMode::Run, yes)?;
    usage.prompt(&task);
    let (frontend, events) = Frontend::start(ui, session_info(wiring, yes, State::Plan));
    usage.observe_permissions(wiring);
    let mut registry = wiring.registry(usage.recording(frontend.prompt(yes)))?;
    frontend.install_tool_hook(
        &mut registry,
        wiring
            .hook_runner()
            .map(|runner| runner as Arc<dyn ToolHook>),
    );
    usage.record_skill_requires(wiring, &registry);
    let mut config = wiring.loop_config(task, session_dir.clone(), &registry)?;
    let hooks = wiring.hook_runner();
    if let Some(hooks) = &hooks {
        config
            .extra_instructions
            .extend(wiring.session_start_instruction(hooks.session_start().await));
    }
    let (sink, tee) = usage.sink(Some(events));
    let answered_by = if plan_yes { "yes_flag" } else { "user" };
    let mut agent = AgentLoop::new(
        config,
        wiring.loop_providers()?,
        registry,
        wiring.tool_context(),
        usage.gate(answered_by, frontend.gate(plan_yes)),
        sink,
    );
    if let Some(checks) = wiring.change_checks()? {
        agent = agent.with_change_checks(checks);
    }
    let result = finish_run(
        agent,
        tee,
        &session_dir,
        &frontend,
        hooks.as_deref(),
        &usage,
    )
    .await;
    if let Err(error) = unaudited(&usage) {
        frontend.shutdown(true).await?;
        return Err(error);
    }
    remember(wiring, id, &frontend, yes, &usage, &result).await;
    frontend.shutdown(true).await?;
    usage.finish_run(&result.status);
    Ok(result)
}

/// Runs the loop to its end, the user's cancel or a failed required audit
/// write, waits for every event to be recorded and shown, then runs the
/// Stop hooks unless the audit log stopped the session.
async fn finish_run(
    agent: AgentLoop,
    tee: JoinHandle<()>,
    session_dir: &Path,
    frontend: &Frontend,
    hooks: Option<&anvil_compat::HookRunner>,
    usage: &SessionUsage,
) -> LoopResult {
    let console = frontend.console();
    let result = drive(agent, frontend.cancel_watch(), session_dir, &console, usage).await;
    let _ = tee.await;
    if usage.audit_failure().is_none() {
        run_stop_hooks(hooks, &result, &console).await;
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
    console: &Console,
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
            if let Some(ui) = console.ui() {
                ui.send(UiMsg::Busy(false));
            }
            console.error(format!("stopped: the audit log cannot be written: {reason}"));
            LoopResult {
                status: Status::Incomplete {
                    reason: IncompleteReason::Unexpected {
                        detail: format!("the audit log cannot be written: {reason}"),
                    },
                },
                summary: String::new(),
                summary_path: session_dir.join(SUMMARY_FILE),
                rounds: Default::default(),
                spend: Default::default(),
                role_spend: Default::default(),
            }
        }
        () = wait_cancel(cancel.as_mut()) => {
            if let Some(ui) = console.ui() {
                ui.send(UiMsg::Busy(false));
            }
            console.warn(CANCELLED);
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
                rounds: Default::default(),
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
    yes: bool,
    usage: &SessionUsage,
    result: &LoopResult,
) {
    let console = frontend.console();
    if let Some(reason) = memory::policy_skip_reason(wiring) {
        console.notice(format!("memory: skipped ({reason})"));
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
                console.notice(format!("memory: skipped ({})", memory::skip_text(reason)));
                usage.record(RecordKind::MemorySkipped { reason });
                return;
            }
            memory::finish_session(
                wiring,
                id,
                &snapshot.messages,
                frontend.decider(yes),
                &console,
                Some(usage),
            )
            .await;
        }
        Err(error) => console.warn(format!("warning: memory extraction skipped: {error}")),
    }
}

/// Runs the Stop hooks after a loop finished. A hook that objects is
/// reported; the loop is not resumed.
async fn run_stop_hooks(
    hooks: Option<&anvil_compat::HookRunner>,
    result: &LoopResult,
    console: &Console,
) {
    if let Some(hooks) = hooks
        && let Some(reason) = hooks.stop(&result.summary, false).await
    {
        console.warn(format!("a Stop hook objected: {reason}"));
    }
}

/// Connects to every MCP server, lists its tools and refreshes the cache.
///
/// # Arguments
///
/// * `wiring` - The MCP server definitions.
///
/// # Returns
///
/// How many servers failed.
pub(crate) async fn report_mcp(wiring: &Wiring) -> usize {
    let servers = &wiring.mcp_servers;
    println!("mcp servers: {} defined", servers.servers().len());
    for error in servers.errors() {
        println!("mcp error: {}", error.error);
    }
    if servers.is_empty() {
        return 0;
    }
    let http = match wiring.http_client() {
        Ok(http) => http,
        Err(error) => {
            println!("mcp error: {error:#}");
            return servers.servers().len();
        }
    };
    let started = Instant::now();
    let tools =
        anvil_compat::McpTools::load(servers, &wiring.cwd, &http, &wiring.mcp_store()).await;
    let millis = started.elapsed().as_millis();
    let mut failures = 0;
    for report in tools.reports() {
        match &report.tools {
            Ok(count) => println!("mcp {}: ok, {count} tool(s)", report.name),
            Err(error) => {
                failures += 1;
                println!("mcp {}: FAILED: {error}", report.name);
            }
        }
        if let Some(digest) = &report.listing_sha256 {
            println!("mcp {}: listing_sha256 = \"{digest}\"", report.name);
        }
    }
    for name in tools.names() {
        println!("mcp tool: {name}");
    }
    println!("mcp: connected and listed in {millis} ms");
    failures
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
    let registry = wiring.registry(Wiring::prompt())?;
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
