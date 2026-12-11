# Changelog

All notable changes to this project are documented in this file. The format
is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the
project follows [Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.6.0] - 2026-12-11

### Added

- `Picker::set_release_after_upload`: images that drop their pixels once
  a window has uploaded them to the GPU, halving what an image costs. A
  window needing them again shows nothing there and `Protocol::is_lost`
  turns true, to make the protocol again.
- `prefer_hardware_vulkan()`, to call first thing in `main`: on a machine
  with a GPU it keeps the Vulkan loader from loading Mesa's software
  driver (lavapipe), which every window otherwise pays for (about 60 MB,
  and LLVM) without drawing with it. It changes nothing without a GPU or
  when a driver variable such as `VK_DRIVER_FILES` is set.
- `outputs()` lists the monitors (`OutputInfo`: connector name,
  description, mode, position, scale), and `WindowBuilder::set_output`
  opens a window on the output with that name. `Error::OutputNotFound`
  when there is none.
- `lock::SessionLock`: lock screens with `ext-session-lock-v1`. One
  `WgpuWindow` per output, all on one connection and GPU device, windows
  for outputs plugged in while locked, and the session stays locked if the
  locker dies. `Error::LockRefused` when another locker holds the lock.
- `offscreen::Offscreen` renders a ratatui `Buffer` into an RGBA `Image`
  without a compositor (thumbnails, previews, snapshot tests), with
  `Image::save_png`.
- `WgpuWindow::is_closed` and `WgpuWindow::is_hidden` (no frame callbacks:
  covered, hidden workspace, output off), to pause animations.
- `EventReader::pointer_cell`: the cell under the pointer, `None` once it
  left the window (crossterm has no leave event).
- `WindowBuilder::cell_size`: the cell size of the font, without a
  compositor or GPU, to size surfaces in cells before building them.
- `WgpuWindow::set_bg_alpha` changes the background opacity at runtime.
- `WindowBuilder::set_click_through`: an empty input region, so pointer
  events reach what is below (overlays, on-screen displays).
- `widgets::image` (cargo feature `image`): images in the cell grid with
  the API of ratatui-image (`Picker`, `Protocol`, `Image`,
  `StatefulProtocol`, `StatefulImage`, `Resize`, `CropOptions`,
  `ResizeEncodeRender`, `thread::ThreadProtocol`), and
  `WgpuWindow::picker` / `Offscreen::picker`. Images are placeholder cells
  naming cell sized tiles, uploaded once into an image atlas and drawn
  texel for texel in the same draw call as the text. Images are resized in
  premultiplied alpha (Catmull-Rom by default), freed when their protocol
  is dropped, and resampled when the output scale changes.

### Changed

- A connection can hold several surfaces. Dropping a `WgpuWindow` destroys
  its surface explicitly.
- A configure event always allows the next frame to render.

### Fixed

- The rounded powerline separators (U+E0B4 to U+E0B7) are drawn
  procedurally like the other powerline symbols, as tall as the cell: the
  font's glyphs were taller than the cell and lost their tops.
- Private use characters (Nerd Font icons) look in the installed Nerd Fonts
  first: other fonts put unrelated glyphs at the same code points.

## [0.5.5] - 2026-12-08

### Changed

- **Breaking:** the event API mirrors `crossterm::event`. The `events`
  module is renamed to `event` and provides `poll`, `read`, `Event`,
  `KeyEvent`, `KeyCode`, `KeyModifiers`, `KeyEventKind`, `MouseEvent`,
  `MouseEventKind` and `MouseButton` with crossterm's names and fields.
  `WindowEventQueue`, `WindowEvent` and `WgpuWindow::get_event_queue` /
  `update` are removed; use `event::poll` / `event::read` or
  `WgpuWindow::event_reader`.
- **Breaking:** mouse positions are reported as the `column` / `row` of the
  cell under the pointer instead of pixels, and `Event::Resize` reports the
  grid size in cells.
- **Breaking:** `WindowBuilder::init_wgpu` is renamed to `build`. The CPU
  backend, `WindowBuilder::get_font` and `get_font_system` are removed.
- **Breaking:** only the Vulkan backend of wgpu is enabled.
- New renderer replacing glyphon, modelled on kitty, alacritty and ghostty:
  12 byte cell instances, only changed cells are uploaded, one instanced
  draw call per frame, a cell slot glyph atlas, and nothing is rendered or
  committed when no cell changed. Fonts are rasterized with swash.
- Line height comes from the font metrics instead of 1.1 times the font size.
- Frames are presented in mailbox mode when available, paced by Wayland
  frame callbacks.
- `raclettui::Error` converts into `std::io::Error`.
- Minimum supported Rust version is 1.92.

### Added

- Client side key repeat, xkb compose / dead keys, focus events, keypad,
  media and modifier keys, `KeyboardEnhancementFlags` via
  `WindowBuilder::set_keyboard_enhancement_flags`.
- Mouse `Drag` events, motion reported once per cell, one scroll event per
  wheel notch, touchpad scrolling.
- Optional `crossterm` feature with conversions into crossterm's event types.
- Underline, strikethrough and dim text, a block cursor, synthetic bold and
  italic, fallback fonts for missing characters, wide characters and color
  emoji.
- Procedurally drawn box drawing characters, block elements, braille and
  powerline separators.
- `WgpuWindow::cell_size`, `physical_size` and `scale_factor`.
- Fractional (`wp_fractional_scale_v1` + `wp_viewporter`) and integer output
  scales: glyphs are rasterized at the scaled size.
- Grapheme clusters (combining marks, emoji ZWJ sequences, flags, variation
  selectors) are shaped within their cell.
- Clipboard paste with Ctrl+Shift+V / Shift+Insert as `Event::Paste`.
- Procedurally drawn double, dashed and diagonal box drawing lines; light
  line thickness follows the font's own box drawing glyphs.
- `WindowBuilder::set_text_gamma` to thicken thin text on dark backgrounds.
- `WindowBuilder::set_incremental_rendering` to draw only changed cells into
  a persistent texture.
- Missing characters fall back to any installed font that has them.

### Removed

- **Breaking:** `RaclettuiColor::premultiply_alpha`, a leftover of the CPU
  backend.

### Fixed

- Drawing no longer blocks while the surface is hidden and the compositor
  sends no frame callbacks.
- When the glyph atlas is full, glyphs that are not on screen are evicted
  instead of re-rasterizing everything.

- `WindowBuilder::set_anchor` combines anchors instead of replacing the
  previous one.
- Keyboard and pointer are released when the seat loses them.

## [0.4.0]

Previous release.

[Unreleased]: https://github.com/ishrut/raclettui/compare/v0.6.0...HEAD
[0.6.0]: https://github.com/ishrut/raclettui/compare/v0.5.5...v0.6.0
[0.5.5]: https://github.com/ishrut/raclettui/compare/v0.4.0...v0.5.5
[0.4.0]: https://github.com/ishrut/raclettui/releases/tag/v0.4.0
