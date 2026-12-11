//! Images in the cell grid, with the API of [ratatui-image].
//!
//! Terminals show images through escape sequence protocols (Sixel, iTerm2,
//! Kitty) that work around a renderer they don't control. raclettui owns its
//! renderer, so images are drawn natively, taking the best of each:
//!
//! - Like kitty's Unicode placeholders, the widgets write ordinary cells
//!   into the ratatui `Buffer`, each naming an image and one cell sized tile
//!   of it. Diffing, clipping, layering and partial redraws keep working: an
//!   unchanged image costs nothing per frame, and a popup drawn over part of
//!   an image simply replaces those cells.
//! - Like kitty's image ids, pixels are transmitted once. A [`Protocol`]
//!   registers its pixels under an id when it is created, every window's
//!   renderer uploads the tiles it shows to the GPU on first use, and they
//!   are freed when the last clone of the protocol is dropped.
//! - Unlike any terminal, layout is exact to the pixel. The image is
//!   resized once on the CPU to its final pixel size (in premultiplied
//!   alpha, so edges don't darken), padded to whole cells, and every tile is
//!   shown texel for texel without GPU filtering. An image that already fits
//!   is shown pixel for pixel.
//!
//! The API follows ratatui-image, so code written for it ports by changing
//! the imports and the way the [`Picker`] is created:
//!
//! | ratatui-image | raclettui |
//! |---|---|
//! | `Picker::from_query_stdio()` | [`WgpuWindow::picker`](crate::WgpuWindow::picker), [`Offscreen::picker`](crate::offscreen::Offscreen::picker) or [`Picker::from_fontsize`] |
//! | `ProtocolType`, `capabilities`, `tmux_detected` | not needed: there is one native protocol |
//! | `Resize::Fit` / `Scale` default to `FilterType::Nearest` | default to [`FilterType::CatmullRom`], and nothing is resampled when the size doesn't change |
//!
//! ## Example
//!
//! ```no_run
//! use raclettui::WindowBuilder;
//! use raclettui::widgets::image::{Resize, StatefulImage};
//! use ratatui::Terminal;
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let window = WindowBuilder::new().set_width(400).set_height(300).build()?;
//! let picker = window.picker();
//! let mut terminal = Terminal::new(window)?;
//!
//! // decoders come from your own `image` dependency
//! let picture = image::open("cover.png")?;
//! let mut state = picker.new_resize_protocol(picture);
//! terminal.draw(|frame| {
//!     frame.render_stateful_widget(StatefulImage::default().resize(Resize::Fit(None)), frame.area(), &mut state);
//! })?;
//! # Ok(())
//! # }
//! ```
//!
//! [`StatefulImage`] resizes the image to the area it is rendered in (and
//! again when the area changes); [`Image`] shows a [`Protocol`] made for a
//! fixed size. Resizing a large image takes a while: in an interactive UI,
//! do it on a worker thread with [`thread::ThreadProtocol`].
//!
//! When the output scale (and so the cell size) changes, get a new picker
//! from the window and pass its font size to
//! [`StatefulProtocol::set_font_size`]. A fixed [`Protocol`] keeps working,
//! the renderer resamples it to the new cell size, less sharply.
//!
//! [ratatui-image]: https://github.com/ratatui/ratatui-image

use std::marker::PhantomData;
use std::sync::Arc;

use ::image::{GenericImageView, RgbaImage, imageops};
use ratatui_core::buffer::Buffer;
use ratatui_core::layout::{Position, Rect, Size};
use ratatui_core::widgets::{StatefulWidget, Widget};

use crate::Error;
use crate::images::{self, ImageData, Pixels};
use crate::placeholder::{self, MAX_TILES, SYMBOL_LEN};

pub use ::image::imageops::FilterType;
pub use ::image::{DynamicImage, Rgba};

/// Filter used by [`Resize::Fit`] and [`Resize::Scale`] when none is given.
const DEFAULT_FILTER: FilterType = FilterType::CatmullRom;

/// Size of a cell in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FontSize {
    /// Width in pixels.
    pub width: u16,
    /// Height in pixels.
    pub height: u16,
}

impl FontSize {
    /// A cell of `width` by `height` pixels.
    pub const fn new(width: u16, height: u16) -> Self {
        Self { width, height }
    }

    /// Width and height in pixels, at least 1.
    fn pixels(self) -> (u32, u32) {
        (u32::from(self.width).max(1), u32::from(self.height).max(1))
    }
}

impl From<(u16, u16)> for FontSize {
    fn from((width, height): (u16, u16)) -> Self {
        Self { width, height }
    }
}

impl From<(u32, u32)> for FontSize {
    fn from((width, height): (u32, u32)) -> Self {
        let clamp = |v: u32| v.min(u32::from(u16::MAX)) as u16;
        Self { width: clamp(width), height: clamp(height) }
    }
}

/// Makes [`Protocol`]s and [`StatefulProtocol`]s for a cell size.
///
/// Get one from the window the images are shown in with
/// [`WgpuWindow::picker`](crate::WgpuWindow::picker), so the images are
/// made for its cell size in physical pixels.
#[derive(Debug, Clone)]
pub struct Picker {
    font_size: FontSize,
    background_color: Option<Rgba<u8>>,
    release: bool,
}

impl Picker {
    /// A picker for cells of `font_size` pixels.
    pub fn from_fontsize(font_size: FontSize) -> Self {
        Self { font_size, background_color: None, release: false }
    }

    /// Size of a cell in pixels.
    pub fn font_size(&self) -> FontSize {
        self.font_size
    }

    /// Color the images are composited over, and their padding filled
    /// with. Transparent by default: transparent pixels show the cells'
    /// background.
    pub fn set_background_color<T: Into<Rgba<u8>>>(&mut self, background_color: Option<T>) {
        self.background_color = background_color.map(Into::into);
    }

    /// See [`set_background_color`](Self::set_background_color).
    pub fn background_color(&self) -> Option<Rgba<u8>> {
        self.background_color
    }

    /// Makes [`new_protocol`](Self::new_protocol) images that drop their
    /// pixels once a window has uploaded them to the GPU, which halves
    /// what an image costs. The window keeps showing it; a window that
    /// needs it again (another one, or after an eviction) shows nothing
    /// there and [`Protocol::is_lost`] turns true: make a new protocol.
    pub fn set_release_after_upload(&mut self, release: bool) {
        self.release = release;
    }

    /// Resizes `image` with `resize` to fit `size` cells, for an [`Image`].
    ///
    /// The protocol is as many cells as the resized image covers (see
    /// [`Protocol::size`]), never more than `size`.
    pub fn new_protocol(&self, image: DynamicImage, size: Size, resize: Resize) -> Result<Protocol, Error> {
        Ok(Protocol::new(encode(&image, self.font_size, &resize, size, self.background_color), self.release))
    }

    /// A protocol resizing `image` to the area it is rendered in, for a
    /// [`StatefulImage`].
    pub fn new_resize_protocol(&self, image: DynamicImage) -> StatefulProtocol {
        StatefulProtocol::new(image, self.font_size, self.background_color)
    }
}

/// Which side [`Resize::Crop`] clips.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct CropOptions {
    /// Clip the top instead of the bottom.
    pub clip_top: bool,
    /// Clip the left instead of the right.
    pub clip_left: bool,
}

/// How an image is fitted into an area.
///
/// Sizes are computed in pixels and rounded up to whole cells only at the
/// end, so an image keeps its exact aspect ratio; the rest of its last
/// column and row of cells is padding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Resize {
    /// Shrinks the image to fit, keeping its aspect ratio. Smaller images
    /// keep their size, and are shown pixel for pixel.
    Fit(Option<FilterType>),
    /// Crops the image to the area without scaling it. Clips the bottom
    /// and right by default.
    Crop(Option<CropOptions>),
    /// Like [`Fit`](Self::Fit), but also enlarges smaller images.
    Scale(Option<FilterType>),
}

impl Default for Resize {
    fn default() -> Self {
        Self::Fit(None)
    }
}

impl Resize {
    /// Size of `image` in cells after resizing it into `available` cells.
    pub fn size_for(&self, image: &DynamicImage, font_size: FontSize, available: Size) -> Size {
        let cell = font_size.pixels();
        let (w, h) = self.pixel_size(image.dimensions(), available_pixels(available, cell));
        Size::new(cells(w, cell.0), cells(h, cell.1))
    }

    /// Size of `image` in cells without resizing it, rounded up.
    pub fn natural_size(image: &DynamicImage, font_size: FontSize) -> Size {
        let cell = font_size.pixels();
        let (w, h) = image.dimensions();
        Size::new(cells(w, cell.0), cells(h, cell.1))
    }

    /// Resizes `image` into `size` cells and pads it to whole cells: the
    /// result is [`size_for`](Self::size_for) cells times the font size,
    /// composited over `background_color` if given.
    pub fn resize(
        &self,
        image: &DynamicImage,
        font_size: FontSize,
        size: Size,
        background_color: Option<Rgba<u8>>,
    ) -> DynamicImage {
        let pixels = encode(image, font_size, self, size, background_color);
        let mut rgba = pixels.rgba.into_vec();
        for px in rgba.chunks_exact_mut(4) {
            let a = u32::from(px[3]);
            if a != 0 && a != 255 {
                for c in &mut px[..3] {
                    *c = ((u32::from(*c) * 255 + a / 2) / a).min(255) as u8;
                }
            }
        }
        let width = pixels.cols * pixels.cell.0;
        let height = pixels.rows * pixels.cell.1;
        RgbaImage::from_raw(width, height, rgba).map_or_else(|| DynamicImage::new_rgba8(0, 0), DynamicImage::ImageRgba8)
    }

    /// Size in pixels of an `image` sized image resized into `available` pixels.
    fn pixel_size(&self, image: (u32, u32), available: (u32, u32)) -> (u32, u32) {
        if image.0 == 0 || image.1 == 0 {
            return (0, 0);
        }
        let fits = image.0 <= available.0 && image.1 <= available.1;
        match self {
            Self::Crop(_) => (image.0.min(available.0), image.1.min(available.1)),
            Self::Fit(_) if fits => image,
            Self::Fit(_) | Self::Scale(_) => fit(image, available),
        }
    }
}

/// The largest size with the aspect ratio of `image` fitting `available`.
fn fit((iw, ih): (u32, u32), (aw, ah): (u32, u32)) -> (u32, u32) {
    if iw == 0 || ih == 0 || aw == 0 || ah == 0 {
        return (0, 0);
    }
    let (iw, ih, aw, ah) = (u64::from(iw), u64::from(ih), u64::from(aw), u64::from(ah));
    let (w, h) = if iw * ah >= ih * aw {
        // limited by the width
        (aw, ((ih * aw + iw / 2) / iw).clamp(1, ah))
    } else {
        (((iw * ah + ih / 2) / ih).clamp(1, aw), ah)
    };
    (w as u32, h as u32)
}

/// Number of `cell` sized cells covering `pixels`.
fn cells(pixels: u32, cell: u32) -> u16 {
    pixels.div_ceil(cell).min(u32::from(u16::MAX)) as u16
}

/// Pixels of `available` cells, at most [`MAX_TILES`] per axis.
fn available_pixels(available: Size, cell: (u32, u32)) -> (u32, u32) {
    let tiles = |n: u16| u32::from(n).min(MAX_TILES);
    (tiles(available.width).saturating_mul(cell.0), tiles(available.height).saturating_mul(cell.1))
}

/// Premultiplies alpha in place.
fn premultiply(rgba: &mut [u8]) {
    for px in rgba.chunks_exact_mut(4) {
        let a = u32::from(px[3]);
        if a != 255 {
            for c in &mut px[..3] {
                *c = ((u32::from(*c) * a + 127) / 255) as u8;
            }
        }
    }
}

/// Resizes `image` into `available` cells and lays it out as premultiplied tiles.
fn encode(
    image: &DynamicImage,
    font_size: FontSize,
    resize: &Resize,
    available: Size,
    background: Option<Rgba<u8>>,
) -> Pixels {
    let cell = font_size.pixels();
    let natural = image.dimensions();
    let (w, h) = resize.pixel_size(natural, available_pixels(available, cell));
    let (cols, rows) = (w.div_ceil(cell.0), h.div_ceil(cell.1));
    let width = (cols * cell.0) as usize;
    let mut rgba = vec![0u8; width * (rows * cell.1) as usize * 4];

    let background = background.map(|Rgba(mut bg)| {
        premultiply(&mut bg);
        bg
    });
    if let Some(bg) = background {
        for px in rgba.chunks_exact_mut(4) {
            px.copy_from_slice(&bg);
        }
    }
    if w == 0 || h == 0 {
        return Pixels { cell, cols, rows, rgba: rgba.into() };
    }

    let source = match resize {
        Resize::Crop(options) => {
            let options = options.unwrap_or_default();
            let x = if options.clip_left { natural.0 - w } else { 0 };
            let y = if options.clip_top { natural.1 - h } else { 0 };
            let mut source = image.crop_imm(x, y, w, h).into_rgba8();
            premultiply(&mut source);
            source
        }
        Resize::Fit(filter) | Resize::Scale(filter) => {
            let mut source = image.to_rgba8();
            premultiply(&mut source);
            if (w, h) != natural {
                source = imageops::resize(&source, w, h, filter.unwrap_or(DEFAULT_FILTER));
                // filters with negative lobes can overshoot the alpha
                for px in source.chunks_exact_mut(4) {
                    let a = px[3];
                    for c in &mut px[..3] {
                        *c = (*c).min(a);
                    }
                }
            }
            source
        }
    };

    let row_bytes = w as usize * 4;
    for (y, src) in source.chunks_exact(row_bytes).enumerate().take(h as usize) {
        let dst = &mut rgba[y * width * 4..y * width * 4 + row_bytes];
        match background {
            None => dst.copy_from_slice(src),
            Some(_) => {
                // source over the background, both premultiplied
                for (d, s) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                    let inv = 255 - u32::from(s[3]);
                    for c in 0..4 {
                        d[c] = (u32::from(s[c]) + (u32::from(d[c]) * inv + 127) / 255).min(255) as u8;
                    }
                }
            }
        }
    }
    Pixels { cell, cols, rows, rgba: rgba.into() }
}

/// An image resized for a fixed size, shown by an [`Image`].
///
/// Clones are cheap and share the image. Its pixels stay registered with
/// the renderers until the last clone is dropped.
#[derive(Clone)]
pub struct Protocol {
    data: Arc<ImageData>,
}

impl std::fmt::Debug for Protocol {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Protocol").field("id", &self.data.id).field("size", &self.size()).finish()
    }
}

impl Protocol {
    fn new(pixels: Pixels, release: bool) -> Self {
        Self { data: images::register(pixels, release) }
    }

    /// Size of the image in cells.
    pub fn size(&self) -> Size {
        let clamp = |v: u32| v.min(u32::from(u16::MAX)) as u16;
        Size::new(clamp(self.data.cols), clamp(self.data.rows))
    }

    /// Whether a window needed the pixels after they were released (see
    /// [`Picker::set_release_after_upload`]): make a new protocol.
    pub fn is_lost(&self) -> bool {
        self.data.is_lost()
    }

    /// Always `None`: an image that doesn't fit is clipped, never left out.
    /// Kept for compatibility with ratatui-image, where some protocols
    /// can't show part of an image.
    pub fn needs_placeholder(&self, _area: Rect) -> Option<Rect> {
        None
    }

    /// Writes the placeholder cells of the tiles that fit `area`.
    fn render(&self, area: Rect, buf: &mut Buffer) {
        let size = self.size();
        let area = area.intersection(buf.area);
        let fg = placeholder::id_color(self.data.id);
        let mut symbol = [0; SYMBOL_LEN];
        for row in 0..area.height.min(size.height) {
            for col in 0..area.width.min(size.width) {
                if let Some(cell) = buf.cell_mut(Position::new(area.x + col, area.y + row)) {
                    cell.reset();
                    cell.set_symbol(placeholder::encode(u32::from(row), u32::from(col), &mut symbol)).set_fg(fg);
                }
            }
        }
    }
}

/// Shows a [`Protocol`] at the top left of the area.
///
/// ```
/// use raclettui::widgets::image::{DynamicImage, FontSize, Image, Picker, Resize};
/// use ratatui::{buffer::Buffer, layout::{Rect, Size}, widgets::Widget};
///
/// let picker = Picker::from_fontsize(FontSize::new(8, 16));
/// let protocol = picker.new_protocol(DynamicImage::new_rgba8(32, 32), Size::new(10, 10), Resize::Fit(None))?;
/// assert_eq!(protocol.size(), Size::new(4, 2));
///
/// let area = Rect::new(0, 0, 10, 10);
/// let mut buffer = Buffer::empty(area);
/// Image::new(&protocol).render(area, &mut buffer);
/// # Ok::<(), raclettui::Error>(())
/// ```
#[derive(Debug, Clone, Copy)]
pub struct Image<'a> {
    image: &'a Protocol,
    allow_clipping: bool,
}

impl<'a> Image<'a> {
    /// Shows `image`.
    pub fn new(image: &'a Protocol) -> Self {
        Self { image, allow_clipping: false }
    }

    /// Show the part of the image that fits when the area is too small.
    /// By default nothing is drawn then.
    pub fn allow_clipping(mut self, allow: bool) -> Self {
        self.allow_clipping = allow;
        self
    }
}

impl Widget for Image<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let size = self.image.size();
        if area.is_empty() || (!self.allow_clipping && (size.width > area.width || size.height > area.height)) {
            return;
        }
        self.image.render(area, buf);
    }
}

/// What a [`StatefulProtocol`] was last encoded for: the resize mode, the
/// size in pixels it gives, the cell size and the background.
type EncodeKey = (Resize, (u32, u32), FontSize, Option<Rgba<u8>>);

/// An image resized to the area it is rendered in, the state of a
/// [`StatefulImage`].
///
/// It is only resized again when the result would change: growing the
/// area of an image that already fits with [`Resize::Fit`] costs nothing.
/// Clones are cheap and share the source image.
pub struct StatefulProtocol {
    source: Arc<DynamicImage>,
    font_size: FontSize,
    background_color: Option<Rgba<u8>>,
    protocol: Option<(Protocol, EncodeKey)>,
    last_encoding_result: Option<Result<(), Error>>,
}

impl Clone for StatefulProtocol {
    fn clone(&self) -> Self {
        Self {
            source: self.source.clone(),
            font_size: self.font_size,
            background_color: self.background_color,
            protocol: self.protocol.clone(),
            last_encoding_result: None,
        }
    }
}

impl std::fmt::Debug for StatefulProtocol {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StatefulProtocol")
            .field("source", &self.source.dimensions())
            .field("font_size", &self.font_size)
            .field("protocol", &self.protocol.as_ref().map(|(p, _)| p))
            .finish_non_exhaustive()
    }
}

impl StatefulProtocol {
    /// A protocol for `image` in cells of `font_size` pixels. Usually made
    /// with [`Picker::new_resize_protocol`].
    pub fn new(image: DynamicImage, font_size: FontSize, background_color: Option<Rgba<u8>>) -> Self {
        Self { source: Arc::new(image), font_size, background_color, protocol: None, last_encoding_result: None }
    }

    /// The source image.
    pub fn image(&self) -> &DynamicImage {
        &self.source
    }

    /// Size of the cells the image is made for.
    pub fn font_size(&self) -> FontSize {
        self.font_size
    }

    /// Changes the cell size, e.g. after the output scale changed. The image
    /// is resized on the next render.
    pub fn set_font_size(&mut self, font_size: FontSize) {
        self.font_size = font_size;
    }

    /// See [`Picker::set_background_color`].
    pub fn background_color(&self) -> Option<Rgba<u8>> {
        self.background_color
    }

    /// Size in cells the image takes in `size` cells with `resize`.
    pub fn size_for(&self, resize: Resize, size: Size) -> Size {
        resize.size_for(&self.source, self.font_size, size)
    }

    /// The result of the last resize, taken.
    pub fn last_encoding_result(&mut self) -> Option<Result<(), Error>> {
        self.last_encoding_result.take()
    }

    fn key(&self, resize: &Resize, size: Size) -> EncodeKey {
        let pixels = resize.pixel_size(self.source.dimensions(), available_pixels(size, self.font_size.pixels()));
        (*resize, pixels, self.font_size, self.background_color)
    }
}

/// Resizing, encoding and rendering of the state of a [`StatefulImage`].
pub trait ResizeEncodeRender {
    /// Resizes the image to fit `size` cells with `resize`.
    fn resize_encode(&mut self, resize: &Resize, size: Size);

    /// Shows the image as last resized in `area`, clipped to it.
    fn render(&mut self, area: Rect, buf: &mut Buffer);

    /// The size to resize to, if the image must be resized to be shown in
    /// `size` cells with `resize`.
    fn needs_resize(&self, resize: &Resize, size: Size) -> Option<Size>;

    /// Resizes if needed, then renders.
    fn resize_encode_render(&mut self, resize: &Resize, area: Rect, buf: &mut Buffer) {
        if let Some(size) = self.needs_resize(resize, area.as_size()) {
            self.resize_encode(resize, size);
        }
        self.render(area, buf);
    }
}

impl ResizeEncodeRender for StatefulProtocol {
    fn resize_encode(&mut self, resize: &Resize, size: Size) {
        let key = self.key(resize, size);
        let pixels = encode(&self.source, self.font_size, resize, size, self.background_color);
        self.protocol = Some((Protocol::new(pixels, false), key));
        self.last_encoding_result = Some(Ok(()));
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer) {
        if let Some((protocol, _)) = &self.protocol {
            protocol.render(area, buf);
        }
    }

    fn needs_resize(&self, resize: &Resize, size: Size) -> Option<Size> {
        let key = self.key(resize, size);
        match &self.protocol {
            Some((_, current)) if *current == key => None,
            _ => Some(size),
        }
    }
}

/// Shows an image resized to the area it is rendered in.
///
/// The state is a [`StatefulProtocol`], or a [`thread::ThreadProtocol`] to
/// resize on another thread.
///
/// ```
/// use raclettui::widgets::image::{DynamicImage, FontSize, Picker, Resize, StatefulImage};
/// use ratatui::{buffer::Buffer, layout::Rect, widgets::StatefulWidget};
///
/// let picker = Picker::from_fontsize(FontSize::new(8, 16));
/// let mut state = picker.new_resize_protocol(DynamicImage::new_rgba8(640, 480));
/// let area = Rect::new(0, 0, 20, 10);
/// let mut buffer = Buffer::empty(area);
/// StatefulImage::default().resize(Resize::Fit(None)).render(area, &mut buffer, &mut state);
/// ```
#[derive(Debug)]
pub struct StatefulImage<T: ResizeEncodeRender = StatefulProtocol> {
    resize: Resize,
    state: PhantomData<T>,
}

impl<T: ResizeEncodeRender> Clone for StatefulImage<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T: ResizeEncodeRender> Copy for StatefulImage<T> {}

impl<T: ResizeEncodeRender> Default for StatefulImage<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: ResizeEncodeRender> StatefulImage<T> {
    /// Shows the image with [`Resize::Fit`].
    pub const fn new() -> Self {
        Self { resize: Resize::Fit(None), state: PhantomData }
    }

    /// How the image is fitted into the area.
    pub const fn resize(mut self, resize: Resize) -> Self {
        self.resize = resize;
        self
    }
}

impl<T: ResizeEncodeRender> StatefulWidget for StatefulImage<T> {
    type State = T;

    fn render(self, area: Rect, buf: &mut Buffer, state: &mut T) {
        if area.is_empty() {
            return;
        }
        state.resize_encode_render(&self.resize, area, buf);
    }
}

pub mod thread {
    //! Resizing images on a worker thread.
    //!
    //! [`ThreadProtocol`] is the state of a [`StatefulImage`](super::StatefulImage) that doesn't
    //! resize while rendering. When a resize is needed it sends a
    //! [`ResizeRequest`] to a worker and keeps showing the previous image;
    //! the worker calls [`ResizeRequest::perform`] and sends the
    //! [`ResizeResponse`] back to the UI thread, which passes it to
    //! [`ThreadProtocol::update_resize_protocol`] and redraws.
    //!
    //! ```no_run
    //! use std::sync::mpsc;
    //! use raclettui::widgets::image::{DynamicImage, FontSize, Picker};
    //! use raclettui::widgets::image::thread::{ResizeRequest, ThreadProtocol};
    //!
    //! let picker = Picker::from_fontsize(FontSize::new(8, 16));
    //! let (to_worker, requests) = mpsc::channel::<ResizeRequest>();
    //! let (to_ui, responses) = mpsc::channel();
    //! std::thread::spawn(move || {
    //!     for request in requests {
    //!         if let Ok(response) = request.perform() {
    //!             let _ = to_ui.send(response);
    //!         }
    //!     }
    //! });
    //! let mut state = ThreadProtocol::new(to_worker, Some(picker.new_resize_protocol(DynamicImage::new_rgb8(4000, 3000))));
    //! // in the event loop: render `StatefulImage::<ThreadProtocol>::default()` with `state`, and
    //! while let Ok(response) = responses.try_recv() {
    //!     state.update_resize_protocol(response);
    //! }
    //! ```

    use std::sync::mpsc::Sender;

    use ratatui_core::buffer::Buffer;
    use ratatui_core::layout::{Rect, Size};

    use super::{EncodeKey, Resize, ResizeEncodeRender, StatefulProtocol};
    use crate::Error;

    /// A resize to perform on a worker thread.
    #[derive(Debug)]
    pub struct ResizeRequest {
        protocol: StatefulProtocol,
        resize: Resize,
        size: Size,
        id: u64,
    }

    impl ResizeRequest {
        /// Resizes the image. Call this on the worker thread.
        pub fn perform(mut self) -> Result<ResizeResponse, Error> {
            self.protocol.resize_encode(&self.resize, self.size);
            if let Some(Err(e)) = self.protocol.last_encoding_result() {
                return Err(e);
            }
            Ok(ResizeResponse { protocol: self.protocol, id: self.id })
        }
    }

    /// A finished resize, for [`ThreadProtocol::update_resize_protocol`].
    #[derive(Debug)]
    pub struct ResizeResponse {
        protocol: StatefulProtocol,
        id: u64,
    }

    /// The state of a [`StatefulImage`](super::StatefulImage) resizing on a
    /// worker thread. See the [module docs](self).
    #[derive(Debug)]
    pub struct ThreadProtocol {
        tx: Sender<ResizeRequest>,
        inner: Option<StatefulProtocol>,
        /// Incremented with every request and protocol change, so stale
        /// responses are dropped.
        id: u64,
        /// What the request in flight is for.
        pending: Option<EncodeKey>,
    }

    impl ThreadProtocol {
        /// Sends resize requests to `tx`. Shows nothing while `inner` is `None`.
        pub fn new(tx: Sender<ResizeRequest>, inner: Option<StatefulProtocol>) -> Self {
            Self { tx, inner, id: 0, pending: None }
        }

        /// Shows another image.
        pub fn replace_protocol(&mut self, inner: StatefulProtocol) {
            self.inner = Some(inner);
            self.id += 1;
            self.pending = None;
        }

        /// The protocol shown.
        pub fn protocol(&self) -> Option<&StatefulProtocol> {
            self.inner.as_ref()
        }

        /// The protocol shown, e.g. to change its font size.
        pub fn protocol_mut(&mut self) -> Option<&mut StatefulProtocol> {
            self.inner.as_mut()
        }

        /// Takes a finished resize. Returns `false` if it is stale (the
        /// protocol was replaced or resized again since), `true` if the
        /// image changed and should be redrawn.
        pub fn update_resize_protocol(&mut self, completed: ResizeResponse) -> bool {
            if completed.id != self.id {
                return false;
            }
            self.inner = Some(completed.protocol);
            self.pending = None;
            true
        }

        /// Size in cells the image takes in `size` cells with `resize`.
        pub fn size_for(&self, resize: Resize, size: Size) -> Option<Size> {
            Some(self.inner.as_ref()?.size_for(resize, size))
        }
    }

    impl ResizeEncodeRender for ThreadProtocol {
        fn resize_encode(&mut self, resize: &Resize, size: Size) {
            let Some(inner) = &mut self.inner else {
                return;
            };
            self.id += 1;
            let request = ResizeRequest { protocol: inner.clone(), resize: *resize, size, id: self.id };
            self.pending = Some(inner.key(resize, size));
            if let Err(e) = self.tx.send(request) {
                // no worker: resize here
                self.pending = None;
                let request = e.0;
                inner.resize_encode(&request.resize, request.size);
            }
        }

        fn render(&mut self, area: Rect, buf: &mut Buffer) {
            if let Some(inner) = &mut self.inner {
                inner.render(area, buf);
            }
        }

        fn needs_resize(&self, resize: &Resize, size: Size) -> Option<Size> {
            let inner = self.inner.as_ref()?;
            if self.pending.as_ref().is_some_and(|pending| *pending == inner.key(resize, size)) {
                return None;
            }
            inner.needs_resize(resize, size)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::placeholder::{color_id, decode};

    const FONT: FontSize = FontSize::new(8, 16);

    fn solid(w: u32, h: u32, px: [u8; 4]) -> DynamicImage {
        DynamicImage::ImageRgba8(RgbaImage::from_pixel(w, h, Rgba(px)))
    }

    /// `(row, col, id)` of every placeholder cell of `buf`.
    fn placeholders(buf: &Buffer) -> Vec<(u16, u16, u32, (u32, u32))> {
        let area = buf.area;
        let mut found = Vec::new();
        for y in area.top()..area.bottom() {
            for x in area.left()..area.right() {
                let cell = &buf[(x, y)];
                if let Some(tile) = decode(cell.symbol()) {
                    found.push((x, y, color_id(cell.fg).unwrap(), tile));
                }
            }
        }
        found
    }

    #[test]
    fn fit_keeps_small_images_and_shrinks_large_ones() {
        let fit = Resize::Fit(None);
        assert_eq!(fit.pixel_size((30, 20), (80, 160)), (30, 20));
        assert_eq!(fit.pixel_size((160, 80), (80, 160)), (80, 40));
        assert_eq!(fit.pixel_size((100, 1000), (80, 160)), (16, 160));
        assert_eq!(fit.pixel_size((10000, 1), (80, 160)), (80, 1));
        assert_eq!(fit.pixel_size((0, 10), (80, 160)), (0, 0));
        assert_eq!(fit.pixel_size((10, 10), (0, 0)), (0, 0));
        assert_eq!(fit.size_for(&solid(30, 20, [0; 4]), FONT, Size::new(10, 10)), Size::new(4, 2));
    }

    #[test]
    fn scale_enlarges() {
        let scale = Resize::Scale(None);
        assert_eq!(scale.pixel_size((30, 20), (90, 160)), (90, 60));
        assert_eq!(scale.size_for(&solid(30, 20, [0; 4]), FONT, Size::new(10, 10)), Size::new(10, 4));
    }

    #[test]
    fn crop_clips_the_chosen_sides() {
        let mut image = RgbaImage::new(4, 4);
        for (x, y, px) in image.enumerate_pixels_mut() {
            *px = Rgba([x as u8 * 10, y as u8 * 10, 0, 255]);
        }
        let image = DynamicImage::ImageRgba8(image);
        let font = FontSize::new(2, 2);
        let size = Size::new(1, 1);
        let top_left = Resize::Crop(None).resize(&image, font, size, None);
        assert_eq!(top_left.get_pixel(0, 0), Rgba([0, 0, 0, 255]));
        let options = CropOptions { clip_top: true, clip_left: true };
        let bottom_right = Resize::Crop(Some(options)).resize(&image, font, size, None);
        assert_eq!(bottom_right.dimensions(), (2, 2));
        assert_eq!(bottom_right.get_pixel(0, 0), Rgba([20, 20, 0, 255]));
        assert_eq!(bottom_right.get_pixel(1, 1), Rgba([30, 30, 0, 255]));
    }

    #[test]
    fn padding_and_background() {
        let image = solid(3, 5, [255, 0, 0, 128]);
        let padded = Resize::Fit(None).resize(&image, FONT, Size::new(4, 4), None);
        assert_eq!(padded.dimensions(), (8, 16));
        assert_eq!(padded.get_pixel(7, 15), Rgba([0, 0, 0, 0]));
        let px = padded.get_pixel(0, 0);
        assert_eq!(px[3], 128);
        assert!(px[0] >= 254 && px[1] == 0);

        let flat = Resize::Fit(None).resize(&image, FONT, Size::new(4, 4), Some(Rgba([0, 0, 255, 255])));
        assert_eq!(flat.get_pixel(7, 15), Rgba([0, 0, 255, 255]));
        let px = flat.get_pixel(0, 0);
        assert_eq!(px[3], 255);
        assert!(px[0].abs_diff(128) <= 1 && px[2].abs_diff(127) <= 1, "{px:?}");
    }

    #[test]
    fn downscaling_doesnt_darken_transparent_edges() {
        // white pixels next to transparent black ones: straight alpha
        // filtering would mix in black
        let mut image = RgbaImage::new(64, 64);
        for (x, _, px) in image.enumerate_pixels_mut() {
            *px = if x < 32 { Rgba([255, 255, 255, 255]) } else { Rgba([0, 0, 0, 0]) };
        }
        let small = Resize::Fit(Some(FilterType::Triangle)).resize(&DynamicImage::ImageRgba8(image), FontSize::new(1, 1), Size::new(16, 16), None);
        for px in small.as_rgba8().unwrap().pixels().filter(|px| px[3] > 8) {
            assert!(px[0] >= 250, "{px:?}");
        }
    }

    #[test]
    fn image_renders_at_any_size() {
        let picker = Picker::from_fontsize(FONT);
        let protocol = picker.new_protocol(solid(40, 48, [1, 2, 3, 255]), Size::new(10, 10), Resize::Fit(None)).unwrap();
        assert_eq!(protocol.size(), Size::new(5, 3));
        let id = protocol.data.id;
        for (w, h) in [(0, 0), (1, 1), (0, 5), (3, 2), (5, 3), (20, 20)] {
            for offset in [0, 3] {
                for clip in [false, true] {
                    let area = Rect::new(offset, offset, w, h);
                    let mut buf = Buffer::empty(Rect::new(0, 0, 12, 12));
                    Image::new(&protocol).allow_clipping(clip).render(area, &mut buf);
                    let cells = placeholders(&buf);
                    let fits = w >= 5 && h >= 3;
                    let expected = if fits || clip { usize::from(w.min(5)) * usize::from(h.min(3)) } else { 0 };
                    let expected = if offset + w > 12 || offset + h > 12 {
                        cells.len() // clipped to the buffer, checked below
                    } else {
                        expected
                    };
                    assert_eq!(cells.len(), expected, "{area:?} clip {clip}");
                    for (x, y, cell_id, (row, col)) in cells {
                        assert_eq!(cell_id, id);
                        assert_eq!((u32::from(x - offset), u32::from(y - offset)), (col, row));
                        assert!(row < 3 && col < 5);
                    }
                }
            }
        }
        // areas reaching outside the buffer
        let mut buf = Buffer::empty(Rect::new(0, 0, 4, 2));
        Image::new(&protocol).allow_clipping(true).render(Rect::new(2, 1, 10, 10), &mut buf);
        assert_eq!(placeholders(&buf).len(), 2);
    }

    #[test]
    fn stateful_image_resizes_only_when_needed() {
        let picker = Picker::from_fontsize(FONT);
        let mut state = picker.new_resize_protocol(solid(40, 48, [9, 9, 9, 255]));
        let image = StatefulImage::<StatefulProtocol>::default();
        for (w, h) in [(0, 0), (1, 1), (2, 1), (10, 10)] {
            let area = Rect::new(0, 0, w, h);
            let mut buf = Buffer::empty(Rect::new(0, 0, 10, 10));
            image.render(area, &mut buf, &mut state);
            assert_eq!(placeholders(&buf).len(), usize::from(w.min(5)) * usize::from(h.min(3)));
        }
        let id = state.protocol.as_ref().unwrap().0.data.id;
        // the image fits both areas: nothing to do
        assert_eq!(state.needs_resize(&Resize::Fit(None), Size::new(40, 40)), None);
        let mut buf = Buffer::empty(Rect::new(0, 0, 40, 40));
        image.render(buf.area, &mut buf, &mut state);
        assert_eq!(state.protocol.as_ref().unwrap().0.data.id, id);
        // a new cell size does
        state.set_font_size(FontSize::new(4, 8));
        assert!(state.needs_resize(&Resize::Fit(None), Size::new(40, 40)).is_some());
        image.render(buf.area, &mut buf, &mut state);
        assert_eq!(state.protocol.as_ref().unwrap().0.size(), Size::new(10, 6));
        assert!(matches!(state.last_encoding_result(), Some(Ok(()))));
    }

    #[test]
    fn dropped_protocols_are_unregistered() {
        let picker = Picker::from_fontsize(FONT);
        let protocol = picker.new_protocol(solid(8, 16, [0; 4]), Size::new(1, 1), Resize::Fit(None)).unwrap();
        let id = protocol.data.id;
        let clone = protocol.clone();
        drop(protocol);
        assert!(images::get(id).is_some());
        drop(clone);
        assert!(images::get(id).is_none());
    }

    #[test]
    fn thread_protocol() {
        let picker = Picker::from_fontsize(FONT);
        let (tx, rx) = std::sync::mpsc::channel();
        let mut state = thread::ThreadProtocol::new(tx, Some(picker.new_resize_protocol(solid(40, 48, [0; 4]))));
        let image = StatefulImage::<thread::ThreadProtocol>::default();
        let area = Rect::new(0, 0, 10, 10);
        let mut buf = Buffer::empty(area);
        image.render(area, &mut buf, &mut state);
        // nothing to show yet, one request in flight, and no second one
        assert!(placeholders(&buf).is_empty());
        image.render(area, &mut buf, &mut state);
        let request = rx.try_recv().unwrap();
        assert!(rx.try_recv().is_err());

        let response = request.perform().unwrap();
        assert!(state.update_resize_protocol(response));
        image.render(area, &mut buf, &mut state);
        assert_eq!(placeholders(&buf).len(), 15);
        assert!(rx.try_recv().is_err());

        // a stale response is dropped
        image.render(Rect::new(0, 0, 2, 2), &mut buf, &mut state);
        let stale = rx.try_recv().unwrap().perform().unwrap();
        state.replace_protocol(picker.new_resize_protocol(solid(8, 8, [0; 4])));
        assert!(!state.update_resize_protocol(stale));

        // without a worker the resize happens inline
        drop(rx);
        let mut buf = Buffer::empty(area);
        image.render(area, &mut buf, &mut state);
        assert_eq!(placeholders(&buf).len(), 1);
    }
}
