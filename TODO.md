# 🚀 TODOs

## Replace glyphon with in-house glyph rendering

Target stack: `fontdb` (font discovery) + `swash` (rasterization, hinting,
color emoji, synthetic bold / italic) + `wgpu`.

### 1. Clean up first
- [ ] Remove unused dependencies: `ab_glyph`, `tempfile`
- [ ] Remove stale CPU backend references (`init_cpu`, `CpuWindow`) from `lib.rs`, `events.rs` docs and the `bar` / `menu` examples
- [ ] Check that `cargo build --examples` and `cargo test --doc` pass before starting
- [ ] Add `swash = "0.2"` (0.2.6 is already in `Cargo.lock` through glyphon)

### 2. Font loading
- [ ] Load the font bytes with `fontdb` and keep them alive yourself (`Arc<[u8]>` + face index). `swash::FontRef` only borrows the data
- [ ] Write a small `Font` struct holding `data`, `offset` and `key` (`swash::CacheKey`), with a `as_ref() -> FontRef` method, as recommended in the swash docs
- [ ] Load bold, italic and bold-italic faces with `fontdb::Query` (`Weight::BOLD`, `Style::Italic`). If one is missing, use the regular face and synthesize it (step 7)
- [ ] Load a few fallback fonts (CJK, symbols, emoji) for characters missing from the main font
- [ ] Write a `pick_font(ch, style)` helper returning the first face where `font.charmap().map(ch) != 0`
- [ ] Replace `WindowBuilder::get_font` (fontdue) with the new loader and drop `fontdue` from `Cargo.toml`

### 3. Cell metrics
- [ ] Compute `cell_width` from the advance of `'M'`: `font.glyph_metrics(&[]).scale(size).advance_width(glyph_id)`, replacing `measure_advance`
- [ ] Compute `cell_height` and the baseline from `font.metrics(&[]).scale(size)` (`ascent`, `descent`, `leading`)
- [ ] Round both to whole pixels so cells don't drift or leave seams

### 4. Glyph rasterization and atlas
- [ ] Create one `swash::scale::ScaleContext` and keep it in the renderer (it caches scalers, don't recreate it per glyph)
- [ ] Build a scaler per font / size: `context.builder(font).size(size).hint(true).build()`
- [ ] Render with `Render::new(&[Source::ColorOutline(0), Source::ColorBitmap(StrikeWith::BestFit), Source::Outline])`, so emoji come out in color and everything else as a mask
- [ ] Handle both `image.content` types: `Content::Mask` (1 byte per pixel coverage) and `Content::Color` (RGBA)
- [ ] Create an `Rgba8Unorm` atlas texture split into fixed-size slots of `cell_width × cell_height` (masks are stored in the alpha channel, color glyphs as is)
- [ ] Add a `HashMap<(glyph_id, font_key, Style), SlotIndex>` cache
- [ ] On a cache miss: render the glyph → place the bitmap in the slot using `image.placement.left` / `top` and the baseline → `queue.write_texture` only that slot
- [ ] Evict least-recently-used slots when the atlas is full (or grow the texture)
- [ ] Clear the cache when the font size changes

### 5. Grid data
- [ ] Replace `ch_buffer: Vec<glyphon::Buffer>` with a plain `Vec<CellData>` (char, style, fg, bg)
- [ ] Make `set_ch` only store data; no shaping or allocation per cell
- [ ] Remove the `FontSystem` parameter from `set_ch` and `set_cell`

### 6. Shader and pipeline
- [ ] Define a per-instance struct: `cell position`, `atlas slot`, `fg`, `bg`, `flags` (derive `bytemuck::Pod`)
- [ ] Write the WGSL: vertex shader expands a unit quad per instance, fragment shader does `mix(bg, fg, texel.a)` for masks and blends `texel` over `bg` when the color flag is set
- [ ] Add a bind group for the atlas texture + sampler (nearest filtering) and a uniform with the window size
- [ ] Replace `render_background` + `render_text` with a single `draw(0..6, 0..cols*rows)`
- [ ] Keep premultiplied alpha behaviour consistent with the current fix (`bg_alpha` / `fg_alpha`)

### 7. Modifiers
- [ ] Bold / italic: select the matching face from step 2
- [ ] Missing bold / italic faces: use `font.attributes().synthesize(requested)` and apply `Render::embolden(strength)` / `.transform(Some(Transform::skew(..)))`
- [ ] Include the style in the atlas cache key so synthesized glyphs are cached separately
- [ ] Underline / crossed out: draw as extra lines in the shader or as a flag in the instance data
- [ ] Wide characters and emoji: let a glyph span two slots / cells

### 8. Remove glyphon
- [ ] Drop `glyphon` from `Cargo.toml`
- [ ] Remove `TextRenderPrepareError` / `TextRenderError` from `error.rs`
- [ ] Remove `From<RaclettuiColor> for glyphon::Color` from `colors.rs`
- [ ] Remove `get_font_system` from `builder.rs`
- [ ] Check `cargo tree` no longer pulls in `cosmic-text` / `etagere` / `fontdue`
- [ ] Run all examples and compare against `assets/demo.png`

## Optimisations

### Rendering
- [ ] Skip rendering when nothing changed: add a `dirty` flag set by `draw`, `set_cell`, `clear` and resize
- [ ] When not dirty, don't commit or request a frame callback; wait for input or a ~16 ms timeout instead (`prepare_read` + `poll` on the connection fd)
- [ ] Keep a persistent instance buffer and update it with `queue.write_buffer` instead of `create_buffer_init` every frame
- [ ] Only upload the instances of changed cells (track dirty ranges)
- [ ] Skip text sampling for space characters (flag in instance data)
- [ ] Pre-rasterize printable ASCII into the atlas at startup

### Events
- [x] `WindowEventQueue::drain`: use `std::mem::take` instead of `drain(..).collect()`
- [ ] Coalesce consecutive pointer `Motion` events between frames

### Other
- [x] Client side key repeat using `wl_keyboard.repeat_info`
- [ ] HiDPI / fractional scale support (rasterize glyphs at the scaled size)
- [ ] Draw a cursor at the position set by `Frame::set_cursor_position`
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
- [ ] `src/render.rs` doesn't compile yet (`quad_shader`, `surface_config`, `QuadVertex` undefined), `window.rs` still uses `grid_renderer.grid` / `font_system`

### Rendering
- [ ] Instance per cell, compute cell → NDC in the vertex shader from a uniform (window size, cell size) instead of 6 CPU-built vertices per cell
- [ ] `RaclettuiColor::to_linear` runs `powf` 3× per cell per frame: convert once on `draw()` with a 256-entry LUT, or keep sRGB and convert in the shader
- [ ] `clear()` reallocates the whole grid: fill the existing `Vec`s, reallocate only on a real size change
- [ ] Pick `PresentMode::Fifo` explicitly instead of `present_modes.first()`
- [ ] Remove duplicated state (`fg_alpha`, `bg_alpha`, `cell_width`, `cell_height` in both `GridRenderer` and `TerminalGrid`)

### Cleanup
- [ ] Remove CPU backend leftovers (wl_shm handling done): `premultiply_alpha`, `get_font` (fontdue), shm mentions in `wayland.rs` docs
- [ ] Delete `src/old_render.rs` and the empty `examples/new_render.rs` once the new renderer is at parity
- [x] Release keyboard / pointer when `wl_seat` capabilities are removed
