//! The key map: one place that turns terminal key events into actions.
//!
//! One rule keeps scrolling and editing apart, whatever the input holds:
//! Home, End, PageUp and PageDown always move the transcript, and Ctrl+A
//! and Ctrl+E always move the cursor in the input.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use super::editor::EditKey;

/// What a key asks the UI to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyAction {
    /// Send the input, or toggle the selected tool call when it is empty.
    Submit,
    /// Insert a line break in the input.
    Newline,
    /// Ctrl+C: cancel the turn, or quit when pressed twice.
    Cancel,
    /// Ctrl+L: clear the transcript view.
    ClearView,
    /// Scroll the transcript up one page.
    PageUp,
    /// Scroll the transcript down one page.
    PageDown,
    /// Home: scroll the transcript to its first line.
    ScrollTop,
    /// End: scroll the transcript to its last line and follow new output.
    ScrollBottom,
    /// F2: hand the mouse to the terminal so dragging selects text, or
    /// take it back so the wheel scrolls.
    ToggleMouse,
    /// Move up in the input, or back through history on its first line.
    Up,
    /// Move down in the input, or forward through history on its last line.
    Down,
    /// Ctrl+Up: select the previous tool call.
    SelectPrev,
    /// Ctrl+Down: select the next tool call.
    SelectNext,
    /// Tab: complete a slash command.
    Complete,
    /// Esc: close a prompt with its safe answer, or drop the selection.
    Escape,
    /// `?` on an empty input: show the key help.
    Help,
    /// Edit the input.
    Edit(EditKey),
    /// Nothing; also every key release, which Windows reports.
    Ignore,
}

/// Maps a key event to an action.
///
/// Shift+Enter, Alt+Enter and Ctrl+J all insert a newline because many
/// terminals cannot tell Shift+Enter from Enter.
///
/// # Arguments
///
/// * `key` - The event.
/// * `editor_empty` - Whether the input is empty, which lets `?` mean help.
///
/// # Returns
///
/// The action.
pub fn map(key: KeyEvent, editor_empty: bool) -> KeyAction {
    if key.kind == KeyEventKind::Release {
        return KeyAction::Ignore;
    }
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    match key.code {
        KeyCode::Enter if shift || alt => KeyAction::Newline,
        KeyCode::Enter => KeyAction::Submit,
        KeyCode::Char('j' | 'J') if ctrl => KeyAction::Newline,
        KeyCode::Char('c' | 'C') if ctrl => KeyAction::Cancel,
        KeyCode::Char('l' | 'L') if ctrl => KeyAction::ClearView,
        KeyCode::Char('a' | 'A') if ctrl => KeyAction::Edit(EditKey::Home),
        KeyCode::Char('e' | 'E') if ctrl => KeyAction::Edit(EditKey::End),
        KeyCode::PageUp => KeyAction::PageUp,
        KeyCode::PageDown => KeyAction::PageDown,
        KeyCode::Home => KeyAction::ScrollTop,
        KeyCode::End => KeyAction::ScrollBottom,
        KeyCode::F(2) => KeyAction::ToggleMouse,
        KeyCode::Up if ctrl => KeyAction::SelectPrev,
        KeyCode::Down if ctrl => KeyAction::SelectNext,
        KeyCode::Up => KeyAction::Up,
        KeyCode::Down => KeyAction::Down,
        KeyCode::Tab => KeyAction::Complete,
        KeyCode::Esc => KeyAction::Escape,
        KeyCode::Char('?') if editor_empty && !ctrl && !alt => KeyAction::Help,
        KeyCode::Left => KeyAction::Edit(EditKey::Left),
        KeyCode::Right => KeyAction::Edit(EditKey::Right),
        KeyCode::Backspace => KeyAction::Edit(EditKey::Backspace),
        KeyCode::Delete => KeyAction::Edit(EditKey::Delete),
        KeyCode::Char(ch) if !ctrl && !alt => KeyAction::Edit(EditKey::Char(ch)),
        _ => KeyAction::Ignore,
    }
}

/// The key help, as key and meaning pairs. The help prompt shows every
/// line, so this is the whole list: keys, scrolling, copying, the slash
/// commands and the answers each prompt takes.
pub const HELP: &[(&str, &str)] = &[
    (
        "Enter",
        "send the request; on an empty input, expand or collapse the selected tool call",
    ),
    ("Shift+Enter, Alt+Enter, Ctrl+J", "new line in the input"),
    ("Ctrl+A, Ctrl+E", "start and end of the line in the input"),
    (
        "Up, Down",
        "earlier and later requests (on the first or last line)",
    ),
    ("Tab", "complete a slash command"),
    (
        "paste",
        "a pasted text with line breaks is inserted, not sent",
    ),
    (
        "mouse wheel, PageUp, PageDown",
        "scroll the session; the view stays put while new output arrives",
    ),
    (
        "Home, End",
        "first line of the session; End returns to the latest and follows it",
    ),
    (
        "Shift+drag (Alt+drag in VS Code)",
        "select text in Windows Terminal and VS Code; copy with Ctrl+Shift+C or Enter",
    ),
    (
        "F2",
        "select mode, for any terminal: the mouse selects text and Up and Down scroll; F2 returns",
    ),
    (
        "Ctrl+Up, Ctrl+Down",
        "select the previous or next tool call; a click on one opens it",
    ),
    (
        "/undo",
        "take back what the last task changed through the file tools",
    ),
    ("/expand", "open every tool call"),
    ("/help or ?", "this list (? on an empty input)"),
    ("/quit", "end the session; /exit and /q do the same"),
    (
        "y, f, n",
        "a plan: approve, send back with feedback (type it, then Enter), reject",
    ),
    (
        "y, t, n",
        "a file change or a command: yes, yes for this one file or exact command until the task ends, no; y and t answer once the end of a long command or diff has been shown",
    ),
    (
        "c, e",
        "after a command changed a protected file: continue the task, end it",
    ),
    ("Ctrl+L", "clear the view (the session keeps everything)"),
    (
        "Ctrl+C",
        "close a prompt with its safe answer and cancel the task; twice within 2 s quits",
    ),
    (
        "Esc",
        "close a prompt with its safe answer; drop the selection; a plan stays open until y, f or n",
    ),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    #[test]
    fn enter_variants() {
        assert_eq!(
            map(key(KeyCode::Enter, KeyModifiers::NONE), true),
            KeyAction::Submit
        );
        assert_eq!(
            map(key(KeyCode::Enter, KeyModifiers::SHIFT), true),
            KeyAction::Newline
        );
        assert_eq!(
            map(key(KeyCode::Enter, KeyModifiers::ALT), true),
            KeyAction::Newline
        );
        assert_eq!(
            map(key(KeyCode::Char('j'), KeyModifiers::CONTROL), true),
            KeyAction::Newline
        );
    }

    #[test]
    fn home_and_end_scroll_and_ctrl_a_and_ctrl_e_edit_whatever_the_input_holds() {
        for editor_empty in [true, false] {
            assert_eq!(
                map(key(KeyCode::Home, KeyModifiers::NONE), editor_empty),
                KeyAction::ScrollTop
            );
            assert_eq!(
                map(key(KeyCode::End, KeyModifiers::NONE), editor_empty),
                KeyAction::ScrollBottom
            );
            assert_eq!(
                map(key(KeyCode::PageUp, KeyModifiers::NONE), editor_empty),
                KeyAction::PageUp
            );
            assert_eq!(
                map(key(KeyCode::PageDown, KeyModifiers::NONE), editor_empty),
                KeyAction::PageDown
            );
            assert_eq!(
                map(key(KeyCode::Char('a'), KeyModifiers::CONTROL), editor_empty),
                KeyAction::Edit(EditKey::Home)
            );
            assert_eq!(
                map(key(KeyCode::Char('e'), KeyModifiers::CONTROL), editor_empty),
                KeyAction::Edit(EditKey::End)
            );
            assert_eq!(
                map(key(KeyCode::F(2), KeyModifiers::NONE), editor_empty),
                KeyAction::ToggleMouse
            );
        }
    }

    #[test]
    fn the_help_lists_scrolling_copying_the_commands_and_every_answer() {
        let keys: Vec<&str> = HELP.iter().map(|(key, _)| *key).collect();
        for wanted in [
            "mouse wheel, PageUp, PageDown",
            "Home, End",
            "Shift+drag (Alt+drag in VS Code)",
            "F2",
            "/undo",
            "/help or ?",
            "/quit",
            "y, f, n",
            "y, t, n",
            "c, e",
            "Ctrl+A, Ctrl+E",
            "paste",
        ] {
            assert!(keys.contains(&wanted), "{wanted} is not in the help");
        }
        let meaning = |key: &str| {
            HELP.iter()
                .find(|(listed, _)| *listed == key)
                .map(|(_, meaning)| *meaning)
                .expect("listed")
        };
        // Every word that ends a session is named, and Esc is described
        // as what it does on a plan: nothing.
        for word in ["/exit", "/q "] {
            assert!(meaning("/quit").contains(word), "{word}");
        }
        assert!(meaning("Esc").contains("a plan stays open"));
        assert!(!meaning("Esc").contains("feedback"));
        assert!(meaning("y, t, n").contains("once the end"));
    }

    #[test]
    fn tab_completes() {
        assert_eq!(
            map(key(KeyCode::Tab, KeyModifiers::NONE), false),
            KeyAction::Complete
        );
    }

    #[test]
    fn ctrl_arrows_select_and_plain_arrows_move() {
        assert_eq!(
            map(key(KeyCode::Up, KeyModifiers::CONTROL), true),
            KeyAction::SelectPrev
        );
        assert_eq!(
            map(key(KeyCode::Down, KeyModifiers::CONTROL), true),
            KeyAction::SelectNext
        );
        assert_eq!(
            map(key(KeyCode::Up, KeyModifiers::NONE), true),
            KeyAction::Up
        );
    }

    #[test]
    fn releases_are_ignored_and_question_mark_needs_an_empty_input() {
        let mut release = key(KeyCode::Char('a'), KeyModifiers::NONE);
        release.kind = KeyEventKind::Release;
        assert_eq!(map(release, true), KeyAction::Ignore);
        assert_eq!(
            map(key(KeyCode::Char('?'), KeyModifiers::NONE), true),
            KeyAction::Help
        );
        assert_eq!(
            map(key(KeyCode::Char('?'), KeyModifiers::NONE), false),
            KeyAction::Edit(EditKey::Char('?'))
        );
    }
}
