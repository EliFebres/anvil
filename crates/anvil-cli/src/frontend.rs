//! The front end of a session: the full-screen UI. The session driver asks
//! it for the prompts a person answers, for the requests the person sends
//! and for the handle its status lines go to. There is no other front end:
//! a session needs a terminal.

use std::io::{self, IsTerminal};
use std::path::Path;
use std::time::Instant;

use anvil_core::agent::{LoopEvent, PlanGate};
use anvil_core::tools::{Conflict, PermissionPrompt};
use anvil_types::policy::{ApprovalMode, Policy};
use anvil_types::shell::ShellMode;
use anyhow::Context;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::tui::runner::{UiChannels, run_ui};
use crate::tui::{App, SessionInfo, Theme, TuiGate, TuiPrompt, UiExit, UiHandle, UiMsg, UserInput};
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
    /// When the UI closes, nobody is left to answer a prompt or send a
    /// request, so the running task is cancelled and the session ends: the
    /// cancel signal is raised, the input channel closes, and the events
    /// the UI did not show are discarded.
    ///
    /// # Arguments
    ///
    /// * `info` - What the UI shows about the session.
    ///
    /// # Returns
    ///
    /// The front end, the sender its loop events go to, and the receiver
    /// of what the person sends.
    pub fn start(
        info: SessionInfo,
    ) -> (
        Self,
        mpsc::UnboundedSender<LoopEvent>,
        mpsc::UnboundedReceiver<UserInput>,
    ) {
        let (events_tx, events_rx) = mpsc::unbounded_channel();
        let (msg_tx, msg_rx) = mpsc::unbounded_channel();
        let (input_tx, input_rx) = mpsc::unbounded_channel();
        let (cancel_tx, cancel_rx) = watch::channel(0u64);
        // The no-color convention: any non-empty value turns color off.
        let no_color =
            anvil_types::process_env::read("NO_COLOR").is_some_and(|value| !value.is_empty());
        let app = App::new(info, Theme::detect(no_color), Instant::now());
        let channels = UiChannels {
            events: events_rx,
            msgs: msg_rx,
            cancel: cancel_tx.clone(),
            inputs: input_tx,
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
        (frontend, events_tx, input_rx)
    }

    /// Where the session's status lines go.
    ///
    /// # Returns
    ///
    /// A handle on the UI.
    pub fn ui(&self) -> UiHandle {
        self.ui.clone()
    }

    /// Who answers about a file change or a command: the person at the
    /// UI's permission prompt.
    ///
    /// # Returns
    ///
    /// The prompt.
    pub fn prompt(&self) -> Box<dyn PermissionPrompt> {
        Box::new(TuiPrompt::new(self.ui.clone()))
    }

    /// Who approves each plan and decides after a violation: the person
    /// at the UI.
    ///
    /// # Returns
    ///
    /// The gate.
    pub fn gate(&self) -> Box<dyn PlanGate> {
        Box::new(TuiGate::new(self.ui.clone()))
    }

    /// Who `/undo` asks before it overwrites a file that changed since
    /// the task ended: the person at the UI.
    ///
    /// # Returns
    ///
    /// The question; `false` leaves the file alone.
    pub fn overwrite(&self) -> Box<dyn FnMut(&Conflict) -> bool + Send> {
        let ui = self.ui.clone();
        Box::new(move |conflict| ui.confirm(format!("{conflict}. Overwrite it to undo the task?")))
    }

    /// The signal raised when the user cancels a turn or closes the UI.
    ///
    /// # Returns
    ///
    /// A watch on it.
    pub fn cancel_watch(&self) -> watch::Receiver<u64> {
        self.cancel.clone()
    }

    /// Ends the front end: waits for the last events to be shown and
    /// restores the terminal.
    ///
    /// The loop must have been dropped before this is awaited, so that its
    /// event sender is gone; otherwise the UI task never ends.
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
                crate::tui::runner::restore_console();
                Err(anyhow::anyhow!("the full-screen UI stopped: {join}"))
            }
        }
    }
}

/// The slash commands the UI takes, for Tab completion.
pub const BUILTIN_COMMANDS: &[&str] = &["/expand", "/help", "/undo", "/quit", "/exit"];

/// How many hex digits of the policy's hash the startup screen shows.
const POLICY_HASH_DIGITS: usize = 12;

/// How the policy approves file changes, in the words the startup screen
/// shows.
fn edits_in_words(policy: &Policy) -> String {
    match policy.approvals.edits {
        ApprovalMode::Each => "ask before every change".to_owned(),
        ApprovalMode::Plan => {
            "an approved plan covers the files it names; every other file asks".to_owned()
        }
    }
}

/// How the policy approves commands, in the words the startup screen
/// shows.
fn commands_in_words(policy: &Policy) -> String {
    let allowed = match policy.shell.allow.len() {
        1 => "1 command pattern is allowed".to_owned(),
        count => format!("{count} command patterns are allowed"),
    };
    match (policy.shell.mode, policy.approvals.commands) {
        (ShellMode::Off, _) => "off: Anvil runs no commands".to_owned(),
        (ShellMode::Allowlist, ApprovalMode::Each) => {
            format!("ask before every command; {allowed}")
        }
        (ShellMode::Allowlist, ApprovalMode::Plan) => format!(
            "an approved plan covers the exact commands it names; every other command asks; {allowed}"
        ),
    }
}

/// What the UI shows about a session.
///
/// # Arguments
///
/// * `wiring` - What the policy allows.
/// * `log_file` - The log file of this session.
///
/// # Returns
///
/// The description.
pub fn session_info(wiring: &Wiring, log_file: &Path) -> SessionInfo {
    let loaded = &wiring.policy;
    let model = &wiring.targets.executor;
    SessionInfo {
        cwd: wiring.cwd.clone(),
        endpoint: wiring.egress.allowed().to_owned(),
        model: model.name.clone(),
        context_window: model.context_window,
        slash_commands: BUILTIN_COMMANDS
            .iter()
            .map(|command| (*command).to_owned())
            .collect(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        policy_hash: loaded
            .sha256
            .get(..POLICY_HASH_DIGITS)
            .unwrap_or(&loaded.sha256)
            .to_owned(),
        edits: edits_in_words(&loaded.policy),
        commands: commands_in_words(&loaded.policy),
        log_file: log_file.to_path_buf(),
        animate: io::stdout().is_terminal(),
    }
}
