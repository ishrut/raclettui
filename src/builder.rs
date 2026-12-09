//! Window configuration, see [`WindowBuilder`].

use std::path::PathBuf;

use crate::event::KeyboardEnhancementFlags;
use crate::layer::{Layer, Anchor};
use crate::KeyboardInteractivity;

/// Builder for configuring and constructing a Wayland layer-shell window.
///
/// `WindowBuilder` follows the builder pattern, allowing ergonomic,
/// chained configuration of layer-shell parameters before the final
/// window object is created with [`build`](WindowBuilder::build), which
/// returns a window implementing ratatui's
/// [`Backend`](ratatui_core::backend::Backend) trait.
///
/// This builder is designed for configuring:
/// - Size (width, height)
/// - Anchoring behavior (screen edges)
/// - Margins
/// - Exclusive zone (for panels/docks)
/// - Keyboard interactivity mode
/// - Layer (background, bottom, top, overlay)
/// - Namespace (for compositor identification)
/// - Font, font size and transparency
///
/// # Sizing
///
/// A width or height of `0` lets the compositor decide that dimension. This
/// is only allowed when the surface is anchored to both opposite edges
/// (left and right for the width, top and bottom for the height), otherwise
/// [`Error::InvalidConfiguration`](crate::Error::InvalidConfiguration) is returned.
///
/// # Example
///
/// A 30px high bar spanning the top of the screen:
///
/// ```no_run
/// use raclettui::{WindowBuilder, Anchor, Layer};
///
/// let window = WindowBuilder::new()
///     .set_namespace("my-panel")
///     .set_height(30)
///     .set_anchor(Anchor::Top)
///     .set_anchor(Anchor::Left)
///     .set_anchor(Anchor::Right)
///     .set_exclusive_zone(30)
///     .set_layer(Layer::Top)
///     .build()?;
/// # Ok::<(), raclettui::Error>(())
/// ```
#[derive(Debug, Clone)]
pub struct WindowBuilder {
    /// Namespace used by the compositor to identify the layer surface.
    /// This is typically used for grouping, debugging, or compositor rules.
    pub namespace: String,

    /// Desired width of the layer surface in logical pixels.
    /// A value of `0` lets the compositor decide, see [Sizing](#sizing).
    pub width: u32,

    /// Desired height of the layer surface in logical pixels.
    /// A value of `0` lets the compositor decide, see [Sizing](#sizing).
    pub height: u32,

    /// Anchors defining which edges of the screen the surface
    /// should be attached to.
    /// Multiple anchors can be combined (e.g., Top + Left + Right).
    pub anchors: Anchor,

    /// Optional margins (top, right, bottom, left).
    /// When `None`, margins default to compositor-defined values (usually zero).
    pub margin: Option<(i32, i32, i32, i32)>,

    /// Optional exclusive zone in logical pixels.
    /// When set, this reserves screen space (commonly used by panels/docks).
    pub exclusive_zone: Option<i32>,

    /// Defines how the surface interacts with keyboard focus.
    /// If `None`, compositor defaults are used (no keyboard focus).
    pub keyboard_interactivity: Option<KeyboardInteractivity>,

    /// The layer in which this surface should be placed.
    /// Defaults to [`Layer::Top`].
    pub layer: Layer,

    /// Optional edge used for determining exclusive zone behavior.
    /// This should typically correspond to one of the set anchors.
    /// Requires layer shell version 5 and is ignored otherwise.
    pub exclusive_edge: Option<Anchor>,

    /// Optional path to a font file. When `None` the system monospace font is used.
    pub font_path: Option<PathBuf>,

    /// Font size in pixels, defaults to 17.
    pub font_size: f32,

    /// Opacity of cell backgrounds, from `0.0` (transparent) to `1.0` (opaque).
    pub bg_alpha: f32,

    /// Opacity of the text, from `0.0` (transparent) to `1.0` (opaque).
    pub fg_alpha: f32,

    /// Gamma applied to glyph coverage, see [`set_text_gamma`](Self::set_text_gamma).
    pub text_gamma: f32,

    /// Draw only changed cells into a persistent texture, see
    /// [`set_incremental_rendering`](Self::set_incremental_rendering).
    pub incremental_rendering: bool,

    /// Let pointer events through, see [`set_click_through`](Self::set_click_through).
    pub click_through: bool,

    /// Which key events are reported, see
    /// [`set_keyboard_enhancement_flags`](Self::set_keyboard_enhancement_flags).
    pub keyboard_enhancement_flags: KeyboardEnhancementFlags,

    /// Name of the output (monitor) to show the surface on, see
    /// [`set_output`](Self::set_output). `None` lets the compositor choose.
    pub output: Option<String>,
}

impl std::default::Default for WindowBuilder {
    /// Creates a builder with sensible defaults:
    ///
    /// - Empty namespace
    /// - Width and height set to 0 (compositor decides)
    /// - No anchors
    /// - No margins
    /// - No exclusive zone
    /// - No keyboard interactivity override
    /// - Layer set to `Layer::Top`
    /// - No exclusive edge
    /// - System monospace font at 17px
    /// - Fully opaque background and text
    /// - No keyboard enhancement flags (only key presses are reported)
    fn default() -> Self {
        Self {
            namespace: "raclettui".to_string(),
            width: 0,
            height: 0,
            anchors: Anchor::empty(),
            margin: None,
            exclusive_zone: None,
            keyboard_interactivity: None,
            layer: Layer::Top,
            exclusive_edge: None,
            font_path: None,
            font_size: 17.0,
            bg_alpha: 1.0,
            fg_alpha: 1.0,
            text_gamma: 1.0,
            incremental_rendering: false,
            click_through: false,
            keyboard_enhancement_flags: KeyboardEnhancementFlags::empty(),
            output: None,
        }
    }
}

impl WindowBuilder {
    /// Creates a new `WindowBuilder` using default values.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the desired width of the surface in logical pixels.
    pub fn set_width(mut self, width: u32) -> Self {
        self.width = width;
        self
    }

    /// Sets the desired height of the surface in logical pixels.
    pub fn set_height(mut self, height: u32) -> Self {
        self.height = height;
        self
    }

    /// Adds a single anchor edge to the surface.
    ///
    /// This method may be called multiple times to combine anchors.
    pub fn set_anchor(mut self, anchor: Anchor) -> Self {
        self.anchors |= anchor;
        self
    }

    /// Sets surface margins in logical pixels.
    ///
    /// Order: `(top, right, bottom, left)`
    pub fn set_margin(mut self, top: i32, right: i32, bottom: i32, left: i32) -> Self {
        self.margin = Some((top, right, bottom, left));
        self
    }

    /// Sets the exclusive zone in logical pixels.
    ///
    /// This reserves screen space for the surface. A value of `-1` asks the
    /// compositor not to move the surface for other surfaces' exclusive zones.
    pub fn set_exclusive_zone(mut self, zone: i32) -> Self {
        self.exclusive_zone = Some(zone);
        self
    }

    /// Sets keyboard interactivity behavior.
    ///
    /// Keyboard events are only delivered with
    /// [`KeyboardInteractivity::Exclusive`] or [`KeyboardInteractivity::OnDemand`].
    pub fn set_keyboard_interactivity(
        mut self,
        keyboard_interactivity: KeyboardInteractivity,
    ) -> Self {
        self.keyboard_interactivity = Some(keyboard_interactivity);
        self
    }

    /// Sets the layer of the surface.
    pub fn set_layer(mut self, layer: Layer) -> Self {
        self.layer = layer;
        self
    }

    /// Sets the exclusive edge used for determining
    /// which anchor edge controls exclusive zone behavior.
    pub fn set_exclusive_edge(mut self, edge: Anchor) -> Self {
        self.exclusive_edge = Some(edge);
        self
    }

    /// Sets the namespace of the surface.
    ///
    /// This is typically used by compositors for identification or rules.
    pub fn set_namespace(mut self, namespace: &str) -> Self {
        self.namespace = namespace.to_string();
        self
    }

    /// Sets the path to a font file (`.ttf` / `.otf`).
    ///
    /// The font should be monospaced. When unset, the system monospace font is used.
    pub fn set_font_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.font_path = Some(path.into());
        self
    }

    /// Sets font size in pixels, default 17.0
    pub fn set_font_size(mut self, size: f32) -> Self {
        self.font_size = size;
        self
    }

    /// Sets the opacity of cell backgrounds, clamped to `0.0..=1.0`.
    ///
    /// Values below `1.0` let the desktop show through the window.
    pub fn set_bg_alpha(mut self, alpha: f32) -> Self {
        self.bg_alpha = alpha.clamp(0.0, 1.0);
        self
    }

    /// Sets the opacity of the text, clamped to `0.0..=1.0`.
    pub fn set_fg_alpha(mut self, alpha: f32) -> Self {
        self.fg_alpha = alpha.clamp(0.0, 1.0);
        self
    }

    /// Sets the gamma applied to glyph coverage, clamped to `0.5..=3.0`.
    ///
    /// The default `1.0` draws glyphs as rasterized. Higher values thicken
    /// and darken antialiased edges, which helps thin fonts on dark, and in
    /// particular translucent, backgrounds (`1.5` to `2.0` is a good start);
    /// lower values make text thinner.
    pub fn set_text_gamma(mut self, gamma: f32) -> Self {
        self.text_gamma = gamma.clamp(0.5, 3.0);
        self
    }

    /// Draws only the cells that changed into a persistent texture, which is
    /// then copied to the surface, instead of drawing every cell each frame.
    ///
    /// This lowers the GPU time of frames that change few cells in large
    /// windows (about 30% for a few cells at 1920x1080), but costs a texture
    /// the size of the window (8 MiB at 1920x1080) and makes frames that
    /// change everything slower. It brings nothing for small surfaces such as
    /// bars. Disabled by default; ignored if the surface can't be copied to.
    pub fn set_incremental_rendering(mut self, enabled: bool) -> Self {
        self.incremental_rendering = enabled;
        self
    }

    /// Lets pointer events through the window to what is below it (an empty
    /// input region), for overlays such as on-screen displays. The window
    /// then gets no mouse events. Disabled by default.
    pub fn set_click_through(mut self, enabled: bool) -> Self {
        self.click_through = enabled;
        self
    }

    /// Sets which key events are reported, the equivalent of crossterm's
    /// `PushKeyboardEnhancementFlags`.
    ///
    /// By default only key presses are reported, with key repeats reported
    /// as presses, like crossterm in a regular terminal.
    /// [`REPORT_EVENT_TYPES`](KeyboardEnhancementFlags::REPORT_EVENT_TYPES)
    /// also reports repeats and releases with their own
    /// [`KeyEventKind`](crate::event::KeyEventKind), and
    /// [`REPORT_ALL_KEYS_AS_ESCAPE_CODES`](KeyboardEnhancementFlags::REPORT_ALL_KEYS_AS_ESCAPE_CODES)
    /// reports modifier and lock keys on their own.
    pub fn set_keyboard_enhancement_flags(mut self, flags: KeyboardEnhancementFlags) -> Self {
        self.keyboard_enhancement_flags = flags;
        self
    }

    /// Size of a cell in logical pixels with this builder's font and font
    /// size, at scale 1. Loads the font, but needs neither a compositor nor
    /// a GPU: use it to size a surface in cells before building it.
    pub fn cell_size(&self) -> Result<(u32, u32), crate::Error> {
        let fonts = crate::font::FontSet::new(self)?;
        Ok((fonts.metrics.width, fonts.metrics.height))
    }

    /// Shows the surface on the output (monitor) with this connector name,
    /// such as `DP-1`, as listed by [`outputs`](crate::outputs).
    ///
    /// By default the compositor chooses, usually the focused output.
    /// [`build`](Self::build) fails with
    /// [`Error::OutputNotFound`](crate::Error::OutputNotFound) when no output
    /// has this name.
    pub fn set_output(mut self, name: impl Into<String>) -> Self {
        self.output = Some(name.into());
        self
    }
}
