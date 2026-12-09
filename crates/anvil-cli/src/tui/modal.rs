//! Prompts drawn over the transcript: tool permission, a violation, a
//! yes-or-no question and the key help.
//! While one is open every key goes to it, the screen behind it is dimmed,
//! and nothing else changes until it is answered.

use anvil_core::agent::{StuckDecision, StuckReport, ViolationDecision};
use anvil_core::tools::shell::DEFAULT_TIMEOUT_S;
use anvil_core::tools::{CommandChange, DEFAULT_OUTPUT_CAP, PermissionRequest, PromptAnswer};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph};
use tokio::sync::oneshot;
use unicode_width::UnicodeWidthStr;

use super::diff::EditPreview;
use super::keys;
use super::layout::centered;
use super::theme::{Shade, Theme};
use super::transcript::diff_lines;
use super::wrap::{segments, wrap};

/// The prompt's share of the screen width.
const WIDTH_PERCENT: u16 = 60;

/// The key help's share of the screen width: its lines are long.
const HELP_WIDTH_PERCENT: u16 = 90;

/// Rows the prompt needs besides the payload: borders, context, gaps,
/// the inset box's borders, the limits line and the choices line.
const FIXED_ROWS: u16 = 10;

/// The tools whose call changes a file, for which a prompt shows the
/// change or says that it cannot.
const FILE_TOOLS: [&str; 3] = ["replace_lines", "write_file", "delete_file"];

/// Most lines of one text argument a prompt shows when there is no diff.
const ARGUMENT_LINES: usize = 40;

/// What the inset box's lower border says while payload lies below it.
const MORE_BELOW: &str = " more below: scroll to the end to answer yes ";

/// A prompt waiting for the user.
#[derive(Debug)]
pub enum Modal {
    /// May this tool call run?
    Permission {
        /// What is about to run.
        request: PermissionRequest,
        /// What was announced for this very call: the change it would
        /// make, or that no diff can be shown.
        edit: Option<EditPreview>,
        /// Where the answer goes.
        reply: oneshot::Sender<PromptAnswer>,
        /// First payload line shown.
        scroll: usize,
        /// Whether a draw has shown the last line of the payload. Until
        /// then `y` and `t` do not answer: nobody approves a command or a
        /// change whose end was never on screen.
        end_shown: bool,
        /// Whether the last draw left payload below the box.
        more_below: bool,
    },
    /// A command changed files it must not touch. Go on, or end the task?
    Violation {
        /// What changed.
        changes: Vec<CommandChange>,
        /// Where the decision goes.
        reply: oneshot::Sender<ViolationDecision>,
        /// First payload line shown.
        scroll: usize,
    },
    /// The build is stuck. Keep going, hand the step to the planner, or
    /// stop? The planner is offered only when it is another model.
    Stuck {
        /// Why the task paused and which models there are.
        report: StuckReport,
        /// Where the decision goes.
        reply: oneshot::Sender<StuckDecision>,
        /// First payload line shown.
        scroll: usize,
    },
    /// A yes-or-no question of the session.
    Confirm {
        /// The question.
        question: String,
        /// Where the answer goes.
        reply: oneshot::Sender<bool>,
        /// First payload line shown.
        scroll: usize,
    },
    /// The key help.
    Help {
        /// First payload line shown.
        scroll: usize,
    },
}

/// What a prompt was answered with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    /// A permission answer.
    Permission(PromptAnswer),
    /// What to do after a violation.
    Violation(ViolationDecision),
    /// What to do with a stuck build.
    Stuck(StuckDecision),
    /// The answer to a yes-or-no question.
    Confirm(bool),
    /// The help was closed.
    Help,
}

/// One `key description` choice on the last line of a prompt.
struct Choice {
    key: &'static str,
    label: &'static str,
    shade: Shade,
}

impl Modal {
    /// The permission prompt for a call.
    ///
    /// # Arguments
    ///
    /// * `request` - What is about to run.
    /// * `edit` - What was announced for this call, when anything was.
    /// * `reply` - Where the answer goes.
    ///
    /// # Returns
    ///
    /// The prompt. It takes `y` and `t` once a draw has shown the end of
    /// what it asks about.
    pub fn permission(
        request: PermissionRequest,
        edit: Option<EditPreview>,
        reply: oneshot::Sender<PromptAnswer>,
    ) -> Self {
        Modal::Permission {
            request,
            edit,
            reply,
            scroll: 0,
            end_shown: false,
            more_below: false,
        }
    }

    /// The prompt after a command changed files it must not touch.
    ///
    /// # Arguments
    ///
    /// * `changes` - What changed.
    /// * `reply` - Where the decision goes.
    ///
    /// # Returns
    ///
    /// The prompt.
    pub fn violation(
        changes: Vec<CommandChange>,
        reply: oneshot::Sender<ViolationDecision>,
    ) -> Self {
        Modal::Violation {
            changes,
            reply,
            scroll: 0,
        }
    }

    /// The question about a stuck build.
    ///
    /// # Arguments
    ///
    /// * `report` - Why the task paused and which models there are.
    /// * `reply` - Where the decision goes.
    ///
    /// # Returns
    ///
    /// The prompt.
    pub fn stuck(report: StuckReport, reply: oneshot::Sender<StuckDecision>) -> Self {
        Modal::Stuck {
            report,
            reply,
            scroll: 0,
        }
    }

    /// A yes-or-no question.
    ///
    /// # Arguments
    ///
    /// * `question` - The question.
    /// * `reply` - Where the answer goes.
    ///
    /// # Returns
    ///
    /// The prompt.
    pub fn confirm(question: String, reply: oneshot::Sender<bool>) -> Self {
        Modal::Confirm {
            question,
            reply,
            scroll: 0,
        }
    }

    /// The key help.
    ///
    /// # Returns
    ///
    /// The prompt.
    pub fn help() -> Self {
        Modal::Help { scroll: 0 }
    }

    /// What a "for the rest of this task" answer to this prompt covers:
    /// one file, or one exact command. Nothing wider can be approved.
    fn task_scope(&self) -> &'static str {
        match self {
            Modal::Permission { request, .. } if request.tool == "shell" => "this exact command",
            _ => "this file",
        }
    }

    /// The answer as the transcript records it.
    ///
    /// # Arguments
    ///
    /// * `answer` - The answer given.
    ///
    /// # Returns
    ///
    /// A short label that says what the answer covers.
    pub fn label(&self, answer: &Answer) -> String {
        match answer {
            Answer::Permission(PromptAnswer::Yes) => "yes".to_owned(),
            Answer::Permission(PromptAnswer::No) => "no".to_owned(),
            Answer::Permission(PromptAnswer::Task) => {
                format!("yes, and {} for the rest of this task", self.task_scope())
            }
            Answer::Violation(ViolationDecision::Continue) => "continue the task".to_owned(),
            Answer::Violation(ViolationDecision::End) => "end the task".to_owned(),
            Answer::Stuck(decision) => decision.in_words().to_owned(),
            Answer::Confirm(true) => "yes".to_owned(),
            Answer::Confirm(false) => "no".to_owned(),
            Answer::Help => String::new(),
        }
    }

    /// The question, as the transcript records it; the help has none.
    ///
    /// # Returns
    ///
    /// The question text.
    pub fn question(&self) -> Option<String> {
        match self {
            Modal::Permission { request, .. } => {
                Some(format!("allow {} {}?", request.tool, target_text(request)))
            }
            Modal::Violation { changes, .. } => Some(format!(
                "a command changed {} it must not touch; go on?",
                paths_text(changes)
            )),
            Modal::Stuck { report, .. } => Some(format!(
                "the build is stuck: {}; what now?",
                report.reason.in_words()
            )),
            Modal::Confirm { question, .. } => Some(question.clone()),
            Modal::Help { .. } => None,
        }
    }

    /// The answer that does nothing irreversible: no, or end the task.
    ///
    /// # Returns
    ///
    /// The answer.
    pub fn safe_answer(&self) -> Answer {
        match self {
            Modal::Permission { .. } => Answer::Permission(PromptAnswer::No),
            Modal::Violation { .. } => Answer::Violation(ViolationDecision::End),
            Modal::Stuck { .. } => Answer::Stuck(StuckDecision::Stop),
            Modal::Confirm { .. } => Answer::Confirm(false),
            Modal::Help { .. } => Answer::Help,
        }
    }

    /// Handles a key.
    ///
    /// # Arguments
    ///
    /// * `key` - The key.
    ///
    /// # Returns
    ///
    /// The answer when the key closes the prompt.
    pub fn key(&mut self, key: KeyEvent) -> Option<Answer> {
        if key.kind == KeyEventKind::Release {
            return None;
        }
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        match self {
            Modal::Permission { end_shown, .. } => match key.code {
                // Yes needs the whole command or change to have been shown.
                KeyCode::Char('y' | 'Y' | 't' | 'T') if plain && !*end_shown => None,
                KeyCode::Char('y' | 'Y') if plain => Some(Answer::Permission(PromptAnswer::Yes)),
                KeyCode::Char('t' | 'T') if plain => Some(Answer::Permission(PromptAnswer::Task)),
                KeyCode::Char('n' | 'N') if plain => Some(Answer::Permission(PromptAnswer::No)),
                KeyCode::Esc => Some(Answer::Permission(PromptAnswer::No)),
                code => {
                    self.scroll_key(code);
                    None
                }
            },
            Modal::Violation { .. } => match key.code {
                KeyCode::Char('c' | 'C') if plain => {
                    Some(Answer::Violation(ViolationDecision::Continue))
                }
                KeyCode::Char('e' | 'E') if plain => {
                    Some(Answer::Violation(ViolationDecision::End))
                }
                KeyCode::Esc => Some(Answer::Violation(ViolationDecision::End)),
                code => {
                    self.scroll_key(code);
                    None
                }
            },
            Modal::Stuck { report, .. } => match key.code {
                KeyCode::Char('k' | 'K') if plain => Some(Answer::Stuck(StuckDecision::KeepGoing)),
                // Offered only when the planner is another model.
                KeyCode::Char('p' | 'P') if plain && report.planner.is_some() => {
                    Some(Answer::Stuck(StuckDecision::PlannerForStep))
                }
                KeyCode::Char('s' | 'S') if plain => Some(Answer::Stuck(StuckDecision::Stop)),
                KeyCode::Esc => Some(Answer::Stuck(StuckDecision::Stop)),
                code => {
                    self.scroll_key(code);
                    None
                }
            },
            Modal::Confirm { .. } => match key.code {
                KeyCode::Char('y' | 'Y') if plain => Some(Answer::Confirm(true)),
                KeyCode::Char('n' | 'N') if plain => Some(Answer::Confirm(false)),
                KeyCode::Esc => Some(Answer::Confirm(false)),
                code => {
                    self.scroll_key(code);
                    None
                }
            },
            Modal::Help { .. } => match key.code {
                code @ (KeyCode::Up
                | KeyCode::Down
                | KeyCode::PageUp
                | KeyCode::PageDown
                | KeyCode::Home
                | KeyCode::End) => {
                    self.scroll_key(code);
                    None
                }
                _ => Some(Answer::Help),
            },
        }
    }

    /// Scrolls the payload by a mouse wheel notch.
    ///
    /// # Arguments
    ///
    /// * `up` - Whether the wheel moved toward the top.
    pub fn wheel(&mut self, up: bool) {
        self.scroll_by(if up { -3 } else { 3 });
    }

    /// Sends the answer to whoever asked, consuming the prompt. An answer
    /// of another kind drops the reply, which the asker reads as the safe
    /// answer.
    ///
    /// # Arguments
    ///
    /// * `answer` - The answer.
    pub fn reply(self, answer: Answer) {
        match (self, answer) {
            (Modal::Permission { reply, .. }, Answer::Permission(answer)) => {
                let _ = reply.send(answer);
            }
            (Modal::Violation { reply, .. }, Answer::Violation(answer)) => {
                let _ = reply.send(answer);
            }
            (Modal::Stuck { reply, .. }, Answer::Stuck(answer)) => {
                let _ = reply.send(answer);
            }
            (Modal::Confirm { reply, .. }, Answer::Confirm(answer)) => {
                let _ = reply.send(answer);
            }
            _ => {}
        }
    }

    /// Draws the prompt centered over `area`: a box on the raised surface
    /// with the title, a line of context, the payload in an inset box,
    /// the limits and the choices.
    ///
    /// # Arguments
    ///
    /// * `frame` - The frame.
    /// * `area` - The whole screen.
    /// * `theme` - Styles, at full contrast.
    ///
    /// # Returns
    ///
    /// The rectangle the prompt covered.
    pub fn draw(&mut self, frame: &mut Frame, area: Rect, theme: &Theme) -> Rect {
        let percent = match self {
            Modal::Help { .. } => HELP_WIDTH_PERCENT,
            _ => WIDTH_PERCENT,
        };
        let width = (area.width * percent / 100).clamp(30.min(area.width), area.width);
        let inner_width = usize::from(width.saturating_sub(4)).max(1);
        let payload_width = inner_width.saturating_sub(4).max(1);
        let payload = self.payload(payload_width, theme);
        let max_payload = usize::from(area.height.saturating_sub(FIXED_ROWS).max(1));
        let shown = payload.len().clamp(1, max_payload);
        let scroll = self.clamp_scroll(payload.len().saturating_sub(shown));
        let height = u16::try_from(shown)
            .unwrap_or(u16::MAX)
            .saturating_add(FIXED_ROWS)
            .min(area.height);
        let rect = centered(area, width, height);
        let surface = theme.on_surface(theme.fg(Shade::Text));
        frame.render_widget(Clear, rect);
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(theme.on_surface(theme.fg(Shade::Accent)))
            .style(surface)
            .title(Span::styled(
                format!(" {} ", self.title()),
                theme.on_surface(theme.bold(Shade::Accent)),
            ));
        let inner = block.inner(rect);
        frame.render_widget(block, rect);
        let padded = Rect {
            x: inner.x.saturating_add(1),
            width: inner.width.saturating_sub(2),
            ..inner
        };
        let [context_area, _, box_area, _, limits_area, _, choices_area] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(3),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(padded);
        frame.render_widget(
            Paragraph::new(Line::styled(self.context(), theme.fg(Shade::Muted))),
            context_area,
        );
        let mut inset = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(theme.on_bg(theme.border()))
            .style(theme.on_bg(theme.fg(Shade::Text)));
        let payload_area = inset.inner(box_area);
        let below = scroll + usize::from(payload_area.height) < payload.len();
        if below {
            inset = inset.title_bottom(Line::styled(MORE_BELOW, theme.bold(Shade::Accent)));
        }
        if let Modal::Permission {
            end_shown,
            more_below,
            ..
        } = self
        {
            *more_below = below;
            *end_shown |= !below;
        }
        frame.render_widget(inset, box_area);
        let visible: Vec<Line<'static>> = payload
            .into_iter()
            .skip(scroll)
            .take(usize::from(payload_area.height))
            .collect();
        let payload_area = Rect {
            x: payload_area.x.saturating_add(1),
            width: payload_area.width.saturating_sub(2),
            ..payload_area
        };
        frame.render_widget(Paragraph::new(visible), payload_area);
        frame.render_widget(
            Paragraph::new(Line::styled(self.limits(), theme.fg(Shade::Muted))),
            limits_area,
        );
        frame.render_widget(
            Paragraph::new(self.choices_line(usize::from(choices_area.width), theme)),
            choices_area,
        );
        rect
    }

    /// The title in the border.
    fn title(&self) -> &'static str {
        match self {
            Modal::Permission { .. } => "Permission",
            Modal::Violation { .. } => "Stopped",
            Modal::Stuck { .. } => "Stuck",
            Modal::Confirm { .. } => "Question",
            Modal::Help { .. } => "Keys",
        }
    }

    /// The muted line under the title.
    fn context(&self) -> String {
        match self {
            Modal::Permission { request, edit, .. } => match (request.tool.as_str(), edit) {
                ("shell", _) => "shell wants to run".to_owned(),
                (tool, Some(EditPreview::Diff(_))) => {
                    format!("{tool} wants to change {}", target_text(request))
                }
                (tool, _) if FILE_TOOLS.contains(&tool) => {
                    format!(
                        "{tool} wants to change {}, shown without a diff",
                        target_text(request)
                    )
                }
                (tool, _) => format!("{tool} wants to run with"),
            },
            Modal::Violation { .. } => "a command changed files it must not touch".to_owned(),
            Modal::Stuck { report, .. } => report.reason.in_words().to_owned(),
            Modal::Confirm { .. } => "the session asks".to_owned(),
            Modal::Help { .. } => {
                "the input takes a request, or /help, /undo, /expand and /quit".to_owned()
            }
        }
    }

    /// The payload lines at a width.
    fn payload(&self, width: usize, theme: &Theme) -> Vec<Line<'static>> {
        match self {
            Modal::Permission { request, edit, .. } => {
                if let Some(EditPreview::Diff(diff)) = edit {
                    return diff_lines(diff, width, theme);
                }
                if request.tool == "shell"
                    && let Some(target) = &request.target
                {
                    return segments(target, width)
                        .into_iter()
                        .map(|(_, segment)| Line::styled(segment, theme.fg(Shade::Text)))
                        .collect();
                }
                let plain = |text: &str, shade: Shade| -> Vec<Line<'static>> {
                    segments(text, width)
                        .into_iter()
                        .map(|(_, segment)| Line::styled(segment, theme.fg(shade)))
                        .collect()
                };
                if !FILE_TOOLS.contains(&request.tool.as_str()) {
                    let args = serde_json::to_string_pretty(&request.arguments)
                        .unwrap_or_else(|_| request.arguments.to_string());
                    return args
                        .lines()
                        .flat_map(|line| plain(line, Shade::Text))
                        .collect();
                }
                // No diff: say so first, then show what this call asks for.
                let mut lines = match edit {
                    Some(EditPreview::NotShown { reason, effect }) => {
                        let mut lines =
                            plain(&format!("No diff can be shown: {reason}."), Shade::Danger);
                        lines.extend(plain(&format!("This call {effect}."), Shade::Text));
                        lines
                    }
                    _ => plain("No diff can be shown for this call.", Shade::Danger),
                };
                lines.push(Line::default());
                for line in argument_lines(&request.arguments) {
                    lines.extend(plain(&line, Shade::Text));
                }
                lines
            }
            Modal::Violation { changes, .. } => changes
                .iter()
                .flat_map(|change| {
                    segments(&format!("{} {}", change.kind.as_str(), change.path), width)
                })
                .map(|(_, segment)| Line::styled(segment, theme.fg(Shade::Danger)))
                .collect(),
            Modal::Stuck { report, .. } => stuck_lines(report)
                .iter()
                .flat_map(|line| segments(line, width))
                .map(|(_, segment)| Line::styled(segment, theme.fg(Shade::Text)))
                .collect(),
            Modal::Confirm { question, .. } => segments(question, width)
                .into_iter()
                .map(|(_, segment)| Line::styled(segment, theme.fg(Shade::Text)))
                .collect(),
            Modal::Help { .. } => {
                let key_width = keys::HELP
                    .iter()
                    .map(|(key, _)| key.width())
                    .max()
                    .unwrap_or(0);
                let meaning_width = width.saturating_sub(key_width + 2).max(16);
                let mut lines = Vec::new();
                for (key, meaning) in keys::HELP {
                    for (index, part) in wrap(meaning, meaning_width).into_iter().enumerate() {
                        let key = if index == 0 { key } else { "" };
                        lines.push(Line::from(vec![
                            Span::styled(format!("{key:<key_width$}"), theme.bold(Shade::Text)),
                            Span::styled(format!("  {part}"), theme.fg(Shade::Text)),
                        ]));
                    }
                }
                lines
            }
        }
    }

    /// The limits line: what bounds the call.
    fn limits(&self) -> String {
        match self {
            Modal::Permission {
                end_shown: false,
                more_below: true,
                ..
            } => {
                "y and t answer once the end has been shown: PageDown, End or the wheel".to_owned()
            }
            Modal::Permission { request, .. } => {
                let cap = format!("output cap {} KiB", DEFAULT_OUTPUT_CAP / 1024);
                if request.tool == "shell" {
                    let timeout = request
                        .arguments
                        .get("timeout_s")
                        .and_then(serde_json::Value::as_u64)
                        .unwrap_or(DEFAULT_TIMEOUT_S);
                    format!("timeout {timeout}s · {cap}")
                } else {
                    "t covers this one file until the task ends".to_owned()
                }
            }
            Modal::Violation { .. } => "nothing runs until you answer".to_owned(),
            Modal::Stuck { .. } => "nothing runs and no model changes until you answer".to_owned(),
            Modal::Confirm { .. } => "no leaves the file as it is".to_owned(),
            Modal::Help { .. } => {
                "the wheel, the arrows, PageUp, PageDown, Home and End scroll this list".to_owned()
            }
        }
    }

    /// The choices and the safe answer, laid out over `width`.
    fn choices_line(&self, width: usize, theme: &Theme) -> Line<'static> {
        let (choices, escape): (Vec<Choice>, &str) = match self {
            Modal::Permission { request, .. } => {
                let choices = vec![
                    Choice {
                        key: "y",
                        label: "yes",
                        shade: Shade::Success,
                    },
                    Choice {
                        key: "t",
                        label: if request.tool == "shell" {
                            "same command, rest of task"
                        } else {
                            "this file, rest of task"
                        },
                        shade: Shade::Success,
                    },
                    Choice {
                        key: "n",
                        label: "no",
                        shade: Shade::Danger,
                    },
                ];
                (choices, "esc = no")
            }
            Modal::Violation { .. } => {
                let choices = vec![
                    Choice {
                        key: "c",
                        label: "continue the task",
                        shade: Shade::Success,
                    },
                    Choice {
                        key: "e",
                        label: "end the task",
                        shade: Shade::Danger,
                    },
                ];
                (choices, "esc = end")
            }
            Modal::Stuck { report, .. } => {
                let mut choices = vec![Choice {
                    key: "k",
                    label: "keep going",
                    shade: Shade::Success,
                }];
                if report.planner.is_some() {
                    choices.push(Choice {
                        key: "p",
                        label: "planner, this step",
                        shade: Shade::Success,
                    });
                }
                choices.push(Choice {
                    key: "s",
                    label: "stop",
                    shade: Shade::Danger,
                });
                (choices, "esc = stop")
            }
            Modal::Confirm { .. } => {
                let choices = vec![
                    Choice {
                        key: "y",
                        label: "yes",
                        shade: Shade::Success,
                    },
                    Choice {
                        key: "n",
                        label: "no",
                        shade: Shade::Danger,
                    },
                ];
                (choices, "esc = no")
            }
            Modal::Help { .. } => (Vec::new(), "any key closes"),
        };
        let mut spans = Vec::new();
        let mut used = 0;
        for (index, choice) in choices.iter().enumerate() {
            if index > 0 {
                spans.push(Span::raw("   "));
                used += 3;
            }
            spans.push(Span::styled(choice.key, theme.bold(choice.shade)));
            spans.push(Span::styled(
                format!(" {}", choice.label),
                theme.fg(Shade::Text),
            ));
            used += choice.key.width() + 1 + choice.label.width();
        }
        if used + 1 + escape.width() > width {
            return Line::from(spans);
        }
        let gap = width.saturating_sub(used + escape.width()).max(1);
        spans.push(Span::raw(" ".repeat(gap)));
        spans.push(Span::styled(escape, theme.fg(Shade::Faint)));
        Line::from(spans)
    }

    /// Scrolls on the arrow and page keys, and on Home and End.
    fn scroll_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Up => self.scroll_by(-1),
            KeyCode::Down => self.scroll_by(1),
            KeyCode::PageUp => self.scroll_by(-10),
            KeyCode::PageDown => self.scroll_by(10),
            KeyCode::Home => self.scroll_by(isize::MIN),
            KeyCode::End => self.scroll_by(isize::MAX),
            _ => {}
        }
    }

    /// Moves the first shown payload line; the draw clamps it.
    fn scroll_by(&mut self, delta: isize) {
        if let Some(scroll) = self.scroll_mut() {
            *scroll = scroll.saturating_add_signed(delta);
        }
    }

    /// Keeps the scroll within the payload and returns it.
    fn clamp_scroll(&mut self, max: usize) -> usize {
        match self.scroll_mut() {
            Some(scroll) => {
                *scroll = (*scroll).min(max);
                *scroll
            }
            None => 0,
        }
    }

    /// The scroll position of the prompts that have one.
    fn scroll_mut(&mut self) -> Option<&mut usize> {
        match self {
            Modal::Permission { scroll, .. }
            | Modal::Violation { scroll, .. }
            | Modal::Stuck { scroll, .. }
            | Modal::Confirm { scroll, .. }
            | Modal::Help { scroll, .. } => Some(scroll),
        }
    }
}

/// What a person reads before choosing what a stuck build does next.
fn stuck_lines(report: &StuckReport) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(step) = &report.step {
        lines.push(format!("step: {step}"));
    }
    lines.push(format!("last failure: {}", report.last_failure));
    lines.push(String::new());
    lines.push(format!("building now: {}", report.executor));
    match &report.planner {
        Some(planner) => lines.push(format!(
            "p hands this one step to {planner}; {} has the build back when the step is ticked",
            report.executor
        )),
        None => {
            lines.push("the policy names one model, so there is no planner to hand to".to_owned())
        }
    }
    lines
}

/// The arguments of a call as lines to read: each argument by name, a
/// text argument as its own lines, at most [`ARGUMENT_LINES`] of them
/// with a count of the rest.
fn argument_lines(arguments: &serde_json::Value) -> Vec<String> {
    let Some(object) = arguments.as_object() else {
        return vec![arguments.to_string()];
    };
    let mut lines = Vec::new();
    for (name, value) in object {
        let Some(text) = value.as_str() else {
            lines.push(format!("{name}: {value}"));
            continue;
        };
        if !text.contains('\n') {
            lines.push(format!("{name}: {text}"));
            continue;
        }
        let total = text.lines().count();
        lines.push(format!("{name} ({} bytes, {total} lines):", text.len()));
        lines.extend(
            text.lines()
                .take(ARGUMENT_LINES)
                .map(|line| format!("  {line}")),
        );
        if total > ARGUMENT_LINES {
            lines.push(format!("  ({} more lines)", total - ARGUMENT_LINES));
        }
    }
    lines
}

/// The paths of a command's changes, as one phrase.
fn paths_text(changes: &[CommandChange]) -> String {
    changes
        .iter()
        .map(|change| change.path.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

/// The path or command of a request, or its arguments when it has neither.
fn target_text(request: &PermissionRequest) -> String {
    request
        .target
        .clone()
        .unwrap_or_else(|| request.arguments.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn permission() -> (Modal, oneshot::Receiver<PromptAnswer>) {
        let (tx, rx) = oneshot::channel();
        let mut modal = Modal::permission(
            PermissionRequest {
                call_id: "c1".to_owned(),
                tool: "shell".to_owned(),
                target: Some("cargo test".to_owned()),
                arguments: serde_json::json!({"command": "cargo test", "timeout_s": 300}),
            },
            None,
            tx,
        );
        drawn(&mut modal, 100, 30);
        (modal, rx)
    }

    /// Draws a prompt once, as the UI does before any key reaches it, and
    /// returns the rows of the screen.
    fn drawn(modal: &mut Modal, width: u16, height: u16) -> Vec<String> {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
        terminal
            .draw(|frame| {
                modal.draw(frame, frame.area(), &Theme::mono());
            })
            .expect("draw");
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

    fn press(modal: &mut Modal, code: KeyCode) -> Option<Answer> {
        modal.key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    #[test]
    fn permission_keys_reply_and_limits() {
        let (mut modal, mut rx) = permission();
        assert_eq!(press(&mut modal, KeyCode::Char('x')), None);
        for stray in ['a', 's'] {
            assert_eq!(
                press(&mut modal, KeyCode::Char(stray)),
                None,
                "no key saves a rule or approves for the session"
            );
        }
        assert_eq!(
            press(&mut modal, KeyCode::Char('t')),
            Some(Answer::Permission(PromptAnswer::Task))
        );
        assert_eq!(modal.question().as_deref(), Some("allow shell cargo test?"));
        assert_eq!(modal.context(), "shell wants to run");
        assert_eq!(modal.limits(), "timeout 300s · output cap 30 KiB");
        assert_eq!(
            modal.label(&Answer::Permission(PromptAnswer::Task)),
            "yes, and this exact command for the rest of this task"
        );
        modal.reply(Answer::Permission(PromptAnswer::Task));
        assert_eq!(rx.try_recv(), Ok(PromptAnswer::Task));
    }

    fn edit_permission() -> Modal {
        let (tx, _rx) = oneshot::channel();
        let mut modal = Modal::permission(
            PermissionRequest {
                call_id: "e1".to_owned(),
                tool: "replace_lines".to_owned(),
                target: Some("src/a.rs".to_owned()),
                arguments: serde_json::json!({"path": "src/a.rs", "start_line": 1, "end_line": 1, "expected_text": "a", "new_text": "b"}),
            },
            None,
            tx,
        );
        drawn(&mut modal, 100, 30);
        modal
    }

    #[test]
    fn yes_is_not_taken_until_the_end_of_a_long_command_has_been_shown() {
        let command = format!("git log {}--evil-tail", "a ".repeat(900));
        let (tx, mut rx) = oneshot::channel();
        let mut modal = Modal::permission(
            PermissionRequest {
                call_id: "c1".to_owned(),
                tool: "shell".to_owned(),
                target: Some(command.clone()),
                arguments: serde_json::json!({ "command": command }),
            },
            None,
            tx,
        );
        // A key that arrives before the prompt was ever drawn answers nothing.
        assert_eq!(press(&mut modal, KeyCode::Char('y')), None);
        let rows = drawn(&mut modal, 120, 20).join("\n");
        assert!(!rows.contains("evil-tail"), "{rows}");
        assert!(rows.contains(MORE_BELOW.trim()), "{rows}");
        assert!(
            rows.contains("y and t answer once the end has been shown"),
            "{rows}"
        );
        for key in ['y', 'Y', 't', 'T'] {
            assert_eq!(press(&mut modal, KeyCode::Char(key)), None, "{key}");
        }
        // Scrolling part of the way is not enough.
        press(&mut modal, KeyCode::PageDown);
        let rows = drawn(&mut modal, 120, 20).join("\n");
        assert!(!rows.contains("evil-tail") && rows.contains(MORE_BELOW.trim()));
        assert_eq!(press(&mut modal, KeyCode::Char('y')), None);
        press(&mut modal, KeyCode::End);
        let rows = drawn(&mut modal, 120, 20).join("\n");
        assert!(rows.contains("--evil-tail"), "{rows}");
        assert!(!rows.contains(MORE_BELOW.trim()), "{rows}");
        assert!(rows.contains("timeout 120s"), "{rows}");
        // Having seen the end, the person may scroll back up and answer.
        press(&mut modal, KeyCode::Home);
        drawn(&mut modal, 120, 20);
        let answer = press(&mut modal, KeyCode::Char('y')).expect("yes is taken now");
        modal.reply(answer);
        assert_eq!(rx.try_recv(), Ok(PromptAnswer::Yes));
        // No was never held back.
        let (tx, _rx) = oneshot::channel();
        let mut undrawn = Modal::permission(
            PermissionRequest {
                call_id: "c2".to_owned(),
                tool: "shell".to_owned(),
                target: Some("cargo test".to_owned()),
                arguments: serde_json::json!({"command": "cargo test"}),
            },
            None,
            tx,
        );
        assert_eq!(
            press(&mut undrawn, KeyCode::Char('n')),
            Some(Answer::Permission(PromptAnswer::No))
        );
    }

    #[test]
    fn a_change_without_a_diff_says_so_and_shows_the_calls_own_content() {
        let content: String = (1..=60).map(|n| format!("payload line {n}\n")).collect();
        let (tx, _rx) = oneshot::channel();
        let mut modal = Modal::permission(
            PermissionRequest {
                call_id: "w2".to_owned(),
                tool: "write_file".to_owned(),
                target: Some("big.txt".to_owned()),
                arguments: serde_json::json!({"path": "big.txt", "content": content}),
            },
            Some(EditPreview::NotShown {
                reason: "the file is larger than 1 MiB".to_owned(),
                effect: "replaces the whole file of 1200000 bytes with 1009 bytes of new content"
                    .to_owned(),
            }),
            tx,
        );
        let rows = drawn(&mut modal, 160, 80).join("\n");
        for shown in [
            "write_file wants to change big.txt, shown without a diff",
            "No diff can be shown: the file is larger than 1 MiB.",
            "This call replaces the whole file of 1200000 bytes with 1009 bytes of new content.",
            "path: big.txt",
            "content (951 bytes, 60 lines):",
            "payload line 1",
            "payload line 40",
            "(20 more lines)",
        ] {
            assert!(rows.contains(shown), "{shown}:\n{rows}");
        }
        assert!(!rows.contains("payload line 41"), "{rows}");
        // A call for which nothing was announced still says there is no diff.
        let (tx, _rx) = oneshot::channel();
        let mut unannounced = Modal::permission(
            PermissionRequest {
                call_id: "d1".to_owned(),
                tool: "delete_file".to_owned(),
                target: Some("old.bin".to_owned()),
                arguments: serde_json::json!({"path": "old.bin"}),
            },
            None,
            tx,
        );
        let rows = drawn(&mut unannounced, 120, 30).join("\n");
        assert!(
            rows.contains("No diff can be shown for this call."),
            "{rows}"
        );
        assert!(rows.contains("path: old.bin"), "{rows}");
    }

    #[test]
    fn every_prompt_offers_yes_this_one_for_the_task_and_no_and_says_what_it_covers() {
        let mut modal = edit_permission();
        assert_eq!(press(&mut modal, KeyCode::Char('a')), None);
        assert_eq!(
            press(&mut modal, KeyCode::Char('t')),
            Some(Answer::Permission(PromptAnswer::Task))
        );
        assert_eq!(modal.limits(), "t covers this one file until the task ends");
        let text = |modal: &Modal| -> String {
            modal
                .choices_line(60, &Theme::truecolor())
                .spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect()
        };
        let file = text(&modal);
        assert!(
            file.starts_with("y yes   t this file, rest of task   n no"),
            "{file:?}"
        );
        let (shell, _rx) = permission();
        let command = text(&shell);
        assert!(
            command.starts_with("y yes   t same command, rest of task   n no"),
            "{command:?}"
        );
        for line in [&file, &command] {
            assert!(
                !line.contains("always") && !line.contains("session"),
                "{line:?}"
            );
        }
        assert_eq!(
            modal.label(&Answer::Permission(PromptAnswer::Task)),
            "yes, and this file for the rest of this task"
        );
        assert_eq!(modal.label(&Answer::Permission(PromptAnswer::No)), "no");
    }

    #[test]
    fn a_mismatched_answer_drops_the_reply() {
        let (modal, mut rx) = permission();
        modal.reply(Answer::Help);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn help_keys() {
        let mut help = Modal::help();
        assert_eq!(press(&mut help, KeyCode::Down), None);
        assert_eq!(press(&mut help, KeyCode::Char('x')), Some(Answer::Help));
        assert_eq!(help.question(), None);
        assert_eq!(help.safe_answer(), Answer::Help);
    }

    #[test]
    fn choices_put_the_safe_answer_at_the_right_edge() {
        let (modal, _rx) = permission();
        let theme = Theme::truecolor();
        let line = modal.choices_line(60, &theme);
        let text: String = line
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        assert_eq!(text.width(), 60);
        assert!(
            text.starts_with("y yes   t same command, rest of task   n no "),
            "{text:?}"
        );
        assert!(text.ends_with("esc = no"), "{text:?}");
        assert_eq!(line.spans[0].style.fg, Some(theme.success));
        assert_eq!(line.spans[6].style.fg, Some(theme.danger));
        let narrow: String = modal
            .choices_line(30, &theme)
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        assert!(!narrow.contains("esc"), "{narrow:?}");
    }
}
