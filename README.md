<p align="center">
<a href="https://github.com/ishrut/raclettui"><img src="https://raw.githubusercontent.com/ishrut/raclettui/main/assets/raclettuilogo.png" width="500"></a>
</p>

<div align="center">

[![Crates.io](https://img.shields.io/crates/v/raclettui.svg)](https://crates.io/crates/raclettui)
[![Docs.rs](https://docs.rs/raclettui/badge.svg)](https://docs.rs/raclettui)
[![License](https://img.shields.io/crates/l/raclettui.svg)](#license)

</div>

# Raclettui

Build terminal-themed Wayland layer shell applications with Rust. Powered by [Ratatui].

## About

**Raclettui** creates windows using the [wlr layer shell] protocol and implements the [Ratatui] `Backend` trait for them, so terminal style UIs can be drawn into bars, panels, launchers, notifications, overlays and lock screens. Any Ratatui application can be turned into a layer shell window by switching its backend.

Windows are rendered on the GPU with `wgpu`, with a renderer modelled on fast terminals (kitty, alacritty, ghostty): 12 bytes per cell, only changed cells are uploaded, one draw call per frame, a cell-slot glyph atlas, procedurally drawn box and block characters, and no rendering at all when nothing changed. Input is read with an API modelled on crossterm's (`event::poll`, `event::read`, `Event::Key`, `Event::Mouse`, ...), so porting an app written for Ratatui's crossterm backend is mostly a matter of changing imports.

This project is still under active development. Expect bugs and breaking changes, but it works if you would like to try it out. It was developed to cook a UI for my own project, as no UI library in the Rust ecosystem implementing the layer shell protocol was to my liking.

## Quickstart

Add **Raclettui** and **Ratatui** as dependencies:

```sh
cargo add raclettui ratatui
```

Here is a minimal example:

```rust no_run
use std::time::Duration;

use raclettui::{
    WindowBuilder,
    layer::{Anchor, Layer, KeyboardInteractivity},
    event::{self, Event, KeyCode, KeyEventKind},
};
use ratatui::{
    Terminal,
    style::{Color, Style},
    widgets::{Block, Paragraph},
};

fn main() -> std::io::Result<()> {
    let window = WindowBuilder::new()
        .set_namespace("example")
        .set_width(300)
        .set_height(300)
        .set_layer(Layer::Top)
        .set_anchor(Anchor::Top)
        .set_keyboard_interactivity(KeyboardInteractivity::OnDemand)
        // .set_font_path("fonts/Some-Mono-Font.ttf") // defaults to the system monospace font
        .set_font_size(18.)
        .set_bg_alpha(0.5)
        .build()?;
    let mut terminal = Terminal::new(window)?;

    loop {
        // renders only if something changed
        terminal.draw(|f| {
            let paragraph = Paragraph::new("Hello World")
                .block(Block::bordered())
                .style(Style::new().fg(Color::Red).bg(Color::Blue));
            f.render_widget(paragraph, f.area());
        })?;

        // same as with crossterm
        if event::poll(Duration::from_millis(100))? {
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press && key.code == KeyCode::Char('q') => return Ok(()),
                Event::Closed => return Ok(()),
                _ => {}
            }
        }
    }
}
```

## Usage

### Window configuration

`WindowBuilder` exposes the layer shell options:

| Method | Description |
|--------|-------------|
| `set_width` / `set_height` | Size in pixels. `0` lets the compositor decide, which requires anchoring to both opposite edges. |
| `set_anchor` | Screen edge to attach to. Calls combine: `Top`, `Left` and `Right` make a full-width bar. |
| `set_layer` | `Background`, `Bottom`, `Top` or `Overlay`. |
| `set_margin` | Distance from the anchored edges, `(top, right, bottom, left)`. |
| `set_exclusive_zone` | Space reserved for the surface so other windows do not cover it. |
| `set_exclusive_edge` | Edge the exclusive zone applies to (layer shell v5). |
| `set_keyboard_interactivity` | `None`, `Exclusive` or `OnDemand`. Needed to receive keyboard events. |
| `set_namespace` | Name compositors use to identify the surface, e.g. in window rules. |
| `set_font_path` / `set_font_size` | Monospace font file and size in pixels. Defaults to the system monospace font at 17px. |
| `set_bg_alpha` / `set_fg_alpha` | Opacity of the background and of the text, from `0.0` to `1.0`. |
| `set_text_gamma` | Gamma for glyph edges: above `1.0` thickens thin text on dark or translucent backgrounds. |
| `set_incremental_rendering` | Draw only changed cells into a persistent texture. Saves GPU time for small updates in large windows, costs a window-sized texture. |
| `set_keyboard_enhancement_flags` | Like crossterm's `PushKeyboardEnhancementFlags`: `REPORT_EVENT_TYPES` adds key repeat / release events. |

### Events

The `raclettui::event` module mirrors `crossterm::event`:

- `event::poll(timeout)` waits up to `timeout` for an event, `event::read()` blocks until one is available. With several windows, use `window.event_reader()` instead.
- `Event::Key(KeyEvent)` with `code`, `modifiers` (`SHIFT`, `CONTROL`, `ALT`, `SUPER`), `kind` and `state`. Only presses are reported unless `REPORT_EVENT_TYPES` is set. Keys repeat at the compositor's rate, dead keys and compose sequences work.
- `Event::Mouse(MouseEvent)` with `kind` (`Down`, `Up`, `Drag`, `Moved`, `ScrollUp`, ...), `column` and `row` **in cells**, ready to compare with Ratatui `Rect`s, and `modifiers`.
- `Event::Resize(columns, rows)` when the number of cells changes, the Ratatui grid follows automatically.
- `Event::FocusGained` / `Event::FocusLost` for keyboard focus.
- `Event::Paste(String)` when the clipboard is pasted with Ctrl+Shift+V or Shift+Insert.
- `Event::Closed` when the compositor closes the surface (not part of crossterm).

`raclettui::Error` converts into `std::io::Error`, so functions returning `std::io::Result` work as with crossterm. The `crossterm` cargo feature adds conversions into the `crossterm::event` types.

### Images

With the `image` cargo feature, `raclettui::widgets::image` shows pictures in the cell grid. Its API is the one of [ratatui-image] (`Picker`, `Image`, `StatefulImage`, `Resize`, `thread::ThreadProtocol`), with the picker coming from the window instead of a terminal query:

```rust ignore
use raclettui::widgets::image::{Resize, StatefulImage};

let picker = window.picker();
let mut state = picker.new_resize_protocol(image::open("cover.png")?);
terminal.draw(|f| f.render_stateful_widget(StatefulImage::default().resize(Resize::Fit(None)), f.area(), &mut state))?;
```

Images are drawn natively rather than through a terminal protocol. The widget writes placeholder cells naming tiles of the image (like kitty's Unicode placeholders), and the pixels reach the renderer once, out of band. Each tile is shown texel for texel from a GPU atlas in the same draw call as the text, so images stay sharp, can be partly covered or clipped, and cost nothing on frames where they don't change. Images are resized in premultiplied alpha with a Catmull-Rom filter by default, and an image that already fits is shown pixel for pixel. Enable the decoders you need (`png`, `jpeg`, ...) on your own `image` dependency.

## Example

[`examples/launcher.rs`](https://github.com/ishrut/raclettui/blob/main/examples/launcher.rs) is a dmenu style launcher in an overlay surface: type to filter, pick with the keyboard or the mouse, the selection is printed to stdout.

```sh
cargo run --example launcher
ls /usr/bin | cargo run --example launcher
```

[`examples/image.rs`](https://github.com/ishrut/raclettui/blob/main/examples/image.rs) shows a picture, resized on a worker thread to fit, scale or crop to the window:

```sh
cargo run --example image --features image -- picture.png
```

## Demo

Converting the [bluetui] app interface into a layer shell window is as simple as switching the backend and the event imports.

<a><img src="https://raw.githubusercontent.com/ishrut/raclettui/main/assets/bluetuidemo.png" width="500"></a>

## Requirements

- A Wayland compositor implementing `wlr-layer-shell`, such as sway, Hyprland, niri, river, KDE Plasma, Wayfire or labwc. GNOME does not support it.
- A Vulkan capable GPU driver.
- `libwayland-client` and `libxkbcommon` (and `pkg-config` to build).
- Rust 1.92 or newer.

A Nix flake provides a development shell (`nix develop`) and runs clippy and the tests with `nix flake check`.

## Limitations

- Text is shaped per cell (combining marks, emoji sequences and flags work), ligatures across cells are not supported.
- Popups (`xdg_popup`) are not provided: applications can open more layer surfaces with their own `WindowBuilder` and read the events of each with `WgpuWindow::event_reader`.
- Blinking text is not animated.

## Documentation

- [API Documentation](https://docs.rs/raclettui)
- [Ratatui documentation](https://ratatui.rs)
- [wlr layer shell protocol][wlr layer shell]

## Acknowledgements

Thanks to [Ratzilla] projects for the inspiration.
Thanks to [Ratatui] for providing the core UI components.

[Ratatui]: https://ratatui.rs
[Ratzilla]: https://github.com/ratatui/ratzilla
[bluetui]: https://github.com/pythops/bluetui
[wlr layer shell]: https://wayland.app/protocols/wlr-layer-shell-unstable-v1

## Contributing

Pull requests are welcome!
Please see the todo list: [TODO](https://github.com/ishrut/raclettui/blob/main/TODO.md)

## License

Licensed under either of [Apache License, Version 2.0](./LICENSE-APACHE) or [MIT license](./LICENSE-MIT) at your option.

## Copyright

Copyright © 2025, Ishrut
[ratatui-image]: https://github.com/ratatui/ratatui-image
