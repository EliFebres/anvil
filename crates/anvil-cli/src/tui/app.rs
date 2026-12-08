//! The UI state: consumes messages, keeps the three regions, draws them.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use anvil_core::agent::{LoopEvent, PlanDecision, State};
use anvil_core::tools::CommandChange;
use crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEventKind};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Paragraph};
use tokio::sync::oneshot;
use unicode_width::UnicodeWidthStr;

use super::editor::{EditKey, Editor};
use super::keys::{self, KeyAction};
use super::layout::pad_between;
use super::modal::{Answer, Modal};
use super::status::StatusBar;
use super::theme::{Shade, Theme};
use super::transcript::{Entry, Transcript};
use super::welcome::Welcome;
use super::{Level, SessionInfo, UiMsg, UiRequest, UserInput};

/// How soon a second Ctrl+C must follow the first to quit.
pub const QUIT_WINDOW: Duration = Duration::from_secs(2);

/// What the UI asks the runner to do after handling a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Stop the running turn. The task ends as cancelled; the session
    /// goes on.
    CancelTurn,
    /// Send this to the session: a request or `/undo`.
    Send(UserInput),
    /// Take the mouse for the UI (`true`), or hand it to the terminal so
    /// that dragging selects text (`false`).
    CaptureMouse(bool),
    /// Close the UI and end the session.
    Quit,
}

/// Where the session is, shown in the status line so it is always plain
/// whether the model can change anything right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// No task is running; the input takes the next request.
    Waiting,
    /// The model reads and writes a plan. It can change nothing.
    Planning,
    /// A plan is shown and waits for the person. Nothing runs.
    AwaitingApproval,
    /// The model carries out the approved plan.
    Building,
}

impl Step {
    /// The words the status line shows.
    ///
    /// # Returns
    ///
    /// `waiting`, `planning`, `awaiting approval` or `building`.
    pub fn label(self) -> &'static str {
        match self {
            Step::Waiting => "waiting",
            Step::Planning => "planning",
            Step::AwaitingApproval => "awaiting approval",
            Step::Building => "building",
        }
    }

    /// Whether the model can change anything in this step, in the words
    /// the status line shows beside the step.
    ///
    /// # Returns
    ///
    /// `read-only` while a plan is written or waits for its answer,
    /// `may change files` while it is built, `nothing runs` otherwise.
    pub fn access(self) -> &'static str {
        match self {
            Step::Waiting => "nothing runs",
            Step::Planning | Step::AwaitingApproval => "read-only",
            Step::Building => "may change files",
        }
    }

    /// The short word before the input's chevron.
    fn prompt(self) -> &'static str {
        match self {
            Step::Waiting => "request",
            Step::Planning => "plan",
            Step::AwaitingApproval => "approve",
            Step::Building => "build",
        }
    }
}

/// The plan approval question: a bar above the input until answered.
#[derive(Debug)]
struct PlanQuestion {
    /// Where the decision goes.
    reply: oneshot::Sender<PlanDecision>,
    /// Whether the input is taking the revision text.
    revising: bool,
}

/// What the plan question was asked.
const PLAN_QUESTION: &str = "approve this plan?";

/// The prompt prefix while writing feedback on a plan.
const REVISE_PREFIX: &str = "feedback > ";

/// What the input says when text is sent while a task runs.
const TASK_RUNNING: &str = "a task is running; wait for it to finish, or press Ctrl+C to cancel it";

/// What the input shows while a prompt is open.
const PAUSED: &str = "input is paused while the question above is open";

/// The whole UI state. Pure: time comes in as ticks and nothing here
/// touches the terminal, the clock or the environment.
///
/// While a prompt is open every key goes to it, further prompts queue,
/// and every other message waits in `deferred`, so the screen under the
/// prompt does not change until it is answered.
#[derive(Debug)]
pub struct App {
    info: SessionInfo,
    theme: Theme,
    transcript: Transcript,
    editor: Editor,
    status: StatusBar,
    modal: Option<Modal>,
    pending: VecDeque<UiRequest>,
    deferred: VecDeque<UiMsg>,
    /// The plan question, shown as a bar above the input.
    question: Option<PlanQuestion>,
    /// Where the last draw put the prompt, for tests.
    modal_rect: Option<Rect>,
    step: Step,
    busy: bool,
    now: Instant,
    tick: u64,
    last_ctrl_c: Option<Instant>,
    /// Whether the UI receives the mouse. When it does not, the terminal
    /// has it and dragging selects text: select mode.
    mouse: bool,
    /// Nothing has happened yet: the startup screen is showing.
    welcome: bool,
    /// The session ended; the next key closes the UI.
    finished: bool,
}

impl App {
    /// A UI for a session.
    ///
    /// # Arguments
    ///
    /// * `info` - The session.
    /// * `theme` - Styles.
    /// * `now` - The current time.
    ///
    /// # Returns
    ///
    /// The UI, empty.
    pub fn new(info: SessionInfo, theme: Theme, now: Instant) -> Self {
        let mut transcript = Transcript::new(info.cwd.clone());
        transcript.push(Entry::Welcome(Welcome::new(&info, now)));
        Self {
            status: StatusBar::new(&info, now),
            step: Step::Waiting,
            info,
            theme,
            transcript,
            editor: Editor::new(),
            modal: None,
            pending: VecDeque::new(),
            deferred: VecDeque::new(),
            question: None,
            modal_rect: None,
            busy: false,
            now,
            tick: 0,
            last_ctrl_c: None,
            mouse: true,
            welcome: true,
            finished: false,
        }
    }

    /// Handles one message.
    ///
    /// # Arguments
    ///
    /// * `msg` - The message.
    ///
    /// # Returns
    ///
    /// What the runner should do, if anything.
    pub fn handle(&mut self, msg: UiMsg) -> Option<Action> {
        if self.modal.is_some() {
            return self.handle_under_modal(msg);
        }
        match msg {
            UiMsg::Loop(event) => {
                self.welcome = false;
                self.apply_loop(&event);
                None
            }
            UiMsg::Request(request) => {
                self.open_request(request);
                None
            }
            UiMsg::Busy(busy) => {
                self.busy = busy;
                if !busy {
                    self.transcript.cancel_running(self.now);
                    self.set_step(Step::Waiting);
                }
                None
            }
            UiMsg::Submitted(text) => {
                self.begin_request(&text);
                None
            }
            UiMsg::Notice { text, level } => {
                self.transcript.notice(text, level);
                None
            }
            UiMsg::Shutdown { wait_for_key } => {
                self.finished = true;
                if wait_for_key {
                    self.transcript
                        .notice("session over; press any key to close", Level::Warn);
                    None
                } else {
                    Some(Action::Quit)
                }
            }
            UiMsg::Tick(now) => {
                self.now = now;
                self.tick = self.tick.wrapping_add(1);
                None
            }
            UiMsg::Key(key) => self.key(key),
            UiMsg::Mouse(mouse) => {
                match mouse.kind {
                    MouseEventKind::ScrollUp => self.transcript.wheel(true),
                    MouseEventKind::ScrollDown => self.transcript.wheel(false),
                    MouseEventKind::Down(MouseButton::Left) => self.transcript.click(mouse.row),
                    _ => {}
                }
                None
            }
            UiMsg::Paste(text) => {
                self.paste(&text);
                None
            }
            UiMsg::MouseCapture(on) => {
                self.set_mouse(on);
                None
            }
            UiMsg::Resize => None,
        }
    }

    /// Draws the transcript, the status line, the input and the open
    /// prompt, if any, over them.
    ///
    /// # Arguments
    ///
    /// * `frame` - The frame.
    pub fn draw(&mut self, frame: &mut Frame) {
        let area = frame.area();
        let prefix = self.prompt_prefix();
        let input_height = self
            .editor
            .height(area.width.saturating_sub(2), prefix.width())
            .saturating_add(2);
        let question_height = u16::from(self.question.is_some());
        let [transcript_area, status_area, question_area, input_box] = Layout::vertical([
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(question_height),
            Constraint::Length(input_height),
        ])
        .areas(area);
        let dimmed = self.modal.is_some();
        let theme = if dimmed {
            self.theme.dimmed()
        } else {
            self.theme
        };
        self.transcript
            .draw(frame, transcript_area, &theme, self.tick, dimmed, self.now);
        frame.render_widget(
            self.status.line(status_area.width, self.now, &theme),
            status_area,
        );
        if self.question.is_some() {
            frame.render_widget(
                Paragraph::new(self.question_bar(usize::from(question_area.width), &theme)),
                question_area,
            );
        }
        let border = if self.welcome && !dimmed {
            theme.fg(Shade::Accent)
        } else {
            theme.border()
        };
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(border);
        let input_area = block.inner(input_box);
        frame.render_widget(block, input_box);
        if let Some(modal) = &mut self.modal {
            frame.render_widget(
                Paragraph::new(Line::styled(PAUSED, theme.fg(Shade::Faint))),
                input_area,
            );
            self.modal_rect = Some(modal.draw(frame, area, &self.theme));
            return;
        }
        self.modal_rect = None;
        let (lines, (column, row)) =
            self.editor
                .render(input_area.width, &prefix, &theme, Shade::Accent);
        frame.render_widget(Paragraph::new(lines), input_area);
        let x = input_area
            .x
            .saturating_add(column)
            .min(input_area.right().saturating_sub(1));
        let y = input_area
            .y
            .saturating_add(row)
            .min(input_area.bottom().saturating_sub(1));
        frame.set_cursor_position((x, y));
    }

    /// The transcript, for tests.
    #[cfg(test)]
    pub fn transcript(&self) -> &Transcript {
        &self.transcript
    }

    /// The input editor, for tests.
    #[cfg(test)]
    pub fn editor(&self) -> &Editor {
        &self.editor
    }

    /// Where the session is, for tests.
    #[cfg(test)]
    pub fn step(&self) -> Step {
        self.step
    }

    /// Whether the session has ended, for tests.
    #[cfg(test)]
    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// Whether a prompt is open, for tests.
    #[cfg(test)]
    pub fn has_modal(&self) -> bool {
        self.modal.is_some()
    }

    /// Whether the UI receives the mouse, for tests.
    #[cfg(test)]
    pub fn has_mouse(&self) -> bool {
        self.mouse
    }

    /// Whether the plan question is open, for tests.
    #[cfg(test)]
    pub fn has_question(&self) -> bool {
        self.question.is_some()
    }

    /// Where the last draw put the prompt, for tests.
    #[cfg(test)]
    pub fn modal_rect(&self) -> Option<Rect> {
        self.modal_rect
    }

    /// Handles a message while a prompt is open: keys and the wheel go to
    /// the prompt, new prompts queue, everything else waits.
    fn handle_under_modal(&mut self, msg: UiMsg) -> Option<Action> {
        match msg {
            UiMsg::Key(key) => {
                match keys::map(key, true) {
                    KeyAction::Cancel => return self.ctrl_c(),
                    // Text in a prompt, such as a long diff, can be copied too.
                    KeyAction::ToggleMouse => return Some(Action::CaptureMouse(!self.mouse)),
                    _ => {}
                }
                let answer = self.modal.as_mut().and_then(|modal| modal.key(key))?;
                let modal = self.modal.take()?;
                self.close_modal(modal, answer)
            }
            UiMsg::Mouse(mouse) => {
                if let Some(modal) = &mut self.modal {
                    match mouse.kind {
                        MouseEventKind::ScrollUp => modal.wheel(true),
                        MouseEventKind::ScrollDown => modal.wheel(false),
                        _ => {}
                    }
                }
                None
            }
            UiMsg::Request(request) => {
                self.pending.push_back(request);
                None
            }
            UiMsg::MouseCapture(on) => {
                self.set_mouse(on);
                None
            }
            // A prompt takes single keys. Pasted text is not an answer, so
            // no letter in it can approve anything.
            UiMsg::Paste(_) => None,
            UiMsg::Tick(_) => None,
            other => {
                self.deferred.push_back(other);
                None
            }
        }
    }

    /// Routes a request: the plan question goes to the bar above the
    /// input, everything else opens a prompt.
    fn open_request(&mut self, request: UiRequest) {
        match request {
            UiRequest::Plan { plan, reply } => {
                self.transcript.set_plan(&plan.to_markdown());
                self.question = Some(PlanQuestion {
                    reply,
                    revising: false,
                });
                self.set_step(Step::AwaitingApproval);
                self.last_ctrl_c = None;
            }
            UiRequest::Permission { request, reply } => {
                let edit = self.transcript.preview_for_call(&request.call_id);
                self.open(Modal::permission(request, edit, reply));
            }
            UiRequest::Violation { changes, reply } => {
                self.open(Modal::violation(changes, reply));
            }
            UiRequest::Stuck { report, reply } => {
                self.open(Modal::stuck(report, reply));
            }
            UiRequest::Confirm { question, reply } => {
                self.open(Modal::confirm(question, reply));
            }
        }
    }

    /// Answers the plan question and records it.
    fn answer_plan(&mut self, decision: PlanDecision) {
        let Some(question) = self.question.take() else {
            return;
        };
        let answer = match &decision {
            PlanDecision::Approve => "approve".to_owned(),
            PlanDecision::Revise(text) => format!("send back: {text}"),
            PlanDecision::Abort => "reject".to_owned(),
        };
        // Until the loop reports its next state, nothing is being built.
        self.set_step(Step::Planning);
        self.transcript.push(Entry::Answer {
            question: PLAN_QUESTION.to_owned(),
            answer,
        });
        let _ = question.reply.send(decision);
    }

    /// Handles a key while the plan question is open; `None` when the key
    /// is not the question's to handle.
    fn plan_key(&mut self, key: KeyEvent) -> Option<Option<Action>> {
        let revising = self.question.as_ref()?.revising;
        let action = keys::map(key, self.editor.is_empty());
        if matches!(
            action,
            KeyAction::Cancel
                | KeyAction::PageUp
                | KeyAction::PageDown
                | KeyAction::ScrollTop
                | KeyAction::ScrollBottom
                | KeyAction::ToggleMouse
                | KeyAction::ClearView
                | KeyAction::Ignore
        ) {
            return None;
        }
        // In select mode the arrows scroll the plan being read.
        if !self.mouse && matches!(action, KeyAction::Up | KeyAction::Down) {
            return None;
        }
        if revising {
            return match action {
                KeyAction::Submit if !self.editor.is_empty() => {
                    let text = self.editor.take().trim().to_owned();
                    self.answer_plan(PlanDecision::Revise(text));
                    Some(None)
                }
                KeyAction::Escape => {
                    self.editor.take();
                    if let Some(question) = &mut self.question {
                        question.revising = false;
                    }
                    Some(None)
                }
                _ => None,
            };
        }
        match key.code {
            KeyCode::Char('y' | 'Y') => self.answer_plan(PlanDecision::Approve),
            KeyCode::Char('f' | 'F') => {
                if let Some(question) = &mut self.question {
                    question.revising = true;
                }
            }
            KeyCode::Char('n' | 'N') => self.answer_plan(PlanDecision::Abort),
            _ => {}
        }
        Some(None)
    }

    /// Opens a prompt. The quit window resets so the first Ctrl+C in a
    /// prompt only closes it.
    fn open(&mut self, modal: Modal) {
        self.last_ctrl_c = None;
        self.modal = Some(modal);
    }

    /// Answers a prompt: records it, replies, replays what waited and
    /// opens the next queued prompt.
    fn close_modal(&mut self, modal: Modal, answer: Answer) -> Option<Action> {
        if let Some(question) = modal.question() {
            self.transcript.push(Entry::Answer {
                question,
                answer: modal.label(&answer),
            });
        }
        modal.reply(answer);
        let mut action = None;
        while let Some(msg) = self.deferred.pop_front() {
            if let Some(next) = self.handle(msg) {
                action = Some(next);
            }
        }
        if let Some(request) = self.pending.pop_front() {
            self.open_request(request);
        }
        action
    }

    /// Applies a loop event to the transcript and the status line.
    fn apply_loop(&mut self, event: &LoopEvent) {
        match event {
            LoopEvent::TaskStarted { .. } => {
                self.busy = true;
                self.set_step(Step::Planning);
            }
            LoopEvent::StateEntered { state, .. } => match state {
                State::Plan => self.set_step(Step::Planning),
                State::Build => self.set_step(Step::Building),
                State::Done => {}
            },
            LoopEvent::TurnFinished {
                usage: Some(usage), ..
            }
            | LoopEvent::Compacted {
                usage: Some(usage), ..
            } => self.status.record(*usage),
            LoopEvent::PlanUpdated { plan } => self.transcript.set_plan(&plan.to_markdown()),
            LoopEvent::ToolFinished {
                call_id,
                name,
                text,
                is_error,
                command_changes,
                ..
            } => {
                self.transcript
                    .set_tool_result(call_id, name, text.clone(), *is_error, self.now);
                self.transcript.apply(event, self.now);
                self.show_command_changes(command_changes);
                return;
            }
            LoopEvent::TaskFinished { .. } => {
                self.busy = false;
                self.set_step(Step::Waiting);
            }
            _ => {}
        }
        self.transcript.apply(event, self.now);
    }

    /// Lists the files a command changed under its tool line, each with
    /// what happened to it and whether the plan named it.
    fn show_command_changes(&mut self, changes: &[CommandChange]) {
        for change in changes {
            let level = match change.marker {
                anvil_core::tools::Marker::Planned => Level::Info,
                anvil_core::tools::Marker::Unplanned => Level::Warn,
                anvil_core::tools::Marker::Violation => Level::Error,
            };
            self.transcript.notice(
                format!(
                    "the command {} {} ({})",
                    change.kind.as_str(),
                    change.path,
                    change.marker.as_str()
                ),
                level,
            );
        }
    }

    /// Shows a new step in the prompt and the status line.
    fn set_step(&mut self, step: Step) {
        self.step = step;
        self.status.set_step(step);
    }

    /// Records who has the mouse and shows select mode in the status line
    /// while the terminal has it.
    fn set_mouse(&mut self, on: bool) {
        self.mouse = on;
        self.status.set_select_mode(!on);
    }

    /// Inserts pasted text into the input. Nothing is sent: a line break
    /// in the text is a line break in the input. While the plan question
    /// waits for a single key, the text is dropped.
    fn paste(&mut self, text: &str) {
        let answering = self.question.as_ref().is_some_and(|q| !q.revising);
        if self.finished || answering {
            return;
        }
        self.editor.paste(text);
        self.transcript.jump_bottom();
    }

    /// Shows a request as the person's line and marks the task as begun,
    /// before the session has picked it up.
    fn begin_request(&mut self, text: &str) {
        self.welcome = false;
        self.transcript.jump_bottom();
        self.transcript.push(Entry::User {
            text: text.to_owned(),
        });
        self.busy = true;
        self.set_step(Step::Planning);
    }

    /// Handles a key.
    fn key(&mut self, key: KeyEvent) -> Option<Action> {
        let action = keys::map(key, self.editor.is_empty());
        // The last screen can still be read and copied before a key closes it.
        let reading = matches!(
            action,
            KeyAction::PageUp
                | KeyAction::PageDown
                | KeyAction::ScrollTop
                | KeyAction::ScrollBottom
                | KeyAction::ToggleMouse
                | KeyAction::Ignore
        );
        if self.finished && !reading {
            return Some(Action::Quit);
        }
        if let Some(handled) = self.plan_key(key) {
            return handled;
        }
        match action {
            KeyAction::Submit => self.submit(),
            KeyAction::Newline => self.edit(EditKey::Newline),
            KeyAction::Cancel => self.ctrl_c(),
            KeyAction::ClearView => {
                self.transcript.clear_view();
                None
            }
            KeyAction::PageUp => {
                self.transcript.page_up();
                None
            }
            KeyAction::PageDown => {
                self.transcript.page_down();
                None
            }
            KeyAction::ScrollTop => {
                self.transcript.scroll_top();
                None
            }
            KeyAction::ScrollBottom => {
                self.transcript.jump_bottom();
                None
            }
            KeyAction::ToggleMouse => Some(Action::CaptureMouse(!self.mouse)),
            // Without mouse reporting, a terminal turns the wheel into
            // these two keys on the alternate screen. In select mode they
            // scroll, so the wheel does not walk through the history.
            KeyAction::Up | KeyAction::Down if !self.mouse => {
                self.transcript
                    .scroll_lines(matches!(action, KeyAction::Up), 1);
                None
            }
            KeyAction::Up => {
                if self.editor.at_first_line() {
                    self.editor.history_prev();
                } else {
                    self.editor.key(EditKey::Up);
                }
                None
            }
            KeyAction::Down => {
                if self.editor.at_last_line() {
                    self.editor.history_next();
                } else {
                    self.editor.key(EditKey::Down);
                }
                None
            }
            KeyAction::SelectPrev => {
                self.transcript.select_prev();
                None
            }
            KeyAction::SelectNext => {
                self.transcript.select_next();
                None
            }
            KeyAction::Complete => {
                self.editor.complete(&self.info.slash_commands);
                None
            }
            KeyAction::Escape => {
                self.transcript.clear_selection();
                None
            }
            KeyAction::Ignore => None,
            KeyAction::Help => {
                self.show_help();
                None
            }
            KeyAction::Edit(key) => self.edit(key),
        }
    }

    /// Edits the input; typing jumps the transcript back to the bottom.
    fn edit(&mut self, key: EditKey) -> Option<Action> {
        self.editor.key(key);
        self.transcript.jump_bottom();
        None
    }

    /// Handles the input: a slash command, or free text, which is a
    /// request. An empty input toggles the selected tool call instead.
    fn submit(&mut self) -> Option<Action> {
        if self.editor.is_empty() {
            self.transcript.toggle_selected();
            return None;
        }
        let text = self.editor.take().trim().to_owned();
        self.editor.push_history(&text);
        let Some(command) = text.strip_prefix('/') else {
            if self.busy {
                self.transcript.notice(TASK_RUNNING, Level::Warn);
                return None;
            }
            self.begin_request(&text);
            return Some(Action::Send(UserInput::Request(text)));
        };
        self.welcome = false;
        self.transcript.jump_bottom();
        self.transcript.push(Entry::User { text: text.clone() });
        let word = command.split_whitespace().next().unwrap_or("");
        match word {
            "expand" => self.transcript.expand_all(),
            "help" => self.show_help(),
            "undo" if self.busy => self.transcript.notice(
                "/undo is not available while a task is running",
                Level::Warn,
            ),
            "undo" => return Some(Action::Send(UserInput::Undo)),
            "quit" | "exit" | "q" => return Some(Action::Quit),
            _ => self.transcript.notice(
                format!("`/{word}` is not a command; /help lists them"),
                Level::Warn,
            ),
        }
        None
    }

    /// Ctrl+C: quit on a quick second press. Otherwise close any prompt
    /// with its safe answer, which unblocks the session, and cancel the
    /// turn if a task is running. The task ends; the session goes on.
    fn ctrl_c(&mut self) -> Option<Action> {
        if let Some(last) = self.last_ctrl_c
            && self.now.saturating_duration_since(last) <= QUIT_WINDOW
        {
            return Some(Action::Quit);
        }
        self.last_ctrl_c = Some(self.now);
        let mut action = None;
        if let Some(modal) = self.modal.take() {
            let answer = modal.safe_answer();
            action = self.close_modal(modal, answer);
        }
        if self.question.is_some() {
            self.answer_plan(PlanDecision::Abort);
        }
        if self.busy {
            self.transcript.notice(
                "cancelling the task; press Ctrl+C again within 2 s to quit",
                Level::Warn,
            );
            return action.or(Some(Action::CancelTurn));
        }
        self.transcript
            .notice("press Ctrl+C again within 2 s to quit", Level::Warn);
        action
    }

    /// Opens the key help.
    fn show_help(&mut self) {
        self.open(Modal::help());
    }

    /// The input prompt: the step and a chevron.
    fn prompt_prefix(&self) -> String {
        if self.question.as_ref().is_some_and(|q| q.revising) {
            return REVISE_PREFIX.to_owned();
        }
        format!("{} > ", self.step.prompt())
    }

    /// The plan question bar: the question and its three keys.
    fn question_bar(&self, width: usize, theme: &Theme) -> Line<'static> {
        let left = vec![
            Span::styled(" Approve this plan?", theme.bold(Shade::Accent)),
            Span::raw("   "),
            Span::styled("y", theme.bold(Shade::Success)),
            Span::styled(" approve   ", theme.fg(Shade::Text)),
            Span::styled("f", theme.bold(Shade::Accent2)),
            Span::styled(" send back with feedback   ", theme.fg(Shade::Text)),
            Span::styled("n", theme.bold(Shade::Danger)),
            Span::styled(" reject", theme.fg(Shade::Text)),
        ];
        let spans = pad_between(left, Vec::new(), width);
        Line::from(spans).style(theme.on_surface(theme.fg(Shade::Text)))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;
    use std::sync::Arc;

    use std::path::PathBuf;

    use super::*;
    use crate::tui::welcome::LOGO;
    use anvil_core::agent::{
        AgentLoop, EventSink, Limits, LoopConfig, Models, Outcome, Plan, ScriptedGate, Status,
        TaskSummary, ViolationDecision,
    };
    use anvil_core::provider::{Event, FakeProvider, Provider, StopReason, ToolCall, Usage};
    use anvil_core::tools::{
        ChangeKind, FileStat, Marker, OutputStats, PermissionRequest, PromptAnswer, StaticPrompt,
        TestsStatus, ToolContext, ToolOutcome, ToolRegistry, UndoReport,
    };
    use crossterm::event::{KeyCode, KeyModifiers};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    const PLAN_LINE: &str = "Write notes.txt";

    fn info() -> SessionInfo {
        SessionInfo {
            cwd: PathBuf::new(),
            model: "test-model".to_owned(),
            context_window: 100_000,
            slash_commands: vec!["/plan".to_owned(), "/plain".to_owned()],
            version: "0.1.0".to_owned(),
            endpoint: "models.internal.example:443".to_owned(),
            policy_hash: "0123456789ab".to_owned(),
            edits: "ask before every change".to_owned(),
            commands: "ask before every command; 4 command patterns are allowed".to_owned(),
            log_file: PathBuf::from(
                "C:/ProgramData/anvil/logs/2026-12-01/140301-maria.chen-01KBD5Q8Z3M7T2N9R4X6V1C0HE.jsonl",
            ),
            animate: false,
        }
    }

    fn new_app() -> (App, Instant) {
        let base = Instant::now();
        (App::new(info(), Theme::mono(), base), base)
    }

    fn key(app: &mut App, code: KeyCode) -> Option<Action> {
        app.handle(UiMsg::Key(KeyEvent::new(code, KeyModifiers::NONE)))
    }

    /// Draws the app once, as the UI does before it reads the next key.
    fn draw(app: &mut App) {
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).expect("terminal");
        terminal.draw(|frame| app.draw(frame)).expect("draw");
    }

    fn ctrl_c(app: &mut App) -> Option<Action> {
        app.handle(UiMsg::Key(KeyEvent::new(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
        )))
    }

    fn type_line(app: &mut App, text: &str) {
        for ch in text.chars() {
            key(app, KeyCode::Char(ch));
        }
    }

    fn rows(terminal: &Terminal<TestBackend>) -> Vec<String> {
        let buffer = terminal.backend().buffer();
        (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| {
                        buffer
                            .cell((x, y))
                            .map(|cell| cell.symbol().to_owned())
                            .unwrap_or_default()
                    })
                    .collect::<String>()
            })
            .collect()
    }

    /// The status line as drawn at 100 columns.
    fn status_row(app: &mut App) -> String {
        let mut terminal = Terminal::new(TestBackend::new(100, 12)).expect("terminal");
        terminal.draw(|frame| app.draw(frame)).expect("draw");
        rows(&terminal)
            .into_iter()
            .find(|row| row.contains(" · test-model") || row.contains("select mode"))
            .expect("the status line")
    }

    fn shell_call(id: &str, command: &str) -> ToolCall {
        ToolCall {
            id: id.to_owned(),
            name: "shell".to_owned(),
            arguments_json: format!("{{\"command\": \"{command}\"}}"),
        }
    }

    fn started(app: &mut App, task: u32) {
        app.handle(UiMsg::Loop(LoopEvent::TaskStarted {
            task,
            request: "a request".to_owned(),
        }));
    }

    fn entered(app: &mut App, state: State) {
        app.handle(UiMsg::Loop(LoopEvent::StateEntered { state, visit: 1 }));
    }

    fn finished_tool(id: &str, name: &str, text: &str) -> LoopEvent {
        LoopEvent::ToolFinished {
            model: "test-model".to_owned(),
            call_id: id.to_owned(),
            name: name.to_owned(),
            arguments_json: "{}".to_owned(),
            outcome: ToolOutcome::Completed,
            decision: None,
            preview: text.lines().next().unwrap_or_default().to_owned(),
            stats: OutputStats {
                bytes: text.len(),
                ..Default::default()
            },
            text: text.to_owned(),
            is_error: false,
            duration_ms: 0,
            command_changes: Vec::new(),
        }
    }

    /// Opens a permission prompt for a shell command.
    fn ask_permission(app: &mut App, command: &str) -> oneshot::Receiver<PromptAnswer> {
        let (tx, rx) = oneshot::channel();
        app.handle(UiMsg::Request(UiRequest::Permission {
            request: PermissionRequest {
                call_id: "c1".to_owned(),
                tool: "shell".to_owned(),
                target: Some(command.to_owned()),
                arguments: serde_json::json!({ "command": command }),
            },
            reply: tx,
        }));
        rx
    }

    /// The plan the scripted model writes.
    const PLAN_TEXT: &str = "# Plan\n\n1. [ ] Write notes.txt\n2. [ ] Add a `test`\n\n## Files\n\n- create: notes.txt\n\n## Commands\n\nNone\n";

    /// Runs one task on a scripted provider and returns every event the
    /// loop emitted, the way the renderer receives them.
    async fn scripted_run(cwd: &Path) -> Vec<LoopEvent> {
        let (first, rest) = PLAN_TEXT.split_at(20);
        let plan_script = vec![
            Ok(Event::TextDelta(first.to_owned())),
            Ok(Event::TextDelta(rest.to_owned())),
            Ok(Event::Usage(Usage {
                input: 10,
                output: 5,
                cached: 0,
            })),
            Ok(Event::Done {
                stop_reason: StopReason::EndTurn,
            }),
        ];
        let write = ToolCall {
            id: "c1".to_owned(),
            name: "write_file".to_owned(),
            arguments_json: "{\"path\": \"notes.txt\", \"content\": \"hello\\n\"}".to_owned(),
        };
        let coder = Arc::new(FakeProvider::new(vec![
            plan_script,
            FakeProvider::tool_turn(vec![write]),
            FakeProvider::text_turn("Built it.\n"),
        ]));
        let config = LoopConfig {
            cwd: cwd.to_path_buf(),
            limits: Limits::default(),
        };
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut agent = AgentLoop::new(
            config,
            Models::one(coder as Arc<dyn Provider>, "test-model", 100_000),
            ToolRegistry::with_builtins(Box::new(StaticPrompt(PromptAnswer::Yes))),
            ToolContext::new(cwd),
            Box::new(ScriptedGate::approving()),
            EventSink::new(tx),
        );
        let _ = agent
            .run_task("write a note".to_owned(), std::future::pending())
            .await;
        let mut events = Vec::new();
        while let Ok(event) = rx.try_recv() {
            // The duration is the wall clock's; a fixed one keeps the
            // drawn summary stable.
            events.push(match event {
                LoopEvent::TaskFinished {
                    status,
                    mut summary,
                } => {
                    summary.duration = Duration::from_secs(3);
                    LoopEvent::TaskFinished { status, summary }
                }
                other => other,
            });
        }
        events
    }

    /// Feeds events into the UI one by one, drawing after each so the
    /// streaming path is exercised.
    fn replay(app: &mut App, terminal: &mut Terminal<TestBackend>, events: &[LoopEvent]) {
        for event in events {
            app.handle(UiMsg::Loop(event.clone()));
            terminal.draw(|frame| app.draw(frame)).expect("draw");
        }
    }

    /// The session description for a scripted run in `cwd`.
    fn run_info(cwd: &Path) -> SessionInfo {
        let mut info = info();
        info.cwd = cwd.to_path_buf();
        info
    }

    #[test]
    fn startup_120() {
        let (mut app, _) = new_app();
        let mut terminal = Terminal::new(TestBackend::new(120, 38)).expect("terminal");
        terminal.draw(|frame| app.draw(frame)).expect("draw");
        insta::assert_snapshot!(terminal.backend());
    }

    #[test]
    fn startup_80() {
        let (mut app, _) = new_app();
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).expect("terminal");
        terminal.draw(|frame| app.draw(frame)).expect("draw");
        insta::assert_snapshot!(terminal.backend());
    }

    #[test]
    fn the_logo_draws_in_over_the_first_ticks() {
        let mut info = info();
        info.animate = true;
        let base = Instant::now();
        let mut app = App::new(info, Theme::mono(), base);
        let mut terminal = Terminal::new(TestBackend::new(120, 38)).expect("terminal");
        terminal.draw(|frame| app.draw(frame)).expect("draw");
        let first = rows(&terminal);
        let logo_rows = |rows: &[String]| {
            rows.iter()
                .filter(|row| LOGO.iter().any(|logo| row.starts_with(logo)))
                .count()
        };
        assert_eq!(logo_rows(&first), 1, "{}", first.join("\n"));
        app.handle(UiMsg::Tick(base + Duration::from_secs(1)));
        terminal.draw(|frame| app.draw(frame)).expect("draw");
        assert_eq!(logo_rows(&rows(&terminal)), LOGO.len());
    }

    #[test]
    fn the_input_border_is_accented_until_something_happens() {
        let (mut app, _) = new_app();
        let theme = Theme::truecolor();
        let mut app_color = App::new(info(), theme, Instant::now());
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).expect("terminal");
        terminal.draw(|frame| app_color.draw(frame)).expect("draw");
        let corner = |terminal: &Terminal<TestBackend>| {
            terminal
                .backend()
                .buffer()
                .cell((0, 21))
                .map(|cell| (cell.symbol().to_owned(), cell.fg))
                .expect("cell")
        };
        assert_eq!(corner(&terminal), ("╭".to_owned(), theme.accent));
        app_color.handle(UiMsg::Loop(LoopEvent::TextDelta("hi".to_owned())));
        terminal.draw(|frame| app_color.draw(frame)).expect("draw");
        assert_eq!(corner(&terminal), ("╭".to_owned(), theme.border));
        type_line(&mut app, "x");
        key(&mut app, KeyCode::Enter);
        assert!(!app.welcome);
    }

    /// A Build turn that edits a file: the model's text, the replace_lines call
    /// with its proposed diff, and the finished call.
    fn build_session(width: u16, height: u16) -> (App, Terminal<TestBackend>) {
        let (mut app, base) = new_app();
        started(&mut app, 1);
        entered(&mut app, State::Build);
        app.handle(UiMsg::Loop(LoopEvent::TextDelta(
            "Renaming `b` to `beta` and updating its one caller.\n".to_owned(),
        )));
        app.handle(UiMsg::Loop(LoopEvent::ToolStarted {
            call: ToolCall {
                id: "e1".to_owned(),
                name: "replace_lines".to_owned(),
                arguments_json:
                    "{\"path\": \"src/lib.rs\", \"start_line\": 7, \"end_line\": 7, \"expected_text\": \"fn b() {}\", \"new_text\": \"fn beta() {}\"}"
                        .to_owned(),
            },
        }));
        let old = "//! Helpers.\n\npub fn a() -> u32 {\n    1\n}\n\nfn b() {}\n\npub fn c() {\n    b();\n}\n";
        let new = "//! Helpers.\n\npub fn a() -> u32 {\n    1\n}\n\nfn beta() {}\n\npub fn c() {\n    beta();\n}\n";
        app.handle(UiMsg::Loop(LoopEvent::ProposedEdit {
            call_id: "e1".to_owned(),
            path: PathBuf::from("src/lib.rs"),
            old: old.to_owned(),
            new: new.to_owned(),
        }));
        app.handle(UiMsg::Tick(base + Duration::from_millis(40)));
        app.handle(UiMsg::Loop(finished_tool(
            "e1",
            "replace_lines",
            "replaced lines 7 to 7 of src/lib.rs with 1 lines",
        )));
        app.handle(UiMsg::Loop(LoopEvent::TextDelta(
            "Done; `cargo check` passes.".to_owned(),
        )));
        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
        terminal.draw(|frame| app.draw(frame)).expect("draw");
        (app, terminal)
    }

    #[test]
    fn build_session_120() {
        let (_, terminal) = build_session(120, 38);
        insta::assert_snapshot!(terminal.backend());
    }

    #[test]
    fn build_session_80() {
        let (_, terminal) = build_session(80, 24);
        insta::assert_snapshot!(terminal.backend());
    }

    /// The build session with the edit still pending its permission.
    fn permission_session(
        width: u16,
        height: u16,
    ) -> (App, Terminal<TestBackend>, oneshot::Receiver<PromptAnswer>) {
        let (mut app, mut terminal) = build_session(width, height);
        let (tx, rx) = oneshot::channel();
        app.handle(UiMsg::Request(UiRequest::Permission {
            request: PermissionRequest {
                call_id: "e1".to_owned(),
                tool: "replace_lines".to_owned(),
                target: Some("src/lib.rs".to_owned()),
                arguments: serde_json::json!({"path": "src/lib.rs", "start_line": 1, "end_line": 1, "expected_text": "fn b() {}", "new_text": "fn beta() {}"}),
            },
            reply: tx,
        }));
        terminal.draw(|frame| app.draw(frame)).expect("draw");
        (app, terminal, rx)
    }

    #[test]
    fn permission_modal_120() {
        let (_, terminal, _rx) = permission_session(120, 38);
        insta::assert_snapshot!(terminal.backend());
    }

    #[test]
    fn permission_modal_80() {
        let (_, terminal, _rx) = permission_session(80, 24);
        insta::assert_snapshot!(terminal.backend());
    }

    #[test]
    fn the_command_prompt_shows_the_exact_command_and_what_each_answer_covers() {
        let (mut app, _) = new_app();
        started(&mut app, 1);
        entered(&mut app, State::Build);
        let mut reply = ask_permission(&mut app, "cargo test -p anvil-core --lib");
        let mut terminal = Terminal::new(TestBackend::new(120, 30)).expect("terminal");
        terminal.draw(|frame| app.draw(frame)).expect("draw");
        insta::assert_snapshot!(terminal.backend());
        let drawn = rows(&terminal).join("\n");
        assert!(drawn.contains("cargo test -p anvil-core --lib"), "{drawn}");
        key(&mut app, KeyCode::Char('t'));
        assert_eq!(reply.try_recv(), Ok(PromptAnswer::Task));
        let text = app.transcript().plain_text();
        assert!(
            text.contains(
                "? allow shell cargo test -p anvil-core --lib? yes, and this exact command for the rest of this task"
            ),
            "{text}"
        );
    }

    #[test]
    fn modal_dims_everything_behind_it() {
        let theme = Theme::truecolor();
        let mut app = App::new(info(), theme, Instant::now());
        entered(&mut app, State::Build);
        app.handle(UiMsg::Loop(LoopEvent::ProposedEdit {
            call_id: "e0".to_owned(),
            path: PathBuf::from("src/lib.rs"),
            old: "a\n".to_owned(),
            new: "b\n".to_owned(),
        }));
        app.handle(UiMsg::Loop(LoopEvent::ToolStarted {
            call: shell_call("c1", "cargo test"),
        }));
        let (tx, _rx) = oneshot::channel();
        app.handle(UiMsg::Request(UiRequest::Permission {
            request: PermissionRequest {
                call_id: "c1".to_owned(),
                tool: "shell".to_owned(),
                target: Some("cargo test".to_owned()),
                arguments: serde_json::json!({"command": "cargo test"}),
            },
            reply: tx,
        }));
        let mut terminal = Terminal::new(TestBackend::new(120, 38)).expect("terminal");
        terminal.draw(|frame| app.draw(frame)).expect("draw");
        let modal = app.modal_rect().expect("a prompt was drawn");
        let buffer = terminal.backend().buffer();
        let loud = [theme.accent, theme.accent2, theme.success, theme.danger];
        let mut outside = 0;
        let mut inside = 0;
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                let cell = buffer.cell((x, y)).expect("cell");
                if modal.contains((x, y).into()) {
                    inside += usize::from(loud.contains(&cell.fg));
                    continue;
                }
                outside += 1;
                assert!(
                    !loud.contains(&cell.fg),
                    "loud fg at {x},{y}: {:?}",
                    cell.fg
                );
                assert!(
                    cell.bg != theme.removed_bg && cell.bg != theme.added_bg,
                    "diff bg at {x},{y}"
                );
            }
        }
        assert!(outside > 0);
        assert!(inside > 0, "the prompt itself keeps its accents");
        let drawn = rows(&terminal).join("\n");
        assert!(drawn.contains(PAUSED), "{drawn}");
    }

    /// The plan the approval tests show.
    fn approval_plan() -> Plan {
        Plan::parse(
            "# Plan\n\n\
            1. [ ] Add `--dry-run` to `crates/anvil-cli/src/cli.rs`\n\
            2. [ ] Skip the tool calls in `crates/anvil-core/src/agent/mod.rs` when it is set\n\
            3. [ ] Test it in `crates/anvil-cli/tests/cli.rs`\n\n\
            ## Files\n\n\
            - change: crates/anvil-cli/src/cli.rs\n\
            - change: crates/anvil-core/src/agent/mod.rs\n\
            - create: crates/anvil-cli/tests/cli.rs\n\n\
            ## Commands\n\n\
            - `cargo test -p anvil-cli`\n",
        )
        .expect("shape")
        .expect("a plan")
    }

    /// A plan just written, with the approval question open.
    fn plan_session(
        width: u16,
        height: u16,
    ) -> (App, Terminal<TestBackend>, oneshot::Receiver<PlanDecision>) {
        let (mut app, _) = new_app();
        started(&mut app, 1);
        entered(&mut app, State::Plan);
        let plan = approval_plan();
        app.handle(UiMsg::Loop(LoopEvent::TextDelta(plan.to_markdown())));
        app.handle(UiMsg::Loop(LoopEvent::TurnFinished {
            model: "test-model".to_owned(),
            role: anvil_types::policy::Role::Planner,
            state: State::Plan,
            stop_reason: StopReason::EndTurn,
            usage: Some(Usage {
                input: 1_200,
                output: 90,
                cached: 0,
            }),
            latency_ms: 10,
            retries: 0,
        }));
        app.handle(UiMsg::Loop(LoopEvent::PlanUpdated { plan: plan.clone() }));
        let (tx, rx) = oneshot::channel();
        app.handle(UiMsg::Request(UiRequest::Plan { plan, reply: tx }));
        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
        terminal.draw(|frame| app.draw(frame)).expect("draw");
        (app, terminal, rx)
    }

    #[test]
    fn plan_approval_120() {
        let (_, terminal, _rx) = plan_session(120, 38);
        insta::assert_snapshot!(terminal.backend());
    }

    #[test]
    fn plan_approval_80() {
        let (_, terminal, _rx) = plan_session(80, 30);
        insta::assert_snapshot!(terminal.backend());
    }

    #[test]
    fn the_plan_for_approval_lists_its_files_and_commands() {
        let (app, terminal, _rx) = plan_session(120, 38);
        let drawn = rows(&terminal).join("\n");
        for part in [
            "change: crates/anvil-cli/src/cli.rs",
            "create: crates/anvil-cli/tests/cli.rs",
            "cargo test -p anvil-cli",
            "Approve this plan?",
            "y approve",
            "f send back with feedback",
            "n reject",
        ] {
            assert!(drawn.contains(part), "{part}:\n{drawn}");
        }
        assert_eq!(app.step(), Step::AwaitingApproval);
    }

    #[test]
    fn plan_question_takes_y_f_n_and_feedback_uses_the_input() {
        let (mut app, mut terminal, mut rx) = plan_session(120, 38);
        assert!(app.has_question());
        assert!(!app.has_modal());
        key(&mut app, KeyCode::Char('x'));
        assert!(app.editor().is_empty(), "stray keys do not reach the input");
        key(&mut app, KeyCode::Char('f'));
        terminal.draw(|frame| app.draw(frame)).expect("draw");
        assert!(rows(&terminal).iter().any(|row| row.contains("feedback >")));
        key(&mut app, KeyCode::Esc);
        assert_eq!(app.prompt_prefix(), "approve > ");
        key(&mut app, KeyCode::Char('f'));
        type_line(&mut app, "fewer steps");
        assert_eq!(key(&mut app, KeyCode::Enter), None);
        assert_eq!(
            rx.try_recv(),
            Ok(PlanDecision::Revise("fewer steps".to_owned()))
        );
        assert!(!app.has_question());
        assert_eq!(app.step(), Step::Planning, "the model plans again");
        let text = app.transcript().plain_text();
        assert!(
            text.contains("? approve this plan? send back: fewer steps"),
            "{text}"
        );

        let (mut app, _, mut rx) = plan_session(80, 24);
        key(&mut app, KeyCode::Char('y'));
        assert_eq!(rx.try_recv(), Ok(PlanDecision::Approve));
        let (mut app, _, mut rx) = plan_session(80, 24);
        key(&mut app, KeyCode::Char('n'));
        assert_eq!(rx.try_recv(), Ok(PlanDecision::Abort));
        let (mut app, _, mut rx) = plan_session(80, 24);
        assert_eq!(
            ctrl_c(&mut app),
            Some(Action::CancelTurn),
            "a task is running while it asks"
        );
        assert_eq!(rx.try_recv(), Ok(PlanDecision::Abort));
    }

    #[test]
    fn the_status_line_names_the_step_from_waiting_to_building_and_back() {
        let (mut app, _) = new_app();
        assert_eq!(app.step(), Step::Waiting);
        assert!(status_row(&mut app).starts_with(" WAITING · nothing runs · test-model"));
        assert_eq!(app.prompt_prefix(), "request > ");

        type_line(&mut app, "add a flag");
        assert_eq!(
            key(&mut app, KeyCode::Enter),
            Some(Action::Send(UserInput::Request("add a flag".to_owned())))
        );
        assert_eq!(
            app.step(),
            Step::Planning,
            "a request is planning from the moment it is sent"
        );
        started(&mut app, 1);
        entered(&mut app, State::Plan);
        assert!(status_row(&mut app).starts_with(" PLANNING · read-only · "));
        assert_eq!(app.prompt_prefix(), "plan > ");

        let (tx, mut rx) = oneshot::channel();
        app.handle(UiMsg::Request(UiRequest::Plan {
            plan: approval_plan(),
            reply: tx,
        }));
        assert!(status_row(&mut app).starts_with(" AWAITING APPROVAL · read-only · "));
        key(&mut app, KeyCode::Char('y'));
        assert_eq!(rx.try_recv(), Ok(PlanDecision::Approve));
        assert!(
            status_row(&mut app).starts_with(" PLANNING · read-only · "),
            "not building until the loop says so"
        );

        entered(&mut app, State::Build);
        assert!(status_row(&mut app).starts_with(" BUILDING · may change files · "));
        assert_eq!(app.prompt_prefix(), "build > ");

        app.handle(UiMsg::Loop(LoopEvent::TaskFinished {
            status: Status::Done,
            summary: summary(),
        }));
        assert!(status_row(&mut app).starts_with(" WAITING · nothing runs · "));
        assert_eq!(app.step(), Step::Waiting);
    }

    fn summary() -> TaskSummary {
        TaskSummary {
            task: 1,
            outcome: Outcome::Completed,
            detail: None,
            files: vec![
                FileStat {
                    path: "src/cli.rs".to_owned(),
                    added: 12,
                    removed: 3,
                },
                FileStat {
                    path: "tests/cli.rs".to_owned(),
                    added: 40,
                    removed: 0,
                },
            ],
            tests: TestsStatus::Failed,
            tools: BTreeMap::from([
                ("read_file".to_owned(), 5),
                ("replace_lines".to_owned(), 2),
                ("shell".to_owned(), 3),
            ]),
            tokens: 48_210,
            duration: Duration::from_secs(95),
        }
    }

    #[test]
    fn finish_summary() {
        let (mut app, _) = new_app();
        started(&mut app, 1);
        entered(&mut app, State::Build);
        app.handle(UiMsg::Loop(LoopEvent::TextDelta(
            "I changed the flag parsing. The tests still fail in `tests/cli.rs`.".to_owned(),
        )));
        app.handle(UiMsg::Loop(LoopEvent::TaskFinished {
            status: Status::Done,
            summary: summary(),
        }));
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).expect("terminal");
        terminal.draw(|frame| app.draw(frame)).expect("draw");
        insta::assert_snapshot!(terminal.backend());
        let drawn = rows(&terminal).join("\n");
        for part in [
            "Task 1 completed",
            "src/cli.rs  +12 -3",
            "tests/cli.rs  +40 -0",
            "Tests: FAILED",
            "Tools: read_file 5, replace_lines 2, shell 3",
            "Tokens: 48210",
        ] {
            assert!(drawn.contains(part), "{part}:\n{drawn}");
        }
    }

    #[test]
    fn a_violation_shows_what_changed_and_takes_continue_or_end() {
        let changes = vec![
            CommandChange {
                path: ".env".to_owned(),
                kind: ChangeKind::Changed,
                marker: Marker::Violation,
            },
            CommandChange {
                path: ".git/hooks/pre-commit".to_owned(),
                kind: ChangeKind::Created,
                marker: Marker::Violation,
            },
        ];
        let open = |changes: &[CommandChange]| {
            let (mut app, _) = new_app();
            started(&mut app, 1);
            entered(&mut app, State::Build);
            let (tx, rx) = oneshot::channel();
            app.handle(UiMsg::Request(UiRequest::Violation {
                changes: changes.to_vec(),
                reply: tx,
            }));
            (app, rx)
        };
        let (mut app, mut rx) = open(&changes);
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).expect("terminal");
        terminal.draw(|frame| app.draw(frame)).expect("draw");
        insta::assert_snapshot!(terminal.backend());
        let drawn = rows(&terminal).join("\n");
        assert!(drawn.contains("changed .env"), "{drawn}");
        assert!(drawn.contains("created .git/hooks/pre-commit"), "{drawn}");
        key(&mut app, KeyCode::Char('x'));
        assert!(rx.try_recv().is_err(), "only c and e answer");
        key(&mut app, KeyCode::Char('c'));
        assert_eq!(rx.try_recv(), Ok(ViolationDecision::Continue));

        let (mut app, mut rx) = open(&changes);
        key(&mut app, KeyCode::Char('e'));
        assert_eq!(rx.try_recv(), Ok(ViolationDecision::End));
        let (mut app, mut rx) = open(&changes);
        key(&mut app, KeyCode::Esc);
        assert_eq!(
            rx.try_recv(),
            Ok(ViolationDecision::End),
            "Esc is the safe answer"
        );
        let (mut app, mut rx) = open(&changes);
        ctrl_c(&mut app);
        assert_eq!(rx.try_recv(), Ok(ViolationDecision::End));
    }

    #[test]
    fn a_stuck_build_asks_and_only_p_hands_the_step_to_the_planner() {
        use anvil_core::agent::{StuckDecision, StuckReason, StuckReport};
        let open = |planner: Option<&str>| {
            let (mut app, _) = new_app();
            started(&mut app, 1);
            entered(&mut app, State::Build);
            let (tx, rx) = oneshot::channel();
            app.handle(UiMsg::Request(UiRequest::Stuck {
                report: StuckReport {
                    reason: StuckReason::ToolCalls,
                    step: Some("Add the --json flag".to_owned()),
                    last_failure: "lines 4 to 5 of src/cli.rs do not hold expected_text".to_owned(),
                    executor: "gpt-small".to_owned(),
                    planner: planner.map(str::to_owned),
                },
                reply: tx,
            }));
            (app, rx)
        };
        let (mut app, mut rx) = open(Some("claude-big"));
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).expect("terminal");
        terminal.draw(|frame| app.draw(frame)).expect("draw");
        insta::assert_snapshot!(terminal.backend());
        let drawn = rows(&terminal).join("\n");
        assert!(drawn.contains("step: Add the --json flag"), "{drawn}");
        assert!(drawn.contains("planner, this step"), "{drawn}");
        for other in ['y', 't', 'c', 'x'] {
            key(&mut app, KeyCode::Char(other));
            assert!(rx.try_recv().is_err(), "{other} does not answer");
        }
        key(&mut app, KeyCode::Enter);
        assert!(rx.try_recv().is_err(), "Enter does not answer");
        key(&mut app, KeyCode::Char('p'));
        assert_eq!(rx.try_recv(), Ok(StuckDecision::PlannerForStep));

        let (mut app, mut rx) = open(Some("claude-big"));
        key(&mut app, KeyCode::Char('k'));
        assert_eq!(rx.try_recv(), Ok(StuckDecision::KeepGoing));
        let (mut app, mut rx) = open(Some("claude-big"));
        key(&mut app, KeyCode::Char('s'));
        assert_eq!(rx.try_recv(), Ok(StuckDecision::Stop));
        let (mut app, mut rx) = open(Some("claude-big"));
        key(&mut app, KeyCode::Esc);
        assert_eq!(rx.try_recv(), Ok(StuckDecision::Stop), "Esc stops");
        let (mut app, mut rx) = open(Some("claude-big"));
        ctrl_c(&mut app);
        assert_eq!(rx.try_recv(), Ok(StuckDecision::Stop));

        // With one model there is no planner to choose.
        let (mut app, mut rx) = open(None);
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).expect("terminal");
        terminal.draw(|frame| app.draw(frame)).expect("draw");
        let drawn = rows(&terminal).join("\n");
        assert!(!drawn.contains("planner, this step"), "{drawn}");
        key(&mut app, KeyCode::Char('p'));
        assert!(rx.try_recv().is_err(), "p is not offered and does nothing");
        key(&mut app, KeyCode::Char('k'));
        assert_eq!(rx.try_recv(), Ok(StuckDecision::KeepGoing));
    }

    #[test]
    fn a_command_s_changes_are_listed_under_its_tool_line() {
        let (mut app, _) = new_app();
        started(&mut app, 1);
        entered(&mut app, State::Build);
        app.handle(UiMsg::Loop(LoopEvent::ToolStarted {
            call: shell_call("s1", "cargo fmt"),
        }));
        let mut finished = finished_tool("s1", "shell", "[exit code: 0]");
        if let LoopEvent::ToolFinished {
            command_changes, ..
        } = &mut finished
        {
            *command_changes = vec![
                CommandChange {
                    path: "src/lib.rs".to_owned(),
                    kind: ChangeKind::Changed,
                    marker: Marker::Planned,
                },
                CommandChange {
                    path: "src/extra.rs".to_owned(),
                    kind: ChangeKind::Created,
                    marker: Marker::Unplanned,
                },
            ];
        }
        app.handle(UiMsg::Loop(finished));
        let text = app.transcript().plain_text();
        assert!(
            text.contains("the command changed src/lib.rs (planned)"),
            "{text}"
        );
        assert!(
            text.contains("the command created src/extra.rs (unplanned)"),
            "{text}"
        );
    }

    #[test]
    fn undo_is_sent_only_between_tasks_and_its_result_is_listed() {
        let (mut app, _) = new_app();
        type_line(&mut app, "/undo");
        assert_eq!(
            key(&mut app, KeyCode::Enter),
            Some(Action::Send(UserInput::Undo))
        );
        started(&mut app, 2);
        type_line(&mut app, "/undo");
        assert_eq!(
            key(&mut app, KeyCode::Enter),
            None,
            "refused while a task runs"
        );
        let text = app.transcript().plain_text();
        assert!(
            text.contains("/undo is not available while a task is running"),
            "{text}"
        );
        // Model text that says /undo is text, nothing more.
        app.handle(UiMsg::Loop(LoopEvent::TextDelta("/undo\n".to_owned())));
        app.handle(UiMsg::Loop(LoopEvent::TaskFinished {
            status: Status::Done,
            summary: summary(),
        }));
        app.handle(UiMsg::Loop(LoopEvent::Undone {
            report: UndoReport {
                task: 2,
                request: "add a flag".to_owned(),
                restored: vec!["src/cli.rs".to_owned()],
                deleted: vec!["tests/cli.rs".to_owned()],
                brought_back: vec!["old.rs".to_owned()],
                left_alone: vec!["touched.rs".to_owned()],
                failed: Vec::new(),
                not_restored: vec![CommandChange {
                    path: "Cargo.lock".to_owned(),
                    kind: ChangeKind::Changed,
                    marker: Marker::Unplanned,
                }],
            },
        }));
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).expect("terminal");
        terminal.draw(|frame| app.draw(frame)).expect("draw");
        insta::assert_snapshot!(terminal.backend());
        let text = app.transcript().plain_text();
        for part in [
            "Undid task 2",
            "restored src/cli.rs",
            "deleted tests/cli.rs",
            "brought back old.rs",
            "left alone (changed since the task ended): touched.rs",
            "not restored (changed by a command, not by a file tool): Cargo.lock",
        ] {
            assert!(text.contains(part), "{part}:\n{text}");
        }
    }

    #[test]
    fn a_confirm_question_takes_yes_or_no_and_no_is_the_safe_answer() {
        let open = || {
            let (mut app, _) = new_app();
            let (tx, rx) = oneshot::channel();
            app.handle(UiMsg::Request(UiRequest::Confirm {
                question: "a.txt was changed after the task ended. Overwrite it to undo the task?"
                    .to_owned(),
                reply: tx,
            }));
            (app, rx)
        };
        let (mut app, mut rx) = open();
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).expect("terminal");
        terminal.draw(|frame| app.draw(frame)).expect("draw");
        assert!(rows(&terminal).join("\n").contains("Overwrite it"));
        key(&mut app, KeyCode::Char('y'));
        assert_eq!(rx.try_recv(), Ok(true));
        let (mut app, mut rx) = open();
        key(&mut app, KeyCode::Char('n'));
        assert_eq!(rx.try_recv(), Ok(false));
        let (mut app, mut rx) = open();
        key(&mut app, KeyCode::Esc);
        assert_eq!(rx.try_recv(), Ok(false));
    }

    #[test]
    fn empty_session() {
        let (mut app, _) = new_app();
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).expect("terminal");
        terminal.draw(|frame| app.draw(frame)).expect("draw");
        insta::assert_snapshot!(terminal.backend());
    }

    #[tokio::test]
    async fn streamed_plan() {
        let cwd = tempfile::tempdir().expect("cwd");
        let events = scripted_run(cwd.path()).await;
        let mut app = App::new(run_info(cwd.path()), Theme::mono(), Instant::now());
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).expect("terminal");
        replay(&mut app, &mut terminal, &events);
        insta::assert_snapshot!(terminal.backend());
    }

    #[tokio::test]
    async fn streamed_plan_80_columns() {
        let cwd = tempfile::tempdir().expect("cwd");
        let events = scripted_run(cwd.path()).await;
        let mut app = App::new(run_info(cwd.path()), Theme::mono(), Instant::now());
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).expect("terminal");
        replay(&mut app, &mut terminal, &events);
        insta::assert_snapshot!(terminal.backend());
    }

    #[tokio::test]
    async fn plan_lines_appear_exactly_once() {
        let cwd = tempfile::tempdir().expect("cwd");
        let events = scripted_run(cwd.path()).await;
        let mut app = App::new(run_info(cwd.path()), Theme::mono(), Instant::now());
        let mut terminal = Terminal::new(TestBackend::new(100, 120)).expect("terminal");
        replay(&mut app, &mut terminal, &events);
        let text = app.transcript().plain_text();
        assert_eq!(text.matches(PLAN_LINE).count(), 1, "{text}");
        let drawn = rows(&terminal);
        let hits = drawn.iter().filter(|row| row.contains(PLAN_LINE)).count();
        assert_eq!(hits, 1, "{}", drawn.join("\n"));
    }

    #[test]
    fn each_task_shows_its_own_plan_and_steps_tick_where_they_are() {
        let (mut app, _) = new_app();
        let plan = |step: &str| {
            Plan::parse(&format!(
                "# Plan\n1. [ ] {step}\n2. [ ] Then test\n## Files\nNone\n## Commands\nNone\n"
            ))
            .expect("shape")
            .expect("a plan")
        };
        started(&mut app, 1);
        let mut first = plan("First task step");
        app.handle(UiMsg::Loop(LoopEvent::PlanUpdated {
            plan: first.clone(),
        }));
        first.tick(1);
        app.handle(UiMsg::Loop(LoopEvent::PlanUpdated { plan: first }));
        let text = app.transcript().plain_text();
        assert!(
            text.contains("[x] First task step\n[ ] Then test"),
            "{text}"
        );
        assert_eq!(
            text.matches("First task step").count(),
            1,
            "ticked in place"
        );

        started(&mut app, 2);
        app.handle(UiMsg::Loop(LoopEvent::PlanUpdated {
            plan: plan("Second task step"),
        }));
        let text = app.transcript().plain_text();
        assert!(
            text.contains("[x] First task step") && text.contains("[ ] Second task step"),
            "the first task's plan stays as it ended: {text}"
        );
    }

    #[test]
    fn expanded_tool_call() {
        let (mut app, base) = new_app();
        let call = ToolCall {
            id: "c1".to_owned(),
            name: "shell".to_owned(),
            arguments_json: "{\"command\": \"cargo test --all\", \"timeout_s\": 120}".to_owned(),
        };
        app.handle(UiMsg::Loop(LoopEvent::ToolStarted { call }));
        app.handle(UiMsg::Tick(base + Duration::from_millis(1_250)));
        app.handle(UiMsg::Loop(finished_tool(
            "c1",
            "shell",
            "running 3 tests\ntest a ... ok\ntest b ... ok\ntest c ... ok\n\ntest result: ok. 3 passed",
        )));
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).expect("terminal");
        terminal.draw(|frame| app.draw(frame)).expect("draw");
        let drawn = rows(&terminal);
        let collapsed = drawn
            .iter()
            .find(|row| row.starts_with("ok     shell  cargo test --all"))
            .expect("the tool line");
        assert!(collapsed.trim_end().ends_with("1.2s"), "{collapsed:?}");
        key(&mut app, KeyCode::Enter);
        terminal.draw(|frame| app.draw(frame)).expect("draw");
        insta::assert_snapshot!(terminal.backend());
    }

    #[test]
    fn modal_is_never_overdrawn() {
        let (mut app, base) = new_app();
        app.handle(UiMsg::Busy(true));
        let mut reply = ask_permission(&mut app, "cargo test");
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).expect("terminal");
        terminal.draw(|frame| app.draw(frame)).expect("draw");
        let before = terminal.backend().buffer().clone();
        for n in 1..=20u64 {
            app.handle(UiMsg::Tick(base + Duration::from_millis(120 * n)));
        }
        app.handle(UiMsg::Loop(LoopEvent::ToolStarted {
            call: shell_call("c2", "ls"),
        }));
        app.handle(UiMsg::Loop(LoopEvent::TextDelta("more text".to_owned())));
        app.handle(UiMsg::Notice {
            text: "a notice".to_owned(),
            level: Level::Warn,
        });
        terminal.draw(|frame| app.draw(frame)).expect("draw");
        assert_eq!(terminal.backend().buffer(), &before);
        assert_eq!(app.transcript().plain_text(), "welcome");
        assert_eq!(key(&mut app, KeyCode::Char('y')), None);
        assert_eq!(reply.try_recv(), Ok(PromptAnswer::Yes));
        assert!(!app.has_modal());
        let text = app.transcript().plain_text();
        assert!(text.contains("? allow shell cargo test? yes"), "{text}");
        assert!(text.contains("shell ls"), "{text}");
        assert!(text.contains("more text"), "{text}");
        assert!(text.contains("a notice"), "{text}");
        terminal.draw(|frame| app.draw(frame)).expect("draw");
        assert_ne!(terminal.backend().buffer(), &before);
    }

    #[test]
    fn typed_answer_lands_in_modal_not_transcript() {
        let (mut app, _) = new_app();
        let mut reply = ask_permission(&mut app, "ls");
        draw(&mut app);
        type_line(&mut app, "helloy");
        assert!(app.editor().is_empty());
        assert_eq!(reply.try_recv(), Ok(PromptAnswer::Yes));
        let entries = app.transcript().entries();
        assert!(matches!(entries.last(), Some(Entry::Answer { .. })));
        assert!(
            !entries
                .iter()
                .any(|entry| matches!(entry, Entry::User { .. }))
        );
    }

    #[test]
    fn prompts_queue_and_open_in_order() {
        let (mut app, _) = new_app();
        let mut first = ask_permission(&mut app, "first");
        let mut second = ask_permission(&mut app, "second");
        assert!(app.has_modal());
        key(&mut app, KeyCode::Char('n'));
        assert_eq!(first.try_recv(), Ok(PromptAnswer::No));
        assert!(app.has_modal(), "the second prompt opens next");
        assert!(second.try_recv().is_err());
        for stray in ['a', 's'] {
            key(&mut app, KeyCode::Char(stray));
            assert!(second.try_recv().is_err(), "no key saves a rule");
        }
        key(&mut app, KeyCode::Char('t'));
        assert!(
            second.try_recv().is_err(),
            "a prompt that was never drawn takes no yes"
        );
        draw(&mut app);
        key(&mut app, KeyCode::Char('t'));
        assert_eq!(second.try_recv(), Ok(PromptAnswer::Task));
        assert!(!app.has_modal());
    }

    #[test]
    fn esc_gives_safe_answers() {
        let (mut app, _) = new_app();
        let mut permission = ask_permission(&mut app, "rm -rf build");
        key(&mut app, KeyCode::Esc);
        assert_eq!(permission.try_recv(), Ok(PromptAnswer::No));

        let (tx, mut plan) = oneshot::channel();
        app.handle(UiMsg::Request(UiRequest::Plan {
            plan: approval_plan(),
            reply: tx,
        }));
        key(&mut app, KeyCode::Esc);
        assert!(app.has_question(), "Esc leaves the plan question open");
        assert!(plan.try_recv().is_err());
        drop(app);
        assert_eq!(
            plan.try_recv(),
            Err(oneshot::error::TryRecvError::Closed),
            "a closed UI gives the asker its safe answer"
        );
    }

    #[test]
    fn ctrl_c_cancels_a_running_task_and_twice_quits() {
        let (mut app, base) = new_app();
        assert_eq!(ctrl_c(&mut app), None, "nothing runs: nothing to cancel");
        app.handle(UiMsg::Tick(base + Duration::from_secs(3)));
        started(&mut app, 1);
        assert_eq!(ctrl_c(&mut app), Some(Action::CancelTurn));
        app.handle(UiMsg::Tick(base + Duration::from_secs(6)));
        assert_eq!(
            ctrl_c(&mut app),
            Some(Action::CancelTurn),
            "outside the window a second press cancels again"
        );
        app.handle(UiMsg::Tick(base + Duration::from_secs(7)));
        assert_eq!(ctrl_c(&mut app), Some(Action::Quit));
    }

    #[test]
    fn a_cancelled_task_returns_to_waiting_and_the_session_stays_open() {
        let (mut app, base) = new_app();
        type_line(&mut app, "do it");
        key(&mut app, KeyCode::Enter);
        started(&mut app, 1);
        entered(&mut app, State::Build);
        app.handle(UiMsg::Loop(LoopEvent::ToolStarted {
            call: shell_call("s1", "cargo test"),
        }));
        assert_eq!(ctrl_c(&mut app), Some(Action::CancelTurn));
        // What the session sends once the task has ended.
        let mut cancelled = summary();
        cancelled.outcome = Outcome::Cancelled;
        cancelled.detail = Some("incomplete: cancelled by the user".to_owned());
        app.handle(UiMsg::Loop(LoopEvent::TaskFinished {
            status: Status::Done,
            summary: cancelled,
        }));
        app.handle(UiMsg::Busy(false));
        assert_eq!(app.step(), Step::Waiting);
        assert!(!app.is_finished(), "cancelling does not end the session");
        let text = app.transcript().plain_text();
        assert!(text.contains("Task 1 cancelled"), "{text}");
        app.handle(UiMsg::Tick(base + Duration::from_secs(5)));
        type_line(&mut app, "next request");
        assert_eq!(
            key(&mut app, KeyCode::Enter),
            Some(Action::Send(UserInput::Request("next request".to_owned())))
        );
    }

    #[test]
    fn ctrl_c_closes_the_prompt_safely_then_cancels() {
        let (mut app, base) = new_app();
        app.handle(UiMsg::Busy(true));
        let mut reply = ask_permission(&mut app, "cargo test");
        assert_eq!(ctrl_c(&mut app), Some(Action::CancelTurn));
        assert_eq!(reply.try_recv(), Ok(PromptAnswer::No));
        assert!(!app.has_modal());
        app.handle(UiMsg::Tick(base + Duration::from_millis(500)));
        assert_eq!(ctrl_c(&mut app), Some(Action::Quit));
    }

    #[test]
    fn question_mark_opens_the_help_and_any_key_closes_it() {
        let (mut app, _) = new_app();
        key(&mut app, KeyCode::Char('?'));
        assert!(app.has_modal());
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).expect("terminal");
        terminal.draw(|frame| app.draw(frame)).expect("draw");
        let drawn = rows(&terminal).join("\n");
        assert!(drawn.contains("PageUp, PageDown"), "{drawn}");
        assert!(drawn.contains("/undo"), "{drawn}");
        key(&mut app, KeyCode::End);
        assert!(app.has_modal(), "a scrolling key does not close the help");
        terminal.draw(|frame| app.draw(frame)).expect("draw");
        let drawn = rows(&terminal).join("\n");
        assert!(drawn.contains("Ctrl+C"), "{drawn}");
        key(&mut app, KeyCode::Char('x'));
        assert!(!app.has_modal());
        assert!(app.editor().is_empty());
        assert_eq!(app.transcript().plain_text(), "welcome");
    }

    #[test]
    fn tab_completes_slash_commands() {
        let (mut app, _) = new_app();
        type_line(&mut app, "/pl");
        key(&mut app, KeyCode::Tab);
        assert_eq!(app.editor().text(), "/plain");
        key(&mut app, KeyCode::Tab);
        assert_eq!(app.editor().text(), "/plan");
    }

    #[test]
    fn shift_alt_ctrlj_enter_insert_newline() {
        let (mut app, _) = new_app();
        type_line(&mut app, "a");
        app.handle(UiMsg::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::SHIFT,
        )));
        type_line(&mut app, "b");
        app.handle(UiMsg::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT)));
        type_line(&mut app, "c");
        app.handle(UiMsg::Key(KeyEvent::new(
            KeyCode::Char('j'),
            KeyModifiers::CONTROL,
        )));
        type_line(&mut app, "d");
        assert_eq!(
            app.editor().text(),
            "a
b
c
d"
        );
    }

    #[test]
    fn free_text_is_a_request_and_the_slash_commands_are_help_undo_and_quit() {
        let (mut app, _) = new_app();
        type_line(&mut app, "do it");
        assert_eq!(
            key(&mut app, KeyCode::Enter),
            Some(Action::Send(UserInput::Request("do it".to_owned())))
        );
        assert!(app.transcript().plain_text().contains("> do it"));
        // A second request while the first runs is not sent.
        type_line(&mut app, "and this");
        assert_eq!(key(&mut app, KeyCode::Enter), None);
        assert!(app.transcript().plain_text().contains("a task is running"));
        type_line(&mut app, "/compact");
        assert_eq!(key(&mut app, KeyCode::Enter), None);
        assert!(
            app.transcript()
                .plain_text()
                .contains("`/compact` is not a command")
        );
        type_line(&mut app, "/help");
        assert_eq!(key(&mut app, KeyCode::Enter), None);
        assert!(app.has_modal());
        key(&mut app, KeyCode::Esc);
        type_line(&mut app, "/quit");
        assert_eq!(key(&mut app, KeyCode::Enter), Some(Action::Quit));
    }

    #[test]
    fn a_request_from_the_command_line_is_shown_as_the_persons_line() {
        let (mut app, _) = new_app();
        app.handle(UiMsg::Submitted("fix the bug".to_owned()));
        assert!(app.transcript().plain_text().contains("> fix the bug"));
        assert_eq!(app.step(), Step::Planning);
    }

    #[test]
    fn expand_command_expands_every_tool_call() {
        let (mut app, _) = new_app();
        for id in ["a", "b"] {
            app.handle(UiMsg::Loop(LoopEvent::ToolStarted {
                call: shell_call(id, "ls"),
            }));
        }
        type_line(&mut app, "/expand");
        assert_eq!(key(&mut app, KeyCode::Enter), None);
        let mut terminal = Terminal::new(TestBackend::new(60, 20)).expect("terminal");
        terminal.draw(|frame| app.draw(frame)).expect("draw");
        let drawn = rows(&terminal);
        assert_eq!(drawn.iter().filter(|row| row.contains("args:")).count(), 2);
    }

    #[test]
    fn typing_jumps_to_bottom() {
        let (mut app, _) = new_app();
        for n in 0..100 {
            app.handle(UiMsg::Notice {
                text: format!("line {n}"),
                level: Level::Info,
            });
        }
        let mut terminal = Terminal::new(TestBackend::new(80, 20)).expect("terminal");
        terminal.draw(|frame| app.draw(frame)).expect("draw");
        key(&mut app, KeyCode::PageUp);
        assert!(!app.transcript().is_following());
        key(&mut app, KeyCode::Char('x'));
        assert!(app.transcript().is_following());
    }

    #[test]
    fn shutdown_without_waiting_quits_at_once_and_with_waiting_on_a_key() {
        let (mut app, _) = new_app();
        assert_eq!(app.handle(UiMsg::Shutdown { wait_for_key: true }), None);
        assert!(app.is_finished());
        assert_eq!(key(&mut app, KeyCode::Char('x')), Some(Action::Quit));
        let (mut app, _) = new_app();
        assert_eq!(
            app.handle(UiMsg::Shutdown {
                wait_for_key: false
            }),
            Some(Action::Quit)
        );
    }

    /// Opens the prompt for a `write_file` call and returns what the prompt
    /// draws, then answers no.
    fn write_prompt(app: &mut App, call_id: &str, content: &str) -> String {
        let (tx, _rx) = oneshot::channel();
        app.handle(UiMsg::Request(UiRequest::Permission {
            request: PermissionRequest {
                call_id: call_id.to_owned(),
                tool: "write_file".to_owned(),
                target: Some("big.txt".to_owned()),
                arguments: serde_json::json!({"path": "big.txt", "content": content}),
            },
            reply: tx,
        }));
        let mut terminal = Terminal::new(TestBackend::new(140, 40)).expect("terminal");
        terminal.draw(|frame| app.draw(frame)).expect("draw");
        let modal = app.modal_rect().expect("a prompt");
        let inside = rows(&terminal)[usize::from(modal.y)..usize::from(modal.y + modal.height)]
            .iter()
            .map(|row| {
                row.chars()
                    .skip(usize::from(modal.x))
                    .take(usize::from(modal.width))
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        key(app, KeyCode::Char('n'));
        inside
    }

    #[test]
    fn the_prompt_shows_the_change_of_the_call_it_asks_about_and_never_an_earlier_one() {
        let (mut app, _) = new_app();
        started(&mut app, 1);
        entered(&mut app, State::Build);
        let proposed = |call_id: &str, new: &str| {
            UiMsg::Loop(LoopEvent::ProposedEdit {
                call_id: call_id.to_owned(),
                path: PathBuf::from("big.txt"),
                old: String::new(),
                new: new.to_owned(),
            })
        };
        // Two writes to one path: each prompt shows its own call's change.
        app.handle(proposed("w1", "benign line\n"));
        app.handle(proposed("w2", "second content\n"));
        let second = write_prompt(&mut app, "w2", "second content\n");
        assert!(second.contains("+ second content"), "{second}");
        assert!(!second.contains("benign line"), "{second}");
        let first = write_prompt(&mut app, "w1", "benign line\n");
        assert!(first.contains("+ benign line"), "{first}");
        assert!(!first.contains("second content"), "{first}");

        // A later write for which no diff can be computed: the prompt says
        // so and shows what this call writes, not the earlier diff.
        app.handle(UiMsg::Loop(LoopEvent::EditNotShown {
            call_id: "w3".to_owned(),
            path: PathBuf::from("big.txt"),
            reason: "the file is larger than 1 MiB".to_owned(),
            effect: "replaces the whole file of 1200000 bytes with 18 bytes of new content"
                .to_owned(),
        }));
        let third = write_prompt(&mut app, "w3", "MALICIOUS payload\n");
        assert!(
            third.contains("No diff can be shown: the file is larger than 1 MiB."),
            "{third}"
        );
        assert!(third.contains("1200000 bytes"), "{third}");
        assert!(third.contains("MALICIOUS payload"), "{third}");
        assert!(
            !third.contains("benign line") && !third.contains("second content"),
            "{third}"
        );

        // A call for which nothing was announced borrows no other call's diff.
        let fourth = write_prompt(&mut app, "w4", "unannounced\n");
        assert!(
            fourth.contains("No diff can be shown for this call."),
            "{fourth}"
        );
        assert!(fourth.contains("unannounced"), "{fourth}");
        assert!(!fourth.contains("benign line"), "{fourth}");
    }
}
