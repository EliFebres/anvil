//! The front end of a session: the full-screen UI. The session driver asks
//! it for the prompts a person answers and for the handle its status lines
//! go to. There is no other front end: a session needs a terminal.

use std::collections::BTreeMap;
use std::io::{self, IsTerminal};
use std::sync::Arc;
use std::time::Instant;

use anvil_core::agent::{LoopEvent, PlanGate, Role, State, Status};
use anvil_core::tools::{PermissionPrompt, ToolHook, ToolRegistry};
use anvil_memory::{Decision, Proposal};
use anvil_types::{AnvilConfig, Price};
use anyhow::Context;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::memory::{self, tui_decider};
use crate::tui::runner::{UiChannels, run_ui};
use crate::tui::{
    App, RecentSession, ResultTee, SessionInfo, Theme, TuiGate, TuiPrompt, UiExit, UiHandle, UiMsg,
    animate_logo,
};
use crate::wiring::Wiring;

/// The running front end of one session: the full-screen UI task and the
/// channels into and out of it.
pub struct Frontend {
    ui: UiHandle,
    cancel: watch::Receiver<u64>,
    task: JoinHandle<io::Result<()>>,
}

impl Frontend {
    /// Starts the full-screen UI.
    ///
    /// When the UI closes before the session is over, nobody is left to
    /// answer a prompt, so the session is cancelled: the cancel signal is
    /// raised and the events the UI did not show are discarded.
    ///
    /// # Arguments
    ///
    /// * `info` - What the UI shows about the session.
    ///
    /// # Returns
    ///
    /// The front end and the sender its loop events go to.
    pub fn start(info: SessionInfo) -> (Self, mpsc::UnboundedSender<LoopEvent>) {
        let (events_tx, events_rx) = mpsc::unbounded_channel();
        let (msg_tx, msg_rx) = mpsc::unbounded_channel();
        let (cancel_tx, cancel_rx) = watch::channel(0u64);
        let cwd = info.cwd.clone();
        let app = App::new(info, Theme::detect(), Instant::now());
        let channels = UiChannels {
            events: events_rx,
            msgs: msg_rx,
            cancel: cancel_tx.clone(),
            cwd,
        };
        let task = tokio::spawn(async move {
            let exit = run_ui(app, channels).await;
            cancel_tx.send_modify(|count| *count = count.wrapping_add(1));
            let UiExit::Quit { mut events } = exit?;
            while events.recv().await.is_some() {}
            Ok(())
        });
        let frontend = Self {
            ui: UiHandle::new(msg_tx),
            cancel: cancel_rx,
            task,
        };
        (frontend, events_tx)
    }

    /// Where the session's status lines go.
    ///
    /// # Returns
    ///
    /// A handle on the UI.
    pub fn ui(&self) -> UiHandle {
        self.ui.clone()
    }

    /// Who answers `ask` permission decisions: the person at the UI's
    /// permission prompt.
    ///
    /// # Returns
    ///
    /// The prompt, not yet in the usage records.
    pub fn prompt(&self) -> Box<dyn PermissionPrompt> {
        Box::new(TuiPrompt::new(self.ui.clone()))
    }

    /// Who approves the plan: the person at the UI's plan prompt.
    ///
    /// # Returns
    ///
    /// The gate.
    pub fn gate(&self) -> Box<dyn PlanGate> {
        Box::new(TuiGate::new(self.ui.clone()))
    }

    /// Who decides which proposed memory facts to keep: the person at the
    /// UI's keep/drop prompt.
    ///
    /// # Returns
    ///
    /// The decider, called once per proposal.
    pub fn decider(&self) -> Box<dyn FnMut(&Proposal) -> Decision> {
        tui_decider(self.ui.clone())
    }

    /// The signal raised when the user cancels a turn or closes the UI.
    ///
    /// # Returns
    ///
    /// A watch on it.
    pub fn cancel_watch(&self) -> watch::Receiver<u64> {
        self.cancel.clone()
    }

    /// Makes every tool result reach the UI, keeping the hook that was
    /// already installed running behind it.
    ///
    /// # Arguments
    ///
    /// * `registry` - The session's tools.
    /// * `inner` - The hook the registry had, if any.
    pub fn install_tool_hook(&self, registry: &mut ToolRegistry, inner: Option<Arc<dyn ToolHook>>) {
        registry.set_hook(Arc::new(ResultTee::new(inner, self.ui.clone())));
    }

    /// Ends the front end: waits for the last events to be shown and
    /// restores the terminal.
    ///
    /// The loop event sender must be dropped before this is awaited, or
    /// the UI task never ends.
    ///
    /// # Arguments
    ///
    /// * `wait_for_key` - Whether the UI should wait for a key before closing.
    ///
    /// # Errors
    ///
    /// When the UI task failed or panicked.
    pub async fn shutdown(self, wait_for_key: bool) -> anyhow::Result<()> {
        self.ui.send(UiMsg::Shutdown { wait_for_key });
        match self.task.await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => Err(error).context("the full-screen UI failed"),
            Err(join) => {
                crate::tui::runner::TerminalGuard::restore();
                Err(anyhow::anyhow!("the full-screen UI stopped: {join}"))
            }
        }
    }
}

/// The slash commands the UI handles during a run, for Tab completion.
pub const BUILTIN_COMMANDS: &[&str] = &["/expand", "/help", "/quit", "/exit"];

/// What the UI shows about a session.
///
/// # Arguments
///
/// * `wiring` - Providers and paths.
/// * `initial_state` - The state before the first event.
///
/// # Returns
///
/// The description.
pub fn session_info(wiring: &Wiring, initial_state: State) -> SessionInfo {
    let coder = &wiring.config.roles.coder;
    let provider = wiring.config.providers.get(coder);
    let slash_commands: Vec<String> = BUILTIN_COMMANDS
        .iter()
        .map(|command| (*command).to_owned())
        .collect();
    let rules = wiring
        .home
        .as_deref()
        .and_then(|home| memory::open_rules(home).ok())
        .map(|set| {
            set.rules
                .into_iter()
                .map(|rule| (rule.id, rule.rule))
                .collect()
        })
        .unwrap_or_default();
    let recent_sessions = anvil_core::context::list_sessions(&wiring.sessions_root())
        .unwrap_or_default()
        .into_iter()
        .take(RECENT_SESSIONS)
        .map(recent_session)
        .collect();
    SessionInfo {
        cwd: wiring.cwd.clone(),
        model: model_id(wiring, coder),
        context_window: wiring.context_window(),
        price: provider.and_then(|provider| provider.price_per_mtoken),
        role_prices: role_prices(wiring),
        initial_state,
        slash_commands,
        version: env!("CARGO_PKG_VERSION").to_owned(),
        coder: model_label(wiring, coder),
        rules,
        skills: wiring.skills.skills().len(),
        policy: policy_label(wiring),
        recent_sessions,
        animate: animate_logo(
            io::stdout().is_terminal(),
            std::env::var_os("ANVIL_NO_ANIMATION").is_some(),
        ),
    }
}

/// The policy as the startup screen shows it: `unmanaged`, or `managed`
/// with the first twelve hex digits of its hash.
fn policy_label(wiring: &Wiring) -> String {
    match &wiring.policy {
        None => anvil_types::policy::UNMANAGED.to_owned(),
        Some(loaded) => format!(
            "managed (sha256:{})",
            loaded.sha256.get(..12).unwrap_or(&loaded.sha256)
        ),
    }
}

/// Each role's price when a planner or a worker other than the coder is
/// configured, so the UI can price every turn with the provider that served
/// it; empty otherwise.
fn role_prices(wiring: &Wiring) -> BTreeMap<Role, Option<Price>> {
    let roles = &wiring.config.roles;
    let differs = |name: &str| name != roles.coder;
    if differs(roles.planner_or_coder()) || differs(roles.worker_or_coder()) {
        role_price_map(&wiring.config)
    } else {
        BTreeMap::new()
    }
}

/// The price of the provider behind every role, so a turn can be priced by
/// the role that served it. The planner and the worker fall back to the
/// coder, as the loop's providers do. A subagent whose `model`
/// names another provider is still priced as the worker.
///
/// # Arguments
///
/// * `config` - The merged configuration.
///
/// # Returns
///
/// One entry per role; `None` for a provider without a price.
pub fn role_price_map(config: &AnvilConfig) -> BTreeMap<Role, Option<Price>> {
    let roles = &config.roles;
    [
        (Role::Planner, roles.planner_or_coder()),
        (Role::Coder, roles.coder.as_str()),
        (Role::Summarizer, roles.summarizer.as_str()),
        (Role::Worker, roles.worker_or_coder()),
    ]
    .into_iter()
    .map(|(role, name)| {
        let price = config
            .providers
            .get(name)
            .and_then(|provider| provider.price_per_mtoken);
        (role, price)
    })
    .collect()
}

/// How many saved sessions the startup screen lists.
const RECENT_SESSIONS: usize = 5;

/// A saved session as the startup screen shows it.
fn recent_session(session: anvil_core::context::SessionSummary) -> RecentSession {
    let (status, ok) = match (&session.status, session.last_state) {
        (Some(Status::Done), _) => ("done", Some(true)),
        (Some(Status::Incomplete { .. }), _) => ("incomplete", Some(false)),
        (Some(Status::Denied { .. }), _) => ("denied", Some(false)),
        (Some(Status::ProviderError { .. }), _) => ("error", Some(false)),
        (None, Some(state)) => {
            return RecentSession {
                status: format!("stopped in {state}"),
                ..recent_session_with(session, "", None)
            };
        }
        (None, None) => ("empty", None),
    };
    recent_session_with(session, status, ok)
}

/// A saved session with its status already decided.
fn recent_session_with(
    session: anvil_core::context::SessionSummary,
    status: &str,
    ok: Option<bool>,
) -> RecentSession {
    let status = status.to_owned();
    RecentSession {
        id: session.meta.id,
        status,
        ok,
        task: session.meta.task,
        when: session
            .meta
            .created_at
            .with_timezone(&chrono::Local)
            .format("%Y-%m-%d %H:%M")
            .to_string(),
    }
}

/// A provider's name with its model, as the startup screen shows it.
///
/// # Arguments
///
/// * `wiring` - Providers and paths.
/// * `name` - The provider name from `[providers]`.
///
/// # Returns
///
/// `name (model)`, or just the name when it is not configured.
pub fn model_label(wiring: &Wiring, name: &str) -> String {
    match wiring.config.providers.get(name) {
        Some(provider) => format!("{name} ({})", provider.model),
        None => name.to_owned(),
    }
}

/// A provider's model id, as the status line shows it.
///
/// # Arguments
///
/// * `wiring` - Providers and paths.
/// * `name` - The provider name from `[providers]`.
///
/// # Returns
///
/// The model id, or the name when the provider is not configured.
pub fn model_id(wiring: &Wiring, name: &str) -> String {
    match wiring.config.providers.get(name) {
        Some(provider) => provider.model.clone(),
        None => name.to_owned(),
    }
}
