//! Keyboard and mouse input, translated from crossterm events into simple values.

use std::io;
use std::time::Duration;

use crossterm::event::{
    self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Up,
    Down,
    Left,
    Right,
    PageUp,
    PageDown,
    Home,
    End,
    Enter,
    Esc,
    Tab,
    Backspace,
    Delete,
    WordLeft,
    WordRight,
    CtrlC,
    Char(char),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseKind {
    Press,
    /// A second quick left click on the same spot (set by the app, not by read()).
    Double,
    WheelUp,
    WheelDown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Left,
    Right,
    Middle,
}

/// A mouse event at a 1-based screen row and column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mouse {
    pub kind: MouseKind,
    pub row: i32,
    pub col: i32,
    pub button: Button,
}

/// What arrived while waiting for input.
pub enum Input {
    Key(Key),
    Mouse(Mouse),
    Resize,
    Timeout,
}

/// Wait up to `timeout` for a key press, mouse press or wheel, or a terminal resize.
pub fn read(timeout: Duration) -> io::Result<Input> {
    if !event::poll(timeout)? {
        return Ok(Input::Timeout);
    }
    match event::read()? {
        // Windows reports presses, repeats and releases; ignore releases.
        Event::Key(key) if key.kind != KeyEventKind::Release => {
            Ok(translate_key(key).map(Input::Key).unwrap_or(Input::Timeout))
        }
        Event::Mouse(mouse) => Ok(translate_mouse(mouse)
            .map(Input::Mouse)
            .unwrap_or(Input::Timeout)),
        Event::Resize(_, _) => Ok(Input::Resize),
        _ => Ok(Input::Timeout),
    }
}

fn translate_key(key: KeyEvent) -> Option<Key> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let translated = match key.code {
        KeyCode::Left if ctrl => Key::WordLeft,
        KeyCode::Right if ctrl => Key::WordRight,
        KeyCode::Up => Key::Up,
        KeyCode::Down => Key::Down,
        KeyCode::Left => Key::Left,
        KeyCode::Right => Key::Right,
        KeyCode::PageUp => Key::PageUp,
        KeyCode::PageDown => Key::PageDown,
        KeyCode::Home => Key::Home,
        KeyCode::End => Key::End,
        KeyCode::Enter => Key::Enter,
        KeyCode::Esc => Key::Esc,
        KeyCode::Tab => Key::Tab,
        KeyCode::Backspace => Key::Backspace,
        KeyCode::Delete => Key::Delete,
        KeyCode::Char('c') | KeyCode::Char('C') if ctrl && !alt => Key::CtrlC,
        KeyCode::Char(ch) if !ctrl && !alt => Key::Char(ch),
        // AltGr on non-US keyboards arrives as Ctrl+Alt plus the character.
        KeyCode::Char(ch) if ctrl && alt => Key::Char(ch),
        _ => return None,
    };
    Some(translated)
}

/// Button presses and wheel turns only; releases, drags and movement are ignored.
fn translate_mouse(mouse: MouseEvent) -> Option<Mouse> {
    let (kind, button) = match mouse.kind {
        MouseEventKind::Down(MouseButton::Left) => (MouseKind::Press, Button::Left),
        MouseEventKind::Down(MouseButton::Right) => (MouseKind::Press, Button::Right),
        MouseEventKind::Down(MouseButton::Middle) => (MouseKind::Press, Button::Middle),
        MouseEventKind::ScrollUp => (MouseKind::WheelUp, Button::Left),
        MouseEventKind::ScrollDown => (MouseKind::WheelDown, Button::Left),
        _ => return None,
    };
    Some(Mouse {
        kind,
        row: mouse.row as i32 + 1,
        col: mouse.column as i32 + 1,
        button,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEventState;

    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent {
            code,
            modifiers,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        }
    }

    fn mouse(kind: MouseEventKind) -> MouseEvent {
        MouseEvent {
            kind,
            column: 4,
            row: 9,
            modifiers: KeyModifiers::NONE,
        }
    }

    #[test]
    fn ctrl_arrows_are_word_jumps() {
        assert_eq!(
            translate_key(key(KeyCode::Left, KeyModifiers::CONTROL)),
            Some(Key::WordLeft)
        );
        assert_eq!(
            translate_key(key(KeyCode::Right, KeyModifiers::CONTROL)),
            Some(Key::WordRight)
        );
    }

    #[test]
    fn ctrl_c_and_altgr() {
        assert_eq!(
            translate_key(key(KeyCode::Char('c'), KeyModifiers::CONTROL)),
            Some(Key::CtrlC)
        );
        let altgr = KeyModifiers::CONTROL | KeyModifiers::ALT;
        assert_eq!(
            translate_key(key(KeyCode::Char('@'), altgr)),
            Some(Key::Char('@'))
        );
    }

    #[test]
    fn mouse_coordinates_are_one_based() {
        let press = translate_mouse(mouse(MouseEventKind::Down(MouseButton::Right))).unwrap();
        assert_eq!((press.row, press.col), (10, 5));
        assert_eq!(press.button, Button::Right);
        assert_eq!(press.kind, MouseKind::Press);
    }

    #[test]
    fn mouse_release_and_movement_are_ignored() {
        assert!(translate_mouse(mouse(MouseEventKind::Up(MouseButton::Left))).is_none());
        assert!(translate_mouse(mouse(MouseEventKind::Moved)).is_none());
        assert_eq!(
            translate_mouse(mouse(MouseEventKind::ScrollDown))
                .unwrap()
                .kind,
            MouseKind::WheelDown
        );
    }
}
