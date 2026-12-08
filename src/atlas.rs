//! Glyph atlas with fixed size slots, like kitty's sprite map.
//!
//! In a monospace grid every glyph fits a cell, so the atlas is split into
//! cell sized slots: allocation is a counter, lookups are O(1) and nothing
//! fragments. A wide character takes two slots, one per cell it covers.
//! Coverage masks go into an `R8Unorm` texture (1 byte per pixel), color
//! glyphs into a separate RGBA texture that is only grown once one is used.
//!
//! Both textures grow by doubling their height. When they can't grow any
//! further the atlas is reset and the renderer re-resolves the visible cells.

use std::collections::HashMap;

use crate::font::{FontSet, FontStyle};

/// Bits of a packed glyph word used for the slot index.
pub(crate) const SLOT_MASK: u32 = (1 << 23) - 1;
/// The slot is in the color atlas.
pub(crate) const GLYPH_COLOR: u32 = 1 << 23;
/// Packed glyph word of a cell without a visible glyph.
pub(crate) const NO_GLYPH: u32 = 0;

/// Width of the atlas textures in pixels (fewer slots per row if a cell is
/// wider than 1/64th of this).
const ATLAS_WIDTH: u32 = 1024;
/// Upper bound of the atlas size, 2048 * 2048 is 4 MiB for masks.
const ATLAS_MAX: u32 = 2048;
/// Initial height of the mask atlas in slot rows.
const INITIAL_MASK_ROWS: u32 = 4;

/// Marks an ASCII fast path entry that was not resolved yet.
const UNRESOLVED: u32 = u32::MAX;

/// The atlas can't hold more glyphs, see [`GlyphAtlas::reset`].
#[derive(Debug)]
pub(crate) struct AtlasFull;

struct AtlasTexture {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    format: wgpu::TextureFormat,
    bytes_per_pixel: u32,
    /// Height in slot rows.
    rows: u32,
    max_rows: u32,
    /// Next free slot.
    next: u32,
}

impl AtlasTexture {
    fn new(device: &wgpu::Device, format: wgpu::TextureFormat, width: u32, cell_h: u32, rows: u32, max_rows: u32) -> Self {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Glyph Atlas"),
            size: wgpu::Extent3d { width, height: rows * cell_h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_DST
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bytes_per_pixel = format.block_copy_size(None).unwrap_or(1);
        Self { texture, view, format, bytes_per_pixel, rows, max_rows, next: 0 }
    }

    fn capacity(&self, slots_per_row: u32) -> u32 {
        self.rows * slots_per_row
    }

    /// Doubles the height, keeping the existing slots. Returns `false` at the maximum size.
    fn grow(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, cell_h: u32) -> bool {
        if self.rows >= self.max_rows {
            return false;
        }
        let rows = (self.rows * 2).min(self.max_rows);
        let width = self.texture.width();
        let grown = Self::new(device, self.format, width, cell_h, rows, self.max_rows);
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("Atlas Grow") });
        encoder.copy_texture_to_texture(
            self.texture.as_image_copy(),
            grown.texture.as_image_copy(),
            self.texture.size(),
        );
        queue.submit(std::iter::once(encoder.finish()));
        self.texture = grown.texture;
        self.view = grown.view;
        self.rows = rows;
        true
    }
}

/// Caches rasterized glyphs in GPU textures and hands out packed glyph words.
pub(crate) struct GlyphAtlas {
    mask: AtlasTexture,
    color: AtlasTexture,
    slots_per_row: u32,
    cell_w: u32,
    cell_h: u32,
    /// Packed glyph words of ASCII characters, indexed by `style << 7 | char`.
    ascii: Box<[u32; 512]>,
    /// Packed glyph words of the (one or two) cells of other characters,
    /// keyed by `char | style << 21`.
    map: HashMap<u32, [u32; 2]>,
    /// Incremented whenever a texture is replaced, so bind groups can be rebuilt.
    pub generation: u64,
}

impl GlyphAtlas {
    pub fn new(device: &wgpu::Device, cell_w: u32, cell_h: u32) -> Self {
        let max_dim = device.limits().max_texture_dimension_2d.min(ATLAS_MAX);
        let slots_per_row = (ATLAS_WIDTH.min(max_dim) / cell_w).max(1);
        let width = slots_per_row * cell_w;
        let max_rows = (max_dim / cell_h).max(1);
        let mut mask = AtlasTexture::new(
            device,
            wgpu::TextureFormat::R8Unorm,
            width,
            cell_h,
            INITIAL_MASK_ROWS.min(max_rows),
            max_rows,
        );
        // slot 0 is never drawn, it stands for "no glyph"
        mask.next = 1;
        let color = AtlasTexture::new(device, wgpu::TextureFormat::Rgba8Unorm, width, cell_h, 1, max_rows);
        Self {
            mask,
            color,
            slots_per_row,
            cell_w,
            cell_h,
            ascii: Box::new([UNRESOLVED; 512]),
            map: HashMap::new(),
            generation: 0,
        }
    }

    pub fn slots_per_row(&self) -> u32 {
        self.slots_per_row
    }

    pub fn mask_view(&self) -> &wgpu::TextureView {
        &self.mask.view
    }

    pub fn color_view(&self) -> &wgpu::TextureView {
        &self.color.view
    }

    /// Bytes of GPU memory used by the atlas textures.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn memory(&self) -> u64 {
        let size = |t: &AtlasTexture| {
            u64::from(t.texture.width()) * u64::from(t.texture.height()) * u64::from(t.bytes_per_pixel)
        };
        size(&self.mask) + size(&self.color)
    }

    /// Forgets every glyph. All packed glyph words handed out before are invalid.
    pub fn reset(&mut self) {
        self.ascii.fill(UNRESOLVED);
        self.map.clear();
        self.mask.next = 1;
        self.color.next = 0;
    }

    /// Packed glyph words of the cell(s) showing `ch` in `style`: one for a
    /// narrow character (the second is [`NO_GLYPH`]), two for a wide one.
    #[inline]
    pub fn lookup(
        &mut self,
        fonts: &mut FontSet,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        ch: char,
        style: FontStyle,
        wide: bool,
    ) -> Result<[u32; 2], AtlasFull> {
        // ASCII fast path, no hashing
        if !wide && (ch as u32) < 128 {
            let index = (style as usize) << 7 | ch as usize;
            let glyph = self.ascii[index];
            if glyph != UNRESOLVED {
                return Ok([glyph, NO_GLYPH]);
            }
            let [glyph, _] = self.insert(fonts, device, queue, ch, style, 1)?;
            self.ascii[index] = glyph;
            return Ok([glyph, NO_GLYPH]);
        }
        let key = ch as u32 | (style as u32) << 21 | u32::from(wide) << 31;
        if let Some(glyphs) = self.map.get(&key) {
            return Ok(*glyphs);
        }
        let glyphs = self.insert(fonts, device, queue, ch, style, if wide { 2 } else { 1 })?;
        self.map.insert(key, glyphs);
        Ok(glyphs)
    }

    fn insert(
        &mut self,
        fonts: &mut FontSet,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        ch: char,
        style: FontStyle,
        cells: u32,
    ) -> Result<[u32; 2], AtlasFull> {
        if ch == ' ' {
            return Ok([NO_GLYPH; 2]);
        }
        let raster = fonts.rasterize(ch, style, cells);
        if raster.is_empty() {
            return Ok([NO_GLYPH; 2]);
        }
        let (cell_w, cell_h, slots_per_row) = (self.cell_w, self.cell_h, self.slots_per_row);
        let (atlas, flag) = if raster.color { (&mut self.color, GLYPH_COLOR) } else { (&mut self.mask, 0) };
        while atlas.next + cells > atlas.capacity(slots_per_row) {
            if !atlas.grow(device, queue, cell_h) {
                return Err(AtlasFull);
            }
            self.generation += 1;
        }

        let mut glyphs = [NO_GLYPH; 2];
        let stride = cells * cell_w * atlas.bytes_per_pixel;
        for (cell, glyph) in glyphs.iter_mut().enumerate().take(cells as usize) {
            let slot = atlas.next;
            atlas.next += 1;
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &atlas.texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d {
                        x: slot % slots_per_row * cell_w,
                        y: slot / slots_per_row * cell_h,
                        z: 0,
                    },
                    aspect: wgpu::TextureAspect::All,
                },
                &raster.data,
                wgpu::TexelCopyBufferLayout {
                    // each cell is a horizontal slice of the raster
                    offset: u64::from(cell as u32 * cell_w * atlas.bytes_per_pixel),
                    bytes_per_row: Some(stride),
                    rows_per_image: None,
                },
                wgpu::Extent3d { width: cell_w, height: cell_h, depth_or_array_layers: 1 },
            );
            *glyph = slot | flag;
        }
        Ok(glyphs)
    }
}
