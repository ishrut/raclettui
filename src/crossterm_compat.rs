//! Conversions into `crossterm::event` types, enabled by the `crossterm`
//! feature, so event handlers written for crossterm can be reused as is:
//!
//! ```ignore
//! let event = raclettui::event::read()?;
//! if let Ok(event) = crossterm::event::Event::try_from(event) {
//!     handle_crossterm_event(event);
//! }
//! ```

use crossterm::event as ct;

use crate::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers, KeyboardEnhancementFlags,
    MediaKeyCode, ModifierKeyCode, MouseButton, MouseEvent, MouseEventKind,
};

impl From<KeyModifiers> for ct::KeyModifiers {
    fn from(value: KeyModifiers) -> Self {
        // same bit layout
        ct::KeyModifiers::from_bits_truncate(value.bits())
    }
}

impl From<KeyEventState> for ct::KeyEventState {
    fn from(value: KeyEventState) -> Self {
        // same bit layout
        ct::KeyEventState::from_bits_truncate(value.bits())
    }
}

impl From<KeyboardEnhancementFlags> for ct::KeyboardEnhancementFlags {
    fn from(value: KeyboardEnhancementFlags) -> Self {
        // same bit layout
        ct::KeyboardEnhancementFlags::from_bits_truncate(value.bits())
    }
}

impl From<KeyEventKind> for ct::KeyEventKind {
    fn from(value: KeyEventKind) -> Self {
        match value {
            KeyEventKind::Press => ct::KeyEventKind::Press,
            KeyEventKind::Repeat => ct::KeyEventKind::Repeat,
            KeyEventKind::Release => ct::KeyEventKind::Release,
        }
    }
}

impl From<MediaKeyCode> for ct::MediaKeyCode {
    fn from(value: MediaKeyCode) -> Self {
        match value {
            MediaKeyCode::Play => ct::MediaKeyCode::Play,
            MediaKeyCode::Pause => ct::MediaKeyCode::Pause,
            MediaKeyCode::PlayPause => ct::MediaKeyCode::PlayPause,
            MediaKeyCode::Reverse => ct::MediaKeyCode::Reverse,
            MediaKeyCode::Stop => ct::MediaKeyCode::Stop,
            MediaKeyCode::FastForward => ct::MediaKeyCode::FastForward,
            MediaKeyCode::Rewind => ct::MediaKeyCode::Rewind,
            MediaKeyCode::TrackNext => ct::MediaKeyCode::TrackNext,
            MediaKeyCode::TrackPrevious => ct::MediaKeyCode::TrackPrevious,
            MediaKeyCode::Record => ct::MediaKeyCode::Record,
            MediaKeyCode::LowerVolume => ct::MediaKeyCode::LowerVolume,
            MediaKeyCode::RaiseVolume => ct::MediaKeyCode::RaiseVolume,
            MediaKeyCode::MuteVolume => ct::MediaKeyCode::MuteVolume,
        }
    }
}

impl From<ModifierKeyCode> for ct::ModifierKeyCode {
    fn from(value: ModifierKeyCode) -> Self {
        match value {
            ModifierKeyCode::LeftShift => ct::ModifierKeyCode::LeftShift,
            ModifierKeyCode::LeftControl => ct::ModifierKeyCode::LeftControl,
            ModifierKeyCode::LeftAlt => ct::ModifierKeyCode::LeftAlt,
            ModifierKeyCode::LeftSuper => ct::ModifierKeyCode::LeftSuper,
            ModifierKeyCode::LeftHyper => ct::ModifierKeyCode::LeftHyper,
            ModifierKeyCode::LeftMeta => ct::ModifierKeyCode::LeftMeta,
            ModifierKeyCode::RightShift => ct::ModifierKeyCode::RightShift,
            ModifierKeyCode::RightControl => ct::ModifierKeyCode::RightControl,
            ModifierKeyCode::RightAlt => ct::ModifierKeyCode::RightAlt,
            ModifierKeyCode::RightSuper => ct::ModifierKeyCode::RightSuper,
            ModifierKeyCode::RightHyper => ct::ModifierKeyCode::RightHyper,
            ModifierKeyCode::RightMeta => ct::ModifierKeyCode::RightMeta,
            ModifierKeyCode::IsoLevel3Shift => ct::ModifierKeyCode::IsoLevel3Shift,
            ModifierKeyCode::IsoLevel5Shift => ct::ModifierKeyCode::IsoLevel5Shift,
        }
    }
}

impl From<KeyCode> for ct::KeyCode {
    fn from(value: KeyCode) -> Self {
        match value {
            KeyCode::Backspace => ct::KeyCode::Backspace,
            KeyCode::Enter => ct::KeyCode::Enter,
            KeyCode::Left => ct::KeyCode::Left,
            KeyCode::Right => ct::KeyCode::Right,
            KeyCode::Up => ct::KeyCode::Up,
            KeyCode::Down => ct::KeyCode::Down,
            KeyCode::Home => ct::KeyCode::Home,
            KeyCode::End => ct::KeyCode::End,
            KeyCode::PageUp => ct::KeyCode::PageUp,
            KeyCode::PageDown => ct::KeyCode::PageDown,
            KeyCode::Tab => ct::KeyCode::Tab,
            KeyCode::BackTab => ct::KeyCode::BackTab,
            KeyCode::Delete => ct::KeyCode::Delete,
            KeyCode::Insert => ct::KeyCode::Insert,
            KeyCode::F(n) => ct::KeyCode::F(n),
            KeyCode::Char(c) => ct::KeyCode::Char(c),
            KeyCode::Null => ct::KeyCode::Null,
            KeyCode::Esc => ct::KeyCode::Esc,
            KeyCode::CapsLock => ct::KeyCode::CapsLock,
            KeyCode::ScrollLock => ct::KeyCode::ScrollLock,
            KeyCode::NumLock => ct::KeyCode::NumLock,
            KeyCode::PrintScreen => ct::KeyCode::PrintScreen,
            KeyCode::Pause => ct::KeyCode::Pause,
            KeyCode::Menu => ct::KeyCode::Menu,
            KeyCode::KeypadBegin => ct::KeyCode::KeypadBegin,
            KeyCode::Media(media) => ct::KeyCode::Media(media.into()),
            KeyCode::Modifier(modifier) => ct::KeyCode::Modifier(modifier.into()),
        }
    }
}

impl From<KeyEvent> for ct::KeyEvent {
    fn from(value: KeyEvent) -> Self {
        ct::KeyEvent::new_with_kind_and_state(
            value.code.into(),
            value.modifiers.into(),
            value.kind.into(),
            value.state.into(),
        )
    }
}

impl From<MouseButton> for ct::MouseButton {
    fn from(value: MouseButton) -> Self {
        match value {
            MouseButton::Left => ct::MouseButton::Left,
            MouseButton::Right => ct::MouseButton::Right,
            MouseButton::Middle => ct::MouseButton::Middle,
        }
    }
}

impl From<MouseEventKind> for ct::MouseEventKind {
    fn from(value: MouseEventKind) -> Self {
        match value {
            MouseEventKind::Down(button) => ct::MouseEventKind::Down(button.into()),
            MouseEventKind::Up(button) => ct::MouseEventKind::Up(button.into()),
            MouseEventKind::Drag(button) => ct::MouseEventKind::Drag(button.into()),
            MouseEventKind::Moved => ct::MouseEventKind::Moved,
            MouseEventKind::ScrollDown => ct::MouseEventKind::ScrollDown,
            MouseEventKind::ScrollUp => ct::MouseEventKind::ScrollUp,
            MouseEventKind::ScrollLeft => ct::MouseEventKind::ScrollLeft,
            MouseEventKind::ScrollRight => ct::MouseEventKind::ScrollRight,
        }
    }
}

impl From<MouseEvent> for ct::MouseEvent {
    fn from(value: MouseEvent) -> Self {
        ct::MouseEvent {
            kind: value.kind.into(),
            column: value.column,
            row: value.row,
            modifiers: value.modifiers.into(),
        }
    }
}

/// Fails with the original event for [`Event::Closed`], which crossterm has
/// no equivalent for.
impl TryFrom<Event> for ct::Event {
    type Error = Event;

    fn try_from(value: Event) -> Result<Self, Self::Error> {
        Ok(match value {
            Event::FocusGained => ct::Event::FocusGained,
            Event::FocusLost => ct::Event::FocusLost,
            Event::Key(key) => ct::Event::Key(key.into()),
            Event::Mouse(mouse) => ct::Event::Mouse(mouse.into()),
            Event::Paste(text) => ct::Event::Paste(text),
            Event::Resize(columns, rows) => ct::Event::Resize(columns, rows),
            Event::Closed => return Err(Event::Closed),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_convert() {
        let key = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL | KeyModifiers::SUPER);
        assert_eq!(
            ct::Event::try_from(Event::Key(key)),
            Ok(ct::Event::Key(ct::KeyEvent::new(
                ct::KeyCode::Char('a'),
                ct::KeyModifiers::CONTROL | ct::KeyModifiers::SUPER,
            )))
        );
        let mouse = MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Right),
            column: 3,
            row: 7,
            modifiers: KeyModifiers::SHIFT,
        };
        assert_eq!(
            ct::MouseEvent::from(mouse),
            ct::MouseEvent {
                kind: ct::MouseEventKind::Drag(ct::MouseButton::Right),
                column: 3,
                row: 7,
                modifiers: ct::KeyModifiers::SHIFT,
            }
        );
        assert_eq!(ct::Event::try_from(Event::Closed), Err(Event::Closed));
    }
}
