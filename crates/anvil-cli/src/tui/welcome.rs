//! The startup screen: the logo, what the session is, and what the
//! policy lets it do. It is the first transcript entry, so it scrolls away
//! as the session proceeds.

use std::time::{Duration, Instant};

use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::SessionInfo;
use anvil_tui::layout::fit_text;
use anvil_tui::wrap::wrap;
use anvil_tui::{Shade, Theme};

pub use anvil_tui::LOGO;

/// The tagline under the version.
const TAGLINE: &str = "A coding agent harness for open-weight models";

/// How long after the previous row the next logo row appears.
const ROW_DELAY: Duration = Duration::from_millis(80);

/// How long a row takes to brighten from muted to the accent.
const BRIGHTEN: Duration = Duration::from_millis(160);

/// Columns between the logo and the text beside it.
const GAP: usize = 3;

/// What the startup screen shows.
#[derive(Debug, Clone)]
pub struct Welcome {
    version: String,
    project: String,
    model: String,
    policy: String,
    summary: String,
    started: Instant,
    animate: bool,
}

impl Welcome {
    /// The startup screen for a session.
    ///
    /// # Arguments
    ///
    /// * `info` - The session.
    /// * `now` - When the screen first drew, for the animation.
    ///
    /// # Returns
    ///
    /// The screen.
    pub fn new(info: &SessionInfo, now: Instant) -> Self {
        Self {
            version: info.version.clone(),
            project: info.cwd.display().to_string(),
            model: info.model.clone(),
            policy: info.policy.clone(),
            summary: info.summary.clone(),
            started: now,
            animate: info.animate,
        }
    }

    /// Whether the logo is still drawing in, so the entry must redraw.
    ///
    /// # Arguments
    ///
    /// * `now` - The current time.
    ///
    /// # Returns
    ///
    /// True while a row is still brightening.
    pub fn is_animating(&self, now: Instant) -> bool {
        self.animate && now.saturating_duration_since(self.started) < self.finished_after()
    }

    /// The lines at a width.
    ///
    /// # Arguments
    ///
    /// * `width` - Columns.
    /// * `theme` - Styles.
    /// * `now` - The current time, for the animation.
    ///
    /// # Returns
    ///
    /// The lines.
    pub fn lines(&self, width: usize, theme: &Theme, now: Instant) -> Vec<Line<'static>> {
        let logo_width = LOGO.iter().map(|row| row.width()).max().unwrap_or(0);
        let right_width = width.saturating_sub(logo_width + GAP).max(20);
        let right = self.header(right_width, theme);
        let rows = right.len().max(LOGO.len());
        let logo_top = rows.saturating_sub(LOGO.len()) / 2;
        let mut lines = Vec::new();
        for row in 0..rows {
            let mut spans = Vec::new();
            let logo_row = row.checked_sub(logo_top).filter(|r| *r < LOGO.len());
            match logo_row.and_then(|r| self.logo_shade(r, now).map(|shade| (r, shade))) {
                Some((r, shade)) => spans.push(Span::styled(
                    format!("{:<logo_width$}", LOGO[r]),
                    theme.bold(shade),
                )),
                None => spans.push(Span::raw(" ".repeat(logo_width))),
            }
            spans.push(Span::raw(" ".repeat(GAP)));
            if let Some(line) = right.get(row) {
                spans.extend(line.spans.iter().cloned());
            }
            lines.push(Line::from(spans));
        }
        lines.push(Line::default());
        lines.push(Line::styled("policy", theme.fg(Shade::Muted)));
        for part in wrap(&self.summary, width.saturating_sub(2).max(1)) {
            lines.push(Line::from(vec![
                Span::raw("  "),
                Span::styled(part, theme.fg(Shade::Secondary)),
            ]));
        }
        lines
    }

    /// The block beside the logo: version, tagline and the key-value lines.
    fn header(&self, width: usize, theme: &Theme) -> Vec<Line<'static>> {
        let mut lines = vec![Line::styled(
            format!("anvil {}", self.version),
            theme.bold(Shade::Text),
        )];
        lines.extend(
            wrap(TAGLINE, width)
                .into_iter()
                .map(|line| Line::styled(line, theme.fg(Shade::Muted))),
        );
        lines.push(Line::default());
        let pair = |key: &str, value: String| {
            Line::from(vec![
                Span::styled(format!("{key:<9}"), theme.fg(Shade::Muted)),
                Span::styled(value, theme.fg(Shade::Secondary)),
            ])
        };
        lines.push(pair(
            "project",
            fit_text(&self.project, width.saturating_sub(9).max(8)),
        ));
        lines.push(pair("model", self.model.clone()));
        lines.push(pair("policy", self.policy.clone()));
        lines
    }

    /// The shade of a logo row at this moment, or `None` before it appears.
    fn logo_shade(&self, row: usize, now: Instant) -> Option<Shade> {
        if !self.animate {
            return Some(Shade::Accent);
        }
        let appears = ROW_DELAY.saturating_mul(u32::try_from(row).unwrap_or(u32::MAX));
        let age = now
            .saturating_duration_since(self.started)
            .checked_sub(appears)?;
        if age < BRIGHTEN / 2 {
            Some(Shade::Muted)
        } else if age < BRIGHTEN {
            Some(Shade::Secondary)
        } else {
            Some(Shade::Accent)
        }
    }

    /// How long after the start the last row reaches the accent.
    fn finished_after(&self) -> Duration {
        ROW_DELAY.saturating_mul(u32::try_from(LOGO.len() - 1).unwrap_or(u32::MAX)) + BRIGHTEN
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use anvil_core::agent::State;

    use super::*;
    use crate::tui::animate_logo;

    fn info(animate: bool) -> SessionInfo {
        SessionInfo {
            cwd: PathBuf::from("/work/anvil"),
            model: "qwen3-coder-next".to_owned(),
            context_window: 200_000,
            initial_state: State::Build,
            slash_commands: Vec::new(),
            version: "0.1.0".to_owned(),
            policy: "sha256:0123456789ab".to_owned(),
            summary: "Anvil may read files in this project, change them after asking each time, run no commands, and contact models.internal.example:443 only.".to_owned(),
            animate,
        }
    }

    #[test]
    fn animation_is_skipped_off_a_tty_or_when_asked() {
        assert!(animate_logo(true, false));
        assert!(!animate_logo(false, false));
        assert!(!animate_logo(true, true));
    }

    #[test]
    fn rows_appear_one_by_one_and_brighten() {
        let start = Instant::now();
        let welcome = Welcome::new(&info(true), start);
        assert!(welcome.is_animating(start));
        assert_eq!(welcome.logo_shade(0, start), Some(Shade::Muted));
        assert_eq!(welcome.logo_shade(1, start), None);
        assert_eq!(
            welcome.logo_shade(0, start + Duration::from_millis(100)),
            Some(Shade::Secondary)
        );
        assert_eq!(
            welcome.logo_shade(1, start + Duration::from_millis(100)),
            Some(Shade::Muted)
        );
        let done = start + Duration::from_secs(1);
        for row in 0..LOGO.len() {
            assert_eq!(welcome.logo_shade(row, done), Some(Shade::Accent));
        }
        assert!(!welcome.is_animating(done));
        let still = Welcome::new(&info(false), start);
        assert!(!still.is_animating(start));
        assert_eq!(still.logo_shade(4, start), Some(Shade::Accent));
    }

    #[test]
    fn the_logo_sits_beside_the_header_and_sections_follow() {
        let start = Instant::now();
        let welcome = Welcome::new(&info(false), start);
        let lines = welcome.lines(100, &Theme::mono(), start);
        let text: Vec<String> = lines.iter().map(ToString::to_string).collect();
        assert!(
            text[0].starts_with(LOGO[0]) && text[0].ends_with("   anvil 0.1.0"),
            "{:?}",
            text[0]
        );
        assert!(
            text[1].ends_with("A coding agent harness for open-weight models"),
            "{:?}",
            text[1]
        );
        assert!(
            text[3].contains("project  /work/anvil") || text[3].contains("project  \\work\\anvil"),
            "{:?}",
            text[3]
        );
        assert!(
            text[4].contains("model    qwen3-coder-next"),
            "{:?}",
            text[4]
        );
        assert!(
            text[5].contains("policy   sha256:0123456789ab"),
            "{:?}",
            text[5]
        );
        let logo_rows: Vec<&String> = text
            .iter()
            .filter(|line| line.starts_with(LOGO[0]) || line.starts_with(LOGO[4]))
            .collect();
        assert_eq!(logo_rows.len(), 2);
        let heading = text
            .iter()
            .position(|line| line == "policy")
            .expect("the policy section");
        assert!(
            text[heading + 1].starts_with("  Anvil may read files in this project,"),
            "{:?}",
            text[heading + 1]
        );
        assert!(
            text[heading + 1..]
                .iter()
                .any(|line| line.contains("models.internal.example:443 only.")),
            "the summary wraps without losing text: {text:?}"
        );
    }
}
