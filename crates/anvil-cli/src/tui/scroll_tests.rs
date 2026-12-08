//! Tests of what a person does with the mouse and the scrolling keys:
//! scrolling the whole session, reading earlier text while new output
//! arrives, select mode, scrolling inside a prompt, and pasting.

use std::path::PathBuf;
use std::time::Instant;

use anvil_core::agent::{LoopEvent, Plan, PlanDecision};
use anvil_core::tools::{PermissionRequest, PromptAnswer};
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent, MouseEventKind,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::oneshot;

use super::app::{Action, App};
use super::runner::messages;
use super::status::SELECT_MODE;
use super::{Level, SessionInfo, Theme, UiMsg, UiRequest, UserInput};

/// Rows of the 80 by 24 screen the transcript takes: all but the status
/// line and the three rows of the input box.
const TRANSCRIPT_ROWS: usize = 20;

fn info() -> SessionInfo {
    SessionInfo {
        cwd: PathBuf::new(),
        endpoint: "models.internal.example:443".to_owned(),
        model: "test-model".to_owned(),
        context_window: 100_000,
        slash_commands: Vec::new(),
        version: "0.1.0".to_owned(),
        policy_hash: "0123456789ab".to_owned(),
        edits: "ask before every change".to_owned(),
        commands: "off: Anvil runs no commands".to_owned(),
        log_file: PathBuf::from("C:/logs/s.jsonl"),
        animate: false,
    }
}

/// A UI whose transcript holds `lines` numbered lines after the startup
/// screen, drawn once so it knows its size.
fn session(lines: usize) -> (App, Terminal<TestBackend>) {
    let mut app = App::new(info(), Theme::mono(), Instant::now());
    for n in 0..lines {
        app.handle(UiMsg::Notice {
            text: format!("line {n}"),
            level: Level::Info,
        });
    }
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).expect("terminal");
    terminal.draw(|frame| app.draw(frame)).expect("draw");
    (app, terminal)
}

/// Draws and returns the screen's rows, trailing spaces removed.
fn drawn(app: &mut App, terminal: &mut Terminal<TestBackend>) -> Vec<String> {
    terminal.draw(|frame| app.draw(frame)).expect("draw");
    let buffer = terminal.backend().buffer();
    (0..buffer.area.height)
        .map(|y| {
            let row: String = (0..buffer.area.width)
                .map(|x| buffer.cell((x, y)).map_or(" ", |cell| cell.symbol()))
                .collect();
            row.trim_end().to_owned()
        })
        .collect()
}

fn key(app: &mut App, code: KeyCode) -> Option<Action> {
    app.handle(UiMsg::Key(KeyEvent::new(code, KeyModifiers::NONE)))
}

fn wheel_event(up: bool) -> Event {
    Event::Mouse(MouseEvent {
        kind: if up {
            MouseEventKind::ScrollUp
        } else {
            MouseEventKind::ScrollDown
        },
        column: 10,
        row: 5,
        modifiers: KeyModifiers::NONE,
    })
}

/// The rows of the open prompt, without what shows beside it.
fn prompt_rows(app: &mut App, terminal: &mut Terminal<TestBackend>) -> Vec<String> {
    let rows = drawn(app, terminal);
    let rect = app.modal_rect().expect("a prompt is open");
    rows.iter()
        .skip(usize::from(rect.y))
        .take(usize::from(rect.height))
        .map(|row| {
            row.chars()
                .skip(usize::from(rect.x))
                .take(usize::from(rect.width))
                .collect()
        })
        .collect()
}

/// One notch of the wheel, through the same translation the runner uses
/// for what the terminal reports.
fn wheel(app: &mut App, up: bool) {
    for msg in messages(vec![wheel_event(up)]) {
        app.handle(msg);
    }
}

#[test]
fn the_wheel_reaches_the_transcript_through_the_runner_s_event_path() {
    let (mut app, mut terminal) = session(200);
    let bottom = app.transcript().top();
    assert!(bottom > 100, "the session is longer than the screen");
    wheel(&mut app, true);
    assert_eq!(app.transcript().top(), bottom - 3);
    wheel(&mut app, true);
    assert_eq!(app.transcript().top(), bottom - 6);
    wheel(&mut app, false);
    drawn(&mut app, &mut terminal);
    assert_eq!(app.transcript().top(), bottom - 3);
    assert!(!app.transcript().is_following());
}

#[test]
fn the_whole_session_scrolls_with_the_wheel_the_page_keys_and_home_and_end() {
    let (mut app, mut terminal) = session(200);
    let bottom = app.transcript().top();
    let last = drawn(&mut app, &mut terminal);
    assert_eq!(last[TRANSCRIPT_ROWS - 1], "line 199");

    // Notices are drawn with an empty row between them.
    key(&mut app, KeyCode::PageUp);
    let page_up = drawn(&mut app, &mut terminal);
    assert_eq!(app.transcript().top(), bottom - (TRANSCRIPT_ROWS - 1));
    assert_eq!(page_up[0], "line 180");
    key(&mut app, KeyCode::PageUp);
    assert_ne!(drawn(&mut app, &mut terminal)[0], page_up[0]);
    key(&mut app, KeyCode::PageDown);
    assert_eq!(
        drawn(&mut app, &mut terminal),
        page_up,
        "a page down undoes a page up"
    );

    key(&mut app, KeyCode::Home);
    let rows = drawn(&mut app, &mut terminal);
    assert_eq!(app.transcript().top(), 0);
    assert!(
        rows[0].contains("anvil 0.1.0"),
        "Home shows the first line of the session: {:?}",
        rows[0]
    );
    for _ in 0..100 {
        wheel(&mut app, true);
    }
    assert_eq!(app.transcript().top(), 0, "the top is the top");

    key(&mut app, KeyCode::End);
    let rows = drawn(&mut app, &mut terminal);
    assert!(app.transcript().is_following());
    assert_eq!(rows[TRANSCRIPT_ROWS - 1], "line 199");
    assert_eq!(app.transcript().top(), bottom);

    // Every line of the session can be reached by paging from the top.
    key(&mut app, KeyCode::Home);
    let mut seen = Vec::new();
    for _ in 0..40 {
        seen.extend(
            drawn(&mut app, &mut terminal)
                .into_iter()
                .take(TRANSCRIPT_ROWS),
        );
        key(&mut app, KeyCode::PageDown);
    }
    for n in 0..200 {
        assert!(
            seen.contains(&format!("line {n}")),
            "line {n} was never shown"
        );
    }
    assert!(
        app.transcript().is_following(),
        "paging down ends at the bottom"
    );
}

#[test]
fn new_output_does_not_move_the_view_while_the_person_reads_earlier_text() {
    let (mut app, mut terminal) = session(200);
    key(&mut app, KeyCode::PageUp);
    key(&mut app, KeyCode::PageUp);
    let before = drawn(&mut app, &mut terminal);
    let top = app.transcript().top();
    assert_eq!(
        before[TRANSCRIPT_ROWS - 1],
        " more below · End to return",
        "the marker takes the last row"
    );

    for n in 0..30 {
        app.handle(UiMsg::Notice {
            text: format!("later {n}"),
            level: Level::Info,
        });
        let rows = drawn(&mut app, &mut terminal);
        assert_eq!(
            app.transcript().top(),
            top,
            "appended line {n} moved the view"
        );
        assert_eq!(rows[..TRANSCRIPT_ROWS - 1], before[..TRANSCRIPT_ROWS - 1]);
    }
    for n in 0..30 {
        app.handle(UiMsg::Loop(LoopEvent::TextDelta(format!(
            "streamed paragraph {n}\n\n"
        ))));
        let rows = drawn(&mut app, &mut terminal);
        assert_eq!(app.transcript().top(), top, "streamed text moved the view");
        assert_eq!(rows[..TRANSCRIPT_ROWS - 1], before[..TRANSCRIPT_ROWS - 1]);
    }
    let rows = drawn(&mut app, &mut terminal);
    assert!(
        rows[TRANSCRIPT_ROWS - 1].starts_with(" ")
            && rows[TRANSCRIPT_ROWS - 1].ends_with(" new lines below · End to return"),
        "the marker counts what arrived: {:?}",
        rows[TRANSCRIPT_ROWS - 1]
    );
    assert!(!app.transcript().is_following());

    key(&mut app, KeyCode::End);
    let rows = drawn(&mut app, &mut terminal);
    assert!(app.transcript().is_following());
    assert!(
        !rows.iter().any(|row| row.contains("more below")),
        "the marker is gone at the bottom"
    );
    app.handle(UiMsg::Notice {
        text: "the newest line".to_owned(),
        level: Level::Info,
    });
    let rows = drawn(&mut app, &mut terminal);
    assert_eq!(
        rows[TRANSCRIPT_ROWS - 1],
        "the newest line",
        "at the bottom the view follows new output"
    );
}

#[test]
fn the_marker_appears_when_scrolled_up_and_goes_when_the_bottom_is_reached() {
    let (mut app, mut terminal) = session(200);
    assert!(
        !drawn(&mut app, &mut terminal)
            .iter()
            .any(|row| row.contains("more below"))
    );
    wheel(&mut app, true);
    assert!(drawn(&mut app, &mut terminal)[TRANSCRIPT_ROWS - 1].contains("more below"));
    wheel(&mut app, false);
    let rows = drawn(&mut app, &mut terminal);
    assert!(!rows.iter().any(|row| row.contains("more below")));
    assert!(app.transcript().is_following());
    assert_eq!(rows[TRANSCRIPT_ROWS - 1], "line 199");

    // A session that fits on the screen has nothing below, whatever is pressed.
    let (mut app, mut terminal) = session(3);
    key(&mut app, KeyCode::PageUp);
    key(&mut app, KeyCode::Home);
    wheel(&mut app, true);
    let rows = drawn(&mut app, &mut terminal);
    assert!(!rows.iter().any(|row| row.contains("more below")));
    assert!(app.transcript().is_following());
}

#[test]
fn home_and_end_scroll_and_ctrl_a_and_ctrl_e_edit_also_when_the_input_holds_text() {
    let (mut app, mut terminal) = session(200);
    for ch in "abc".chars() {
        key(&mut app, KeyCode::Char(ch));
    }
    key(&mut app, KeyCode::Home);
    drawn(&mut app, &mut terminal);
    assert_eq!(
        app.transcript().top(),
        0,
        "Home scrolls, with text in the input"
    );
    app.handle(UiMsg::Key(KeyEvent::new(
        KeyCode::Char('a'),
        KeyModifiers::CONTROL,
    )));
    assert_eq!(app.transcript().top(), 0, "moving the cursor is not typing");
    key(&mut app, KeyCode::End);
    assert!(app.transcript().is_following(), "End returns to the bottom");
    key(&mut app, KeyCode::Char('x'));
    assert_eq!(
        app.editor().text(),
        "xabc",
        "Ctrl+A moved the cursor to the start"
    );
    app.handle(UiMsg::Key(KeyEvent::new(
        KeyCode::Char('e'),
        KeyModifiers::CONTROL,
    )));
    key(&mut app, KeyCode::Char('y'));
    assert_eq!(app.editor().text(), "xabcy");
}

#[test]
fn f2_switches_between_scrolling_with_the_mouse_and_selecting_with_it() {
    let (mut app, mut terminal) = session(5);
    assert!(app.has_mouse());
    assert!(
        !drawn(&mut app, &mut terminal)
            .iter()
            .any(|row| row.contains(SELECT_MODE))
    );

    assert_eq!(
        key(&mut app, KeyCode::F(2)),
        Some(Action::CaptureMouse(false))
    );
    // The runner makes the change and reports the state the terminal is in.
    app.handle(UiMsg::MouseCapture(false));
    assert!(!app.has_mouse());
    let rows = drawn(&mut app, &mut terminal);
    assert!(
        rows[TRANSCRIPT_ROWS].starts_with(&format!(" WAITING · nothing runs · {SELECT_MODE}")),
        "{:?}",
        rows[TRANSCRIPT_ROWS]
    );

    assert_eq!(
        key(&mut app, KeyCode::F(2)),
        Some(Action::CaptureMouse(true))
    );
    app.handle(UiMsg::MouseCapture(true));
    assert!(
        !drawn(&mut app, &mut terminal)
            .iter()
            .any(|row| row.contains(SELECT_MODE))
    );

    // In select mode the arrows scroll: a terminal that is not asked for
    // the mouse sends the wheel as these keys on the alternate screen.
    let (mut app, mut terminal) = session(200);
    for ch in "draft".chars() {
        key(&mut app, KeyCode::Char(ch));
    }
    key(&mut app, KeyCode::Enter);
    app.handle(UiMsg::Busy(false));
    drawn(&mut app, &mut terminal);
    let bottom = app.transcript().top();
    key(&mut app, KeyCode::F(2));
    app.handle(UiMsg::MouseCapture(false));
    key(&mut app, KeyCode::Up);
    key(&mut app, KeyCode::Up);
    assert_eq!(app.transcript().top(), bottom - 2);
    assert!(app.editor().is_empty(), "the history was not walked");
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Down);
    drawn(&mut app, &mut terminal);
    assert!(app.transcript().is_following());
    key(&mut app, KeyCode::F(2));
    app.handle(UiMsg::MouseCapture(true));
    key(&mut app, KeyCode::Up);
    assert_eq!(
        app.editor().text(),
        "draft",
        "with the mouse, Up is the history"
    );

    // A terminal that refused the change leaves the UI where it was.
    assert_eq!(
        key(&mut app, KeyCode::F(2)),
        Some(Action::CaptureMouse(false))
    );
    app.handle(UiMsg::MouseCapture(true));
    assert!(app.has_mouse());
}

/// A permission prompt for an edit whose diff is far longer than the screen.
fn long_diff_prompt() -> (App, Terminal<TestBackend>, oneshot::Receiver<PromptAnswer>) {
    let (mut app, terminal) = session(5);
    let old: String = (0..120).map(|n| format!("old line {n}\n")).collect();
    let new: String = (0..120).map(|n| format!("new line {n}\n")).collect();
    app.handle(UiMsg::Loop(LoopEvent::ProposedEdit {
        call_id: "e1".to_owned(),
        path: PathBuf::from("src/lib.rs"),
        old,
        new,
    }));
    let (tx, rx) = oneshot::channel();
    app.handle(UiMsg::Request(UiRequest::Permission {
        request: PermissionRequest {
            call_id: "e1".to_owned(),
            tool: "replace_lines".to_owned(),
            target: Some("src/lib.rs".to_owned()),
            arguments: serde_json::json!({"path": "src/lib.rs"}),
        },
        reply: tx,
    }));
    (app, terminal, rx)
}

#[test]
fn a_long_diff_in_the_approval_prompt_scrolls_with_the_wheel_and_the_keys() {
    let (mut app, mut terminal, mut reply) = long_diff_prompt();
    let shows = |rows: &[String], text: &str| rows.iter().any(|row| row.contains(text));
    let first = prompt_rows(&mut app, &mut terminal);
    assert!(shows(&first, "old line 0"), "{}", first.join("\n"));
    assert!(!shows(&first, "new line 119"));
    assert!(shows(&first, "more below"), "{}", first.join("\n"));
    key(&mut app, KeyCode::Char('y'));
    assert!(
        app.has_modal() && reply.try_recv().is_err(),
        "yes is not taken before the end of the diff was shown"
    );

    for msg in messages(vec![wheel_event(false)]) {
        app.handle(msg);
    }
    let rows = prompt_rows(&mut app, &mut terminal);
    assert_ne!(rows, first, "the wheel moved the diff");
    assert!(!shows(&rows, "old line 0 "), "{}", rows.join("\n"));
    assert!(shows(&rows, "old line 3"));

    key(&mut app, KeyCode::End);
    let rows = prompt_rows(&mut app, &mut terminal);
    assert!(
        shows(&rows, "new line 119"),
        "End shows the last line of the diff"
    );
    key(&mut app, KeyCode::Home);
    // The top again; only the line under the box differs, which no longer
    // asks to scroll to the end now that the end has been shown.
    let top = prompt_rows(&mut app, &mut terminal);
    let differing: Vec<&String> = top
        .iter()
        .zip(&first)
        .filter(|(now, before)| now != before)
        .map(|(now, _)| now)
        .collect();
    assert_eq!(differing.len(), 1, "{}", top.join("\n"));
    assert!(differing[0].contains("t covers this one file"));
    key(&mut app, KeyCode::PageDown);
    assert!(shows(&prompt_rows(&mut app, &mut terminal), "old line 10"));
    for msg in messages(vec![wheel_event(true)]) {
        app.handle(msg);
    }
    assert!(shows(&prompt_rows(&mut app, &mut terminal), "old line 7"));

    assert!(app.has_modal(), "scrolling does not answer the prompt");
    assert!(reply.try_recv().is_err());
    // Select mode works inside a prompt, so a diff can be copied.
    assert_eq!(
        key(&mut app, KeyCode::F(2)),
        Some(Action::CaptureMouse(false))
    );
    app.handle(UiMsg::MouseCapture(false));
    assert!(!app.has_mouse());
    assert!(app.has_modal());
    key(&mut app, KeyCode::Char('n'));
    assert_eq!(reply.try_recv(), Ok(PromptAnswer::No));
}

/// The key events a console delivers for pasted text.
fn pasted_keys(text: &str) -> Vec<Event> {
    let mut events = Vec::new();
    for ch in text.chars() {
        let (code, modifiers) = match ch {
            '\r' => (KeyCode::Enter, KeyModifiers::NONE),
            '\n' => (KeyCode::Char('j'), KeyModifiers::CONTROL),
            ch => (KeyCode::Char(ch), KeyModifiers::NONE),
        };
        let mut release = KeyEvent::new(code, modifiers);
        release.kind = KeyEventKind::Release;
        events.push(Event::Key(KeyEvent::new(code, modifiers)));
        events.push(Event::Key(release));
    }
    events
}

#[test]
fn pasted_lines_are_inserted_as_text_and_nothing_is_sent_until_enter() {
    // A terminal that reports a paste as one event.
    let (mut app, _terminal) = session(0);
    let actions: Vec<Action> =
        messages(vec![Event::Paste("first line\r\nsecond line\n".to_owned())])
            .into_iter()
            .filter_map(|msg| app.handle(msg))
            .collect();
    assert!(actions.is_empty(), "a paste sends nothing: {actions:?}");
    assert_eq!(app.editor().text(), "first line\nsecond line\n");

    // The console, which reports a paste as key presses that arrive together.
    let (mut app, mut terminal) = session(0);
    let actions: Vec<Action> = messages(pasted_keys("fn a() {\r\n    1\r\n}\r\n"))
        .into_iter()
        .filter_map(|msg| app.handle(msg))
        .collect();
    assert!(actions.is_empty(), "no line was sent: {actions:?}");
    assert_eq!(app.editor().text(), "fn a() {\n    1\n}");
    let rows = drawn(&mut app, &mut terminal);
    assert!(
        rows.iter().any(|row| row.contains("fn a() {")),
        "{}",
        rows.join("\n")
    );
    assert_eq!(
        key(&mut app, KeyCode::Enter),
        Some(Action::Send(UserInput::Request(
            "fn a() {\n    1\n}".to_owned()
        ))),
        "Enter sends the whole text as one request"
    );

    // Typed keys still arrive one by one, and Enter sends.
    let (mut app, _terminal) = session(0);
    let mut sent = Vec::new();
    for text in ["h", "i", "\r"] {
        for msg in messages(pasted_keys(text)) {
            sent.extend(app.handle(msg));
        }
    }
    assert_eq!(sent, [Action::Send(UserInput::Request("hi".to_owned()))]);
}

#[test]
fn pasted_text_never_answers_a_prompt() {
    let (mut app, _terminal, mut reply) = long_diff_prompt();
    for msg in messages(pasted_keys("yes\r\ny\r\n")) {
        app.handle(msg);
    }
    app.handle(UiMsg::Paste("y".to_owned()));
    assert!(app.has_modal(), "the prompt is still open");
    assert!(reply.try_recv().is_err(), "nothing was approved");
    assert!(app.editor().is_empty(), "and nothing waits in the input");
    key(&mut app, KeyCode::Char('n'));
    assert_eq!(reply.try_recv(), Ok(PromptAnswer::No));

    // The plan question takes one key as well, and a paste is not that key.
    let (mut app, _terminal) = session(0);
    let plan = Plan::parse(
        "# Plan\n\n1. [ ] Write notes.txt\n\n## Files\n\n- create: notes.txt\n\n## Commands\n\nNone\n",
    )
    .expect("shape")
    .expect("a plan");
    let (tx, mut decision) = oneshot::channel();
    app.handle(UiMsg::Request(UiRequest::Plan { plan, reply: tx }));
    for msg in messages(pasted_keys("yes\r\ny\r\n")) {
        app.handle(msg);
    }
    app.handle(UiMsg::Paste("y".to_owned()));
    assert!(app.has_question(), "the plan still waits for its answer");
    assert!(decision.try_recv().is_err(), "nothing was approved");
    assert!(app.editor().is_empty());
    key(&mut app, KeyCode::Char('y'));
    assert_eq!(decision.try_recv(), Ok(PlanDecision::Approve));
}

#[test]
fn the_last_screen_can_be_scrolled_before_a_key_closes_it() {
    let (mut app, mut terminal) = session(200);
    app.handle(UiMsg::Shutdown { wait_for_key: true });
    drawn(&mut app, &mut terminal);
    assert_eq!(key(&mut app, KeyCode::PageUp), None);
    assert_eq!(key(&mut app, KeyCode::Home), None);
    assert_eq!(app.transcript().top(), 0);
    assert_eq!(
        key(&mut app, KeyCode::F(2)),
        Some(Action::CaptureMouse(false))
    );
    assert_eq!(key(&mut app, KeyCode::Char('x')), Some(Action::Quit));
}

#[test]
fn the_help_lists_every_key_with_scrolling_copying_and_the_answers() {
    let (mut app, _) = session(0);
    key(&mut app, KeyCode::Char('?'));
    let mut terminal = Terminal::new(TestBackend::new(120, 44)).expect("terminal");
    terminal.draw(|frame| app.draw(frame)).expect("draw");
    insta::assert_snapshot!("help_120", terminal.backend());
    let rows = drawn(&mut app, &mut terminal).join("\n");
    for part in [
        "mouse wheel, PageUp, PageDown",
        "Home, End",
        "Shift+drag",
        "F2",
        "select mode",
        "Ctrl+Shift+C",
        "/undo",
        "/help or ?",
        "/quit",
        "y, f, n",
        "y, t, n",
        "c, e",
        "Ctrl+C",
    ] {
        assert!(rows.contains(part), "{part}:\n{rows}");
    }
    // On a small screen the list scrolls to its end.
    let mut small = Terminal::new(TestBackend::new(80, 24)).expect("terminal");
    let first = drawn(&mut app, &mut small).join("\n");
    assert!(!first.contains("drop the selection"), "{first}");
    key(&mut app, KeyCode::End);
    let last = drawn(&mut app, &mut small).join("\n");
    assert!(last.contains("drop the selection"), "{last}");
    assert!(app.has_modal(), "scrolling keys do not close the help");
    key(&mut app, KeyCode::Char('q'));
    assert!(!app.has_modal());
}
