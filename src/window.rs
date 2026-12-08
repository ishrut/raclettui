use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::rc::Rc;
use pollster::FutureExt as _;

use ratatui_core::layout::Position;
use ratatui_core::style::Modifier;
use wayland_client::Proxy;
use raw_window_handle::{
    RawDisplayHandle, RawWindowHandle, WaylandDisplayHandle, WaylandWindowHandle,
};

use super::render::{self, GridRenderer};
use super::utils;
use crate::colors::{RaclettuiColor, cell_colors};
use crate::event::{self, EventReader};
use crate::input::GridMetrics;
use crate::event::Event;
use crate::wayland::{self, SCALE_ONE, Wayland};
use crate::Error;
use crate::WindowBuilder;

/// A layer-shell window rendered on the GPU with `wgpu`.
///
/// Create it with [`WindowBuilder::build`], pass it to ratatui's
/// `Terminal::new` and read input with [`event::poll`] / [`event::read`].
///
/// Only cells that changed are uploaded to the GPU, and when nothing changed
/// since the last frame, drawing does not render or commit anything.
pub struct WgpuWindow {
    // fields are dropped in declaration order: gpu resources first, then the
    // wgpu surface and finally the wayland objects it points to
    pub(crate) grid_renderer: GridRenderer,
    wgpu_surface: wgpu::Surface<'static>,
    wgpu_device: wgpu::Device,
    wgpu_queue: wgpu::Queue,
    wgpu_config: wgpu::SurfaceConfiguration,
    /// Format the grid is rendered in, the non-sRGB variant of the surface format.
    view_format: wgpu::TextureFormat,
    /// Premultiplied color of the padding right / below the grid.
    clear_color: wgpu::Color,
    /// Keeps the previous frame, so only damaged cells are drawn and the
    /// result is copied to the swapchain. Only with incremental rendering
    /// enabled and a surface that can be copied to; otherwise every frame is
    /// drawn completely.
    persistent: Option<PersistentTarget>,
    pub(crate) cursor: Position,
    pub(crate) cursor_visible: bool,

    /// Shared with the window's [`EventReader`]s.
    wayland: Rc<RefCell<Wayland>>,
}

impl WindowBuilder {
    /// Connects to the compositor, creates the layer surface, waits for it
    /// to be configured and sets up a wgpu device rendering to it.
    ///
    /// The window becomes the source of the free [`event::poll`] and
    /// [`event::read`] functions on this thread.
    pub fn build(self) -> Result<WgpuWindow, Error> {
        let mut wayland = wayland::connect(&self)?;

        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: wgpu::Backends::default(),
            flags: wgpu::InstanceFlags::default(),
            memory_budget_thresholds: wgpu::MemoryBudgetThresholds::default(),
            backend_options: wgpu::BackendOptions::default(),
        });

        let display_ptr = NonNull::new(wayland.conn.backend().display_ptr() as *mut c_void)
            .ok_or(Error::WgpuWindowError)?;
        let surface = wayland.state.surface.as_ref().ok_or(Error::WaylandSurfaceConfigurationError)?;
        let surface_ptr = NonNull::new(surface.id().as_ptr() as *mut c_void)
            .ok_or(Error::WgpuWindowError)?;

        // SAFETY: the display and surface outlive the wgpu surface, which is
        // dropped first (see the field order of `WgpuWindow`). Event readers
        // may keep the wayland objects alive even longer.
        let wgpu_surface = unsafe {
            instance.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
                raw_display_handle: RawDisplayHandle::Wayland(WaylandDisplayHandle::new(display_ptr)),
                raw_window_handle: RawWindowHandle::Wayland(WaylandWindowHandle::new(surface_ptr)),
            })
        }
        .map_err(|_| Error::WgpuWindowError)?;

        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptionsBase {
                power_preference: wgpu::PowerPreference::default(),
                force_fallback_adapter: false,
                compatible_surface: Some(&wgpu_surface),
            })
            .block_on()
            .map_err(Error::WgpuAdapterError)?;

        let (wgpu_device, wgpu_queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("Default Wgpu Device"),
                required_features: wgpu::Features::empty(),
                experimental_features: wgpu::ExperimentalFeatures::disabled(),
                required_limits: wgpu::Limits::default(),
                // whether to favor performance or memory, performance is default
                memory_hints: Default::default(),
                trace: wgpu::Trace::Off,
            })
            .block_on()
            .map_err(Error::WgpuRequestDeviceError)?;

        let wgpu_config = utils::wgpu_get_surface_config(
            &wgpu_surface,
            &adapter,
            wayland.state.width,
            wayland.state.height,
            self.incremental_rendering,
        )?;
        wgpu_surface.configure(&wgpu_device, &wgpu_config);
        let view_format = wgpu_config.format.remove_srgb_suffix();

        let grid_renderer = GridRenderer::new(
            &wgpu_device,
            &wgpu_queue,
            view_format,
            wgpu_config.width,
            wgpu_config.height,
            &self,
        )?;

        let (r, g, b, a) = cell_colors(&Default::default()).1.set_alpha(self.bg_alpha).to_rgba();
        let a = f64::from(a) / 255.0;
        let clear_color = wgpu::Color {
            r: f64::from(r) / 255.0 * a,
            g: f64::from(g) / 255.0 * a,
            b: f64::from(b) / 255.0 * a,
            a,
        };

        let persistent = wgpu_config
            .usage
            .contains(wgpu::TextureUsages::COPY_DST)
            .then(|| PersistentTarget::new(&wgpu_device, &wgpu_config, view_format));

        wayland.state.input.grid = grid_metrics(&grid_renderer);
        let wayland = Rc::new(RefCell::new(wayland));
        // the free `event::poll` / `event::read` functions read this window
        event::set_current(&wayland);

        Ok(WgpuWindow {
            grid_renderer,
            wgpu_surface,
            wgpu_device,
            wgpu_queue,
            wgpu_config,
            view_format,
            clear_color,
            persistent,
            cursor: Position::ORIGIN,
            cursor_visible: false,
            wayland,
        })
    }
}

impl WgpuWindow {
    /// Returns a handle reading this window's [`Event`](crate::event::Event)s.
    ///
    /// Only needed with several windows on one thread, otherwise use
    /// [`event::poll`] and [`event::read`]. Call this before moving the window
    /// into a ratatui `Terminal`.
    pub fn event_reader(&self) -> EventReader {
        EventReader { wayland: self.wayland.clone() }
    }

    /// Window width in logical pixels.
    pub fn width(&self) -> u32 {
        self.wayland.borrow().state.width
    }

    /// Window height in logical pixels.
    pub fn height(&self) -> u32 {
        self.wayland.borrow().state.height
    }

    /// Number of `(columns, rows)` in the cell grid.
    ///
    /// Follows the size configured by the compositor, even before the next
    /// draw resizes the grid.
    pub fn grid_size(&self) -> (u32, u32) {
        let wayland = self.wayland.borrow();
        let state = &wayland.state;
        let (cell_w, cell_h) = self.grid_renderer.cell_size();
        let renderer_scale = f64::from(self.grid_renderer.scale());
        if (f64::from(state.scale120) / f64::from(SCALE_ONE) - renderer_scale).abs() < f64::EPSILON {
            let (width, height) = state.physical_size();
            render::grid_size(width, height, (cell_w, cell_h))
        } else {
            // the scale changed and glyphs are not rasterized at the new
            // scale yet: assume cells keep their logical size
            let cells = |len: u32, cell: u32| (f64::from(len) * renderer_scale / f64::from(cell.max(1))) as u32;
            (cells(state.width, cell_w), cells(state.height, cell_h))
        }
    }

    /// Size of the buffer in physical pixels, the window size times the
    /// output scale.
    pub fn physical_size(&self) -> (u32, u32) {
        self.wayland.borrow().state.physical_size()
    }

    /// Scale factor of the output the window is shown on, e.g. `1.25`.
    pub fn scale_factor(&self) -> f64 {
        f64::from(self.wayland.borrow().state.scale120) / f64::from(SCALE_ONE)
    }

    /// Size of a cell in physical pixels.
    pub fn cell_size(&self) -> (u32, u32) {
        self.grid_renderer.cell_size()
    }

    /// Sets the character and colors of the cell at column `x`, row `y`,
    /// without going through ratatui. Call [`render`](Self::render) to show it.
    ///
    /// Colors are used as is, without applying the window's alpha settings.
    pub fn set_cell(
        &mut self,
        x: u32,
        y: u32,
        ch: char,
        fg: RaclettuiColor,
        bg: RaclettuiColor,
    ) -> Result<(), Error> {
        self.sync_size();
        let wide = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(1) > 1;
        self.grid_renderer.set_cell(x, y, ch, wide, fg, bg, Modifier::empty())
    }

    /// Applies a size or scale change from the compositor to the surface,
    /// the glyphs and the grid.
    pub(crate) fn sync_size(&mut self) {
        let (logical, (width, height), scale120) = {
            let wayland = self.wayland.borrow();
            let state = &wayland.state;
            ((state.width, state.height), state.physical_size(), state.scale120)
        };
        let scale = scale120 as f32 / SCALE_ONE as f32;
        let rescaled = scale != self.grid_renderer.scale();
        if !rescaled && (width, height) == (self.wgpu_config.width, self.wgpu_config.height) {
            return;
        }
        if rescaled && let Err(e) = self.grid_renderer.set_scale(scale) {
            eprintln!("raclettui: unable to scale the font: {e}");
        }
        self.wgpu_config.width = width.max(1);
        self.wgpu_config.height = height.max(1);
        self.wgpu_surface.configure(&self.wgpu_device, &self.wgpu_config);
        self.grid_renderer.resize(width, height);
        if self.persistent.is_some() {
            self.persistent = Some(PersistentTarget::new(&self.wgpu_device, &self.wgpu_config, self.view_format));
        }

        let mut wayland = self.wayland.borrow_mut();
        let state = &mut wayland.state;
        // both take effect with the next commit, together with the new buffer
        if let Some(viewport) = &state.viewport {
            viewport.set_destination(logical.0.max(1) as i32, logical.1.max(1) as i32);
        } else if let Some(surface) = &state.surface {
            surface.set_buffer_scale((scale120 / SCALE_ONE).max(1) as i32);
        }
        let old = state.input.grid;
        let new = grid_metrics(&self.grid_renderer);
        state.input.grid = new;
        // the guess made when the configure event arrived may be off by a cell
        if (old.cols, old.rows) != (new.cols, new.rows) {
            state.input.push(Event::Resize(new.cols, new.rows));
        }
    }

    /// Renders the grid if anything changed since the last frame.
    ///
    /// Waits until the compositor is ready for a new frame first, which paces
    /// rendering to the refresh rate of the output. When nothing changed this
    /// returns immediately without rendering. While the surface is hidden
    /// and the compositor sends no frame callbacks, this doesn't block
    /// either: the changes are rendered on the first draw after the surface
    /// is shown again.
    pub fn render(&mut self) -> Result<(), Error> {
        self.sync_size();
        if !self.grid_renderer.needs_render() {
            return Ok(());
        }
        if !self.wayland.borrow_mut().wait_for_frame()? {
            // hidden surface: keep the damage, render once it is shown again
            return Ok(());
        }
        // the compositor may have resized the surface in the meantime
        self.sync_size();

        let output = match self.wgpu_surface.get_current_texture() {
            Ok(output) => output,
            Err(wgpu::SurfaceError::Outdated | wgpu::SurfaceError::Lost) => {
                self.wgpu_surface.configure(&self.wgpu_device, &self.wgpu_config);
                self.wgpu_surface
                    .get_current_texture()
                    .map_err(Error::WgpuSurfaceError)?
            }
            Err(wgpu::SurfaceError::Timeout) => {
                // nothing was committed so no frame callback will fire; the
                // damage is kept and rendered on the next call
                self.wayland.borrow_mut().state.needs_redraw = true;
                return Ok(());
            }
            Err(e) => return Err(Error::WgpuSurfaceError(e)),
        };
        let full = self.grid_renderer.prepare();
        let mut encoder = self.wgpu_device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("Grid Encoder"),
        });
        match &self.persistent {
            // draw the damaged cells over the previous frame, then copy it
            Some(target) => {
                draw_pass(&mut encoder, &target.view, full, self.clear_color, &mut self.grid_renderer);
                encoder.copy_texture_to_texture(
                    target.texture.as_image_copy(),
                    output.texture.as_image_copy(),
                    target.texture.size(),
                );
            }
            None => {
                let view = output.texture.create_view(&wgpu::TextureViewDescriptor {
                    format: Some(self.view_format),
                    ..Default::default()
                });
                draw_pass(&mut encoder, &view, true, self.clear_color, &mut self.grid_renderer);
            }
        }
        self.wgpu_queue.submit(std::iter::once(encoder.finish()));

        // the frame callback must be requested before present() commits the surface
        {
            let mut wayland = self.wayland.borrow_mut();
            let qh = wayland.queue.handle();
            wayland.state.request_frame(&qh)?;
        }
        output.present();
        Ok(())
    }
}

/// Texture keeping the last frame between renders.
struct PersistentTarget {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
}

impl PersistentTarget {
    fn new(device: &wgpu::Device, config: &wgpu::SurfaceConfiguration, view_format: wgpu::TextureFormat) -> Self {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Persistent Frame"),
            size: wgpu::Extent3d { width: config.width.max(1), height: config.height.max(1), depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            // same format as the surface, so it can be copied to it
            format: config.format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[view_format],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor {
            format: Some(view_format),
            ..Default::default()
        });
        Self { texture, view }
    }
}

/// Records the grid pass into `view`, clearing it first when drawing everything.
fn draw_pass(
    encoder: &mut wgpu::CommandEncoder,
    view: &wgpu::TextureView,
    full: bool,
    clear_color: wgpu::Color,
    renderer: &mut GridRenderer,
) {
    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("Grid Pass"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
            resolve_target: None,
            ops: wgpu::Operations {
                // the grid covers everything but the padding strips
                load: if full { wgpu::LoadOp::Clear(clear_color) } else { wgpu::LoadOp::Load },
                store: wgpu::StoreOp::Store,
            },
            depth_slice: None,
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    });
    renderer.draw(&mut pass, full);
}

/// Cell geometry of the renderer in logical pixels, used to map pointer
/// positions (which are logical) to cells.
fn grid_metrics(renderer: &GridRenderer) -> GridMetrics {
    let (cell_width, cell_height) = renderer.cell_size();
    let scale = f64::from(renderer.scale());
    GridMetrics {
        cell_width: f64::from(cell_width) / scale,
        cell_height: f64::from(cell_height) / scale,
        cols: renderer.cols().min(u32::from(u16::MAX)) as u16,
        rows: renderer.rows().min(u32::from(u16::MAX)) as u16,
    }
}
