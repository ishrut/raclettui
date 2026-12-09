//! GPU renderer of the cell grid.
//!
//! The design follows the renderers of kitty, alacritty and ghostty:
//!
//! - The grid is a flat array of 12 byte [`CellInstance`]s (glyph slot,
//!   foreground, background) mirrored in a persistent GPU buffer. Cell
//!   positions are not stored, the shader derives them from the instance
//!   index.
//! - Writes compare against the current cell and record a damaged column
//!   span per row. Only damaged spans are uploaded, adjacent spans are
//!   merged into one copy.
//! - The whole grid is drawn with one instanced draw call of 4 vertices per
//!   cell, backgrounds and glyphs in the same pass, without blending.
//! - Glyphs are rasterized once into cell sized atlas slots (see
//!   [`crate::atlas`]) and looked up through an array for ASCII.
//! - When nothing changed no frame is rendered at all, see
//!   [`GridRenderer::needs_render`].
//! - Image placeholder cells (see [`crate::placeholder`]) show a cell sized
//!   tile of an image from the image atlas ([`crate::image_atlas`]), in the
//!   same draw call.

use bytemuck::{Pod, Zeroable};
use ratatui_core::buffer::Cell;
use ratatui_core::style::Modifier;

use crate::atlas::{GlyphAtlas, NO_GLYPH};
use crate::image_atlas::ImageAtlas;
use crate::placeholder;
use crate::builder::WindowBuilder;
use crate::colors::{RaclettuiColor, cell_colors};
use crate::font::{CellMetrics, FontSet, FontStyle};
use crate::Error;

/// Packed glyph word flag: draw an underline.
const UNDERLINE: u32 = 1 << 24;
/// Packed glyph word flag: draw a strikethrough.
const STRIKETHROUGH: u32 = 1 << 25;
/// Packed glyph word flag: the slot is a tile in the image atlas.
const IMAGE: u32 = 1 << 26;
/// Bits of the packed glyph word that come from the atlas.
const GLYPH_BITS: u32 = crate::atlas::SLOT_MASK | crate::atlas::GLYPH_COLOR;
/// Uniform value of a hidden cursor.
const NO_CURSOR: u32 = u32::MAX;
/// Damaged spans closer than this many cells are uploaded as one copy.
const MERGE_GAP: usize = 64;

/// Cell text flag: the cell shows the right half of a wide symbol.
const TEXT_WIDE_RIGHT: u32 = 1 << 23;
/// Cell text flag: the symbol is wide.
const TEXT_WIDE: u32 = 1 << 24;
/// Cell text flag: the low 21 bits are an index into the cluster interner,
/// not a character.
const TEXT_CLUSTER: u32 = 1 << 25;
/// Cell text flag: the cell shows an image tile, see `GridRenderer::image_cells`.
const TEXT_IMAGE: u32 = 1 << 26;
/// Bits of the cell text holding the character or cluster index.
const TEXT_VALUE: u32 = 0x1F_FFFF;
/// The cluster interner is compacted when it grows beyond this.
const MAX_CLUSTERS: usize = 4096;

/// One cell as uploaded to the GPU.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Pod, Zeroable)]
pub(crate) struct CellInstance {
    /// Atlas slot, color flag and line flags.
    glyph: u32,
    /// Foreground as little endian sRGB RGBA, straight alpha.
    fg: u32,
    /// Background as little endian sRGB RGBA, straight alpha.
    bg: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Pod, Zeroable)]
struct Uniforms {
    viewport: [f32; 2],
    cell_size: [f32; 2],
    cols: u32,
    cursor: u32,
    slots_per_row: u32,
    image_slots_per_row: u32,
    /// underline y, strikethrough y, thickness, inverse text gamma
    lines: [f32; 4],
}

/// Number of `(columns, rows)` of `cell` sized cells fitting in `width * height` pixels.
pub(crate) fn grid_size(width: u32, height: u32, cell: (u32, u32)) -> (u32, u32) {
    (width / cell.0.max(1), height / cell.1.max(1))
}

/// Statistics of the last [`GridRenderer::prepare`], used by benchmarks.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct FrameStats {
    pub uploaded_bytes: usize,
    pub upload_copies: usize,
    /// Cells drawn by [`GridRenderer::draw`] with a persistent target.
    pub drawn_cells: usize,
}

pub(crate) struct GridRenderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    fonts: FontSet,
    atlas: GlyphAtlas,
    images: ImageAtlas,
    metrics: CellMetrics,

    cols: u32,
    rows: u32,
    cells: Vec<CellInstance>,
    /// What each cell shows (`char | style << 21 | flags`, or a cluster
    /// index with [`TEXT_CLUSTER`]), kept to re-resolve glyphs after an
    /// atlas reset.
    text: Vec<u32>,
    /// Grapheme clusters (symbols of more than one character) shown in cells.
    clusters: Vec<Box<str>>,
    cluster_ids: std::collections::HashMap<Box<str>, u32>,
    /// Image tile `(id, row, col)` shown by each cell with [`TEXT_IMAGE`],
    /// kept to re-resolve tiles after a scale change.
    image_cells: std::collections::HashMap<u32, (u32, u32, u32)>,
    blank: CellInstance,
    /// Damaged `[start, end)` column span per row, empty when `start >= end`.
    damage: Vec<(u32, u32)>,
    damaged: bool,
    /// Damaged cell ranges of the frame being prepared, uploaded and, with a
    /// persistent target, redrawn.
    upload_ranges: Vec<(usize, usize)>,
    /// The whole grid must be drawn, e.g. after a resize: a persistent
    /// target doesn't hold a valid previous frame.
    full_redraw: bool,
    pub stats: FrameStats,

    instance_buffer: wgpu::Buffer,
    instance_capacity: usize,
    uniforms: Uniforms,
    uniform_buffer: wgpu::Buffer,
    uniforms_dirty: bool,
    bind_group_layout: wgpu::BindGroupLayout,
    bind_group: wgpu::BindGroup,
    /// Generations of the glyph and image atlas the bind group was made with.
    bind_generation: (u64, u64),
    pipeline: wgpu::RenderPipeline,

    /// Alpha bytes applied to ratatui cells, precomputed so the hot path
    /// has no float math.
    fg_alpha: u8,
    dim_fg_alpha: u8,
    bg_alpha: u8,
    /// Font size at scale 1.
    base_font_size: f32,
    scale: f32,
}

impl GridRenderer {
    /// Creates a renderer drawing into `format` targets of `width * height` pixels.
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        format: wgpu::TextureFormat,
        width: u32,
        height: u32,
        builder: &WindowBuilder,
    ) -> Result<Self, Error> {
        let fonts = FontSet::new(builder)?;
        let metrics = fonts.metrics;
        let atlas = GlyphAtlas::new(device, metrics.width, metrics.height);

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Grid Shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/grid.wgsl").into()),
        });
        let texture_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: false },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Grid Bind Group Layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                texture_entry(1),
                texture_entry(2),
                texture_entry(3),
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Grid Pipeline Layout"),
            bind_group_layouts: &[&bind_group_layout],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Grid Pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: size_of::<CellInstance>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &wgpu::vertex_attr_array![0 => Uint32, 1 => Uint32, 2 => Uint32],
                }],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    // every pixel of the grid is written exactly once
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Grid Uniforms"),
            size: size_of::<Uniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let images = ImageAtlas::new(device, metrics.width, metrics.height);
        let bind_group = create_bind_group(device, &bind_group_layout, &uniform_buffer, &atlas, &images);
        let bind_generation = (atlas.generation, images.generation);
        let instance_buffer = create_instance_buffer(device, 1);

        let (fg, bg) = cell_colors(&Cell::default());
        let blank = CellInstance {
            glyph: NO_GLYPH,
            fg: fg.set_alpha(builder.fg_alpha).pack(),
            bg: bg.set_alpha(builder.bg_alpha).pack(),
        };

        let mut renderer = Self {
            device: device.clone(),
            queue: queue.clone(),
            fonts,
            atlas,
            images,
            metrics,
            cols: 0,
            rows: 0,
            cells: Vec::new(),
            text: Vec::new(),
            clusters: Vec::new(),
            cluster_ids: std::collections::HashMap::new(),
            image_cells: std::collections::HashMap::new(),
            blank,
            damage: Vec::new(),
            damaged: false,
            upload_ranges: Vec::new(),
            full_redraw: true,
            stats: FrameStats::default(),
            instance_buffer,
            instance_capacity: 1,
            uniforms: Uniforms {
                cursor: NO_CURSOR,
                lines: [
                    metrics.underline_y as f32,
                    metrics.strike_y as f32,
                    metrics.stroke as f32,
                    1.0 / builder.text_gamma.clamp(0.5, 3.0),
                ],
                ..Default::default()
            },
            uniform_buffer,
            uniforms_dirty: true,
            bind_group_layout,
            bind_group,
            bind_generation,
            pipeline,
            fg_alpha: RaclettuiColor::alpha_byte(builder.fg_alpha),
            dim_fg_alpha: RaclettuiColor::alpha_byte(builder.fg_alpha * 0.5),
            base_font_size: builder.font_size,
            scale: 1.0,
            bg_alpha: RaclettuiColor::alpha_byte(builder.bg_alpha),
        };
        renderer.resize(width, height);
        renderer.preload_ascii();
        Ok(renderer)
    }

    /// Rasterizes printable ASCII of the regular face up front, so the first
    /// frames don't stall on glyph rendering.
    fn preload_ascii(&mut self) {
        let mut buf = [0; 4];
        for ch in '!'..='~' {
            let text = ch.encode_utf8(&mut buf);
            let _ = self.atlas.lookup(&mut self.fonts, &self.device, &self.queue, text, FontStyle::Regular, false);
        }
    }

    pub fn cols(&self) -> u32 {
        self.cols
    }

    pub fn rows(&self) -> u32 {
        self.rows
    }

    /// Cell size in pixels.
    pub fn cell_size(&self) -> (u32, u32) {
        (self.metrics.width, self.metrics.height)
    }

    /// `(evictions, resets)` of the atlas, for tests.
    #[cfg(test)]
    pub fn atlas_stats(&self) -> (u32, u32) {
        (self.atlas.evictions, self.atlas.resets)
    }

    /// The image atlas, for tests.
    #[cfg(all(test, feature = "image"))]
    pub fn image_atlas(&mut self) -> &mut ImageAtlas {
        self.uniforms_dirty = true;
        &mut self.images
    }

    /// `(tiles, evictions)` of the image atlas, for tests.
    #[cfg(all(test, feature = "image"))]
    pub fn image_atlas_stats(&self) -> (usize, u32) {
        (self.images.tile_count(), self.images.evictions)
    }

    /// Atlas glyph of every cell, for tests.
    #[cfg(test)]
    pub fn visible_glyphs(&self) -> impl Iterator<Item = u32> + '_ {
        self.cells.iter().filter(|cell| cell.glyph & IMAGE == 0).map(|cell| cell.glyph & GLYPH_BITS)
    }

    /// Bytes of GPU memory used by the atlas, instance and uniform buffers.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn gpu_memory(&self) -> u64 {
        self.atlas.memory() + self.images.memory() + self.instance_buffer.size() + self.uniform_buffer.size()
    }

    /// Resizes the grid to fit `width * height` pixels and clears it.
    ///
    /// The cells are kept if the number of columns and rows doesn't change,
    /// e.g. when only the scale changed.
    pub fn resize(&mut self, width: u32, height: u32) {
        let (cols, rows) = grid_size(width, height, self.cell_size());
        let len = (cols * rows) as usize;
        if (cols, rows) != (self.cols, self.rows) || self.cells.len() != len {
            self.cols = cols;
            self.rows = rows;
            self.cells.clear();
            self.cells.resize(len, self.blank);
            self.text.clear();
            self.text.resize(len, ' ' as u32);
            self.image_cells.clear();
            self.uniforms.cursor = NO_CURSOR;
        }
        self.damage.clear();
        self.damage.resize(rows as usize, (0, cols));
        self.damaged = true;
        self.full_redraw = true;

        if len > self.instance_capacity {
            // grow geometrically so repeated resizes don't reallocate every time
            self.instance_capacity = len.max(self.instance_capacity * 3 / 2);
            self.instance_buffer = create_instance_buffer(&self.device, self.instance_capacity);
        }
        self.uniforms.viewport = [width as f32, height as f32];
        self.uniforms.cell_size = [self.metrics.width as f32, self.metrics.height as f32];
        self.uniforms.cols = cols.max(1);
        self.uniforms_dirty = true;
    }

    /// The scale glyphs are rasterized at.
    pub fn scale(&self) -> f32 {
        self.scale
    }

    /// Rasterizes glyphs for a new output scale. The cells keep their
    /// content; call [`resize`](Self::resize) with the new buffer size after.
    pub fn set_scale(&mut self, scale: f32) -> Result<(), Error> {
        if scale == self.scale {
            return Ok(());
        }
        self.fonts.set_font_size(self.base_font_size * scale)?;
        self.scale = scale;
        self.metrics = self.fonts.metrics;
        let generation = self.atlas.generation + 1;
        self.atlas = GlyphAtlas::new(&self.device, self.metrics.width, self.metrics.height);
        self.atlas.generation = generation;
        let m = self.metrics;
        self.uniforms.cell_size = [m.width as f32, m.height as f32];
        self.uniforms.lines[..3].copy_from_slice(&[m.underline_y as f32, m.strike_y as f32, m.stroke as f32]);
        self.uniforms_dirty = true;
        self.preload_ascii();
        // re-resolve the glyphs of every cell in the new atlas
        self.reset_atlas();
        // and the image tiles at the new cell size
        let generation = self.images.generation + 1;
        self.images = ImageAtlas::new(&self.device, m.width, m.height);
        self.images.generation = generation;
        self.uniforms.image_slots_per_row = self.images.slots_per_row();
        let image_cells: Vec<_> = self.image_cells.iter().map(|(&index, &tile)| (index, tile)).collect();
        for (index, (id, row, col)) in image_cells {
            let glyph = self.image_glyph(id, (row, col));
            let cell = &mut self.cells[index as usize];
            cell.glyph = cell.glyph & !(GLYPH_BITS | IMAGE) | glyph;
        }
        Ok(())
    }

    /// Changes the opacity of cell backgrounds. Cells set before keep their
    /// old opacity until they are set again (redraw everything after).
    pub fn set_bg_alpha(&mut self, alpha: f32) {
        self.bg_alpha = RaclettuiColor::alpha_byte(alpha);
        let (_, bg) = cell_colors(&Cell::default());
        let blank = CellInstance { bg: bg.set_alpha(alpha).pack(), ..self.blank };
        // blank cells take the new background
        for cell in self.cells.iter_mut().filter(|c| **c == self.blank) {
            *cell = blank;
        }
        self.blank = blank;
        self.damage.fill((0, self.cols));
        self.damaged = true;
        self.full_redraw = true;
    }

    /// Resets every cell to a blank cell.
    pub fn clear(&mut self) {
        for row in 0..self.rows {
            let start = (row * self.cols) as usize;
            let cells = &mut self.cells[start..start + self.cols as usize];
            if cells.iter().any(|cell| *cell != self.blank) {
                cells.fill(self.blank);
                self.damage[row as usize] = (0, self.cols);
                self.damaged = true;
            }
        }
        self.text.fill(' ' as u32);
        self.image_cells.clear();
    }

    /// Shows the block cursor at `(col, row)`, or hides it.
    pub fn set_cursor(&mut self, cursor: Option<(u32, u32)>) {
        let index = match cursor {
            Some((col, row)) if col < self.cols && row < self.rows => row * self.cols + col,
            _ => NO_CURSOR,
        };
        if self.uniforms.cursor != index {
            // only the old and the new cursor cell need to be redrawn
            for cell in [self.uniforms.cursor, index] {
                if cell != NO_CURSOR {
                    self.damage_cell(cell as usize);
                }
            }
            self.uniforms.cursor = index;
            self.uniforms_dirty = true;
        }
    }

    /// Sets a cell from a ratatui cell, applying the window's alpha settings.
    ///
    /// A wide character also fills the cell to its right, which ratatui
    /// leaves empty.
    pub fn set_ratatui_cell(&mut self, col: u32, row: u32, cell: &Cell) -> Result<(), Error> {
        let symbol = cell.symbol();
        if symbol.is_empty() {
            // the trailing half of a wide character, already drawn
            return Ok(());
        }
        if let Some(tile) = placeholder::decode(symbol) {
            let bg = cell_colors(cell).1.with_alpha_byte(self.bg_alpha);
            let id = placeholder::color_id(cell.fg).unwrap_or(0);
            return self.set_image_cell(col, row, id, tile, bg);
        }
        // ASCII (one byte) is never wide, skip the width lookup
        let wide = symbol.len() > 1 && unicode_width::UnicodeWidthStr::width(symbol) > 1;
        let (fg, bg) = cell_colors(cell);
        let modifier = cell.modifier;
        let fg_alpha = if modifier.contains(Modifier::DIM) { self.dim_fg_alpha } else { self.fg_alpha };
        let fg = fg.with_alpha_byte(fg_alpha);
        let bg = bg.with_alpha_byte(self.bg_alpha);
        self.set_symbol(col, row, symbol, wide, fg, bg, modifier)
    }

    /// Sets the character, colors and modifiers of a cell. Colors are used as is.
    #[allow(clippy::too_many_arguments)]
    pub fn set_cell(
        &mut self,
        col: u32,
        row: u32,
        ch: char,
        wide: bool,
        fg: RaclettuiColor,
        bg: RaclettuiColor,
        modifier: Modifier,
    ) -> Result<(), Error> {
        let mut buf = [0; 4];
        self.set_symbol(col, row, ch.encode_utf8(&mut buf), wide, fg, bg, modifier)
    }

    /// Sets the symbol (a character or a grapheme cluster), colors and
    /// modifiers of a cell. Colors are used as is.
    #[allow(clippy::too_many_arguments)]
    fn set_symbol(
        &mut self,
        col: u32,
        row: u32,
        symbol: &str,
        wide: bool,
        fg: RaclettuiColor,
        bg: RaclettuiColor,
        modifier: Modifier,
    ) -> Result<(), Error> {
        if col >= self.cols || row >= self.rows {
            return Err(Error::OutOfBounds);
        }
        let style = FontStyle::new(modifier.contains(Modifier::BOLD), modifier.contains(Modifier::ITALIC));
        let mut lines = 0;
        if modifier.contains(Modifier::UNDERLINED) {
            lines |= UNDERLINE;
        }
        if modifier.contains(Modifier::CROSSED_OUT) {
            lines |= STRIKETHROUGH;
        }
        // a wide character at the last column is drawn narrow
        let wide = wide && col + 1 < self.cols;
        let glyphs = self.glyphs(symbol, style, wide);
        let (fg, bg) = (fg.pack(), bg.pack());
        let index = (row * self.cols + col) as usize;
        let value = match symbol.as_bytes() {
            [ascii] => u32::from(*ascii),
            _ => {
                let mut chars = symbol.chars();
                match (chars.next(), chars.next()) {
                    (Some(ch), None) => ch as u32,
                    _ => self.intern(symbol) | TEXT_CLUSTER,
                }
            }
        };
        let text = value | (style as u32) << 21 | if wide { TEXT_WIDE } else { 0 };

        self.set_text(index, text);
        self.write(index, row, col, CellInstance { glyph: glyphs[0] | lines, fg, bg });
        if wide {
            self.set_text(index + 1, text | TEXT_WIDE_RIGHT);
            self.write(index + 1, row, col + 1, CellInstance { glyph: glyphs[1] | lines, fg, bg });
        }
        Ok(())
    }

    /// Shows tile `tile` (row, column) of image `id` in a cell, over `bg`.
    /// A missing image or tile shows only the background.
    pub fn set_image_cell(&mut self, col: u32, row: u32, id: u32, tile: (u32, u32), bg: RaclettuiColor) -> Result<(), Error> {
        if col >= self.cols || row >= self.rows {
            return Err(Error::OutOfBounds);
        }
        let index = (row * self.cols + col) as usize;
        let glyph = self.image_glyph(id, tile);
        self.text[index] = TEXT_IMAGE;
        self.image_cells.insert(index as u32, (id, tile.0, tile.1));
        self.write(index, row, col, CellInstance { glyph, fg: 0, bg: bg.pack() });
        Ok(())
    }

    /// Packed glyph word of an image tile. When the image atlas is full,
    /// tiles not on screen are evicted.
    fn image_glyph(&mut self, id: u32, tile: (u32, u32)) -> u32 {
        let lookup = |this: &mut Self| this.images.lookup(&this.device, &this.queue, id, tile);
        let slot = match lookup(self) {
            Ok(slot) => slot,
            Err(_) => {
                let live = self.cells.iter().filter(|cell| cell.glyph & IMAGE != 0).map(|cell| cell.glyph & crate::atlas::SLOT_MASK);
                if self.images.evict_unused(live) > 0 { lookup(self).ok().flatten() } else { None }
            }
        };
        slot.map_or(NO_GLYPH, |slot| IMAGE | slot)
    }

    /// Sets what a cell shows, forgetting the image tile it showed before.
    #[inline]
    fn set_text(&mut self, index: usize, text: u32) {
        if self.text[index] & TEXT_IMAGE != 0 {
            self.image_cells.remove(&(index as u32));
        }
        self.text[index] = text;
    }

    /// Index of `cluster` in the cluster interner.
    fn intern(&mut self, cluster: &str) -> u32 {
        if let Some(&id) = self.cluster_ids.get(cluster) {
            return id;
        }
        if self.clusters.len() >= MAX_CLUSTERS {
            self.compact_clusters();
        }
        let id = self.clusters.len() as u32;
        self.clusters.push(Box::from(cluster));
        self.cluster_ids.insert(Box::from(cluster), id);
        id
    }

    /// Drops the interned clusters no cell shows anymore.
    fn compact_clusters(&mut self) {
        let old = std::mem::take(&mut self.clusters);
        self.cluster_ids.clear();
        for text in self.text.iter_mut().filter(|text| **text & TEXT_CLUSTER != 0) {
            let cluster = &old[(*text & TEXT_VALUE) as usize];
            let id = match self.cluster_ids.get(cluster) {
                Some(&id) => id,
                None => {
                    let id = self.clusters.len() as u32;
                    self.clusters.push(cluster.clone());
                    self.cluster_ids.insert(cluster.clone(), id);
                    id
                }
            };
            *text = *text & !TEXT_VALUE | id;
        }
    }

    /// Atlas glyphs of `symbol`. When the atlas is full, glyphs not on
    /// screen are evicted; if that frees nothing the atlas is reset.
    fn glyphs(&mut self, symbol: &str, style: FontStyle, wide: bool) -> [u32; 2] {
        let lookup = |this: &mut Self| {
            this.atlas.lookup(&mut this.fonts, &this.device, &this.queue, symbol, style, wide)
        };
        if let Ok(glyphs) = lookup(self) {
            return glyphs;
        }
        let live = self.cells.iter().filter(|cell| cell.glyph & IMAGE == 0).map(|cell| cell.glyph & GLYPH_BITS);
        if self.atlas.evict_unused(live) > 0
            && let Ok(glyphs) = lookup(self)
        {
            return glyphs;
        }
        self.reset_atlas();
        lookup(self).unwrap_or([NO_GLYPH; 2])
    }

    /// Empties the atlas and re-resolves the glyphs of every cell.
    fn reset_atlas(&mut self) {
        self.atlas.reset();
        let mut buf = [0; 4];
        for index in 0..self.cells.len() {
            let text = self.text[index];
            if text & TEXT_IMAGE != 0 {
                // image tiles are not in the glyph atlas
                continue;
            }
            let value = text & TEXT_VALUE;
            let symbol: &str = if text & TEXT_CLUSTER != 0 {
                &self.clusters[value as usize]
            } else {
                char::from_u32(value).unwrap_or(' ').encode_utf8(&mut buf)
            };
            let style = FontStyle::ALL[(text >> 21 & 3) as usize];
            let wide = text & TEXT_WIDE != 0;
            let glyphs = self
                .atlas
                .lookup(&mut self.fonts, &self.device, &self.queue, symbol, style, wide)
                .unwrap_or([NO_GLYPH; 2]);
            let glyph = if text & TEXT_WIDE_RIGHT != 0 { glyphs[1] } else { glyphs[0] };
            let cell = &mut self.cells[index];
            cell.glyph = cell.glyph & !GLYPH_BITS | glyph;
        }
        self.damage.fill((0, self.cols));
        self.damaged = true;
        self.full_redraw = true;
    }

    #[inline]
    fn write(&mut self, index: usize, row: u32, col: u32, cell: CellInstance) {
        if self.cells[index] == cell {
            return;
        }
        self.cells[index] = cell;
        self.damage_at(row, col);
    }

    #[inline]
    fn damage_cell(&mut self, index: usize) {
        let cols = self.cols.max(1) as usize;
        self.damage_at((index / cols) as u32, (index % cols) as u32);
    }

    #[inline]
    fn damage_at(&mut self, row: u32, col: u32) {
        let span = &mut self.damage[row as usize];
        *span = (span.0.min(col), span.1.max(col + 1));
        self.damaged = true;
    }

    /// Whether anything changed since the last frame.
    pub fn needs_render(&self) -> bool {
        self.damaged || self.uniforms_dirty
    }

    /// Uploads the damaged cells and changed uniforms.
    ///
    /// Returns `true` if the whole grid must be drawn, `false` if drawing
    /// only the damaged cells over the previous frame is enough.
    pub fn prepare(&mut self) -> bool {
        self.stats = FrameStats::default();
        self.upload_ranges.clear();
        if self.damaged {
            let cols = self.cols as usize;
            for (row, span) in self.damage.iter_mut().enumerate() {
                if span.0 >= span.1 {
                    continue;
                }
                let start = row * cols + span.0 as usize;
                let end = row * cols + span.1 as usize;
                *span = (u32::MAX, 0);
                match self.upload_ranges.last_mut() {
                    Some(last) if start <= last.1 + MERGE_GAP => last.1 = end,
                    _ => self.upload_ranges.push((start, end)),
                }
            }
            for &(start, end) in &self.upload_ranges {
                let bytes = bytemuck::cast_slice(&self.cells[start..end]);
                self.queue.write_buffer(
                    &self.instance_buffer,
                    (start * size_of::<CellInstance>()) as u64,
                    bytes,
                );
                self.stats.uploaded_bytes += bytes.len();
            }
            self.stats.upload_copies = self.upload_ranges.len();
            self.damaged = false;
        }
        self.stats.uploaded_bytes += self.images.flush(&self.queue);
        if self.uniforms_dirty {
            self.uniforms.slots_per_row = self.atlas.slots_per_row();
            self.uniforms.image_slots_per_row = self.images.slots_per_row();
            self.queue.write_buffer(&self.uniform_buffer, 0, bytemuck::bytes_of(&self.uniforms));
            self.stats.uploaded_bytes += size_of::<Uniforms>();
            self.uniforms_dirty = false;
        }
        let generation = (self.atlas.generation, self.images.generation);
        if self.bind_generation != generation {
            self.bind_group =
                create_bind_group(&self.device, &self.bind_group_layout, &self.uniform_buffer, &self.atlas, &self.images);
            self.bind_generation = generation;
        }
        std::mem::take(&mut self.full_redraw)
    }

    /// Records the draw calls of the frame: the whole grid if `full`,
    /// otherwise only the cells damaged since the last frame (one instanced
    /// draw per damaged range), for a target that keeps the previous frame.
    pub fn draw(&mut self, pass: &mut wgpu::RenderPass<'_>, full: bool) {
        let len = self.cells.len() as u32;
        if len == 0 {
            return;
        }
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.bind_group, &[]);
        pass.set_vertex_buffer(0, self.instance_buffer.slice(..u64::from(len) * size_of::<CellInstance>() as u64));
        if full {
            pass.draw(0..4, 0..len);
            self.stats.drawn_cells = len as usize;
        } else {
            // instance_index includes the first instance, so the shader
            // still derives the right cell positions
            for &(start, end) in &self.upload_ranges {
                pass.draw(0..4, start as u32..end as u32);
                self.stats.drawn_cells += end - start;
            }
        }
    }
}

fn create_instance_buffer(device: &wgpu::Device, cells: usize) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("Grid Instances"),
        size: (cells.max(1) * size_of::<CellInstance>()) as u64,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn create_bind_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    uniforms: &wgpu::Buffer,
    atlas: &GlyphAtlas,
    images: &ImageAtlas,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("Grid Bind Group"),
        layout,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: uniforms.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(atlas.mask_view()) },
            wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(atlas.color_view()) },
            wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(images.view()) },
        ],
    })
}
