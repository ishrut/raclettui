//! Offscreen renderer benchmark, run with
//! `cargo test --release --lib bench -- --ignored --nocapture`.
//!
//! Renders into an offscreen texture, so no compositor is involved. Each
//! workload feeds pre-generated ratatui cells to the renderer (the work the
//! `Backend::draw` + `flush` pair does) and measures per frame:
//!
//! - CPU: updating cells, uploading and recording / submitting the frame
//! - total: CPU plus waiting for the GPU to finish the frame
//!
//! Frames the renderer skips because nothing changed count as zero work.

use std::time::{Duration, Instant};

use ratatui_core::buffer::Cell;
use ratatui_core::style::{Color, Modifier};

use crate::builder::WindowBuilder;
use crate::render::GridRenderer;

const WARMUP: usize = 20;
const FRAMES: usize = 300;
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8Unorm;

/// What changes every frame.
#[derive(Clone, Copy)]
enum Workload {
    /// Every cell changes, like fast scrolling output.
    Full,
    /// A handful of cells on one row change, like a clock in a bar.
    Clock,
    /// Nothing changes, like an idle bar redrawn in a loop.
    Idle,
}

impl Workload {
    fn name(self) -> &'static str {
        match self {
            Workload::Full => "full redraw",
            Workload::Clock => "clock (8 cells)",
            Workload::Idle => "idle",
        }
    }
}

/// Cells changed in frame `frame`, as `Backend::draw` would receive them.
fn frame_cells(workload: Workload, frame: usize, cols: u32, rows: u32) -> Vec<(u32, u32, Cell)> {
    const TEXT: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJ0123456789 .,:;-_=+()[]{}<>/|";
    let cell = |ch: char, fg: Color, bg: Color, bold: bool| {
        let mut cell = Cell::default();
        cell.set_char(ch).set_fg(fg).set_bg(bg);
        if bold {
            cell.modifier = Modifier::BOLD;
        }
        cell
    };
    let mut cells = Vec::new();
    match workload {
        Workload::Full => {
            for y in 0..rows {
                for x in 0..cols {
                    let i = (x + y * 7) as usize + frame;
                    let ch = TEXT[i % TEXT.len()] as char;
                    let fg = Color::Indexed((i % 256) as u8);
                    let bg = if (y as usize + frame).is_multiple_of(5) { Color::Rgb(30, 30, 40) } else { Color::Reset };
                    cells.push((x, y, cell(ch, fg, bg, i.is_multiple_of(7))));
                }
            }
        }
        Workload::Clock => {
            let digits = format!("{:08}", frame);
            for (x, ch) in digits.chars().enumerate() {
                cells.push((cols.saturating_sub(8) + x as u32, 0, cell(ch, Color::Cyan, Color::Reset, false)));
            }
        }
        Workload::Idle => {}
    }
    cells
}

/// A renderer under test.
trait Subject {
    fn grid(&self) -> (u32, u32);
    fn set(&mut self, x: u32, y: u32, cell: &Cell);
    /// Renders a frame into `view` if needed, returns whether anything was submitted.
    fn frame(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, view: &wgpu::TextureView) -> bool;
}

/// The new renderer, drawing either every cell into the target each frame
/// (`persistent: None`) or only damaged cells into a persistent texture
/// that is then copied to the target, as `WgpuWindow` does.
struct New {
    renderer: GridRenderer,
    persistent: Option<(wgpu::Texture, wgpu::TextureView)>,
    target: wgpu::Texture,
}

impl Subject for New {
    fn grid(&self) -> (u32, u32) {
        (self.renderer.cols(), self.renderer.rows())
    }

    fn set(&mut self, x: u32, y: u32, cell: &Cell) {
        self.renderer.set_ratatui_cell(x, y, cell).unwrap();
    }

    fn frame(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, view: &wgpu::TextureView) -> bool {
        if !self.renderer.needs_render() {
            return false;
        }
        let full = self.renderer.prepare();
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        match &self.persistent {
            Some((texture, persistent_view)) => {
                {
                    let mut pass = begin_pass(&mut encoder, persistent_view, full);
                    self.renderer.draw(&mut pass, full);
                }
                encoder.copy_texture_to_texture(texture.as_image_copy(), self.target.as_image_copy(), texture.size());
            }
            None => {
                let mut pass = begin_pass(&mut encoder, view, true);
                self.renderer.draw(&mut pass, true);
            }
        }
        queue.submit(std::iter::once(encoder.finish()));
        true
    }
}

fn begin_pass<'a>(encoder: &'a mut wgpu::CommandEncoder, view: &'a wgpu::TextureView, clear: bool) -> wgpu::RenderPass<'a> {
    let load = if clear { wgpu::LoadOp::Clear(wgpu::Color::BLACK) } else { wgpu::LoadOp::Load };
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: None,
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
            resolve_target: None,
            ops: wgpu::Operations { load, store: wgpu::StoreOp::Store },
            depth_slice: None,
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    })
}

fn gpu() -> (wgpu::Device, wgpu::Queue, String) {
    use pollster::FutureExt as _;
    let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor::default());
    let adapter = instance
        .request_adapter(&wgpu::RequestAdapterOptions::default())
        .block_on()
        .expect("no gpu adapter");
    let info = adapter.get_info();
    let (device, queue) = adapter
        .request_device(&wgpu::DeviceDescriptor::default())
        .block_on()
        .expect("no gpu device");
    (device, queue, format!("{} ({:?})", info.name, info.backend))
}

fn texture(device: &wgpu::Device, width: u32, height: u32) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    })
}

/// Resident memory of the process in KiB.
fn rss_kib() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            let line = status.lines().find(|line| line.starts_with("VmRSS:"))?;
            line.split_whitespace().nth(1)?.parse().ok()
        })
        .unwrap_or(0)
}

struct Result {
    cpu: Duration,
    total: Duration,
    rendered: usize,
}

fn run(subject: &mut dyn Subject, device: &wgpu::Device, queue: &wgpu::Queue, view: &wgpu::TextureView, workload: Workload) -> Result {
    let (cols, rows) = subject.grid();
    // the first frame always draws everything, as after a ratatui resize
    for (x, y, cell) in frame_cells(Workload::Full, usize::MAX / 2, cols, rows) {
        subject.set(x, y, &cell);
    }
    let frames: Vec<_> = (0..WARMUP + FRAMES).map(|f| frame_cells(workload, f, cols, rows)).collect();
    let mut result = Result { cpu: Duration::ZERO, total: Duration::ZERO, rendered: 0 };
    for (f, cells) in frames.iter().enumerate() {
        let start = Instant::now();
        for (x, y, cell) in cells {
            subject.set(*x, *y, cell);
        }
        let rendered = subject.frame(device, queue, view);
        let cpu = start.elapsed();
        if rendered {
            device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        }
        let total = start.elapsed();
        if f >= WARMUP {
            result.cpu += cpu;
            result.total += total;
            result.rendered += usize::from(rendered);
        }
    }
    result
}

fn report(name: &str, subject: &mut dyn Subject, device: &wgpu::Device, queue: &wgpu::Queue, view: &wgpu::TextureView) {
    let (cols, rows) = subject.grid();
    println!("  {name}: {cols}x{rows} cells");
    for workload in [Workload::Full, Workload::Clock, Workload::Idle] {
        let r = run(subject, device, queue, view, workload);
        let per = |d: Duration| d.as_secs_f64() * 1e6 / FRAMES as f64;
        println!(
            "    {:<16} cpu {:>9.1} us/frame   cpu+gpu {:>9.1} us/frame   rendered {}/{}",
            workload.name(),
            per(r.cpu),
            per(r.total),
            r.rendered,
            FRAMES
        );
    }
}

/// Window sizes benchmarked: a 1080p overlay and a full width bar.
const SIZES: [(&str, u32, u32); 2] = [("1920x1080 panel", 1920, 1080), ("1920x24 bar", 1920, 24)];

#[test]
#[ignore = "benchmark, run with --ignored --nocapture"]
fn bench_renderer() {
    let (device, queue, name) = gpu();
    println!("\nnew renderer on {name}");
    for (label, width, height) in SIZES {
        for persistent in [false, true] {
            let rss = rss_kib();
            let target = texture(&device, width, height);
            let view = target.create_view(&wgpu::TextureViewDescriptor::default());
            let builder = WindowBuilder::new();
            let renderer = GridRenderer::new(&device, &queue, FORMAT, width, height, &builder).unwrap();
            let persistent = persistent.then(|| {
                let texture = texture(&device, width, height);
                let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
                (texture, view)
            });
            let mode = if persistent.is_some() { "damaged cells + copy" } else { "full redraw" };
            let mut new = New { renderer, persistent, target };
            report(&format!("{label}, {mode}"), &mut new, &device, &queue, &view);
            let (cols, rows) = new.grid();
            let cpu_bytes = cols as usize * rows as usize * (12 + 4);
            let target_bytes = if new.persistent.is_some() { u64::from(width * height * 4) } else { 0 };
            println!(
                "    memory: gpu buffers+atlas+persistent {} KiB, cpu grid {} KiB, process rss +{} KiB",
                (new.renderer.gpu_memory() + target_bytes) / 1024,
                cpu_bytes / 1024,
                rss_kib().saturating_sub(rss)
            );
            println!("    last frame: {:?}", new.renderer.stats);
        }
    }
}

/// Writes a PNG snapshot.
fn write_png(path: &std::path::Path, width: u32, height: u32, rgba: &[u8]) {
    std::fs::write(path, crate::offscreen::encode_png(width, height, rgba)).unwrap();
}

/// Renders `buffer` with a renderer of `width * height` pixels, composites
/// the result over a grey "desktop" and writes it as a PNG to `path`.
fn render_png(builder: &WindowBuilder, width: u32, height: u32, path: &str, scene: impl FnOnce(&mut GridRenderer)) {
    let (device, queue, _) = gpu();
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let mut renderer =
        GridRenderer::new(&device, &queue, wgpu::TextureFormat::Rgba8Unorm, width, height, builder).unwrap();
    scene(&mut renderer);
    renderer.prepare();

    let stride = (width * 4).div_ceil(256) * 256;
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: u64::from(stride * height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    {
        // padding strips in the window clear color, like `WgpuWindow` does
        let mut pass = begin_pass(&mut encoder, &view, true);
        renderer.draw(&mut pass, true);
    }
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(stride), rows_per_image: None },
        },
        texture.size(),
    );
    queue.submit(std::iter::once(encoder.finish()));
    readback.slice(..).map_async(wgpu::MapMode::Read, |r| r.unwrap());
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    let data = readback.slice(..).get_mapped_range();
    let mut rgba = Vec::with_capacity((width * height * 4) as usize);
    for row in data.chunks_exact(stride as usize) {
        for px in row[..(width * 4) as usize].chunks_exact(4) {
            let a = f32::from(px[3]) / 255.0;
            for &c in &px[..3] {
                rgba.push((f32::from(c) + 96.0 * (1.0 - a)).min(255.0) as u8);
            }
            rgba.push(255);
        }
    }
    write_png(std::path::Path::new(path), width, height, &rgba);
    println!("snapshot written to {path}");
}

/// Draws a ratatui buffer the way a `Terminal` sends it to the backend.
fn draw_buffer(renderer: &mut GridRenderer, buffer: &ratatui::buffer::Buffer) {
    for (x, y, cell) in ratatui::buffer::Buffer::empty(buffer.area).diff(buffer) {
        renderer.set_ratatui_cell(u32::from(x), u32::from(y), cell).unwrap();
    }
}

/// Renders a sample UI offscreen and writes it to `$RACLETTUI_SNAPSHOT`
/// (default `snapshot.png`), for checking the output by eye.
#[test]
#[ignore = "writes a snapshot image, run with --ignored"]
fn snapshot() {
    use ratatui::layout::Rect;
    use ratatui::style::{Style, Stylize};
    use ratatui::text::{Line, Span};
    use ratatui::widgets::{Block, BorderType, Paragraph, Widget};

    let font_size: f32 = std::env::var("RACLETTUI_SNAPSHOT_FONT_SIZE").ok().and_then(|s| s.parse().ok()).unwrap_or(17.0);
    let (width, height) = ((720.0 * font_size / 17.0) as u32, (300.0 * font_size / 17.0) as u32);
    let builder = WindowBuilder::new().set_bg_alpha(0.9).set_font_size(font_size);
    let path = std::env::var("RACLETTUI_SNAPSHOT").unwrap_or_else(|_| "snapshot.png".into());
    render_png(&builder, width, height, &path, |renderer| {
        let area = Rect::new(0, 0, renderer.cols() as u16, renderer.rows() as u16);
        let mut buffer = ratatui::buffer::Buffer::empty(area);
        let lines = vec![
            Line::from(vec![
                "regular ".into(),
                "bold ".bold(),
                "italic ".italic(),
                "bold-italic ".bold().italic(),
                "underlined ".underlined(),
                "crossed".crossed_out(),
            ]),
            Line::from(vec![
                "red ".red(),
                "green ".green(),
                "on blue ".on_blue(),
                "reversed ".reversed(),
                "dim ".dim(),
                Span::styled("rgb", Style::new().fg(ratatui::style::Color::Rgb(255, 160, 0))),
            ]),
            Line::from("─│┌┐└┘├┤┬┴┼ ━┃┏┓┗┛╋ ╭╮╰╯ ═║╔╗╚╝"),
            Line::from("▁▂▃▄▅▆▇█ ▏▎▍▌▋▊▉ ░▒▓ ▖▗▘▝▚▞"),
            Line::from("⣿⠿⡇⢸⣀⠉ braille   \u{e0b0}\u{e0b1}\u{e0b2}\u{e0b3} powerline"),
            Line::from("wide: 日本語テキスト 🦀🚀 ✓ ★ → λ"),
            Line::from("double ═║╔╗╚╝╠╣╦╩╬╒╓╞╟╤╥ dashed ┄┆╌╎ diagonal ╱╲╳"),
            Line::from("clusters: e\u{301} n\u{303} a\u{308} 👍🏽 🇫🇷 👨\u{200d}👩\u{200d}👧 ❤\u{fe0f}"),
            Line::from("The quick brown fox jumps over the lazy dog 0123456789"),
        ];
        let block = Block::bordered().border_type(BorderType::Rounded).title(" raclettui snapshot ");
        Paragraph::new(lines).block(block).render(area, &mut buffer);
        let inner = Rect::new(2, area.height.saturating_sub(4), 24, 3);
        Block::bordered().title(" plain ").render(inner, &mut buffer);
        let inner = Rect::new(28, area.height.saturating_sub(4), 18, 3);
        Block::bordered().border_type(BorderType::Thick).title(" thick ").render(inner, &mut buffer);
        let inner = Rect::new(48, area.height.saturating_sub(4), 18, 3);
        Block::bordered().border_type(BorderType::Double).title(" double ").render(inner, &mut buffer);
        draw_buffer(renderer, &buffer);
        renderer.set_cursor(Some((10, 11)));
    });
}

/// The README quickstart, for comparing with `assets/demo.png`; written to
/// `$RACLETTUI_SNAPSHOT` (default `quickstart.png`).
#[test]
#[ignore = "writes a snapshot image, run with --ignored"]
fn quickstart_snapshot() {
    use ratatui::style::{Color, Style};
    use ratatui::widgets::{Block, Paragraph, Widget};

    let builder = WindowBuilder::new().set_font_size(18.0).set_bg_alpha(0.5);
    let path = std::env::var("RACLETTUI_SNAPSHOT").unwrap_or_else(|_| "quickstart.png".into());
    render_png(&builder, 300, 300, &path, |renderer| {
        let area = ratatui::layout::Rect::new(0, 0, renderer.cols() as u16, renderer.rows() as u16);
        let mut buffer = ratatui::buffer::Buffer::empty(area);
        Paragraph::new("Hello World")
            .block(Block::bordered())
            .style(Style::new().fg(Color::Red).bg(Color::Blue))
            .render(area, &mut buffer);
        draw_buffer(renderer, &buffer);
    });
}

/// Fills the atlas past its maximum size with distinct glyphs: glyphs that
/// scrolled off screen must be evicted and every visible cell must still
/// have its glyph.
#[test]
#[ignore = "needs a GPU, run with --ignored"]
fn atlas_eviction() {
    let (device, queue, _) = gpu();
    let builder = WindowBuilder::new();
    let mut renderer = GridRenderer::new(&device, &queue, FORMAT, 800, 40, &builder).unwrap();
    let cols = renderer.cols();
    let mut cell = Cell::default();
    // more distinct glyphs than the largest atlas holds
    for (i, ch) in ('\u{4E00}'..'\u{9FFF}').take(14_000).enumerate() {
        cell.set_char(ch);
        renderer.set_ratatui_cell(i as u32 * 2 % (cols - 1), 0, &cell).unwrap();
    }
    renderer.prepare();
    // the cells written last (left halves at even columns) all have a glyph
    let glyphs: Vec<_> = renderer.visible_glyphs().collect();
    let missing = glyphs[..cols as usize - 1].iter().step_by(2).filter(|&&g| g == crate::atlas::NO_GLYPH).count();
    assert_eq!(missing, 0, "visible cells without a glyph");
    let (evictions, resets) = renderer.atlas_stats();
    println!("atlas after 14000 glyphs: {} KiB, {evictions} evictions, {resets} resets", renderer.gpu_memory() / 1024);
    assert!(evictions > 0, "the atlas never filled up");
    assert_eq!(resets, 0, "evicting off screen glyphs must be enough");
}

/// A new output scale re-rasterizes glyphs and keeps the content.
#[test]
#[ignore = "needs a GPU, run with --ignored"]
fn rescale_keeps_content() {
    let (device, queue, _) = gpu();
    let builder = WindowBuilder::new();
    let mut renderer = GridRenderer::new(&device, &queue, FORMAT, 400, 200, &builder).unwrap();
    let (cols, rows) = (renderer.cols(), renderer.rows());
    let (cell_w, _) = renderer.cell_size();
    let mut cell = Cell::default();
    cell.set_char('x');
    renderer.set_ratatui_cell(3, 2, &cell).unwrap();
    renderer.prepare();
    let before: Vec<_> = renderer.visible_glyphs().collect();

    renderer.set_scale(2.0).unwrap();
    renderer.resize(800, 400);
    assert_eq!((renderer.cols(), renderer.rows()), (cols, rows));
    assert!(renderer.cell_size().0 >= cell_w * 2 - 1);
    let after: Vec<_> = renderer.visible_glyphs().collect();
    assert_eq!(
        before.iter().map(|&g| g != crate::atlas::NO_GLYPH).collect::<Vec<_>>(),
        after.iter().map(|&g| g != crate::atlas::NO_GLYPH).collect::<Vec<_>>(),
        "the same cells show a glyph after rescaling"
    );
}

/// Cost of a full screen image: resizing it on the CPU, the first frame
/// (resolving and uploading every tile) and the frames after it.
#[cfg(feature = "image")]
#[test]
#[ignore = "benchmark, run with --ignored --nocapture"]
fn bench_image() {
    use ratatui_core::buffer::Buffer;
    use ratatui_core::layout::{Rect, Size};
    use ratatui_core::widgets::Widget;

    use crate::widgets::image::{DynamicImage, Image, Picker, Resize};

    let (device, queue, name) = gpu();
    println!("\nimage on {name}");
    let (width, height) = (1920, 1080);
    let target = texture(&device, width, height);
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());
    let mut renderer = GridRenderer::new(&device, &queue, FORMAT, width, height, &WindowBuilder::new()).unwrap();
    let (cols, rows) = (renderer.cols(), renderer.rows());
    let area = Rect::new(0, 0, cols as u16, rows as u16);

    // a 4K photo-like source, downscaled to the panel
    let source = ::image::RgbaImage::from_fn(3840, 2160, |x, y| {
        let h = (x.wrapping_mul(73_856_093) ^ y.wrapping_mul(19_349_663)).wrapping_mul(2_654_435_761);
        ::image::Rgba([(x / 15) as u8, (y / 9) as u8, (h >> 24) as u8, 255])
    });
    let picker = Picker::from_fontsize(renderer.cell_size().into());
    let start = Instant::now();
    let protocol = picker.new_protocol(DynamicImage::ImageRgba8(source), Size::new(area.width, area.height), Resize::Fit(None)).unwrap();
    println!("  resize 3840x2160 -> {:?} cells (CatmullRom): {:.1} ms", protocol.size(), start.elapsed().as_secs_f64() * 1e3);

    let mut buffer = Buffer::empty(area);
    Image::new(&protocol).render(area, &mut buffer);
    let frame = |renderer: &mut GridRenderer| {
        let start = Instant::now();
        for y in 0..rows as u16 {
            for x in 0..cols as u16 {
                renderer.set_ratatui_cell(u32::from(x), u32::from(y), &buffer[(x, y)]).unwrap();
            }
        }
        let rendered = renderer.needs_render();
        if rendered {
            let full = renderer.prepare();
            let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            crate::window::draw_pass(&mut encoder, &view, full, wgpu::Color::BLACK, renderer);
            queue.submit(std::iter::once(encoder.finish()));
            device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        }
        (start.elapsed(), rendered, renderer.stats.uploaded_bytes)
    };
    let (time, _, bytes) = frame(&mut renderer);
    println!(
        "  first frame ({} tiles): {:.2} ms, uploaded {} KiB",
        cols * rows,
        time.as_secs_f64() * 1e3,
        bytes / 1024
    );
    let mut total = Duration::ZERO;
    let mut rendered = 0;
    for _ in 0..FRAMES {
        let (time, r, _) = frame(&mut renderer);
        total += time;
        rendered += usize::from(r);
    }
    println!(
        "  unchanged frames (every cell set again): {:.1} us/frame, rendered {rendered}/{FRAMES}",
        total.as_secs_f64() * 1e6 / FRAMES as f64
    );
    println!("  gpu memory: {} KiB", renderer.gpu_memory() / 1024);
}
