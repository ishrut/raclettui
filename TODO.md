# 🚀 TODOs

## Renderer (done: glyphon replaced by an in-house renderer)

`fontdb` + `swash` + `wgpu`, modelled on kitty / alacritty / ghostty:

- [x] Fonts: four styled faces via `fontdb`, memory mapped, synthetic bold / italic when a face is missing, lazy fallback fonts for missing characters
- [x] Cell metrics from the font, font size adjusted so the advance is a whole pixel
- [x] Glyph atlas with cell sized slots (`R8Unorm` masks, `Rgba8Unorm` color glyphs), ASCII lookup array, grows by doubling, reset + re-resolve when full
- [x] 12 byte `CellInstance` per cell, position derived from the instance index
- [x] One instanced draw (triangle strip, 4 vertices per cell), `textureLoad` instead of a sampler, no blending
- [x] Per row damage spans, merged into few `write_buffer` calls; persistent instance buffer
- [x] No render / commit at all when nothing changed
- [x] Underline, strikethrough, dim, block cursor, wide characters and color emoji over two cells
- [x] Procedural box drawing, rounded corners, block elements, shades, braille, powerline separators
- [x] Rendering in sRGB space with premultiplied alpha (non-sRGB view of the surface), mailbox present mode paced by frame callbacks
- [x] glyphon / fontdue removed, `cargo tree` no longer contains cosmic-text / etagere / fontdue
- [x] Benchmarks: `cargo test --release --lib bench -- --ignored --nocapture` (offscreen), `examples/loop_bench.rs` (real window), snapshot test for checking output by eye

### Follow-ups
- [ ] Procedural double line box drawing (`═║╔╗╚╝` and junctions), dashed lines, diagonals
- [ ] Least-recently-used eviction instead of resetting the whole atlas when it is full
- [ ] Use fontconfig for fallback fonts instead of a fixed family list
- [ ] Optional text contrast / gamma adjustment (thin text on dark backgrounds)
- [ ] Don't block in `render` while the surface is hidden and no frame callback arrives
- [ ] Optional persistent offscreen target so the GPU only redraws damaged cells (saves GPU time on large windows, costs one surface sized texture + a copy)
- [ ] Run all examples and compare against `assets/demo.png`

### Events
- [x] `WindowEventQueue::drain`: use `std::mem::take` instead of `drain(..).collect()`
- [x] Coalesce consecutive pointer `Motion` events between frames (reported once per cell)

### Other
- [x] Client side key repeat using `wl_keyboard.repeat_info`
- [ ] HiDPI / fractional scale support (rasterize glyphs at the scaled size)
- [x] Draw a cursor at the position set by `Frame::set_cursor_position`
- [ ] Grapheme cluster handling for the backend (combining marks; would need `rustybuzz`)
- [ ] Popup window widget
- [ ] Vulkan backend libraries in nix

## Event API: mirror crossterm

Goal: an app written for `ratatui` + `crossterm` ports by changing imports.
Positions are in cells (`column`, `row`), never pixels.

### 1. Types (`src/events.rs`), same names and shapes as `crossterm::event`
- [x] `enum Event { FocusGained, FocusLost, Key(KeyEvent), Mouse(MouseEvent), Paste(String), Resize(u16, u16), Closed }`
  - `Resize(cols, rows)` is in cells like crossterm (currently pixels)
  - `Closed` is the one extra, layer-surface-specific variant
- [x] `struct KeyEvent { code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind, state: KeyEventState }` + `KeyEvent::new(code, modifiers)`
- [x] `enum KeyCode`: add `BackTab`, `Insert`, `Null`, `CapsLock`, `ScrollLock`, `NumLock`, `PrintScreen`, `Pause`, `Menu`, `KeypadBegin`, `Media(MediaKeyCode)`, `Modifier(ModifierKeyCode)`, `F(u8)` up to F24; remove `Unidentified`
- [x] `KeyModifiers` bitflags: `SHIFT`, `CONTROL`, `ALT`, `SUPER`, `HYPER`, `META`, `NONE` (replaces the `shift` / `ctrl` / `alt` bools)
- [x] `enum KeyEventKind { Press, Repeat, Release }` (replaces `value: u32`)
- [x] `KeyEventState` bitflags: `KEYPAD`, `CAPS_LOCK`, `NUM_LOCK`
- [x] `struct MouseEvent { kind: MouseEventKind, column: u16, row: u16, modifiers: KeyModifiers }`
- [x] `enum MouseEventKind { Down(MouseButton), Up(MouseButton), Drag(MouseButton), Moved, ScrollDown, ScrollUp, ScrollLeft, ScrollRight }`
- [x] `enum MouseButton { Left, Right, Middle }` (other evdev buttons dropped, as in crossterm)
- [x] Derive the same traits as crossterm (`Debug, Clone, Copy, PartialEq, Eq, Hash`, `PartialOrd` where crossterm has it)
- [x] Optional `crossterm` cargo feature: `From<raclettui::events::Event> for crossterm::event::Event`, so existing handlers can be reused as-is

### 2. Reading events: `poll` / `read` like crossterm
- [x] Event handle with `poll(timeout: Duration) -> Result<bool>` and `read() -> Result<Event>` (blocking), replacing `drain()`
- [x] Give `wl_seat` / `wl_keyboard` / `wl_pointer` their own wayland `EventQueue`, owned by the handle together with a `Connection` clone, so `poll` / `read` dispatch input without going through `Terminal::draw` (use `prepare_read` + `poll(2)` on the connection fd with the timeout)
- [x] Share cell size and grid size between the renderer and the input queue (`Rc<Cell<..>>`), updated at init and on resize
- [x] Use `VecDeque` internally so `read()` pops one event in O(1)
- [x] Keep the usual crossterm loop working:
  ```rust
  loop {
      terminal.draw(|f| ui(f, &app))?;
      if events.poll(Duration::from_millis(16))? {
          match events.read()? { Event::Key(k) if k.kind == KeyEventKind::Press => ..., _ => {} }
      }
  }
  ```

### 3. Pointer → cells (`src/wayland.rs`)
- [x] Store the last pointer position in pixels; convert to `column = floor(x / cell_w)`, `row = floor(y / cell_h)`
- [x] Clamp to the last column / row, so clicks in the right / bottom padding strip still land on a cell
- [x] Emit `Moved` only when the cell changes (one per `wl_pointer.frame` at most)
- [x] Track held buttons (bitmask): motion while a button is held → `Drag(button)`
- [x] Button press / release → `Down(button)` / `Up(button)` at the current cell
- [x] Scrolling: one `ScrollUp` / `ScrollDown` / `ScrollLeft` / `ScrollRight` per notch from `axis_value120` (`wl_pointer` v8+) or `axis_discrete`; touchpads: accumulate pixel `axis` values and emit one event per cell height
- [x] Fill `MouseEvent.modifiers` from the current xkb state
- [x] `Enter` → `Moved` at the entry cell; `Leave` → no crossterm equivalent, drop it (or `FocusLost` if keyboard focus is also gone)

### 4. Keyboard (`src/wayland.rs`)
- [x] `wl_keyboard.enter` / `leave` → `FocusGained` / `FocusLost`
- [x] `KeyModifiers` from xkb: `MOD_NAME_SHIFT`, `MOD_NAME_CTRL`, `MOD_NAME_ALT`, `MOD_NAME_LOGO` → `SUPER`
- [x] Shift+Tab → `BackTab` with `SHIFT`; uppercase `Char` keeps `SHIFT`, like crossterm
- [x] Use `key_get_utf8` + an xkb compose table instead of `keysym_to_utf32` (dead keys and compose sequences)
- [x] Client side key repeat from `wl_keyboard.repeat_info`, emitted as `KeyEventKind::Repeat` from `poll` / `read`
- [ ] Clipboard paste (`wl_data_device`) → `Event::Paste` (later)

### 5. Docs and examples
- [x] Rewrite the `events.rs` / `lib.rs` docs and the `menu` example around `poll` / `read`
- [x] Mouse support in the `menu` example (hover, click, scroll) and `wgpu_ratatui` (last clicked cell)

## Review findings (custom-renderer branch)

### Bugs
- [x] `WindowBuilder::set_anchor` replaces the anchor (`self.anchors = anchor`) but the docs and examples chain it to combine edges, use `|=`
- [ ] A configure event while idle doesn't set `needs_redraw`, so a resize waits for an unrelated frame callback
- [x] `init_cpu` / `init_wgpu` are still used in `lib.rs`, `events.rs` and `builder.rs` docs and the `bar` / `menu` / `wgpu_grid` / `wgpu_ratatui` examples, rename to `build()`
- [x] `src/render.rs` doesn't compile yet (`quad_shader`, `surface_config`, `QuadVertex` undefined), `window.rs` still uses `grid_renderer.grid` / `font_system`

### Rendering
- [x] Instance per cell, compute cell → NDC in the vertex shader from a uniform (window size, cell size) instead of 6 CPU-built vertices per cell
- [x] `RaclettuiColor::to_linear` runs `powf` 3× per cell per frame: convert once on `draw()` with a 256-entry LUT, or keep sRGB and convert in the shader
- [x] `clear()` reallocates the whole grid: fill the existing `Vec`s, reallocate only on a real size change
- [x] Pick the present mode explicitly (mailbox, fifo fallback) instead of `present_modes.first()`
- [x] Remove duplicated state (`fg_alpha`, `bg_alpha`, `cell_width`, `cell_height` in both `GridRenderer` and `TerminalGrid`)

### Cleanup
- [ ] Remove CPU backend leftovers: `premultiply_alpha` (`get_font` / fontdue and wl_shm are gone)
- [x] Delete `src/old_render.rs` and the empty `examples/new_render.rs` once the new renderer is at parity
- [x] Release keyboard / pointer when `wl_seat` capabilities are removed
