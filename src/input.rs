//! Translates `wl_keyboard` / `wl_pointer` input into crossterm style
//! [`Event`]s, see [`crate::event`].

use std::collections::VecDeque;
use std::ffi::OsString;
use std::os::fd::AsFd;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle, WEnum,
    event_created_child,
    protocol::{wl_data_device, wl_data_offer, wl_keyboard, wl_pointer, wl_seat},
};
use xkbcommon::xkb::{self, compose, keysyms};

use crate::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers, KeyboardEnhancementFlags,
    MediaKeyCode, ModifierKeyCode, MouseButton, MouseEvent, MouseEventKind,
};
use crate::wayland::WaylandState;

/// Events beyond this are dropped, oldest first, so an application that
/// never reads its events doesn't grow the queue forever.
const MAX_QUEUED_EVENTS: usize = 4096;

/// Clipboard formats accepted for pasting, most preferred first.
const TEXT_MIME_TYPES: [&str; 5] = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain", "TEXT", "STRING"];

/// How long pasting waits for the clipboard owner to send the data.
const PASTE_TIMEOUT: Duration = Duration::from_millis(500);

/// Upper bound of repeats emitted at once after the application stalled.
const MAX_REPEATS_AT_ONCE: u32 = 8;

/// One notch of a scroll wheel in `axis_value120` units.
const WHEEL_STEP: i32 = 120;

/// Linux evdev button codes.
const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;

/// Cell geometry used to convert pointer positions into cells.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub(crate) struct GridMetrics {
    pub cell_width: f64,
    pub cell_height: f64,
    pub cols: u16,
    pub rows: u16,
}

impl GridMetrics {
    /// The cell containing the surface-local pixel position `(x, y)`.
    ///
    /// Positions in the padding strip right / below the grid are clamped to
    /// the last column / row. A surface thinner than a cell (a strip that
    /// only watches for the pointer) counts as one cell there. Returns
    /// `None` before the cell size is known.
    pub fn cell_at(&self, x: f64, y: f64) -> Option<(u16, u16)> {
        if self.cell_width <= 0.0 || self.cell_height <= 0.0 {
            return None;
        }
        let col = (x / self.cell_width).floor().clamp(0.0, f64::from(self.cols.max(1) - 1)) as u16;
        let row = (y / self.cell_height).floor().clamp(0.0, f64::from(self.rows.max(1) - 1)) as u16;
        Some((col, row))
    }
}

struct KeyRepeat {
    /// evdev key code of the repeating key.
    key: u32,
    next: Instant,
}

/// What a keysym maps to before modifiers and enhancement flags are applied.
enum Mapped {
    Key(KeyCode),
    /// Only reported with `REPORT_ALL_KEYS_AS_ESCAPE_CODES`.
    Extra(KeyCode),
    /// Produces text, see `keysym_to_utf32`.
    Text,
}

/// Keyboard and pointer state, and the queue of translated events.
pub(crate) struct Input {
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer: Option<wl_pointer::WlPointer>,
    pub data_device: Option<wl_data_device::WlDataDevice>,
    /// The current clipboard content, if any.
    selection: Option<wl_data_offer::WlDataOffer>,

    xkb_context: xkb::Context,
    xkb_state: Option<xkb::State>,
    compose: Option<compose::State>,
    enhancement: KeyboardEnhancementFlags,
    /// Repeats per second, 0 disables key repeat.
    repeat_rate: i32,
    /// Milliseconds before the first repeat.
    repeat_delay: i32,
    repeat: Option<KeyRepeat>,

    pub grid: GridMetrics,
    pointer_position: Option<(f64, f64)>,
    pub pointer_cell: Option<(u16, u16)>,
    /// Held buttons in press order, the first one is reported by `Drag`.
    buttons: Vec<MouseButton>,
    /// Set when a wheel step was reported for an axis in the current frame,
    /// so the continuous `axis` event that follows it is skipped.
    scroll_discrete: [bool; 2],
    scroll_value120: [i32; 2],
    scroll_pixels: [f64; 2],

    pub events: VecDeque<Event>,
}

impl Input {
    pub fn new(enhancement: KeyboardEnhancementFlags) -> Self {
        Self {
            keyboard: None,
            pointer: None,
            data_device: None,
            selection: None,
            xkb_context: xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
            xkb_state: None,
            compose: None,
            enhancement,
            // common compositor defaults, replaced by `repeat_info`
            repeat_rate: 25,
            repeat_delay: 600,
            repeat: None,
            grid: GridMetrics::default(),
            pointer_position: None,
            pointer_cell: None,
            buttons: Vec::new(),
            scroll_discrete: [false; 2],
            scroll_value120: [0; 2],
            scroll_pixels: [0.0; 2],
            events: VecDeque::new(),
        }
    }

    pub fn push(&mut self, event: Event) {
        if self.events.len() >= MAX_QUEUED_EVENTS {
            self.events.pop_front();
        }
        self.events.push_back(event);
    }

    // ---------------------------------------------------------------- keyboard

    fn modifiers(&self) -> KeyModifiers {
        let Some(state) = &self.xkb_state else {
            return KeyModifiers::NONE;
        };
        let mut modifiers = KeyModifiers::NONE;
        for (name, modifier) in [
            (xkb::MOD_NAME_SHIFT, KeyModifiers::SHIFT),
            (xkb::MOD_NAME_CTRL, KeyModifiers::CONTROL),
            (xkb::MOD_NAME_ALT, KeyModifiers::ALT),
            (xkb::MOD_NAME_LOGO, KeyModifiers::SUPER),
        ] {
            if state.mod_name_is_active(name, xkb::STATE_MODS_EFFECTIVE) {
                modifiers |= modifier;
            }
        }
        modifiers
    }

    /// Builds the key event for evdev key `key`, or `None` if it should not
    /// be reported (releases without `REPORT_EVENT_TYPES`, modifier keys,
    /// dead keys, keys without a mapping, ...).
    fn key_event(&mut self, key: u32, kind: KeyEventKind) -> Option<KeyEvent> {
        let report_types = self.enhancement.contains(KeyboardEnhancementFlags::REPORT_EVENT_TYPES);
        let kind = match kind {
            KeyEventKind::Release if !report_types => return None,
            // a terminal without enhancements repeats keys as presses
            KeyEventKind::Repeat if !report_types => KeyEventKind::Press,
            kind => kind,
        };

        let xkb_state = self.xkb_state.as_ref()?;
        let keysym = xkb_state.key_get_one_sym(xkb::Keycode::new(key + 8));
        let mut state = KeyEventState::empty();
        if !self.enhancement.is_empty() {
            if xkb_state.led_name_is_active(xkb::LED_NAME_CAPS) {
                state |= KeyEventState::CAPS_LOCK;
            }
            if xkb_state.led_name_is_active(xkb::LED_NAME_NUM) {
                state |= KeyEventState::NUM_LOCK;
            }
        }
        let mut modifiers = self.modifiers();

        let code = match map_keysym(keysym.raw()) {
            Mapped::Key(code) => code,
            Mapped::Extra(code) => {
                if !self
                    .enhancement
                    .contains(KeyboardEnhancementFlags::REPORT_ALL_KEYS_AS_ESCAPE_CODES)
                {
                    return None;
                }
                code
            }
            Mapped::Text => {
                let mut text = char::from_u32(xkb::keysym_to_utf32(keysym));
                // dead keys and compose sequences, only on the initial press
                if kind == KeyEventKind::Press
                    && key_is_fresh_press(&self.repeat, key)
                    && let Some(compose) = self.compose.as_mut()
                    && compose.feed(keysym) == compose::FeedResult::Accepted
                {
                    match compose.status() {
                        compose::Status::Composing => return None,
                        compose::Status::Composed => {
                            text = compose.utf8().and_then(|s| s.chars().next());
                            compose.reset();
                        }
                        compose::Status::Cancelled => {
                            compose.reset();
                            return None;
                        }
                        compose::Status::Nothing => {}
                    }
                }
                let ch = text.filter(|ch| *ch != '\0' && !ch.is_control())?;
                // like a terminal, shift is only reported for letters, not
                // for the symbols it produces ('!' instead of shift + '1')
                if ch.to_lowercase().eq(ch.to_uppercase()) {
                    modifiers.remove(KeyModifiers::SHIFT);
                }
                KeyCode::Char(ch)
            }
        };

        let code = match code {
            KeyCode::Tab if modifiers.contains(KeyModifiers::SHIFT) => KeyCode::BackTab,
            KeyCode::BackTab => {
                modifiers |= KeyModifiers::SHIFT;
                KeyCode::BackTab
            }
            code => code,
        };
        if is_keypad(keysym.raw()) && !self.enhancement.is_empty() {
            state |= KeyEventState::KEYPAD;
        }

        Some(KeyEvent::new_with_kind_and_state(code, modifiers, kind, state))
    }

    fn key_pressed(&mut self, key: u32, conn: &Connection) {
        if self.is_paste_shortcut(key) {
            // like a terminal, the paste shortcut is not reported as a key
            if let Some(text) = self.read_clipboard(conn) {
                self.push(Event::Paste(text));
            }
            return;
        }
        // the repeat is replaced here, so a fresh press is detected before that
        if let Some(event) = self.key_event(key, KeyEventKind::Press) {
            self.push(Event::Key(event));
        }
        let repeats = self
            .xkb_state
            .as_ref()
            .is_some_and(|state| state.get_keymap().key_repeats(xkb::Keycode::new(key + 8)));
        self.repeat = (repeats && self.repeat_rate > 0).then(|| KeyRepeat {
            key,
            next: Instant::now() + Duration::from_millis(self.repeat_delay.max(0) as u64),
        });
    }

    /// Ctrl+Shift+V or Shift+Insert, the usual paste shortcuts of terminals.
    fn is_paste_shortcut(&self, key: u32) -> bool {
        let Some(state) = &self.xkb_state else {
            return false;
        };
        let keysym = state.key_get_one_sym(xkb::Keycode::new(key + 8)).raw();
        let modifiers = self.modifiers();
        let ctrl_shift = KeyModifiers::CONTROL | KeyModifiers::SHIFT;
        (modifiers == ctrl_shift && matches!(keysym, keysyms::KEY_v | keysyms::KEY_V))
            || (modifiers == KeyModifiers::SHIFT && keysym == keysyms::KEY_Insert)
    }

    /// Reads the clipboard as text, waiting at most [`PASTE_TIMEOUT`] for its owner.
    fn read_clipboard(&self, conn: &Connection) -> Option<String> {
        let offer = self.selection.as_ref()?;
        let mime = {
            let offered = offer.data::<OfferedMimeTypes>()?.0.lock().ok()?;
            TEXT_MIME_TYPES.into_iter().find(|mime| offered.iter().any(|m| m == mime))?
        };
        let (read, write) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC).ok()?;
        offer.receive(mime.to_string(), write.as_fd());
        // the compositor passes the write end on, close ours so reading ends
        drop(write);
        conn.flush().ok()?;

        let deadline = Instant::now() + PASTE_TIMEOUT;
        let mut data = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let timeout = rustix::event::Timespec::try_from(remaining).ok()?;
            let mut fds = [rustix::event::PollFd::new(&read, rustix::event::PollFlags::IN)];
            match rustix::event::poll(&mut fds, Some(&timeout)) {
                Ok(0) => break,
                Ok(_) => {}
                Err(rustix::io::Errno::INTR) => continue,
                Err(_) => break,
            }
            match rustix::io::read(&read, &mut buf) {
                Ok(0) => break,
                Ok(n) => data.extend_from_slice(&buf[..n]),
                Err(rustix::io::Errno::INTR | rustix::io::Errno::AGAIN) => continue,
                Err(_) => break,
            }
        }
        let text = String::from_utf8_lossy(&data).into_owned();
        (!text.is_empty()).then_some(text)
    }

    fn key_released(&mut self, key: u32) {
        if self.repeat.as_ref().is_some_and(|repeat| repeat.key == key) {
            self.repeat = None;
        }
        if let Some(event) = self.key_event(key, KeyEventKind::Release) {
            self.push(Event::Key(event));
        }
    }

    /// When the next key repeat is due, if a key is held.
    pub fn next_repeat(&self) -> Option<Instant> {
        self.repeat.as_ref().map(|repeat| repeat.next)
    }

    /// Emits the key repeats that are due at `now`.
    pub fn fire_repeats(&mut self, now: Instant) {
        let Some(repeat) = self.repeat.as_mut() else {
            return;
        };
        if repeat.next > now || self.repeat_rate <= 0 {
            return;
        }
        let interval = Duration::from_secs_f64(1.0 / f64::from(self.repeat_rate));
        let mut count = 0;
        while repeat.next <= now && count < MAX_REPEATS_AT_ONCE {
            repeat.next += interval;
            count += 1;
        }
        if repeat.next <= now {
            repeat.next = now + interval;
        }
        let key = repeat.key;
        for _ in 0..count {
            if let Some(event) = self.key_event(key, KeyEventKind::Repeat) {
                self.push(Event::Key(event));
            }
        }
    }

    fn load_keymap(&mut self, fd: std::os::fd::OwnedFd, size: u32) {
        // SAFETY: the compositor sends a readable, mappable keymap of `size` bytes.
        let keymap = unsafe {
            xkb::Keymap::new_from_fd(
                &self.xkb_context,
                fd,
                size as usize,
                xkb::KEYMAP_FORMAT_TEXT_V1,
                xkb::KEYMAP_COMPILE_NO_FLAGS,
            )
        };
        match keymap {
            Ok(Some(keymap)) => self.xkb_state = Some(xkb::State::new(&keymap)),
            Ok(None) => eprintln!("raclettui: unable to compile keymap"),
            Err(e) => eprintln!("raclettui: error reading keymap: {e}"),
        }
        if self.compose.is_none() {
            let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
                .iter()
                .filter_map(std::env::var_os)
                .find(|value| !value.is_empty())
                .unwrap_or_else(|| OsString::from("C"));
            self.compose = compose::Table::new_from_locale(&self.xkb_context, &locale, compose::COMPILE_NO_FLAGS)
                .ok()
                .map(|table| compose::State::new(&table, compose::STATE_NO_FLAGS));
        }
    }

    // ----------------------------------------------------------------- pointer

    fn push_mouse(&mut self, kind: MouseEventKind) {
        let Some((column, row)) = self.pointer_cell else {
            return;
        };
        let modifiers = self.modifiers();
        self.push(Event::Mouse(MouseEvent { kind, column, row, modifiers }));
    }

    fn pointer_moved(&mut self, x: f64, y: f64) {
        self.pointer_position = Some((x, y));
        let cell = self.grid.cell_at(x, y);
        // like a terminal, motion is only reported when the cell changes
        if cell.is_none() || cell == self.pointer_cell {
            return;
        }
        self.pointer_cell = cell;
        let kind = match self.buttons.first() {
            Some(button) => MouseEventKind::Drag(*button),
            None => MouseEventKind::Moved,
        };
        self.push_mouse(kind);
    }

    fn pointer_left(&mut self) {
        self.pointer_position = None;
        self.pointer_cell = None;
        self.buttons.clear();
        self.scroll_discrete = [false; 2];
        self.scroll_value120 = [0; 2];
        self.scroll_pixels = [0.0; 2];
    }

    fn button(&mut self, code: u32, pressed: bool) {
        let button = match code {
            BTN_LEFT => MouseButton::Left,
            BTN_RIGHT => MouseButton::Right,
            BTN_MIDDLE => MouseButton::Middle,
            _ => return,
        };
        // the grid may have changed since the last motion
        if let Some((x, y)) = self.pointer_position {
            self.pointer_cell = self.grid.cell_at(x, y);
        }
        if pressed {
            if !self.buttons.contains(&button) {
                self.buttons.push(button);
            }
            self.push_mouse(MouseEventKind::Down(button));
        } else {
            self.buttons.retain(|held| *held != button);
            self.push_mouse(MouseEventKind::Up(button));
        }
    }

    fn scroll_steps(&mut self, axis: usize, steps: i32) {
        let kind = match (axis, steps > 0) {
            (0, true) => MouseEventKind::ScrollDown,
            (0, false) => MouseEventKind::ScrollUp,
            (_, true) => MouseEventKind::ScrollRight,
            (_, false) => MouseEventKind::ScrollLeft,
        };
        for _ in 0..steps.unsigned_abs().min(32) {
            self.push_mouse(kind);
        }
    }

    /// High resolution wheel steps (`wl_pointer` v8+), 120 per notch.
    fn scroll_value120(&mut self, axis: usize, value120: i32) {
        self.scroll_discrete[axis] = true;
        self.scroll_value120[axis] += value120;
        let steps = self.scroll_value120[axis] / WHEEL_STEP;
        self.scroll_value120[axis] -= steps * WHEEL_STEP;
        self.scroll_steps(axis, steps);
    }

    /// Wheel notches (`wl_pointer` v5 to v7).
    fn scroll_discrete(&mut self, axis: usize, discrete: i32) {
        self.scroll_discrete[axis] = true;
        self.scroll_steps(axis, discrete);
    }

    /// Continuous scrolling in pixels, e.g. touchpads: one step per cell.
    fn scroll_continuous(&mut self, axis: usize, value: f64) {
        // wheels send a discrete / value120 event before this one in the same frame
        if std::mem::take(&mut self.scroll_discrete[axis]) {
            return;
        }
        let step = if axis == 0 { self.grid.cell_height } else { self.grid.cell_width };
        if step <= 0.0 {
            return;
        }
        self.scroll_pixels[axis] += value;
        let steps = (self.scroll_pixels[axis] / step).trunc();
        self.scroll_pixels[axis] -= steps * step;
        self.scroll_steps(axis, steps as i32);
    }
}

/// Whether `key` is pressed for the first time, not repeating.
fn key_is_fresh_press(repeat: &Option<KeyRepeat>, key: u32) -> bool {
    repeat.as_ref().is_none_or(|repeat| repeat.key != key)
}

fn is_keypad(raw: u32) -> bool {
    (keysyms::KEY_KP_Space..=keysyms::KEY_KP_Equal).contains(&raw)
}

fn map_keysym(raw: u32) -> Mapped {
    use KeyCode as K;
    use MediaKeyCode as M;
    use ModifierKeyCode as Mod;
    let key = match raw {
        keysyms::KEY_BackSpace => K::Backspace,
        keysyms::KEY_Return | keysyms::KEY_KP_Enter | keysyms::KEY_ISO_Enter => K::Enter,
        keysyms::KEY_Left | keysyms::KEY_KP_Left => K::Left,
        keysyms::KEY_Right | keysyms::KEY_KP_Right => K::Right,
        keysyms::KEY_Up | keysyms::KEY_KP_Up => K::Up,
        keysyms::KEY_Down | keysyms::KEY_KP_Down => K::Down,
        keysyms::KEY_Home | keysyms::KEY_KP_Home => K::Home,
        keysyms::KEY_End | keysyms::KEY_KP_End => K::End,
        keysyms::KEY_Page_Up | keysyms::KEY_KP_Page_Up => K::PageUp,
        keysyms::KEY_Page_Down | keysyms::KEY_KP_Page_Down => K::PageDown,
        keysyms::KEY_Tab | keysyms::KEY_KP_Tab => K::Tab,
        keysyms::KEY_ISO_Left_Tab => K::BackTab,
        keysyms::KEY_Delete | keysyms::KEY_KP_Delete => K::Delete,
        keysyms::KEY_Insert | keysyms::KEY_KP_Insert => K::Insert,
        keysyms::KEY_Escape => K::Esc,
        keysyms::KEY_Print => K::PrintScreen,
        keysyms::KEY_Pause => K::Pause,
        keysyms::KEY_Menu => K::Menu,
        keysyms::KEY_KP_Begin | keysyms::KEY_Begin => K::KeypadBegin,
        keysyms::KEY_F1..=keysyms::KEY_F35 => K::F((raw - keysyms::KEY_F1 + 1) as u8),

        keysyms::KEY_XF86AudioPlay => K::Media(M::PlayPause),
        keysyms::KEY_XF86AudioPause => K::Media(M::Pause),
        keysyms::KEY_XF86AudioStop => K::Media(M::Stop),
        keysyms::KEY_XF86AudioNext => K::Media(M::TrackNext),
        keysyms::KEY_XF86AudioPrev => K::Media(M::TrackPrevious),
        keysyms::KEY_XF86AudioForward => K::Media(M::FastForward),
        keysyms::KEY_XF86AudioRewind => K::Media(M::Rewind),
        keysyms::KEY_XF86AudioRecord => K::Media(M::Record),
        keysyms::KEY_XF86AudioLowerVolume => K::Media(M::LowerVolume),
        keysyms::KEY_XF86AudioRaiseVolume => K::Media(M::RaiseVolume),
        keysyms::KEY_XF86AudioMute => K::Media(M::MuteVolume),

        keysyms::KEY_Caps_Lock => return Mapped::Extra(K::CapsLock),
        keysyms::KEY_Num_Lock => return Mapped::Extra(K::NumLock),
        keysyms::KEY_Scroll_Lock => return Mapped::Extra(K::ScrollLock),
        keysyms::KEY_Shift_L => return Mapped::Extra(K::Modifier(Mod::LeftShift)),
        keysyms::KEY_Shift_R => return Mapped::Extra(K::Modifier(Mod::RightShift)),
        keysyms::KEY_Control_L => return Mapped::Extra(K::Modifier(Mod::LeftControl)),
        keysyms::KEY_Control_R => return Mapped::Extra(K::Modifier(Mod::RightControl)),
        keysyms::KEY_Alt_L => return Mapped::Extra(K::Modifier(Mod::LeftAlt)),
        keysyms::KEY_Alt_R => return Mapped::Extra(K::Modifier(Mod::RightAlt)),
        keysyms::KEY_Super_L => return Mapped::Extra(K::Modifier(Mod::LeftSuper)),
        keysyms::KEY_Super_R => return Mapped::Extra(K::Modifier(Mod::RightSuper)),
        keysyms::KEY_Hyper_L => return Mapped::Extra(K::Modifier(Mod::LeftHyper)),
        keysyms::KEY_Hyper_R => return Mapped::Extra(K::Modifier(Mod::RightHyper)),
        keysyms::KEY_Meta_L => return Mapped::Extra(K::Modifier(Mod::LeftMeta)),
        keysyms::KEY_Meta_R => return Mapped::Extra(K::Modifier(Mod::RightMeta)),
        keysyms::KEY_ISO_Level3_Shift => return Mapped::Extra(K::Modifier(Mod::IsoLevel3Shift)),
        keysyms::KEY_ISO_Level5_Shift => return Mapped::Extra(K::Modifier(Mod::IsoLevel5Shift)),

        _ => return Mapped::Text,
    };
    Mapped::Key(key)
}

fn axis_index(axis: wl_pointer::Axis) -> Option<usize> {
    match axis {
        wl_pointer::Axis::VerticalScroll => Some(0),
        wl_pointer::Axis::HorizontalScroll => Some(1),
        _ => None,
    }
}

// --------------------------------------------------------------- dispatching

impl Dispatch<wl_seat::WlSeat, ()> for WaylandState {
    fn event(
        state: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let wl_seat::Event::Capabilities { capabilities: WEnum::Value(capabilities) } = event else {
            return;
        };
        let input = &mut state.input;
        // capabilities are re-announced when devices come and go
        if capabilities.contains(wl_seat::Capability::Keyboard) {
            input.keyboard.get_or_insert_with(|| seat.get_keyboard(qh, ()));
        } else if let Some(keyboard) = input.keyboard.take() {
            if keyboard.version() >= 3 {
                keyboard.release();
            }
            input.repeat = None;
        }
        if capabilities.contains(wl_seat::Capability::Pointer) {
            input.pointer.get_or_insert_with(|| seat.get_pointer(qh, ()));
        } else if let Some(pointer) = input.pointer.take() {
            if pointer.version() >= 3 {
                pointer.release();
            }
            input.pointer_left();
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for WaylandState {
    fn event(
        state: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        conn: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let input = &mut state.input;
        match event {
            wl_keyboard::Event::Keymap { fd, size, .. } => input.load_keymap(fd, size),
            wl_keyboard::Event::Enter { .. } => input.push(Event::FocusGained),
            wl_keyboard::Event::Leave { .. } => {
                input.repeat = None;
                if let Some(compose) = input.compose.as_mut() {
                    compose.reset();
                }
                input.push(Event::FocusLost);
            }
            wl_keyboard::Event::Key { key, state: WEnum::Value(key_state), .. } => match key_state {
                wl_keyboard::KeyState::Pressed => input.key_pressed(key, conn),
                wl_keyboard::KeyState::Released => input.key_released(key),
                _ => {}
            },
            wl_keyboard::Event::Modifiers { mods_depressed, mods_latched, mods_locked, group, .. } => {
                if let Some(xkb_state) = input.xkb_state.as_mut() {
                    xkb_state.update_mask(mods_depressed, mods_latched, mods_locked, 0, 0, group);
                }
            }
            wl_keyboard::Event::RepeatInfo { rate, delay } => {
                input.repeat_rate = rate;
                input.repeat_delay = delay;
                if rate <= 0 {
                    input.repeat = None;
                }
            }
            _ => {}
        }
    }
}

/// MIME types offered by a clipboard / drag and drop offer.
#[derive(Debug, Default)]
pub(crate) struct OfferedMimeTypes(Mutex<Vec<String>>);

impl Dispatch<wl_data_device::WlDataDevice, ()> for WaylandState {
    fn event(
        state: &mut Self,
        _: &wl_data_device::WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_device::Event::Selection { id } => {
                if let Some(old) = std::mem::replace(&mut state.input.selection, id) {
                    old.destroy();
                }
            }
            // drag and drop is not supported, release its offers right away
            wl_data_device::Event::Enter { id: Some(offer), .. } => offer.destroy(),
            _ => {}
        }
    }

    event_created_child!(WaylandState, wl_data_device::WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (wl_data_offer::WlDataOffer, OfferedMimeTypes::default()),
    ]);
}

impl Dispatch<wl_data_offer::WlDataOffer, OfferedMimeTypes> for WaylandState {
    fn event(
        _: &mut Self,
        _: &wl_data_offer::WlDataOffer,
        event: wl_data_offer::Event,
        mime_types: &OfferedMimeTypes,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_offer::Event::Offer { mime_type } = event
            && let Ok(mut mime_types) = mime_types.0.lock()
        {
            mime_types.push(mime_type);
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for WaylandState {
    fn event(
        state: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // pointer positions are converted with the grid of the surface below
        if let wl_pointer::Event::Enter { surface, .. } = &event {
            state.pointer_entered(surface);
        }
        let input = &mut state.input;
        match event {
            wl_pointer::Event::Enter { surface_x, surface_y, .. }
            | wl_pointer::Event::Motion { surface_x, surface_y, .. } => input.pointer_moved(surface_x, surface_y),
            wl_pointer::Event::Leave { .. } => input.pointer_left(),
            wl_pointer::Event::Button { button, state: WEnum::Value(button_state), .. } => {
                input.button(button, button_state == wl_pointer::ButtonState::Pressed);
            }
            wl_pointer::Event::AxisValue120 { axis: WEnum::Value(axis), value120 } => {
                if let Some(axis) = axis_index(axis) {
                    input.scroll_value120(axis, value120);
                }
            }
            wl_pointer::Event::AxisDiscrete { axis: WEnum::Value(axis), discrete } => {
                if let Some(axis) = axis_index(axis) {
                    input.scroll_discrete(axis, discrete);
                }
            }
            wl_pointer::Event::Axis { axis: WEnum::Value(axis), value, .. } => {
                if let Some(axis) = axis_index(axis) {
                    input.scroll_continuous(axis, value);
                }
            }
            wl_pointer::Event::AxisStop { axis: WEnum::Value(axis), .. } => {
                if let Some(axis) = axis_index(axis) {
                    input.scroll_pixels[axis] = 0.0;
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid() -> GridMetrics {
        GridMetrics { cell_width: 10.0, cell_height: 20.0, cols: 8, rows: 4 }
    }

    #[test]
    fn pixels_map_to_cells() {
        let grid = grid();
        assert_eq!(grid.cell_at(0.0, 0.0), Some((0, 0)));
        assert_eq!(grid.cell_at(9.9, 19.9), Some((0, 0)));
        assert_eq!(grid.cell_at(10.0, 20.0), Some((1, 1)));
        assert_eq!(grid.cell_at(79.0, 79.0), Some((7, 3)));
    }

    #[test]
    fn padding_is_clamped_to_last_cell() {
        let grid = grid();
        assert_eq!(grid.cell_at(85.0, 95.0), Some((7, 3)));
        assert_eq!(grid.cell_at(-1.0, -1.0), Some((0, 0)));
        assert_eq!(GridMetrics::default().cell_at(5.0, 5.0), None);
        // a strip a few pixels tall: no full row, still the pointer's
        let strip = GridMetrics { cell_width: 10.0, cell_height: 20.0, cols: 192, rows: 0 };
        assert_eq!(strip.cell_at(500.0, 1.0), Some((50, 0)));
    }

    fn input() -> Input {
        let mut input = Input::new(KeyboardEnhancementFlags::empty());
        input.grid = grid();
        input
    }

    fn mouse(input: &mut Input) -> Vec<(MouseEventKind, u16, u16)> {
        input
            .events
            .drain(..)
            .filter_map(|event| event.as_mouse_event())
            .map(|event| (event.kind, event.column, event.row))
            .collect()
    }

    #[test]
    fn motion_is_reported_per_cell() {
        let mut input = input();
        input.pointer_moved(1.0, 1.0);
        input.pointer_moved(5.0, 5.0);
        input.pointer_moved(15.0, 5.0);
        assert_eq!(mouse(&mut input), [(MouseEventKind::Moved, 0, 0), (MouseEventKind::Moved, 1, 0)]);
    }

    #[test]
    fn click_and_drag() {
        let mut input = input();
        input.pointer_moved(25.0, 45.0);
        input.button(BTN_LEFT, true);
        input.pointer_moved(35.0, 45.0);
        input.button(BTN_LEFT, false);
        input.button(0x113, true); // side button, not reported
        assert_eq!(
            mouse(&mut input),
            [
                (MouseEventKind::Moved, 2, 2),
                (MouseEventKind::Down(MouseButton::Left), 2, 2),
                (MouseEventKind::Drag(MouseButton::Left), 3, 2),
                (MouseEventKind::Up(MouseButton::Left), 3, 2),
            ]
        );
    }

    #[test]
    fn wheel_and_touchpad_scrolling() {
        let mut input = input();
        input.pointer_moved(0.0, 0.0);
        input.events.clear();

        // one wheel notch: value120 followed by the continuous axis event
        input.scroll_value120(0, 120);
        input.scroll_continuous(0, 15.0);
        // high resolution wheel: two half notches
        input.scroll_value120(0, -60);
        input.scroll_continuous(0, -7.5);
        input.scroll_value120(0, -180);
        input.scroll_continuous(0, -22.5);
        // touchpad: 50px at 10px per column
        input.scroll_continuous(1, 50.0);
        assert_eq!(
            mouse(&mut input),
            [
                (MouseEventKind::ScrollDown, 0, 0),
                (MouseEventKind::ScrollUp, 0, 0),
                (MouseEventKind::ScrollUp, 0, 0),
                (MouseEventKind::ScrollRight, 0, 0),
                (MouseEventKind::ScrollRight, 0, 0),
                (MouseEventKind::ScrollRight, 0, 0),
                (MouseEventKind::ScrollRight, 0, 0),
                (MouseEventKind::ScrollRight, 0, 0),
            ]
        );
    }

    #[test]
    fn keysyms_map_like_crossterm() {
        assert!(matches!(map_keysym(keysyms::KEY_ISO_Left_Tab), Mapped::Key(KeyCode::BackTab)));
        assert!(matches!(map_keysym(keysyms::KEY_F12), Mapped::Key(KeyCode::F(12))));
        assert!(matches!(map_keysym(keysyms::KEY_KP_Enter), Mapped::Key(KeyCode::Enter)));
        assert!(matches!(map_keysym(keysyms::KEY_Shift_L), Mapped::Extra(_)));
        assert!(matches!(map_keysym(keysyms::KEY_a), Mapped::Text));
    }
}
