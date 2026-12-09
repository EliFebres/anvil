//! The pictures of the UI in `README.md`, drawn by the UI itself.
//!
//! Each picture is a screen of one made-up session, drawn by [`App`] into
//! a test terminal with the true-color theme and written as an SVG file
//! under `assets/screens/`. A picture is therefore what Anvil draws, cell
//! for cell and color for color; only the font is the reader's own.
//!
//! `the_readme_screens_are_what_the_ui_draws` fails when a picture and
//! the UI differ, so the README cannot show a screen Anvil no longer has.
//! To draw them again after a change to the UI:
//!
//! ```text
//! cargo test -p anvil-cli readme_screens -- --ignored
//! ```

use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anvil_core::agent::{LoopEvent, Plan, State};
use anvil_core::provider::{StopReason, ToolCall, Usage};
use anvil_core::tools::{OutputStats, PermissionRequest, ToolOutcome};
use anvil_types::policy::Role;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::{Buffer, Cell};
use ratatui::style::{Color, Modifier};
use tokio::sync::oneshot;

use super::app::App;
use super::{SessionInfo, Theme, UiMsg, UiRequest};

/// Columns and rows of every picture.
const SIZE: (u16, u16) = (110, 34);
/// Width and height of one cell in the picture, in pixels.
const CELL: (u32, u32) = (9, 20);
/// The model of the made-up session.
const MODEL: &str = "qwen3-coder";
/// What the person asked for.
const REQUEST: &str = "add a --json flag to the list command";

/// The made-up session: a small project and a careful policy.
fn info() -> SessionInfo {
    SessionInfo {
        cwd: PathBuf::from(r"C:\src\inventory"),
        endpoint: "models.internal.example:443".to_owned(),
        model: MODEL.to_owned(),
        context_window: 128_000,
        slash_commands: Vec::new(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        policy_hash: "8c1f4e02a97b".to_owned(),
        edits: "ask before every change".to_owned(),
        commands: "ask before every command; 4 command patterns are allowed".to_owned(),
        log_file: PathBuf::from(
            r"C:\ProgramData\anvil\logs\2026-12-07\140301-maria.chen-01KBD5Q8Z3M7T2N9R4X6V1C0HE.jsonl",
        ),
        animate: false,
    }
}

/// The plan the model writes for [`REQUEST`].
fn plan() -> Plan {
    Plan::parse(
        "# Plan\n\n\
        1. [ ] Add a `--json` flag to the `list` command in `src/cli.rs`\n\
        2. [ ] Print the items as JSON in `src/list.rs` when the flag is set\n\
        3. [ ] Cover the new output in `tests/list.rs`\n\n\
        ## Files\n\n\
        - change: src/cli.rs\n\
        - change: src/list.rs\n\
        - create: tests/list.rs\n\n\
        ## Commands\n\n\
        - `cargo test`\n",
    )
    .expect("the required shape")
    .expect("a plan")
}

/// A session of one task, fed to the UI event by event.
struct Scene {
    /// The UI.
    app: App,
    /// When the session started, for the clock.
    start: Instant,
}

impl Scene {
    /// A session that has just started.
    fn new() -> Self {
        let start = Instant::now();
        Self {
            app: App::new(info(), Theme::truecolor(), start),
            start,
        }
    }

    /// Hands one loop event to the UI.
    fn event(&mut self, event: LoopEvent) {
        self.app.handle(UiMsg::Loop(event));
    }

    /// The person sends [`REQUEST`] and the task enters `state`.
    fn task(&mut self, state: State) {
        self.app.handle(UiMsg::Submitted(REQUEST.to_owned()));
        self.event(LoopEvent::TaskStarted {
            task: 1,
            request: REQUEST.to_owned(),
        });
        self.event(LoopEvent::StateEntered { state, visit: 1 });
    }

    /// One finished tool call.
    fn call(&mut self, id: &str, tool: &str, arguments: serde_json::Value, result: &str) {
        self.event(LoopEvent::ToolStarted {
            call: ToolCall {
                id: id.to_owned(),
                name: tool.to_owned(),
                arguments_json: arguments.to_string(),
            },
        });
        self.finish(id, tool, arguments, result);
    }

    /// The end of a tool call that already started.
    fn finish(&mut self, id: &str, tool: &str, arguments: serde_json::Value, result: &str) {
        self.event(LoopEvent::ToolFinished {
            model: MODEL.to_owned(),
            call_id: id.to_owned(),
            name: tool.to_owned(),
            arguments_json: arguments.to_string(),
            outcome: ToolOutcome::Completed,
            decision: None,
            preview: result.lines().next().unwrap_or_default().to_owned(),
            stats: OutputStats {
                bytes: result.len(),
                ..Default::default()
            },
            text: result.to_owned(),
            is_error: false,
            duration_ms: 12,
            command_changes: Vec::new(),
        });
    }

    /// The end of a model turn, with what it used.
    fn turn(&mut self, state: State, input: u64, output: u64) {
        self.event(LoopEvent::TurnFinished {
            model: MODEL.to_owned(),
            role: Role::Executor,
            state,
            stop_reason: StopReason::EndTurn,
            usage: Some(Usage {
                input,
                output,
                cached: 0,
            }),
            latency_ms: 900,
            retries: 0,
        });
    }

    /// The model reads the project and writes the plan.
    fn planned(&mut self) -> Plan {
        self.task(State::Plan);
        self.call(
            "r1",
            "read_file",
            serde_json::json!({"paths": ["src/cli.rs", "src/list.rs"]}),
            "src/cli.rs\n",
        );
        let plan = plan();
        self.event(LoopEvent::TextDelta(plan.to_markdown()));
        self.turn(State::Plan, 6_400, 310);
        self.event(LoopEvent::PlanUpdated { plan: plan.clone() });
        plan
    }

    /// The build so far: one change to `src/cli.rs`, shown as a diff.
    fn built(&mut self) {
        self.task(State::Build);
        self.event(LoopEvent::TextDelta(
            "Adding the `--json` flag to the `list` command.\n".to_owned(),
        ));
        let old = "#[derive(Args)]\npub struct ListArgs {\n    /// Show archived items too.\n    #[arg(long)]\n    pub all: bool,\n}\n";
        let new = "#[derive(Args)]\npub struct ListArgs {\n    /// Show archived items too.\n    #[arg(long)]\n    pub all: bool,\n    /// Print the items as JSON.\n    #[arg(long)]\n    pub json: bool,\n}\n";
        let arguments = serde_json::json!({
            "path": "src/cli.rs", "start_line": 5, "end_line": 5,
            "expected_text": "    pub all: bool,",
            "new_text": "    pub all: bool,\n    /// Print the items as JSON.\n    #[arg(long)]\n    pub json: bool,",
        });
        self.event(LoopEvent::ToolStarted {
            call: ToolCall {
                id: "e1".to_owned(),
                name: "replace_lines".to_owned(),
                arguments_json: arguments.to_string(),
            },
        });
        self.event(LoopEvent::ProposedEdit {
            call_id: "e1".to_owned(),
            path: PathBuf::from("src/cli.rs"),
            old: old.to_owned(),
            new: new.to_owned(),
        });
        self.finish(
            "e1",
            "replace_lines",
            arguments,
            "replaced lines 5 to 5 of src/cli.rs with 4 lines",
        );
        self.turn(State::Build, 9_800, 420);
        self.event(LoopEvent::TextDelta(
            "The flag is in place. Next, `src/list.rs` prints JSON when it is set.".to_owned(),
        ));
    }

    /// Moves the clock to `seconds` into the session.
    fn at(&mut self, seconds: u64) {
        self.app
            .handle(UiMsg::Tick(self.start + Duration::from_secs(seconds)));
    }

    /// The screen as an SVG picture.
    fn picture(mut self) -> String {
        let mut terminal = Terminal::new(TestBackend::new(SIZE.0, SIZE.1)).expect("terminal");
        terminal.draw(|frame| self.app.draw(frame)).expect("draw");
        svg(terminal.backend().buffer(), &Theme::truecolor())
    }
}

/// Every picture of the README: its file name and its content.
fn pictures() -> Vec<(&'static str, String)> {
    let startup = Scene::new();

    let mut approval = Scene::new();
    let plan = approval.planned();
    approval.at(41);
    let (plan_reply, _plan_rx) = oneshot::channel();
    approval.app.handle(UiMsg::Request(UiRequest::Plan {
        plan,
        reply: plan_reply,
    }));

    let mut build = Scene::new();
    build.built();
    build.at(97);

    let mut permission = Scene::new();
    permission.built();
    permission.at(124);
    let (reply, _rx) = oneshot::channel();
    permission.app.handle(UiMsg::Request(UiRequest::Permission {
        request: PermissionRequest {
            call_id: "c1".to_owned(),
            tool: "shell".to_owned(),
            target: Some("cargo test".to_owned()),
            arguments: serde_json::json!({"command": "cargo test"}),
        },
        reply,
    }));

    vec![
        ("startup.svg", startup.picture()),
        ("plan-approval.svg", approval.picture()),
        ("build-diff.svg", build.picture()),
        ("command-permission.svg", permission.picture()),
    ]
}

/// A color as the picture writes it; the terminal's own color is `reset`.
fn hex(color: Color, reset: Color) -> String {
    match color {
        Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
        Color::Reset => hex(reset, Color::Rgb(0, 0, 0)),
        other => panic!("the true-color theme draws no {other:?}"),
    }
}

/// How one cell is drawn: foreground, background, bold and dim.
fn look(cell: &Cell, theme: &Theme) -> (String, String, bool, bool) {
    let mut fg = hex(cell.fg, theme.text);
    let mut bg = hex(cell.bg, theme.bg);
    if cell.modifier.contains(Modifier::REVERSED) {
        std::mem::swap(&mut fg, &mut bg);
    }
    (
        fg,
        bg,
        cell.modifier.contains(Modifier::BOLD),
        cell.modifier.contains(Modifier::DIM),
    )
}

/// Draws a terminal buffer as SVG: one rectangle for each run of cells
/// with a background of their own and one text element for each run of
/// cells that look alike, placed on the cell grid.
fn svg(buffer: &Buffer, theme: &Theme) -> String {
    let (columns, rows) = (buffer.area.width, buffer.area.height);
    let (width, height) = (u32::from(columns) * CELL.0, u32::from(rows) * CELL.1);
    let page = hex(theme.bg, theme.bg);
    let mut out = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {width} {height}\" \
         font-family=\"'Cascadia Mono', Consolas, 'DejaVu Sans Mono', Menlo, monospace\" \
         font-size=\"15\">\n<rect width=\"{width}\" height=\"{height}\" fill=\"{page}\"/>\n"
    );
    for y in 0..rows {
        let mut x = 0;
        while x < columns {
            let first = look(&buffer[(x, y)], theme);
            let mut text = String::new();
            let mut end = x;
            while end < columns && look(&buffer[(end, y)], theme) == first {
                text.push_str(buffer[(end, y)].symbol());
                end += 1;
            }
            let (fg, bg, bold, dim) = first;
            let left = u32::from(x) * CELL.0;
            let top = u32::from(y) * CELL.1;
            let run = u32::from(end - x) * CELL.0;
            if bg != page {
                let _ = writeln!(
                    out,
                    "<rect x=\"{left}\" y=\"{top}\" width=\"{run}\" height=\"{}\" fill=\"{bg}\"/>",
                    CELL.1
                );
            }
            if !text.trim().is_empty() {
                let weight = if bold { " font-weight=\"bold\"" } else { "" };
                let opacity = if dim { " opacity=\"0.6\"" } else { "" };
                let escaped = text
                    .replace('&', "&amp;")
                    .replace('<', "&lt;")
                    .replace('>', "&gt;");
                let _ = writeln!(
                    out,
                    "<text x=\"{left}\" y=\"{}\" textLength=\"{run}\" lengthAdjust=\"spacingAndGlyphs\" \
                     xml:space=\"preserve\" fill=\"{fg}\"{weight}{opacity}>{escaped}</text>",
                    top + 15
                );
            }
            x = end;
        }
    }
    out.push_str("</svg>\n");
    out
}

/// The folder the pictures are kept in.
fn folder() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/screens")
}

#[test]
fn the_readme_screens_are_what_the_ui_draws() {
    for (name, drawn) in pictures() {
        let path = folder().join(name);
        let kept = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        assert!(
            kept.replace("\r\n", "\n") == drawn,
            "{name} is not what the UI draws now; draw it again with \
             `cargo test -p anvil-cli readme_screens -- --ignored`"
        );
    }
}

#[test]
fn every_readme_screen_is_shown_in_the_readme() {
    let readme = std::fs::read_to_string(folder().join("../../README.md")).expect("README.md");
    for (name, _) in pictures() {
        assert!(
            readme.contains(&format!("assets/screens/{name}")),
            "README.md does not show {name}"
        );
    }
}

#[test]
#[ignore = "writes the pictures under assets/screens"]
fn draw_the_readme_screens() {
    std::fs::create_dir_all(folder()).expect("the folder");
    for (name, drawn) in pictures() {
        std::fs::write(folder().join(name), drawn).expect("write");
    }
}
