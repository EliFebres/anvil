//! The UI task: owns the terminal, feeds the [`App`] and draws it.
//!
//! This is the only module under `tui` that touches the terminal or the
//! clock. Nothing under `tui` reads or writes a file.
//!
//! The UI runs on the alternate screen, which has no scrollback of its
//! own, so scrolling is the UI's job. A terminal sends the mouse wheel to
//! a program only when the program asks for the mouse; without that, the
//! wheel is dropped, or arrives as the Up and Down keys and walks through
//! the input history. [`TerminalGuard::enter`] therefore turns mouse
//! reporting on. That takes drag-to-select away from the terminal, so one
//! key gives the mouse back and takes it again ([`TerminalGuard::set_mouse`]).

use std::io;
use std::sync::Once;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anvil_core::agent::LoopEvent;
use crossterm::event::{
    DisableMouseCapture, EnableMouseCapture, Event, EventStream, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use futures_util::{FutureExt, StreamExt};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use tokio::sync::{mpsc, watch};
use tokio::time::MissedTickBehavior;

use super::app::{Action, App};
use super::{Level, UiExit, UiMsg, UserInput};

/// How often the UI ticks for spinners and the clock.
pub const TICK: Duration = Duration::from_millis(120);

/// How long the runner waits for the rest of a burst of keys. A paste
/// reaches a Windows program as key presses, sometimes in several pieces.
const PASTE_SETTLE: Duration = Duration::from_millis(5);

/// The most terminal events handled as one batch, so a flood cannot keep
/// the screen from being drawn.
const BATCH_LIMIT: usize = 200_000;

/// The fewest text keys, besides the line break, that make a burst a
/// paste. Nobody types this many keys and Enter within a few milliseconds.
const PASTE_MIN_KEYS: usize = 3;

/// Whether the real console is in raw mode on the alternate screen.
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Whether the real console is reporting the mouse to the UI.
static MOUSE: AtomicBool = AtomicBool::new(false);

/// Installs the panic hook once.
static PANIC_HOOK: Once = Once::new();

/// One change to how the terminal behaves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// Keys arrive one by one, unechoed, or line by line again.
    RawMode(bool),
    /// The UI's own screen, or the screen the shell was using.
    AlternateScreen(bool),
    /// The wheel and clicks go to the UI, or the mouse selects text in
    /// the terminal.
    MouseCapture(bool),
}

/// Something that can change the terminal's modes: the console, or a
/// recorder in a test.
pub trait Screen {
    /// Makes one change.
    ///
    /// # Arguments
    ///
    /// * `change` - The change.
    ///
    /// # Errors
    ///
    /// When the terminal refuses it.
    fn apply(&mut self, change: Change) -> io::Result<()>;
}

/// The console the process is attached to.
#[derive(Debug, Clone, Copy, Default)]
pub struct Console;

impl Screen for Console {
    fn apply(&mut self, change: Change) -> io::Result<()> {
        match change {
            Change::RawMode(true) => enable_raw_mode()?,
            Change::RawMode(false) => disable_raw_mode()?,
            Change::AlternateScreen(true) => {
                execute!(io::stdout(), EnterAlternateScreen)?;
                ACTIVE.store(true, Ordering::SeqCst);
            }
            Change::AlternateScreen(false) => {
                ACTIVE.store(false, Ordering::SeqCst);
                execute!(io::stdout(), LeaveAlternateScreen)?;
            }
            Change::MouseCapture(true) => {
                execute!(io::stdout(), EnableMouseCapture)?;
                MOUSE.store(true, Ordering::SeqCst);
            }
            Change::MouseCapture(false) => {
                MOUSE.store(false, Ordering::SeqCst);
                execute!(io::stdout(), DisableMouseCapture)?;
            }
        }
        Ok(())
    }
}

/// Puts the real console back as the shell had it: the mouse, the screen
/// and line input. Safe to call more than once, from any thread; the
/// panic hook calls it, and so does the session when the UI task died.
pub fn restore_console() {
    if MOUSE.swap(false, Ordering::SeqCst) {
        let _ = execute!(io::stdout(), DisableMouseCapture);
    }
    if ACTIVE.swap(false, Ordering::SeqCst) {
        let _ = execute!(io::stdout(), LeaveAlternateScreen);
        let _ = disable_raw_mode();
    }
}

/// Makes a panic restore the console before its message is printed, so
/// the message is readable and the shell gets a working terminal back.
fn install_panic_hook() {
    PANIC_HOOK.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            restore_console();
            previous(info);
        }));
    });
}

/// Raw mode, the alternate screen and mouse reporting, undone on drop,
/// which covers a normal exit, an error and an unwinding panic.
#[derive(Debug)]
pub struct TerminalGuard<S: Screen> {
    screen: S,
    /// Whether the UI receives the mouse right now.
    mouse: bool,
    /// Whether there is anything left to undo.
    active: bool,
}

impl<S: Screen> TerminalGuard<S> {
    /// Puts the terminal into full-screen mode with mouse reporting on.
    ///
    /// # Arguments
    ///
    /// * `screen` - The terminal.
    ///
    /// # Returns
    ///
    /// The guard. When the terminal refuses the mouse, the guard reports
    /// that through [`TerminalGuard::mouse`] and the UI works from the
    /// keyboard.
    ///
    /// # Errors
    ///
    /// When the terminal refuses raw mode or the alternate screen; the
    /// terminal is left as it was.
    pub fn enter(mut screen: S) -> io::Result<Self> {
        screen.apply(Change::RawMode(true))?;
        if let Err(error) = screen.apply(Change::AlternateScreen(true)) {
            let _ = screen.apply(Change::RawMode(false));
            return Err(error);
        }
        let mouse = screen.apply(Change::MouseCapture(true)).is_ok();
        Ok(Self {
            screen,
            mouse,
            active: true,
        })
    }

    /// Whether the UI receives the mouse.
    ///
    /// # Returns
    ///
    /// `false` in select mode, where the terminal has it.
    pub fn mouse(&self) -> bool {
        self.mouse
    }

    /// Takes the mouse for the UI, or hands it to the terminal so that
    /// dragging selects text.
    ///
    /// # Arguments
    ///
    /// * `on` - Whether the UI should receive the mouse.
    ///
    /// # Errors
    ///
    /// When the terminal refuses; the state is then unchanged.
    pub fn set_mouse(&mut self, on: bool) -> io::Result<()> {
        if on != self.mouse {
            self.screen.apply(Change::MouseCapture(on))?;
            self.mouse = on;
        }
        Ok(())
    }

    /// Restores the terminal: the mouse first, then the screen, then line
    /// input. Safe to call more than once.
    pub fn restore(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        if self.mouse {
            let _ = self.screen.apply(Change::MouseCapture(false));
            self.mouse = false;
        }
        let _ = self.screen.apply(Change::AlternateScreen(false));
        let _ = self.screen.apply(Change::RawMode(false));
    }
}

impl<S: Screen> Drop for TerminalGuard<S> {
    fn drop(&mut self) {
        self.restore();
    }
}

/// The channels the UI task reads and writes.
#[derive(Debug)]
pub struct UiChannels {
    /// Events from the agent loop.
    pub events: mpsc::UnboundedReceiver<LoopEvent>,
    /// Everything else the session sends.
    pub msgs: mpsc::UnboundedReceiver<UiMsg>,
    /// Bumped once per cancelled turn; the session watches it.
    pub cancel: watch::Sender<u64>,
    /// What the person sends: requests and `/undo`. Closing it ends the
    /// session.
    pub inputs: mpsc::UnboundedSender<UserInput>,
}

/// Runs the UI until the session ends or the user leaves.
///
/// Every message that is already waiting is handled before a draw, so a
/// fast stream of deltas does not become a frame per delta.
///
/// # Arguments
///
/// * `app` - The UI state.
/// * `channels` - The session's channels.
///
/// # Returns
///
/// How the UI ended, with the terminal restored.
///
/// # Errors
///
/// When the terminal cannot be set up or drawn to.
pub async fn run_ui(mut app: App, mut channels: UiChannels) -> io::Result<UiExit> {
    install_panic_hook();
    let mut guard = TerminalGuard::enter(Console)?;
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    let mut keys = EventStream::new();
    let mut ticker = tokio::time::interval(TICK);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut events_open = true;
    app.handle(UiMsg::MouseCapture(guard.mouse()));
    terminal.draw(|frame| app.draw(frame))?;
    loop {
        let mut actions: Vec<Action> = Vec::new();
        tokio::select! {
            event = channels.events.recv(), if events_open => match event {
                Some(event) => actions.extend(app.handle(UiMsg::Loop(event))),
                None => events_open = false,
            },
            msg = channels.msgs.recv() => match msg {
                Some(msg) => actions.extend(app.handle(msg)),
                None => break,
            },
            key = keys.next() => match key {
                Some(Ok(event)) => {
                    let batch = read_burst(event, &mut keys).await?;
                    for msg in messages(batch) {
                        actions.extend(app.handle(msg));
                    }
                }
                Some(Err(error)) => return Err(error),
                None => break,
            },
            _ = ticker.tick() => actions.extend(app.handle(UiMsg::Tick(Instant::now()))),
        }
        while let Ok(event) = channels.events.try_recv() {
            actions.extend(app.handle(UiMsg::Loop(event)));
        }
        while let Ok(msg) = channels.msgs.try_recv() {
            actions.extend(app.handle(msg));
        }
        let mut quit = false;
        for action in actions {
            match action {
                Action::CancelTurn => channels.cancel.send_modify(|n| *n = n.wrapping_add(1)),
                Action::Send(input) => {
                    let _ = channels.inputs.send(input);
                }
                Action::CaptureMouse(on) => {
                    if let Err(error) = guard.set_mouse(on) {
                        app.handle(UiMsg::Notice {
                            text: format!("the terminal did not change the mouse mode: {error}"),
                            level: Level::Warn,
                        });
                    }
                    app.handle(UiMsg::MouseCapture(guard.mouse()));
                }
                Action::Quit => quit = true,
            }
        }
        if quit {
            break;
        }
        terminal.draw(|frame| app.draw(frame))?;
    }
    drop(terminal);
    drop(guard);
    Ok(UiExit::Quit {
        events: channels.events,
    })
}

/// Reads the terminal events that arrived together with `first`.
///
/// One key is the usual case and returns at once. When several keys are
/// already waiting, which is how a paste looks, the rest of the burst is
/// collected so that [`messages`] sees the paste whole.
async fn read_burst(first: Event, keys: &mut EventStream) -> io::Result<Vec<Event>> {
    let mut batch = vec![first];
    loop {
        let before = batch.len();
        while batch.len() < BATCH_LIMIT {
            match keys.next().now_or_never() {
                Some(Some(Ok(event))) => batch.push(event),
                Some(Some(Err(error))) => return Err(error),
                _ => break,
            }
        }
        let grew = batch.len() > before;
        if !grew || presses(&batch).count() < 2 || batch.len() >= BATCH_LIMIT {
            return Ok(batch);
        }
        tokio::time::sleep(PASTE_SETTLE).await;
    }
}

/// The key presses of a batch; Windows reports the releases as well.
fn presses(batch: &[Event]) -> impl Iterator<Item = &KeyEvent> {
    batch.iter().filter_map(|event| match event {
        Event::Key(key) if key.kind != KeyEventKind::Release => Some(key),
        _ => None,
    })
}

/// What one key press of a paste stands for.
enum Pasted {
    /// A character.
    Char(char),
    /// Carriage return: the Enter key.
    Return,
    /// Line feed, which follows a carriage return in Windows text.
    LineFeed,
}

/// Reads a key press as pasted text, or `None` for a key no text produces.
fn pasted_key(key: &KeyEvent) -> Option<Pasted> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    match key.code {
        KeyCode::Enter if !ctrl && !alt => Some(Pasted::Return),
        KeyCode::Char('\r') => Some(Pasted::Return),
        KeyCode::Char('\n') => Some(Pasted::LineFeed),
        KeyCode::Char('m' | 'M') if ctrl && !alt => Some(Pasted::Return),
        KeyCode::Char('j' | 'J') if ctrl && !alt => Some(Pasted::LineFeed),
        KeyCode::Tab if !ctrl && !alt => Some(Pasted::Char('\t')),
        KeyCode::Char(ch) if !ctrl && !alt => Some(Pasted::Char(ch)),
        _ => None,
    }
}

/// The text a batch of terminal events pastes, when it is a paste.
///
/// The console delivers a paste as key presses. Handled one by one, each
/// line break would send what was pasted so far as a request. A batch is
/// a paste when it holds nothing but text keys, at least one line break
/// and at least [`PASTE_MIN_KEYS`] other keys: keys that arrive together
/// were not typed.
///
/// # Arguments
///
/// * `batch` - The events that arrived together.
///
/// # Returns
///
/// The text with `\n` for each line break, without the line breaks at its
/// end; `None` when the batch is ordinary typing.
pub fn pasted_text(batch: &[Event]) -> Option<String> {
    if batch.iter().any(|event| !matches!(event, Event::Key(_))) {
        return None;
    }
    let mut text = String::new();
    let (mut breaks, mut others) = (0usize, 0usize);
    let mut after_return = false;
    for key in presses(batch) {
        match pasted_key(key)? {
            Pasted::Char(ch) => {
                text.push(ch);
                others += 1;
                after_return = false;
            }
            Pasted::Return => {
                text.push('\n');
                breaks += 1;
                after_return = true;
            }
            // The line feed of a CR LF pair is the same line break.
            Pasted::LineFeed if after_return => after_return = false,
            Pasted::LineFeed => {
                text.push('\n');
                breaks += 1;
            }
        }
    }
    (breaks > 0 && others >= PASTE_MIN_KEYS).then(|| text.trim_end_matches('\n').to_owned())
}

/// Turns the terminal events that arrived together into UI messages: one
/// paste, or each event by itself.
///
/// # Arguments
///
/// * `batch` - The events, in order.
///
/// # Returns
///
/// The messages, in order.
pub fn messages(batch: Vec<Event>) -> Vec<UiMsg> {
    match pasted_text(&batch) {
        Some(text) => vec![UiMsg::Paste(text)],
        None => batch.into_iter().filter_map(terminal_event).collect(),
    }
}

/// Turns a terminal event into a UI message, dropping the kinds the UI
/// does not use.
fn terminal_event(event: Event) -> Option<UiMsg> {
    match event {
        Event::Key(key) => Some(UiMsg::Key(key)),
        Event::Mouse(mouse) => Some(UiMsg::Mouse(mouse)),
        Event::Paste(text) => Some(UiMsg::Paste(text)),
        Event::Resize(_, _) => Some(UiMsg::Resize),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use crossterm::event::{MouseEvent, MouseEventKind};

    use super::*;

    /// A terminal that records every change, and refuses the ones listed.
    #[derive(Clone, Default)]
    struct Recorder {
        log: Arc<Mutex<Vec<Change>>>,
        refuse: Vec<Change>,
    }

    impl Recorder {
        fn changes(&self) -> Vec<Change> {
            self.log.lock().expect("lock").clone()
        }
    }

    impl Screen for Recorder {
        fn apply(&mut self, change: Change) -> io::Result<()> {
            if self.refuse.contains(&change) {
                return Err(io::Error::other("refused"));
            }
            self.log.lock().expect("lock").push(change);
            Ok(())
        }
    }

    /// The cause of "the wheel does not scroll": nothing asked the
    /// terminal for the mouse. Entering the UI now does.
    #[test]
    fn entering_the_full_screen_ui_turns_mouse_reporting_on() {
        let recorder = Recorder::default();
        let guard = TerminalGuard::enter(recorder.clone()).expect("enters");
        assert_eq!(
            recorder.changes(),
            [
                Change::RawMode(true),
                Change::AlternateScreen(true),
                Change::MouseCapture(true)
            ]
        );
        assert!(guard.mouse());
    }

    #[test]
    fn leaving_restores_the_mouse_the_screen_and_line_input_once() {
        let recorder = Recorder::default();
        let mut guard = TerminalGuard::enter(recorder.clone()).expect("enters");
        guard.restore();
        guard.restore();
        drop(guard);
        assert_eq!(
            recorder.changes()[3..],
            [
                Change::MouseCapture(false),
                Change::AlternateScreen(false),
                Change::RawMode(false)
            ]
        );
    }

    #[test]
    fn the_toggle_hands_the_mouse_to_the_terminal_and_takes_it_back() {
        let recorder = Recorder::default();
        let mut guard = TerminalGuard::enter(recorder.clone()).expect("enters");
        guard.set_mouse(false).expect("select mode");
        assert!(!guard.mouse());
        guard.set_mouse(false).expect("already off");
        guard.set_mouse(true).expect("back");
        assert!(guard.mouse());
        assert_eq!(
            recorder.changes()[3..],
            [Change::MouseCapture(false), Change::MouseCapture(true)],
            "one change for each real switch"
        );
        guard.set_mouse(false).expect("select mode");
        drop(guard);
        assert_eq!(
            recorder.changes()[6..],
            [Change::AlternateScreen(false), Change::RawMode(false)],
            "in select mode there is no mouse reporting left to turn off"
        );
    }

    #[test]
    fn a_panic_that_unwinds_through_the_ui_restores_the_terminal() {
        let recorder = Recorder::default();
        let inside = recorder.clone();
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _guard = TerminalGuard::enter(inside).expect("enters");
            std::panic::resume_unwind(Box::new("a simulated panic"));
        }));
        assert!(unwound.is_err());
        assert_eq!(
            recorder.changes()[3..],
            [
                Change::MouseCapture(false),
                Change::AlternateScreen(false),
                Change::RawMode(false)
            ]
        );
    }

    #[test]
    fn a_terminal_that_refuses_parts_is_left_usable() {
        let no_mouse = Recorder {
            refuse: vec![Change::MouseCapture(true)],
            ..Recorder::default()
        };
        let mut guard = TerminalGuard::enter(no_mouse.clone()).expect("enters without a mouse");
        assert!(!guard.mouse(), "the UI starts in select mode");
        assert!(guard.set_mouse(true).is_err());
        assert!(!guard.mouse(), "a refused switch changes nothing");
        drop(guard);
        assert_eq!(
            no_mouse.changes()[2..],
            [Change::AlternateScreen(false), Change::RawMode(false)]
        );

        let no_screen = Recorder {
            refuse: vec![Change::AlternateScreen(true)],
            ..Recorder::default()
        };
        assert!(TerminalGuard::enter(no_screen.clone()).is_err());
        assert_eq!(
            no_screen.changes(),
            [Change::RawMode(true), Change::RawMode(false)],
            "raw mode is undone when the screen cannot be entered"
        );
    }

    /// Restoring the real console when nothing was set up changes
    /// nothing, so the panic hook is safe at any time.
    #[test]
    fn restoring_a_console_that_was_never_entered_does_nothing() {
        restore_console();
        restore_console();
        assert!(!ACTIVE.load(Ordering::SeqCst));
        assert!(!MOUSE.load(Ordering::SeqCst));
    }

    fn press(code: KeyCode, modifiers: KeyModifiers) -> Event {
        Event::Key(KeyEvent::new(code, modifiers))
    }

    fn release(code: KeyCode) -> Event {
        let mut key = KeyEvent::new(code, KeyModifiers::NONE);
        key.kind = KeyEventKind::Release;
        Event::Key(key)
    }

    /// The key events a console delivers for pasted text: a press and a
    /// release for each character, Enter for a carriage return and Ctrl+J
    /// for a line feed.
    fn typed(text: &str) -> Vec<Event> {
        let mut events = Vec::new();
        for ch in text.chars() {
            let (code, modifiers) = match ch {
                '\r' => (KeyCode::Enter, KeyModifiers::NONE),
                '\n' => (KeyCode::Char('j'), KeyModifiers::CONTROL),
                '\t' => (KeyCode::Tab, KeyModifiers::NONE),
                ch if ch.is_uppercase() => (KeyCode::Char(ch), KeyModifiers::SHIFT),
                ch => (KeyCode::Char(ch), KeyModifiers::NONE),
            };
            events.push(press(code, modifiers));
            events.push(release(code));
        }
        events
    }

    #[test]
    fn keys_that_arrive_together_with_a_line_break_are_one_paste() {
        assert_eq!(
            pasted_text(&typed("fn a() {\r\n    1\r\n}\r\n")).as_deref(),
            Some("fn a() {\n    1\n}")
        );
        assert_eq!(
            pasted_text(&typed("One\rTwo\rthree")).as_deref(),
            Some("One\nTwo\nthree"),
            "a carriage return alone, as Windows Terminal pastes"
        );
        assert_eq!(
            pasted_text(&typed("a\nb\n\nc")).as_deref(),
            Some("a\nb\n\nc"),
            "line feeds alone, and an empty line is kept"
        );
        assert_eq!(pasted_text(&typed("a\tb\r")).as_deref(), Some("a\tb"));
        let msgs = messages(typed("first line\r\nsecond line"));
        assert!(
            matches!(msgs.as_slice(), [UiMsg::Paste(text)] if text == "first line\nsecond line"),
            "{msgs:?}"
        );
    }

    #[test]
    fn ordinary_typing_is_not_a_paste() {
        assert_eq!(pasted_text(&typed("\r")), None, "Enter alone sends");
        assert_eq!(pasted_text(&typed("y")), None);
        assert_eq!(pasted_text(&typed("hello")), None, "no line break");
        assert_eq!(pasted_text(&typed("y\r")), None, "too short to be a paste");
        let mut with_arrow = typed("abc\r");
        with_arrow.push(press(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(pasted_text(&with_arrow), None, "an arrow is not text");
        let mut with_ctrl_c = typed("abc\r");
        with_ctrl_c.push(press(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert_eq!(pasted_text(&with_ctrl_c), None);
        let mut with_wheel = typed("abc\rdef");
        with_wheel.push(Event::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        }));
        assert_eq!(pasted_text(&with_wheel), None);
        let msgs = messages(typed("ok\r"));
        assert_eq!(
            msgs.iter()
                .filter(|msg| matches!(msg, UiMsg::Key(_)))
                .count(),
            6,
            "each press and release is passed on by itself"
        );
    }

    #[test]
    fn terminal_events_become_messages_and_a_paste_event_keeps_its_text() {
        let wheel = Event::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: 3,
            row: 4,
            modifiers: KeyModifiers::NONE,
        });
        assert!(matches!(
            messages(vec![wheel]).as_slice(),
            [UiMsg::Mouse(mouse)] if mouse.kind == MouseEventKind::ScrollUp
        ));
        assert!(matches!(
            messages(vec![Event::Paste("a\nb".to_owned())]).as_slice(),
            [UiMsg::Paste(text)] if text == "a\nb"
        ));
        assert!(matches!(
            messages(vec![Event::Resize(80, 24)]).as_slice(),
            [UiMsg::Resize]
        ));
        assert!(messages(vec![Event::FocusGained]).is_empty());
    }
}
