//! The full-screen terminal UI: a transcript, a status line and a
//! multi-line input, drawn with ratatui over crossterm.
//!
//! Everything here is pure except [`runner`], which owns the terminal.
//! [`App`] consumes [`UiMsg`]s and draws into a frame, so tests drive it
//! with messages and a `TestBackend`. The module knows the core's events
//! and prompt types and nothing about how a session is wired: it never
//! imports `Wiring` or the session log.
//!
//! Every color comes from [`theme`]; [`layout`] and [`wrap`] are the small
//! pure helpers the screens are laid out with.

pub mod app;
pub mod bridge;
pub mod diff;
pub mod editor;
pub mod keys;
pub mod layout;
pub mod markdown;
pub mod modal;
pub mod runner;
pub mod status;
pub mod theme;
pub mod transcript;
pub mod welcome;
pub mod wrap;

#[cfg(test)]
mod readme_screens;
#[cfg(test)]
mod scroll_tests;

use std::path::PathBuf;
use std::time::Instant;

use anvil_core::agent::{
    LoopEvent, Plan, PlanDecision, StuckDecision, StuckReport, ViolationDecision,
};
use anvil_core::tools::{CommandChange, PermissionRequest, PromptAnswer};
use crossterm::event::{KeyEvent, MouseEvent};
use tokio::sync::{mpsc, oneshot};

pub use app::App;
pub use bridge::{TuiGate, TuiPrompt, UiHandle, wait_cancel};
pub use theme::Theme;

/// What a session tells the UI about itself when it starts.
#[derive(Debug, Clone)]
pub struct SessionInfo {
    /// The project root: paths under it are shown relative to it, and the
    /// paths tools write resolve against it.
    pub cwd: PathBuf,
    /// The one address requests go to, as `host:port`.
    pub endpoint: String,
    /// The model's name, shown in the status line.
    pub model: String,
    /// The model's context window, for the context percentage.
    pub context_window: u32,
    /// Every slash command Tab may complete, each starting with `/`.
    pub slash_commands: Vec<String>,
    /// The anvil version, for the startup screen.
    pub version: String,
    /// The first characters of the SHA-256 of the policy in force.
    pub policy_hash: String,
    /// How file changes are approved, in plain words.
    pub edits: String,
    /// How commands are approved, in plain words.
    pub commands: String,
    /// The log file of this session, as a full path.
    pub log_file: PathBuf,
    /// Whether the logo draws in over time; off when stdout is not a
    /// terminal.
    pub animate: bool,
}

/// How loud a notice is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// Routine progress, drawn dimmed.
    Info,
    /// Something to notice, drawn plainly.
    Warn,
    /// A failure, drawn with the failure accent.
    Error,
}

/// What the person sends to the session from the input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserInput {
    /// A request: free text, run as one task.
    Request(String),
    /// `/undo`: take back what the last task changed.
    Undo,
}

/// A question the session asks the user; the UI answers on the channel it
/// carries. Dropping the sender gives the asker its safe answer.
#[derive(Debug)]
pub enum UiRequest {
    /// May this tool call run?
    Permission {
        /// What is about to run.
        request: PermissionRequest,
        /// Where the answer goes.
        reply: oneshot::Sender<PromptAnswer>,
    },
    /// Should this plan be built?
    Plan {
        /// The plan: its steps, files and commands.
        plan: Plan,
        /// Where the decision goes.
        reply: oneshot::Sender<PlanDecision>,
    },
    /// A command changed files it must not touch. Go on, or end the task?
    Violation {
        /// What changed.
        changes: Vec<CommandChange>,
        /// Where the decision goes.
        reply: oneshot::Sender<ViolationDecision>,
    },
    /// The build is stuck. Keep going, hand the step to the planner, or
    /// stop?
    Stuck {
        /// Why the task paused and which models there are.
        report: StuckReport,
        /// Where the decision goes.
        reply: oneshot::Sender<StuckDecision>,
    },
    /// A yes-or-no question of the session itself, such as whether
    /// `/undo` may overwrite a file that changed since.
    Confirm {
        /// The question.
        question: String,
        /// Where the answer goes; `false` is the safe one.
        reply: oneshot::Sender<bool>,
    },
}

/// Everything the UI consumes, from the session and from the terminal.
#[derive(Debug)]
pub enum UiMsg {
    /// An event from the agent loop.
    Loop(LoopEvent),
    /// A question for the user, shown as a modal.
    Request(UiRequest),
    /// Whether a task is running.
    Busy(bool),
    /// A request that did not come from the input: the one given on the
    /// command line. It is shown as the person's own line.
    Submitted(String),
    /// A line the session wants shown.
    Notice {
        /// The text.
        text: String,
        /// How loud.
        level: Level,
    },
    /// The session is over; the UI may close.
    Shutdown {
        /// Whether to wait for a key before closing, so the last screen stays readable.
        wait_for_key: bool,
    },
    /// The clock advanced; the only source of time inside the UI.
    Tick(Instant),
    /// A key from the terminal.
    Key(KeyEvent),
    /// A mouse event from the terminal.
    Mouse(MouseEvent),
    /// Text pasted into the terminal, line breaks included.
    Paste(String),
    /// Whether the UI now receives the mouse. The runner sends it once the
    /// terminal is set up and after each change.
    MouseCapture(bool),
    /// The terminal was resized; the next draw re-lays everything out.
    Resize,
}

/// How the UI task ended.
#[derive(Debug)]
pub enum UiExit {
    /// The terminal is restored. The receiver still holds any events the
    /// UI did not show, and more may arrive while the session winds down.
    Quit {
        /// The loop events the UI was consuming.
        events: mpsc::UnboundedReceiver<LoopEvent>,
    },
}
