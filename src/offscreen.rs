//! Rendering ratatui buffers to images, without a compositor.
//!
//! [`Offscreen`] draws a ratatui [`Buffer`] with the same renderer as
//! [`WgpuWindow`](crate::WgpuWindow) into a GPU texture and reads it back,
//! for thumbnails, previews, screenshots of a UI and snapshot tests.
//!
//! ```no_run
//! use raclettui::{WindowBuilder, offscreen::Offscreen};
//! use ratatui::{buffer::Buffer, layout::Rect, widgets::{Block, Widget}};
//!
//! let mut offscreen = Offscreen::new(&WindowBuilder::new().set_font_size(16.0))?;
//! let area = Rect::new(0, 0, 40, 10);
//! let mut buffer = Buffer::empty(area);
//! Block::bordered().title(" hello ").render(area, &mut buffer);
//! offscreen.render(&buffer)?.save_png("hello.png")?;
//! # Ok::<(), raclettui::Error>(())
//! ```

use ratatui_core::buffer::Buffer;

use crate::Error;
use crate::WindowBuilder;
use crate::colors::cell_colors;
use crate::render::GridRenderer;
use crate::window::{Gpu, draw_pass};

/// Texture format rendered to: sRGB encoded values with premultiplied
/// alpha, like the windows.
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// An RGBA image with straight (not premultiplied) alpha, row by row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// `width * height * 4` bytes: red, green, blue, alpha.
    pub rgba: Vec<u8>,
}

impl Image {
    /// The pixel at `(x, y)` as `[r, g, b, a]`.
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * self.width + x) * 4) as usize;
        [self.rgba[i], self.rgba[i + 1], self.rgba[i + 2], self.rgba[i + 3]]
    }

    /// Encodes the image as a PNG file (uncompressed).
    pub fn to_png(&self) -> Vec<u8> {
        encode_png(self.width, self.height, &self.rgba)
    }

    /// Writes the image as a PNG file.
    pub fn save_png(&self, path: impl AsRef<std::path::Path>) -> Result<(), Error> {
        std::fs::write(path, self.to_png()).map_err(Error::IoError)
    }
}

/// Renders ratatui buffers into [`Image`]s on the GPU, without a window.
///
/// The font, font size and alpha settings come from the [`WindowBuilder`]
/// it is created with; the layer shell settings are ignored. Each cell is
/// [`cell_size`](Self::cell_size) pixels, so an image is the buffer size
/// times the cell size.
pub struct Offscreen {
    gpu: Gpu,
    renderer: GridRenderer,
    clear_color: wgpu::Color,
    target: Option<(wgpu::Texture, wgpu::TextureView)>,
}

impl std::fmt::Debug for Offscreen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Offscreen").field("cell_size", &self.cell_size()).finish_non_exhaustive()
    }
}

impl Offscreen {
    /// Sets up a GPU device and loads the font. Fails without a usable GPU.
    pub fn new(builder: &WindowBuilder) -> Result<Self, Error> {
        let gpu = Gpu::new(Gpu::instance(), None)?;
        let renderer = GridRenderer::new(&gpu.device, &gpu.queue, FORMAT, 1, 1, builder)?;
        let (r, g, b, a) = cell_colors(&Default::default()).1.set_alpha(builder.bg_alpha).to_rgba();
        let a = f64::from(a) / 255.0;
        let clear_color = wgpu::Color {
            r: f64::from(r) / 255.0 * a,
            g: f64::from(g) / 255.0 * a,
            b: f64::from(b) / 255.0 * a,
            a,
        };
        Ok(Self { gpu, renderer, clear_color, target: None })
    }

    /// Size of a cell in pixels.
    pub fn cell_size(&self) -> (u32, u32) {
        self.renderer.cell_size()
    }

    /// A [`Picker`](crate::widgets::image::Picker) making images for these cells.
    #[cfg(feature = "image")]
    #[cfg_attr(docsrs, doc(cfg(feature = "image")))]
    pub fn picker(&self) -> crate::widgets::image::Picker {
        crate::widgets::image::Picker::from_fontsize(self.cell_size().into())
    }

    /// Number of `(columns, rows)` that fit in `width * height` pixels.
    pub fn grid_size(&self, width: u32, height: u32) -> (u16, u16) {
        let (cw, ch) = self.cell_size();
        ((width / cw.max(1)).min(u32::from(u16::MAX)) as u16, (height / ch.max(1)).min(u32::from(u16::MAX)) as u16)
    }

    /// Renders `buffer` into an image of its size in cells times the cell size.
    pub fn render(&mut self, buffer: &Buffer) -> Result<Image, Error> {
        let (cw, ch) = self.cell_size();
        let width = (u32::from(buffer.area.width) * cw).max(1);
        let height = (u32::from(buffer.area.height) * ch).max(1);
        let device = &self.gpu.device;

        let resized = self.target.as_ref().is_none_or(|(t, _)| (t.width(), t.height()) != (width, height));
        if resized {
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("Offscreen Target"),
                size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            self.target = Some((texture, view));
            self.renderer.resize(width, height);
        }
        self.renderer.clear();
        let area = buffer.area;
        for y in 0..area.height {
            for x in 0..area.width {
                let cell = &buffer[(area.x + x, area.y + y)];
                if !crate::backend::skipped(cell) {
                    self.renderer.set_ratatui_cell(u32::from(x), u32::from(y), cell)?;
                }
            }
        }
        self.renderer.prepare();

        let (texture, view) = self.target.as_ref().ok_or(Error::WgpuWindowError)?;
        // rows of a texture copy are aligned to 256 bytes
        let stride = (width * 4).div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Offscreen Readback"),
            size: u64::from(stride * height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("Offscreen") });
        draw_pass(&mut encoder, view, true, self.clear_color, &mut self.renderer);
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(stride), rows_per_image: None },
            },
            texture.size(),
        );
        self.gpu.queue.submit(std::iter::once(encoder.finish()));

        let (tx, rx) = std::sync::mpsc::channel();
        readback.slice(..).map_async(wgpu::MapMode::Read, move |result| {
            let _ = tx.send(result);
        });
        device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|e| Error::IoError(std::io::Error::other(e)))?;
        rx.recv()
            .map_err(|e| Error::IoError(std::io::Error::other(e)))?
            .map_err(|e| Error::IoError(std::io::Error::other(e)))?;

        let data = readback.slice(..).get_mapped_range();
        let mut rgba = Vec::with_capacity((width * height * 4) as usize);
        for row in data.chunks_exact(stride as usize).take(height as usize) {
            for px in row[..(width * 4) as usize].chunks_exact(4) {
                // un-premultiply
                let a = px[3];
                if a == 0 {
                    rgba.extend_from_slice(&[0, 0, 0, 0]);
                } else {
                    let un = |c: u8| ((u32::from(c) * 255 + u32::from(a) / 2) / u32::from(a)).min(255) as u8;
                    rgba.extend_from_slice(&[un(px[0]), un(px[1]), un(px[2]), a]);
                }
            }
        }
        drop(data);
        readback.unmap();
        Ok(Image { width, height, rgba })
    }
}

/// Minimal PNG encoder with stored (uncompressed) deflate blocks.
pub(crate) fn encode_png(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    fn crc32(data: &[u8]) -> u32 {
        let mut crc = !0u32;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if crc & 1 != 0 { 0xEDB8_8320 ^ (crc >> 1) } else { crc >> 1 };
            }
        }
        !crc
    }
    fn chunk(out: &mut Vec<u8>, kind: &[u8], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let start = out.len();
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        let crc = crc32(&out[start..]);
        out.extend_from_slice(&crc.to_be_bytes());
    }
    let mut raw = Vec::with_capacity(rgba.len() + height as usize);
    for row in rgba.chunks_exact((width as usize * 4).max(1)) {
        raw.push(0);
        raw.extend_from_slice(row);
    }
    let mut zlib = vec![0x78, 0x01];
    if raw.is_empty() {
        zlib.extend_from_slice(&[1, 0, 0, 0xff, 0xff]);
    }
    for (i, block) in raw.chunks(65535).enumerate() {
        let last = (i + 1) * 65535 >= raw.len();
        zlib.push(u8::from(last));
        zlib.extend_from_slice(&(block.len() as u16).to_le_bytes());
        zlib.extend_from_slice(&(!(block.len() as u16)).to_le_bytes());
        zlib.extend_from_slice(block);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in &raw {
        a = (a + u32::from(byte)) % 65521;
        b = (b + a) % 65521;
    }
    zlib.extend_from_slice(&(b << 16 | a).to_be_bytes());

    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(&mut png, b"IHDR", &ihdr);
    chunk(&mut png, b"IDAT", &zlib);
    chunk(&mut png, b"IEND", &[]);
    png
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui_core::layout::Rect;
    use ratatui_core::style::Color;

    #[test]
    fn png_has_signature_and_chunks() {
        let png = encode_png(2, 1, &[255, 0, 0, 255, 0, 255, 0, 255]);
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(&png[12..16], b"IHDR");
        assert_eq!(&png[png.len() - 8..png.len() - 4], b"IEND");
    }

    /// Needs a GPU, skipped (passes) when there is none, e.g. in a build sandbox.
    #[test]
    fn renders_cell_colors() {
        let Ok(mut offscreen) = Offscreen::new(&WindowBuilder::new().set_font_size(14.0)) else {
            eprintln!("no gpu, skipping");
            return;
        };
        let (cw, ch) = offscreen.cell_size();
        let area = Rect::new(0, 0, 3, 2);
        let mut buffer = Buffer::empty(area);
        buffer[(1, 1)].set_bg(Color::Rgb(255, 0, 0));
        buffer[(0, 0)].set_bg(Color::Rgb(0, 0, 255));
        let image = offscreen.render(&buffer).unwrap();
        assert_eq!((image.width, image.height), (3 * cw, 2 * ch));
        assert_eq!(image.pixel(cw + cw / 2, ch + ch / 2), [255, 0, 0, 255]);
        assert_eq!(image.pixel(cw / 2, ch / 2), [0, 0, 255, 255]);
        // rendering again at another size works
        let image = offscreen.render(&Buffer::empty(Rect::new(0, 0, 5, 1))).unwrap();
        assert_eq!((image.width, image.height), (5 * cw, ch));
    }
}

/// Images through the whole pipeline: widget, placeholder cells, image
/// atlas and shader. Need a GPU, skipped (pass) when there is none.
#[cfg(all(test, feature = "image"))]
mod image_tests {
    use super::*;
    use crate::widgets::image::{DynamicImage, FontSize, Image as ImageWidget, Picker, Resize, Rgba};
    use ::image::RgbaImage;
    use ratatui_core::layout::{Rect, Size};
    use ratatui_core::style::Color;
    use ratatui_core::widgets::Widget;

    fn offscreen() -> Option<Offscreen> {
        let offscreen = Offscreen::new(&WindowBuilder::new().set_font_size(14.0)).ok();
        if offscreen.is_none() {
            eprintln!("no gpu, skipping");
        }
        offscreen
    }

    /// An opaque image full of detail: every pixel differs from its neighbours.
    fn noise(width: u32, height: u32, seed: u32) -> RgbaImage {
        RgbaImage::from_fn(width, height, |x, y| {
            let h = (x.wrapping_mul(73_856_093) ^ y.wrapping_mul(19_349_663) ^ seed.wrapping_mul(83_492_791))
                .wrapping_mul(2_654_435_761);
            Rgba([(h >> 24) as u8, (h >> 16) as u8, (h >> 8) as u8, 255])
        })
    }

    #[test]
    fn image_is_shown_pixel_for_pixel() {
        let Some(mut offscreen) = offscreen() else { return };
        let (cw, ch) = offscreen.cell_size();
        let picker = offscreen.picker();
        let source = noise(3 * cw, 2 * ch, 1);
        let protocol = picker
            .new_protocol(DynamicImage::ImageRgba8(source.clone()), Size::new(10, 10), Resize::Fit(None))
            .unwrap();
        assert_eq!(protocol.size(), Size::new(3, 2));

        let mut buffer = Buffer::empty(Rect::new(0, 0, 6, 4));
        ImageWidget::new(&protocol).render(Rect::new(1, 1, 5, 3), &mut buffer);
        let image = offscreen.render(&buffer).unwrap();
        for (x, y, px) in source.enumerate_pixels() {
            assert_eq!(image.pixel(cw + x, ch + y), px.0, "pixel {x},{y}");
        }
        // the cells around it are untouched
        let blank = offscreen.render(&Buffer::empty(Rect::new(0, 0, 1, 1))).unwrap().pixel(0, 0);
        assert_eq!(image.pixel(0, 0), blank);
        assert_eq!(image.pixel(4 * cw + 1, ch + 1), blank);
    }

    #[test]
    fn clipped_image_shows_the_right_tiles() {
        let Some(mut offscreen) = offscreen() else { return };
        let (cw, ch) = offscreen.cell_size();
        let source = noise(5 * cw, 3 * ch, 2);
        let protocol = offscreen
            .picker()
            .new_protocol(DynamicImage::ImageRgba8(source.clone()), Size::new(5, 3), Resize::Fit(None))
            .unwrap();
        let mut buffer = Buffer::empty(Rect::new(0, 0, 2, 2));
        ImageWidget::new(&protocol).allow_clipping(true).render(buffer.area, &mut buffer);
        let image = offscreen.render(&buffer).unwrap();
        for y in 0..2 * ch {
            for x in 0..2 * cw {
                assert_eq!(image.pixel(x, y), source.get_pixel(x, y).0);
            }
        }
    }

    #[test]
    fn transparency_shows_the_cell_background() {
        let Some(mut offscreen) = offscreen() else { return };
        let (cw, ch) = offscreen.cell_size();
        // left half transparent, right half half-transparent red
        let source = RgbaImage::from_fn(2 * cw, ch, |x, _| {
            if x < cw { Rgba([255, 255, 255, 0]) } else { Rgba([255, 0, 0, 128]) }
        });
        let protocol = offscreen
            .picker()
            .new_protocol(DynamicImage::ImageRgba8(source), Size::new(2, 1), Resize::Fit(None))
            .unwrap();
        let mut buffer = Buffer::empty(Rect::new(0, 0, 2, 1));
        ImageWidget::new(&protocol).render(buffer.area, &mut buffer);
        for x in 0..2 {
            buffer[(x, 0)].set_bg(Color::Rgb(0, 0, 255));
        }
        let image = offscreen.render(&buffer).unwrap();
        assert_eq!(image.pixel(cw / 2, ch / 2), [0, 0, 255, 255]);
        let [r, g, b, a] = image.pixel(cw + cw / 2, ch / 2);
        assert!(r.abs_diff(128) <= 1 && g == 0 && b.abs_diff(127) <= 1 && a == 255, "{:?}", [r, g, b, a]);
    }

    #[test]
    fn missing_images_show_the_background() {
        let Some(mut offscreen) = offscreen() else { return };
        let (cw, ch) = offscreen.cell_size();
        let protocol = offscreen
            .picker()
            .new_protocol(DynamicImage::ImageRgba8(noise(cw, ch, 3)), Size::new(1, 1), Resize::Fit(None))
            .unwrap();
        let mut buffer = Buffer::empty(Rect::new(0, 0, 1, 1));
        ImageWidget::new(&protocol).render(buffer.area, &mut buffer);
        buffer[(0, 0)].set_bg(Color::Rgb(0, 255, 0));
        drop(protocol);
        let image = offscreen.render(&buffer).unwrap();
        assert_eq!(image.pixel(cw / 2, ch / 2), [0, 255, 0, 255]);
    }

    #[test]
    fn full_atlas_evicts_tiles_not_on_screen() {
        let Some(mut offscreen) = offscreen() else { return };
        let (cw, ch) = offscreen.cell_size();
        // room for 8 tiles
        offscreen.renderer.image_atlas().limit(4, 2);
        let picker = offscreen.picker();
        let area = Rect::new(0, 0, 2, 2);
        let mut protocols = Vec::new();
        for seed in 0..4 {
            let source = noise(2 * cw, 2 * ch, 10 + seed);
            let protocol =
                picker.new_protocol(DynamicImage::ImageRgba8(source.clone()), area.as_size(), Resize::Fit(None)).unwrap();
            let mut buffer = Buffer::empty(area);
            ImageWidget::new(&protocol).render(area, &mut buffer);
            let image = offscreen.render(&buffer).unwrap();
            for (x, y, px) in source.enumerate_pixels() {
                assert_eq!(image.pixel(x, y), px.0, "image {seed} pixel {x},{y}");
            }
            // kept alive, so only eviction can free their tiles
            protocols.push(protocol);
        }
        assert!(offscreen.renderer.image_atlas_stats().1 > 0, "no eviction");

        // more tiles on screen than fit: the rest shows the background, no panic
        let protocol = picker
            .new_protocol(DynamicImage::ImageRgba8(noise(3 * cw, 3 * ch, 20)), Size::new(3, 3), Resize::Fit(None))
            .unwrap();
        let mut buffer = Buffer::empty(Rect::new(0, 0, 3, 3));
        ImageWidget::new(&protocol).render(buffer.area, &mut buffer);
        offscreen.render(&buffer).unwrap();
    }

    #[test]
    fn images_for_another_cell_size_are_resampled() {
        let Some(mut offscreen) = offscreen() else { return };
        let (cw, ch) = offscreen.cell_size();
        let picker = Picker::from_fontsize(FontSize::from((cw * 2, ch * 2)));
        let source = RgbaImage::from_pixel(4 * cw, 2 * ch, Rgba([10, 200, 30, 255]));
        let protocol = picker.new_protocol(DynamicImage::ImageRgba8(source), Size::new(2, 1), Resize::Fit(None)).unwrap();
        assert_eq!(protocol.size(), Size::new(2, 1));
        let mut buffer = Buffer::empty(Rect::new(0, 0, 2, 1));
        ImageWidget::new(&protocol).render(buffer.area, &mut buffer);
        let image = offscreen.render(&buffer).unwrap();
        for (x, y) in [(0, 0), (cw, ch - 1), (2 * cw - 1, ch / 2)] {
            assert_eq!(image.pixel(x, y), [10, 200, 30, 255]);
        }
    }

    #[test]
    fn released_images_keep_showing_where_uploaded() {
        let (Some(mut offscreen), Some(mut other)) = (offscreen(), offscreen()) else { return };
        let (cw, ch) = offscreen.cell_size();
        let source = noise(2 * cw, ch, 5);
        let mut picker = offscreen.picker();
        picker.set_release_after_upload(true);
        let protocol = picker.new_protocol(DynamicImage::ImageRgba8(source.clone()), Size::new(2, 1), Resize::Fit(None)).unwrap();
        let mut buffer = Buffer::empty(Rect::new(0, 0, 2, 1));
        ImageWidget::new(&protocol).render(buffer.area, &mut buffer);
        // uploaded, then the pixels go: the tiles stay in the atlas
        for _ in 0..2 {
            let image = offscreen.render(&buffer).unwrap();
            for (x, y, px) in source.enumerate_pixels() {
                assert_eq!(image.pixel(x, y), px.0);
            }
        }
        assert!(!protocol.is_lost());
        // another window needs the pixels: lost, so the app makes it again
        other.render(&buffer).unwrap();
        assert!(protocol.is_lost());
    }

    #[test]
    fn dropped_images_leave_the_atlas() {
        let Some(mut offscreen) = offscreen() else { return };
        let (cw, ch) = offscreen.cell_size();
        let protocol = offscreen
            .picker()
            .new_protocol(DynamicImage::ImageRgba8(noise(2 * cw, ch, 4)), Size::new(2, 1), Resize::Fit(None))
            .unwrap();
        let mut buffer = Buffer::empty(Rect::new(0, 0, 2, 1));
        ImageWidget::new(&protocol).render(buffer.area, &mut buffer);
        offscreen.render(&buffer).unwrap();
        assert_eq!(offscreen.renderer.image_atlas_stats().0, 2);
        drop(protocol);
        offscreen.render(&Buffer::empty(buffer.area)).unwrap();
        assert_eq!(offscreen.renderer.image_atlas_stats().0, 0);
    }
}
