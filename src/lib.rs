//! # raclettui
//!
//! Build terminal-themed [Wayland layer shell] applications with [ratatui].
//!
//! raclettui creates a `wlr-layer-shell` surface and implements ratatui's
//! [`Backend`](ratatui_core::backend::Backend) trait for it, so any ratatui
//! application can be drawn into a bar, panel, launcher, notification or
//! overlay by swapping its backend.
//!
//! The crate is still under development: expect bugs and breaking changes.
//!
//! ## Example
//!
//! The API follows ratatui with the crossterm backend: draw with a
//! `Terminal`, read input with [`event::poll`] and [`event::read`].
//!
//! ```no_run
//! use std::time::Duration;
//! use raclettui::{WindowBuilder, Anchor, Layer, KeyboardInteractivity};
//! use raclettui::event::{self, Event, KeyCode, MouseEventKind};
//! use ratatui::{Terminal, widgets::{Block, Paragraph}};
//!
//! fn main() -> std::io::Result<()> {
//!     let window = WindowBuilder::new()
//!         .set_namespace("hello")
//!         .set_width(400)
//!         .set_height(200)
//!         .set_layer(Layer::Top)
//!         .set_anchor(Anchor::Top)
//!         .set_keyboard_interactivity(KeyboardInteractivity::OnDemand)
//!         .set_bg_alpha(0.8)
//!         .build()?;
//!     let mut terminal = Terminal::new(window)?;
//!
//!     loop {
//!         // renders only if something changed
//!         terminal.draw(|frame| {
//!             let block = Block::bordered().title("raclettui");
//!             frame.render_widget(Paragraph::new("Press q to quit").block(block), frame.area());
//!         })?;
//!
//!         if event::poll(Duration::from_millis(100))? {
//!             match event::read()? {
//!                 Event::Key(key) if key.code == KeyCode::Char('q') => return Ok(()),
//!                 Event::Mouse(mouse) if mouse.kind == MouseEventKind::ScrollDown => {
//!                     println!("scrolled at column {}, row {}", mouse.column, mouse.row);
//!                 }
//!                 Event::Closed => return Ok(()),
//!                 _ => {}
//!             }
//!         }
//!     }
//! }
//! ```
//!
//! ## Event loop
//!
//! [`event::poll`] waits for input up to a timeout and [`event::read`] blocks
//! until an event is available, like their crossterm counterparts. Mouse
//! positions are reported in cells. See [`event`] for the differences from
//! crossterm.
//!
//! Drawing only renders when cells changed: a draw that changes nothing
//! returns immediately without touching the GPU or the compositor, so the
//! loop is paced by [`event::poll`]. A draw that changes something waits for
//! the compositor to be ready for a new frame first.
//!
//! ## Sizing
//!
//! The ratatui grid is as large as the number of cells of the configured
//! font that fit in the surface. A width or height of `0` lets the compositor
//! size the surface, which requires anchoring to both opposite edges. When the
//! compositor resizes the surface so the number of cells changes, an
//! [`Event::Resize`](event::Event::Resize) is emitted and ratatui redraws the
//! whole grid on the next frame.
//!
//! ## Layer shell
//!
//! The following layer-shell types are re-exported to configure windows:
//!
//! - [`Layer`] — background, bottom, top or overlay
//! - [`Anchor`] — screen edges the surface is attached to
//! - [`KeyboardInteractivity`] — whether the surface receives keyboard focus
//!
//! ## Requirements
//!
//! - A Wayland compositor implementing `wlr-layer-shell` (sway, Hyprland,
//!   river, niri, KDE Plasma, Wayfire, labwc, ...). GNOME does not support it.
//! - `libwayland-client` and `libxkbcommon`.
//! - A Vulkan capable driver.
//!
//! ## Rendering
//!
//! - Grapheme clusters (combining marks, emoji sequences, flags) are shaped
//!   within their cell; there are no ligatures across cells.
//! - Bold and italic use the matching faces of the font, or are synthesized.
//!   Underline, crossed out, dim, reversed and hidden are supported, blink is not.
//! - The cursor is drawn as a block.
//! - Box drawing, block elements, braille and powerline separators are drawn
//!   procedurally so they join seamlessly.
//! - Missing characters fall back to common symbol, emoji and CJK families
//!   first, then to any installed font that has them.
//! - Fractional (`wp_fractional_scale_v1`) and integer output scales are
//!   supported: glyphs are rasterized at the scaled size.
//! - With the `image` feature, [`widgets::image`] shows pictures, drawn
//!   natively texel for texel with the API of ratatui-image.
//! - Only the cells that changed are uploaded, and nothing is rendered when
//!   no cell changed. See [`WindowBuilder::set_incremental_rendering`] and
//!   [`WindowBuilder::set_text_gamma`] for tuning.
//!
//! ## Error handling
//!
//! All fallible operations return [`Error`].
//!
//! [Wayland layer shell]: https://wayland.app/protocols/wlr-layer-shell-unstable-v1
//! [ratatui]: https://ratatui.rs

#![cfg_attr(docsrs, feature(doc_cfg))]

pub mod builder;
pub mod event;
pub mod colors;
mod input;
mod font;
mod boxdraw;
mod atlas;
mod image_atlas;
mod images;
mod placeholder;
#[cfg(test)]
mod bench;
#[cfg(feature = "crossterm")]
mod crossterm_compat;
mod wayland;
mod error;
pub mod lock;
pub mod offscreen;
mod window;
mod render;
mod backend;
mod utils;
mod vulkan;
#[cfg(feature = "image")]
#[cfg_attr(docsrs, doc(cfg(feature = "image")))]
pub mod widgets;

/// Layer shell types used to configure a [`WindowBuilder`].
pub mod layer {
    pub use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;
    pub use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::Anchor;
    pub use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::KeyboardInteractivity;
}

// flattening imports
pub use layer::{Layer, Anchor, KeyboardInteractivity};
pub use builder::WindowBuilder;
pub use error::Error;
pub use window::WgpuWindow;
pub use wayland::{OutputInfo, outputs};
pub use vulkan::prefer_hardware_vulkan;
