//! The status line between the transcript and the input.

use std::time::Instant;

use anvil_core::provider::Usage;
use ratatui::text::{Line, Span};

use super::SessionInfo;
use super::app::Step;
use super::layout::{elapsed, fit_parts, short, spans_width};
use super::theme::{Shade, Theme};

/// What the status line says while the mouse belongs to the terminal.
pub const SELECT_MODE: &str = "select mode: drag to select, F2 to return";

/// What the status line shows: the step, whether the model can change
/// anything right now and the model on the left, usage and time on the
/// right. While the mouse belongs to the terminal, the select mode notice
/// takes the model's place.
#[derive(Debug)]
pub struct StatusBar {
    state: String,
    /// Whether the model can change anything in this step, in words.
    access: &'static str,
    /// Whether the mouse belongs to the terminal, so dragging selects.
    select_mode: bool,
    model: String,
    input: u64,
    output: u64,
    /// Prompt tokens of the latest completion, for the context percentage.
    last_prompt: u64,
    context_window: u32,
    started: Instant,
}

impl StatusBar {
    /// A status line for a session.
    ///
    /// # Arguments
    ///
    /// * `info` - The session.
    /// * `started` - When the session began, for the elapsed time.
    ///
    /// # Returns
    ///
    /// The status line.
    pub fn new(info: &SessionInfo, started: Instant) -> Self {
        Self {
            state: Step::Waiting.label().to_uppercase(),
            access: Step::Waiting.access(),
            select_mode: false,
            model: info.model.clone(),
            input: 0,
            output: 0,
            last_prompt: 0,
            context_window: info.context_window,
            started,
        }
    }

    /// Shows a new step, and with it whether the model can change
    /// anything right now.
    ///
    /// # Arguments
    ///
    /// * `step` - The step.
    pub fn set_step(&mut self, step: Step) {
        self.state = step.label().to_uppercase();
        self.access = step.access();
    }

    /// Shows or hides the select mode notice.
    ///
    /// # Arguments
    ///
    /// * `on` - Whether the mouse belongs to the terminal.
    pub fn set_select_mode(&mut self, on: bool) {
        self.select_mode = on;
    }

    /// Adds one completion's usage.
    ///
    /// # Arguments
    ///
    /// * `usage` - The tokens.
    pub fn record(&mut self, usage: Usage) {
        self.input = self.input.saturating_add(usage.input);
        self.output = self.output.saturating_add(usage.output);
        self.last_prompt = usage.input.saturating_add(usage.cached);
    }

    /// How much of the context window the latest prompt used.
    ///
    /// # Returns
    ///
    /// A percentage, capped at 100.
    pub fn context_pct(&self) -> u8 {
        if self.context_window == 0 {
            return 0;
        }
        let pct = self.last_prompt.saturating_mul(100) / u64::from(self.context_window);
        u8::try_from(pct.min(100)).unwrap_or(100)
    }

    /// The line to draw, fitted to `width`, on the raised surface.
    ///
    /// # Arguments
    ///
    /// * `width` - Columns.
    /// * `now` - The current time, for the elapsed clock.
    /// * `theme` - Styles.
    ///
    /// # Returns
    ///
    /// One styled line exactly `width` wide.
    pub fn line(&self, width: u16, now: Instant, theme: &Theme) -> Line<'static> {
        let width = usize::from(width);
        let mut left = vec![
            Span::styled(format!(" {}", self.state), theme.bold(Shade::Accent)),
            Span::styled(" · ", theme.fg(Shade::Muted)),
            Span::styled(self.access, theme.bold(Shade::Text)),
            Span::styled(" · ", theme.fg(Shade::Muted)),
        ];
        if self.select_mode {
            left.push(Span::styled(SELECT_MODE, theme.bold(Shade::Accent2)));
        } else {
            left.push(Span::styled(self.model.clone(), theme.fg(Shade::Secondary)));
        }
        let parts = [
            format!("ctx {}%", self.context_pct()),
            format!("in {} · out {}", short(self.input), short(self.output)),
            elapsed(now.saturating_duration_since(self.started).as_secs()),
        ];
        let mut right = vec![Span::styled(
            format!("{} ", parts.join(" · ")),
            theme.fg(Shade::Muted),
        )];
        // The step, its access and select mode come first: the usage
        // gives way when the line is too narrow for both.
        if spans_width(&left) + spans_width(&right) + 2 > width {
            right.clear();
        }
        let spans = fit_parts(left, Vec::new(), right, width);
        Line::from(spans).style(theme.on_surface(theme.fg(Shade::Text)))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use ratatui::style::Color;

    use super::*;
    use unicode_width::UnicodeWidthStr;

    fn info() -> SessionInfo {
        SessionInfo {
            cwd: std::path::PathBuf::new(),
            model: "qwen3-coder-next".to_owned(),
            context_window: 131_072,
            slash_commands: Vec::new(),
            version: String::new(),
            endpoint: String::new(),
            policy_hash: String::new(),
            edits: String::new(),
            commands: String::new(),
            log_file: std::path::PathBuf::new(),
            animate: false,
        }
    }

    fn text_of(line: &Line<'_>) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    #[test]
    fn status_bar_layout() {
        let started = Instant::now();
        let mut bar = StatusBar::new(&info(), started);
        bar.set_step(Step::Building);
        bar.record(Usage {
            input: 41_200,
            output: 3_800,
            cached: 1_000,
        });
        let theme = Theme::truecolor();
        let line = bar.line(120, started + Duration::from_secs(137), &theme);
        let text = text_of(&line);
        assert_eq!(text.width(), 120);
        assert!(
            text.starts_with(" BUILDING · may change files · qwen3-coder-next"),
            "{text:?}"
        );
        assert!(
            text.ends_with("ctx 32% · in 41.2k · out 3.8k · 02:17 "),
            "{text:?}"
        );
        assert_eq!(line.spans[0].style.fg, Some(theme.accent));
        assert_eq!(line.style.bg, Some(theme.surface));
    }

    #[test]
    fn every_width_is_filled_exactly() {
        let started = Instant::now();
        let bar = StatusBar::new(&info(), started);
        assert!(
            text_of(&bar.line(60, started, &Theme::mono()))
                .starts_with(" WAITING · nothing runs · "),
            "a session starts waiting for a request"
        );
        for width in [60, 30, 10, 1] {
            let text = text_of(&bar.line(width, started, &Theme::mono()));
            assert_eq!(text.width(), usize::from(width), "width {width}");
        }
    }

    /// The status line at 100 columns for each step, and in select mode.
    fn lines_for_every_step(select_mode: bool) -> String {
        let started = Instant::now();
        let mut bar = StatusBar::new(&info(), started);
        bar.set_select_mode(select_mode);
        [
            Step::Waiting,
            Step::Planning,
            Step::AwaitingApproval,
            Step::Building,
        ]
        .into_iter()
        .map(|step| {
            bar.set_step(step);
            text_of(&bar.line(100, started, &Theme::mono()))
        })
        .collect::<Vec<_>>()
        .join("\n")
    }

    #[test]
    fn the_status_line_says_in_every_step_whether_the_model_can_change_anything() {
        insta::assert_snapshot!(lines_for_every_step(false));
    }

    #[test]
    fn the_status_line_shows_select_mode_while_the_terminal_has_the_mouse() {
        let shown = lines_for_every_step(true);
        for line in shown.lines() {
            assert!(line.contains(SELECT_MODE), "{line}");
        }
        insta::assert_snapshot!(shown);
    }

    #[test]
    fn the_step_and_its_access_survive_a_narrow_screen() {
        let started = Instant::now();
        let mut bar = StatusBar::new(&info(), started);
        bar.set_step(Step::Planning);
        bar.set_select_mode(true);
        let narrow = text_of(&bar.line(40, started, &Theme::mono()));
        assert!(
            narrow.starts_with(" PLANNING · read-only · select mode"),
            "{narrow:?}"
        );
        assert_eq!(narrow.width(), 40);
    }

    #[test]
    fn mono_status_has_no_background() {
        let started = Instant::now();
        let bar = StatusBar::new(&info(), started);
        let line = bar.line(80, started, &Theme::mono());
        assert_eq!(line.style.bg, None);
        assert_ne!(Theme::truecolor().surface, Color::Reset);
    }
}
