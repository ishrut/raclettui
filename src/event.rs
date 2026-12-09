//! Keyboard, mouse and window events, modelled on [`crossterm::event`].
//!
//! The types and functions in this module have the same names and shapes as
//! their crossterm counterparts, so an application written for ratatui's
//! crossterm backend can usually be ported by changing its imports:
//!
//! ```no_run
//! use std::time::Duration;
//! use raclettui::{WindowBuilder, Anchor, KeyboardInteractivity};
//! use raclettui::event::{self, Event, KeyCode, KeyEventKind};
//! use ratatui::{Terminal, widgets::Paragraph};
//!
//! let window = WindowBuilder::new()
//!     .set_width(400)
//!     .set_height(200)
//!     .set_anchor(Anchor::Top)
//!     .set_keyboard_interactivity(KeyboardInteractivity::OnDemand)
//!     .build()?;
//! let mut terminal = Terminal::new(window)?;
//!
//! loop {
//!     terminal.draw(|f| f.render_widget(Paragraph::new("press q"), f.area()))?;
//!     if event::poll(Duration::from_millis(16))? {
//!         match event::read()? {
//!             Event::Key(key) if key.kind == KeyEventKind::Press && key.code == KeyCode::Char('q') => break,
//!             Event::Closed => break,
//!             _ => {}
//!         }
//!     }
//! }
//! # Ok::<(), raclettui::Error>(())
//! ```
//!
//! # Differences from crossterm
//!
//! - Positions in [`MouseEvent`] and the size in [`Event::Resize`] are in
//!   cells, like in a terminal. Pointer positions in the padding strip on the
//!   right and bottom edges, left over when the window size is not a multiple
//!   of the cell size, are clamped to the last column / row.
//! - Mouse and focus events are always reported, there is no
//!   `EnableMouseCapture` / `EnableFocusChange`.
//! - [`Event::Closed`] is emitted when the compositor closes the layer surface.
//! - Ctrl+Shift+V and Shift+Insert paste the clipboard as [`Event::Paste`],
//!   like the paste shortcut of a terminal with bracketed paste enabled.
//! - Keyboard enhancement flags are set once with
//!   [`WindowBuilder::set_keyboard_enhancement_flags`](crate::WindowBuilder::set_keyboard_enhancement_flags)
//!   instead of `PushKeyboardEnhancementFlags`. Without
//!   [`REPORT_EVENT_TYPES`](KeyboardEnhancementFlags::REPORT_EVENT_TYPES) only
//!   key presses are reported (key repeats included, as presses), exactly like
//!   crossterm in a regular terminal.
//! - With the `crossterm` cargo feature, every type converts into its
//!   `crossterm::event` counterpart (`TryFrom` for [`Event`], which fails for
//!   [`Event::Closed`]).
//!
//! # Event sources
//!
//! [`poll`] and [`read`] read the events of the most recently built window on
//! the current thread. With several windows, get a reader per window with
//! [`WgpuWindow::event_reader`](crate::WgpuWindow::event_reader) before moving
//! it into a ratatui `Terminal`.
//!
//! Drawing also dispatches Wayland events, so events received while
//! `Terminal::draw` waits for the compositor are queued and returned by the
//! next [`poll`] / [`read`].
//!
//! [`crossterm::event`]: https://docs.rs/crossterm/latest/crossterm/event/index.html

use std::cell::RefCell;
use std::hash::{Hash, Hasher};
use std::io;
use std::rc::{Rc, Weak};
use std::time::Duration;

use bitflags::bitflags;

use crate::wayland::Wayland;

thread_local! {
    /// Event source used by the free [`poll`] and [`read`] functions.
    static CURRENT: RefCell<Weak<RefCell<Wayland>>> = const { RefCell::new(Weak::new()) };
}

pub(crate) fn set_current(wayland: &Rc<RefCell<Wayland>>) {
    CURRENT.with(|current| *current.borrow_mut() = Rc::downgrade(wayland));
}

fn current() -> io::Result<EventReader> {
    CURRENT
        .with(|current| current.borrow().upgrade())
        .map(|wayland| EventReader { wayland })
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotConnected, "no raclettui window on this thread"))
}

/// Checks if there is an [`Event`] available.
///
/// Returns `Ok(true)` if an event is available, `Ok(false)` if `timeout`
/// elapsed first. A zero timeout returns immediately. Reads the events of the
/// most recently built window on this thread, see [Event sources](self#event-sources).
pub fn poll(timeout: Duration) -> io::Result<bool> {
    current()?.poll(timeout)
}

/// Reads a single [`Event`], blocking until one is available.
///
/// Combine with [`poll`] to avoid blocking. Reads the events of the most
/// recently built window on this thread, see [Event sources](self#event-sources).
pub fn read() -> io::Result<Event> {
    current()?.read()
}

/// A handle reading the events of one window.
///
/// Get it with [`WgpuWindow::event_reader`](crate::WgpuWindow::event_reader).
/// Clones share the same queue.
#[derive(Clone)]
pub struct EventReader {
    pub(crate) wayland: Rc<RefCell<Wayland>>,
}

impl std::fmt::Debug for EventReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventReader").finish_non_exhaustive()
    }
}

impl EventReader {
    /// Checks if there is an [`Event`] available, waiting at most `timeout`.
    /// See [`poll`].
    pub fn poll(&self, timeout: Duration) -> io::Result<bool> {
        self.wayland.borrow_mut().poll_events(Some(timeout))
    }

    /// The cell under the pointer, or `None` when the pointer is outside of
    /// the window (or of every window of a session lock).
    ///
    /// Crossterm has no event for the pointer leaving a terminal, so this is
    /// a query instead: it is up to date after [`poll`](Self::poll) or
    /// [`read`](Self::read) dispatched the pending events.
    pub fn pointer_cell(&self) -> Option<(u16, u16)> {
        self.wayland.borrow().state.input.pointer_cell
    }

    /// Reads a single [`Event`], blocking until one is available. See [`read`].
    pub fn read(&self) -> io::Result<Event> {
        let mut wayland = self.wayland.borrow_mut();
        loop {
            if let Some(event) = wayland.state.input.events.pop_front() {
                return Ok(event);
            }
            wayland.poll_events(None)?;
        }
    }
}

/// Represents an event.
#[derive(Debug, PartialOrd, PartialEq, Eq, Clone, Hash)]
pub enum Event {
    /// The window gained keyboard focus.
    FocusGained,
    /// The window lost keyboard focus.
    FocusLost,
    /// A single key event with additional pressed modifiers.
    Key(KeyEvent),
    /// A single mouse event with additional pressed modifiers.
    Mouse(MouseEvent),
    /// Text pasted from the clipboard with Ctrl+Shift+V or Shift+Insert.
    Paste(String),
    /// The window was resized to `(columns, rows)` cells.
    ///
    /// The ratatui grid is resized automatically on the next draw.
    Resize(u16, u16),
    /// The compositor closed the window, e.g. because its output was
    /// disconnected. Drawing returns [`Error::WindowClosed`](crate::Error::WindowClosed)
    /// afterwards. Not part of crossterm.
    Closed,
}

impl Event {
    /// Returns `true` if the event is a key press event.
    pub fn is_key_press(&self) -> bool {
        matches!(self, Event::Key(KeyEvent { kind: KeyEventKind::Press, .. }))
    }

    /// Returns `true` if the event is a key release event.
    pub fn is_key_release(&self) -> bool {
        matches!(self, Event::Key(KeyEvent { kind: KeyEventKind::Release, .. }))
    }

    /// Returns `true` if the event is a key repeat event.
    pub fn is_key_repeat(&self) -> bool {
        matches!(self, Event::Key(KeyEvent { kind: KeyEventKind::Repeat, .. }))
    }

    /// Returns `true` if the event is a key event.
    pub fn is_key(&self) -> bool {
        matches!(self, Event::Key(_))
    }

    /// Returns `true` if the event is a mouse event.
    pub fn is_mouse(&self) -> bool {
        matches!(self, Event::Mouse(_))
    }

    /// Returns `true` if the event is a resize event.
    pub fn is_resize(&self) -> bool {
        matches!(self, Event::Resize(..))
    }

    /// Returns the key event if the event is a key event.
    pub fn as_key_event(&self) -> Option<KeyEvent> {
        match self {
            Event::Key(event) => Some(*event),
            _ => None,
        }
    }

    /// Returns the key event if the event is a key press event.
    pub fn as_key_press_event(&self) -> Option<KeyEvent> {
        match self {
            Event::Key(event) if event.is_press() => Some(*event),
            _ => None,
        }
    }

    /// Returns the key event if the event is a key release event.
    pub fn as_key_release_event(&self) -> Option<KeyEvent> {
        match self {
            Event::Key(event) if event.is_release() => Some(*event),
            _ => None,
        }
    }

    /// Returns the key event if the event is a key repeat event.
    pub fn as_key_repeat_event(&self) -> Option<KeyEvent> {
        match self {
            Event::Key(event) if event.is_repeat() => Some(*event),
            _ => None,
        }
    }

    /// Returns the mouse event if the event is a mouse event.
    pub fn as_mouse_event(&self) -> Option<MouseEvent> {
        match self {
            Event::Mouse(event) => Some(*event),
            _ => None,
        }
    }

    /// Returns the pasted string if the event is a paste event.
    pub fn as_paste_event(&self) -> Option<&str> {
        match self {
            Event::Paste(paste) => Some(paste),
            _ => None,
        }
    }

    /// Returns `(columns, rows)` if the event is a resize event.
    pub fn as_resize_event(&self) -> Option<(u16, u16)> {
        match self {
            Event::Resize(columns, rows) => Some((*columns, *rows)),
            _ => None,
        }
    }
}

/// Represents a mouse event.
///
/// `column` and `row` are the zero-based cell under the pointer, so they can
/// be checked against ratatui `Rect`s directly:
///
/// ```
/// use raclettui::event::{MouseButton, MouseEvent, MouseEventKind, KeyModifiers};
/// use ratatui::layout::{Position, Rect};
///
/// let button = Rect::new(2, 1, 10, 3);
/// let click = MouseEvent {
///     kind: MouseEventKind::Down(MouseButton::Left),
///     column: 5,
///     row: 2,
///     modifiers: KeyModifiers::NONE,
/// };
/// assert!(button.contains(Position::new(click.column, click.row)));
/// ```
#[derive(Debug, PartialOrd, PartialEq, Eq, Clone, Copy, Hash)]
pub struct MouseEvent {
    /// The kind of mouse event that was caused.
    pub kind: MouseEventKind,
    /// The column that the event occurred on.
    pub column: u16,
    /// The row that the event occurred on.
    pub row: u16,
    /// The key modifiers active when the event occurred.
    pub modifiers: KeyModifiers,
}

/// A mouse event kind.
#[derive(Debug, PartialOrd, PartialEq, Eq, Clone, Copy, Hash)]
pub enum MouseEventKind {
    /// Pressed mouse button. Contains the button that was pressed.
    Down(MouseButton),
    /// Released mouse button. Contains the button that was released.
    Up(MouseButton),
    /// Moved the mouse cursor while pressing the contained mouse button.
    Drag(MouseButton),
    /// Moved the mouse cursor while not pressing a mouse button.
    Moved,
    /// Scrolled mouse wheel downwards (towards the user).
    ScrollDown,
    /// Scrolled mouse wheel upwards (away from the user).
    ScrollUp,
    /// Scrolled mouse wheel left (mostly on a laptop touchpad).
    ScrollLeft,
    /// Scrolled mouse wheel right (mostly on a laptop touchpad).
    ScrollRight,
}

/// Represents a mouse button.
#[derive(Debug, PartialOrd, PartialEq, Eq, Clone, Copy, Hash)]
pub enum MouseButton {
    /// Left mouse button.
    Left,
    /// Right mouse button.
    Right,
    /// Middle mouse button.
    Middle,
}

bitflags! {
    /// Represents key modifiers (shift, control, alt, etc.).
    ///
    /// `HYPER` and `META` are never reported.
    #[derive(Debug, PartialOrd, PartialEq, Eq, Clone, Copy, Hash)]
    pub struct KeyModifiers: u8 {
        /// Shift key.
        const SHIFT = 0b0000_0001;
        /// Control key.
        const CONTROL = 0b0000_0010;
        /// Alt key.
        const ALT = 0b0000_0100;
        /// Super / logo key.
        const SUPER = 0b0000_1000;
        /// Hyper key.
        const HYPER = 0b0001_0000;
        /// Meta key.
        const META = 0b0010_0000;
        /// No modifiers.
        const NONE = 0b0000_0000;
    }
}

bitflags! {
    /// Represents extra state about the key event.
    ///
    /// Only reported when keyboard enhancement flags are set.
    #[derive(Debug, PartialOrd, PartialEq, Eq, Clone, Copy, Hash)]
    pub struct KeyEventState: u8 {
        /// The key event origins from the keypad.
        const KEYPAD = 0b0000_0001;
        /// Caps Lock was enabled for this key event.
        const CAPS_LOCK = 0b0000_0010;
        /// Num Lock was enabled for this key event.
        const NUM_LOCK = 0b0000_0100;
        /// No extra state.
        const NONE = 0b0000_0000;
    }
}

bitflags! {
    /// Changes which key events are reported, see
    /// [`WindowBuilder::set_keyboard_enhancement_flags`](crate::WindowBuilder::set_keyboard_enhancement_flags).
    #[derive(Debug, PartialOrd, PartialEq, Eq, Clone, Copy, Hash, Default)]
    pub struct KeyboardEnhancementFlags: u8 {
        /// Accepted for compatibility, keys are never ambiguous here.
        const DISAMBIGUATE_ESCAPE_CODES = 0b0000_0001;
        /// Report key repeat and release events, and fill [`KeyEvent::state`].
        const REPORT_EVENT_TYPES = 0b0000_0010;
        /// Accepted for compatibility, has no effect.
        const REPORT_ALTERNATE_KEYS = 0b0000_0100;
        /// Also report modifier and lock keys as [`KeyCode::Modifier`],
        /// [`KeyCode::CapsLock`], [`KeyCode::NumLock`] and [`KeyCode::ScrollLock`].
        const REPORT_ALL_KEYS_AS_ESCAPE_CODES = 0b0000_1000;
    }
}

/// Represents a keyboard event kind.
#[derive(Debug, PartialOrd, PartialEq, Eq, Clone, Copy, Hash)]
pub enum KeyEventKind {
    /// The key was pressed.
    Press,
    /// The key is held down and repeats.
    Repeat,
    /// The key was released.
    Release,
}

/// Represents a key event.
///
/// Like in crossterm, comparing and hashing normalize the case of
/// [`KeyCode::Char`]: an uppercase character implies [`KeyModifiers::SHIFT`],
/// and a lowercase character with `SHIFT` is uppercased.
#[derive(Debug, PartialOrd, Clone, Copy)]
pub struct KeyEvent {
    /// The key itself.
    pub code: KeyCode,
    /// Additional key modifiers.
    pub modifiers: KeyModifiers,
    /// Kind of event.
    pub kind: KeyEventKind,
    /// Keyboard state. Only set when keyboard enhancement flags are set.
    pub state: KeyEventState,
}

impl KeyEvent {
    /// Creates a key press event.
    pub const fn new(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent { code, modifiers, kind: KeyEventKind::Press, state: KeyEventState::empty() }
    }

    /// Creates a key event of the given kind.
    pub const fn new_with_kind(code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) -> KeyEvent {
        KeyEvent { code, modifiers, kind, state: KeyEventState::empty() }
    }

    /// Creates a key event of the given kind and state.
    pub const fn new_with_kind_and_state(
        code: KeyCode,
        modifiers: KeyModifiers,
        kind: KeyEventKind,
        state: KeyEventState,
    ) -> KeyEvent {
        KeyEvent { code, modifiers, kind, state }
    }

    /// Returns `true` if the key was pressed.
    pub fn is_press(&self) -> bool {
        self.kind == KeyEventKind::Press
    }

    /// Returns `true` if the key was released.
    pub fn is_release(&self) -> bool {
        self.kind == KeyEventKind::Release
    }

    /// Returns `true` if the key is repeating.
    pub fn is_repeat(&self) -> bool {
        self.kind == KeyEventKind::Repeat
    }

    fn normalize_case(mut self) -> KeyEvent {
        let KeyCode::Char(c) = self.code else {
            return self;
        };
        if c.is_ascii_uppercase() {
            self.modifiers.insert(KeyModifiers::SHIFT);
        } else if self.modifiers.contains(KeyModifiers::SHIFT) {
            self.code = KeyCode::Char(c.to_ascii_uppercase());
        }
        self
    }
}

impl From<KeyCode> for KeyEvent {
    fn from(code: KeyCode) -> Self {
        KeyEvent::new(code, KeyModifiers::empty())
    }
}

impl PartialEq for KeyEvent {
    fn eq(&self, other: &KeyEvent) -> bool {
        let a = self.normalize_case();
        let b = other.normalize_case();
        a.code == b.code && a.modifiers == b.modifiers && a.kind == b.kind && a.state == b.state
    }
}

impl Eq for KeyEvent {}

impl Hash for KeyEvent {
    fn hash<H: Hasher>(&self, hasher: &mut H) {
        let event = self.normalize_case();
        event.code.hash(hasher);
        event.modifiers.hash(hasher);
        event.kind.hash(hasher);
        event.state.hash(hasher);
    }
}

/// Represents a media key.
#[derive(Debug, PartialOrd, PartialEq, Eq, Clone, Copy, Hash)]
pub enum MediaKeyCode {
    /// Play media key.
    Play,
    /// Pause media key.
    Pause,
    /// Play/Pause media key.
    PlayPause,
    /// Reverse media key.
    Reverse,
    /// Stop media key.
    Stop,
    /// Fast-forward media key.
    FastForward,
    /// Rewind media key.
    Rewind,
    /// Next-track media key.
    TrackNext,
    /// Previous-track media key.
    TrackPrevious,
    /// Record media key.
    Record,
    /// Lower-volume media key.
    LowerVolume,
    /// Raise-volume media key.
    RaiseVolume,
    /// Mute media key.
    MuteVolume,
}

/// Represents a modifier key.
#[derive(Debug, PartialOrd, PartialEq, Eq, Clone, Copy, Hash)]
pub enum ModifierKeyCode {
    /// Left Shift key.
    LeftShift,
    /// Left Control key.
    LeftControl,
    /// Left Alt key.
    LeftAlt,
    /// Left Super key.
    LeftSuper,
    /// Left Hyper key.
    LeftHyper,
    /// Left Meta key.
    LeftMeta,
    /// Right Shift key.
    RightShift,
    /// Right Control key.
    RightControl,
    /// Right Alt key.
    RightAlt,
    /// Right Super key.
    RightSuper,
    /// Right Hyper key.
    RightHyper,
    /// Right Meta key.
    RightMeta,
    /// Iso Level3 Shift key (AltGr).
    IsoLevel3Shift,
    /// Iso Level5 Shift key.
    IsoLevel5Shift,
}

/// Represents a key.
#[derive(Debug, PartialOrd, PartialEq, Eq, Clone, Copy, Hash)]
pub enum KeyCode {
    /// Backspace key.
    Backspace,
    /// Enter key.
    Enter,
    /// Left arrow key.
    Left,
    /// Right arrow key.
    Right,
    /// Up arrow key.
    Up,
    /// Down arrow key.
    Down,
    /// Home key.
    Home,
    /// End key.
    End,
    /// Page up key.
    PageUp,
    /// Page down key.
    PageDown,
    /// Tab key.
    Tab,
    /// Shift + Tab key.
    BackTab,
    /// Delete key.
    Delete,
    /// Insert key.
    Insert,
    /// F key, `KeyCode::F(1)` is F1.
    F(u8),
    /// A character.
    Char(char),
    /// Null.
    Null,
    /// Escape key.
    Esc,
    /// Caps Lock key, see [`KeyboardEnhancementFlags::REPORT_ALL_KEYS_AS_ESCAPE_CODES`].
    CapsLock,
    /// Scroll Lock key, see [`KeyboardEnhancementFlags::REPORT_ALL_KEYS_AS_ESCAPE_CODES`].
    ScrollLock,
    /// Num Lock key, see [`KeyboardEnhancementFlags::REPORT_ALL_KEYS_AS_ESCAPE_CODES`].
    NumLock,
    /// Print Screen key.
    PrintScreen,
    /// Pause key.
    Pause,
    /// Menu key.
    Menu,
    /// The "Begin" key (often mapped to the 5 key when Num Lock is off).
    KeypadBegin,
    /// A media key.
    Media(MediaKeyCode),
    /// A modifier key, see [`KeyboardEnhancementFlags::REPORT_ALL_KEYS_AS_ESCAPE_CODES`].
    Modifier(ModifierKeyCode),
}

impl KeyCode {
    /// Returns `true` if the key code is the given function key.
    pub fn is_function_key(&self, n: u8) -> bool {
        matches!(self, KeyCode::F(m) if *m == n)
    }

    /// Returns `true` if the key code is the given character.
    pub fn is_char(&self, c: char) -> bool {
        matches!(self, KeyCode::Char(m) if *m == c)
    }

    /// Returns the character if the key code is a character key.
    pub fn as_char(&self) -> Option<char> {
        match self {
            KeyCode::Char(c) => Some(*c),
            _ => None,
        }
    }

    /// Returns `true` if the key code is the given media key.
    pub fn is_media_key(&self, media: MediaKeyCode) -> bool {
        matches!(self, KeyCode::Media(m) if *m == media)
    }

    /// Returns `true` if the key code is the given modifier key.
    pub fn is_modifier(&self, modifier: ModifierKeyCode) -> bool {
        matches!(self, KeyCode::Modifier(m) if *m == modifier)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_event_case_is_normalized() {
        let upper = KeyEvent::new(KeyCode::Char('A'), KeyModifiers::NONE);
        let shifted = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::SHIFT);
        let both = KeyEvent::new(KeyCode::Char('A'), KeyModifiers::SHIFT);
        assert_eq!(upper, shifted);
        assert_eq!(upper, both);
        assert_ne!(upper, KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
    }

    #[test]
    fn event_helpers() {
        let press = Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(press.is_key_press());
        assert_eq!(press.as_key_press_event().map(|k| k.code), Some(KeyCode::Enter));
        assert_eq!(Event::Resize(80, 24).as_resize_event(), Some((80, 24)));
        assert!(Event::FocusGained.as_key_event().is_none());
    }
}
