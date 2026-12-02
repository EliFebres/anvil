//! The status line between the transcript and the input.

use std::time::Instant;

use anvil_core::provider::Usage;
use ratatui::text::{Line, Span};

use super::SessionInfo;
use anvil_tui::layout::{elapsed, fit_parts, short};
use anvil_tui::{Shade, Theme};

/// The step a session starts in: no task is running.
const INITIAL_STEP: &str = "waiting";

/// What the status line shows: the step and the model on the left, usage
/// and time on the right.
#[derive(Debug)]
pub struct StatusBar {
    state: String,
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
            state: INITIAL_STEP.to_uppercase(),
            model: info.model.clone(),
            input: 0,
            output: 0,
            last_prompt: 0,
            context_window: info.context_window,
            started,
        }
    }

    /// Shows a new step.
    ///
    /// # Arguments
    ///
    /// * `step` - The step's words, such as `awaiting approval`.
    pub fn set_step(&mut self, step: &str) {
        self.state = step.to_uppercase();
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
        let left = vec![
            Span::styled(format!(" {}", self.state), theme.bold(Shade::Accent)),
            Span::styled(" · ", theme.fg(Shade::Muted)),
            Span::styled(self.model.clone(), theme.fg(Shade::Secondary)),
        ];
        let parts = [
            format!("ctx {}%", self.context_pct()),
            format!("in {} · out {}", short(self.input), short(self.output)),
            elapsed(now.saturating_duration_since(self.started).as_secs()),
        ];
        let right = vec![Span::styled(
            format!("{} ", parts.join(" · ")),
            theme.fg(Shade::Muted),
        )];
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
            policy: "sha256:0123456789ab".to_owned(),
            summary: String::new(),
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
        bar.set_step("building");
        bar.record(Usage {
            input: 41_200,
            output: 3_800,
            cached: 1_000,
        });
        let theme = Theme::truecolor();
        let line = bar.line(120, started + Duration::from_secs(137), &theme);
        let text = text_of(&line);
        assert_eq!(text.width(), 120);
        assert!(text.starts_with(" BUILDING · qwen3-coder-next"), "{text:?}");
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
            text_of(&bar.line(60, started, &Theme::mono())).starts_with(" WAITING · "),
            "a session starts waiting for a request"
        );
        for width in [60, 30, 10, 1] {
            let text = text_of(&bar.line(width, started, &Theme::mono()));
            assert_eq!(text.width(), usize::from(width), "width {width}");
        }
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
