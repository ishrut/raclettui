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

use bytemuck::{Pod, Zeroable};
use ratatui_core::buffer::Cell;
use ratatui_core::style::Modifier;

use crate::atlas::{GlyphAtlas, NO_GLYPH};
use crate::builder::WindowBuilder;
use crate::colors::{RaclettuiColor, cell_colors};
use crate::font::{CellMetrics, FontSet, FontStyle};
use crate::Error;

/// Packed glyph word flag: draw an underline.
const UNDERLINE: u32 = 1 << 24;
/// Packed glyph word flag: draw a strikethrough.
const STRIKETHROUGH: u32 = 1 << 25;
/// Bits of the packed glyph word that come from the atlas.
const GLYPH_BITS: u32 = crate::atlas::SLOT_MASK | crate::atlas::GLYPH_COLOR;
/// Uniform value of a hidden cursor.
const NO_CURSOR: u32 = u32::MAX;
/// Damaged spans closer than this many cells are uploaded as one copy.
const MERGE_GAP: usize = 64;

/// `CellText` flag: the cell shows the right half of a wide character.
const TEXT_WIDE_RIGHT: u32 = 1 << 23;
/// `CellText` flag: the character is wide.
const TEXT_WIDE: u32 = 1 << 24;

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
    _pad: u32,
    /// underline y, strikethrough y, thickness, unused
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
}

pub(crate) struct GridRenderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    fonts: FontSet,
    atlas: GlyphAtlas,
    metrics: CellMetrics,

    cols: u32,
    rows: u32,
    cells: Vec<CellInstance>,
    /// What each cell shows (`char | style << 21 | flags`), kept to
    /// re-resolve glyphs after an atlas reset.
    text: Vec<u32>,
    blank: CellInstance,
    /// Damaged `[start, end)` column span per row, empty when `start >= end`.
    damage: Vec<(u32, u32)>,
    damaged: bool,
    upload_ranges: Vec<(usize, usize)>,
    pub stats: FrameStats,

    instance_buffer: wgpu::Buffer,
    instance_capacity: usize,
    uniforms: Uniforms,
    uniform_buffer: wgpu::Buffer,
    uniforms_dirty: bool,
    bind_group_layout: wgpu::BindGroupLayout,
    bind_group: wgpu::BindGroup,
    bind_generation: u64,
    pipeline: wgpu::RenderPipeline,

    fg_alpha: f32,
    bg_alpha: f32,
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
        let bind_group = create_bind_group(device, &bind_group_layout, &uniform_buffer, &atlas);
        let bind_generation = atlas.generation;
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
            metrics,
            cols: 0,
            rows: 0,
            cells: Vec::new(),
            text: Vec::new(),
            blank,
            damage: Vec::new(),
            damaged: false,
            upload_ranges: Vec::new(),
            stats: FrameStats::default(),
            instance_buffer,
            instance_capacity: 1,
            uniforms: Uniforms {
                cursor: NO_CURSOR,
                lines: [
                    metrics.underline_y as f32,
                    metrics.strike_y as f32,
                    metrics.stroke as f32,
                    0.0,
                ],
                ..Default::default()
            },
            uniform_buffer,
            uniforms_dirty: true,
            bind_group_layout,
            bind_group,
            bind_generation,
            pipeline,
            fg_alpha: builder.fg_alpha,
            bg_alpha: builder.bg_alpha,
        };
        renderer.resize(width, height);
        renderer.preload_ascii();
        Ok(renderer)
    }

    /// Rasterizes printable ASCII of the regular face up front, so the first
    /// frames don't stall on glyph rendering.
    fn preload_ascii(&mut self) {
        for ch in '!'..='~' {
            let _ = self.atlas.lookup(&mut self.fonts, &self.device, &self.queue, ch, FontStyle::Regular, false);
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

    /// Bytes of GPU memory used by the atlas, instance and uniform buffers.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn gpu_memory(&self) -> u64 {
        self.atlas.memory() + self.instance_buffer.size() + self.uniform_buffer.size()
    }

    /// Resizes the grid to fit `width * height` pixels and clears it.
    pub fn resize(&mut self, width: u32, height: u32) {
        let (cols, rows) = grid_size(width, height, self.cell_size());
        let len = (cols * rows) as usize;
        self.cols = cols;
        self.rows = rows;
        self.cells.clear();
        self.cells.resize(len, self.blank);
        self.text.clear();
        self.text.resize(len, ' ' as u32);
        self.damage.clear();
        self.damage.resize(rows as usize, (0, cols));
        self.damaged = true;

        if len > self.instance_capacity {
            // grow geometrically so repeated resizes don't reallocate every time
            self.instance_capacity = len.max(self.instance_capacity * 3 / 2);
            self.instance_buffer = create_instance_buffer(&self.device, self.instance_capacity);
        }
        self.uniforms.viewport = [width as f32, height as f32];
        self.uniforms.cell_size = [self.metrics.width as f32, self.metrics.height as f32];
        self.uniforms.cols = cols.max(1);
        self.uniforms.cursor = NO_CURSOR;
        self.uniforms_dirty = true;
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
    }

    /// Shows the block cursor at `(col, row)`, or hides it.
    pub fn set_cursor(&mut self, cursor: Option<(u32, u32)>) {
        let index = match cursor {
            Some((col, row)) if col < self.cols && row < self.rows => row * self.cols + col,
            _ => NO_CURSOR,
        };
        if self.uniforms.cursor != index {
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
        let Some(ch) = symbol.chars().next() else {
            // the trailing half of a wide character, already drawn
            return Ok(());
        };
        let wide = unicode_width::UnicodeWidthStr::width(symbol) > 1;
        let (fg, bg) = cell_colors(cell);
        let modifier = cell.modifier;
        let fg_alpha = if modifier.contains(Modifier::DIM) { self.fg_alpha * 0.5 } else { self.fg_alpha };
        let fg = fg.set_alpha(fg_alpha);
        let bg = bg.set_alpha(self.bg_alpha);
        self.set_cell(col, row, ch, wide, fg, bg, modifier)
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
        let glyphs = self.glyphs(ch, style, wide);
        let (fg, bg) = (fg.pack(), bg.pack());
        let index = (row * self.cols + col) as usize;
        let text = ch as u32 | (style as u32) << 21 | if wide { TEXT_WIDE } else { 0 };

        self.text[index] = text;
        self.write(index, CellInstance { glyph: glyphs[0] | lines, fg, bg });
        if wide {
            self.text[index + 1] = text | TEXT_WIDE_RIGHT;
            self.write(index + 1, CellInstance { glyph: glyphs[1] | lines, fg, bg });
        }
        Ok(())
    }

    /// Atlas glyphs of `ch`, resetting the atlas if it is full.
    fn glyphs(&mut self, ch: char, style: FontStyle, wide: bool) -> [u32; 2] {
        let lookup = |this: &mut Self| {
            this.atlas.lookup(&mut this.fonts, &this.device, &this.queue, ch, style, wide)
        };
        match lookup(self) {
            Ok(glyphs) => glyphs,
            Err(_) => {
                self.reset_atlas();
                lookup(self).unwrap_or([NO_GLYPH; 2])
            }
        }
    }

    /// Empties the atlas and re-resolves the glyphs of every cell.
    fn reset_atlas(&mut self) {
        self.atlas.reset();
        for index in 0..self.cells.len() {
            let text = self.text[index];
            let ch = char::from_u32(text & 0x1F_FFFF).unwrap_or(' ');
            let style = FontStyle::ALL[(text >> 21 & 3) as usize];
            let wide = text & TEXT_WIDE != 0;
            let glyphs = self
                .atlas
                .lookup(&mut self.fonts, &self.device, &self.queue, ch, style, wide)
                .unwrap_or([NO_GLYPH; 2]);
            let glyph = if text & TEXT_WIDE_RIGHT != 0 { glyphs[1] } else { glyphs[0] };
            let cell = &mut self.cells[index];
            cell.glyph = cell.glyph & !GLYPH_BITS | glyph;
        }
        self.damage.fill((0, self.cols));
        self.damaged = true;
    }

    #[inline]
    fn write(&mut self, index: usize, cell: CellInstance) {
        if self.cells[index] == cell {
            return;
        }
        self.cells[index] = cell;
        let row = index / self.cols as usize;
        let col = (index % self.cols as usize) as u32;
        let span = &mut self.damage[row];
        *span = (span.0.min(col), span.1.max(col + 1));
        self.damaged = true;
    }

    /// Whether anything changed since the last frame.
    pub fn needs_render(&self) -> bool {
        self.damaged || self.uniforms_dirty
    }

    /// Uploads the damaged cells and changed uniforms.
    pub fn prepare(&mut self) {
        self.stats = FrameStats::default();
        if self.damaged {
            let cols = self.cols as usize;
            self.upload_ranges.clear();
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
        if self.uniforms_dirty {
            self.uniforms.slots_per_row = self.atlas.slots_per_row();
            self.queue.write_buffer(&self.uniform_buffer, 0, bytemuck::bytes_of(&self.uniforms));
            self.stats.uploaded_bytes += size_of::<Uniforms>();
            self.uniforms_dirty = false;
        }
        if self.bind_generation != self.atlas.generation {
            self.bind_group = create_bind_group(&self.device, &self.bind_group_layout, &self.uniform_buffer, &self.atlas);
            self.bind_generation = self.atlas.generation;
        }
    }

    /// Records the draw call of the whole grid.
    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>) {
        let len = self.cells.len() as u32;
        if len == 0 {
            return;
        }
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.bind_group, &[]);
        pass.set_vertex_buffer(0, self.instance_buffer.slice(..u64::from(len) * size_of::<CellInstance>() as u64));
        pass.draw(0..4, 0..len);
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
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("Grid Bind Group"),
        layout,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: uniforms.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(atlas.mask_view()) },
            wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(atlas.color_view()) },
        ],
    })
}
