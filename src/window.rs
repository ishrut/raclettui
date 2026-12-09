use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::ManuallyDrop;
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
use crate::wayland::{SCALE_ONE, SurfaceId, Wayland};
use crate::Error;
use crate::WindowBuilder;

/// A wgpu instance, adapter and device, shared by the windows of a
/// [`SessionLock`](crate::lock::SessionLock) and used by
/// [`Offscreen`](crate::offscreen::Offscreen) renderers.
#[derive(Clone)]
pub(crate) struct Gpu {
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
}

impl Gpu {
    /// Picks an adapter, able to present to `surface` when given.
    pub fn new(instance: wgpu::Instance, surface: Option<&wgpu::Surface<'_>>) -> Result<Self, Error> {
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptionsBase {
                power_preference: wgpu::PowerPreference::default(),
                force_fallback_adapter: false,
                compatible_surface: surface,
            })
            .block_on()
            .map_err(Error::WgpuAdapterError)?;
        let (device, queue) = adapter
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
        Ok(Self { instance, adapter, device, queue })
    }

    pub fn instance() -> wgpu::Instance {
        wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: wgpu::Backends::default(),
            flags: wgpu::InstanceFlags::default(),
            memory_budget_thresholds: wgpu::MemoryBudgetThresholds::default(),
            backend_options: wgpu::BackendOptions::default(),
        })
    }
}

/// A layer-shell window rendered on the GPU with `wgpu`.
///
/// Create it with [`WindowBuilder::build`], pass it to ratatui's
/// `Terminal::new` and read input with [`event::poll`] / [`event::read`].
/// The windows of a [`SessionLock`](crate::lock::SessionLock) are
/// `WgpuWindow`s too.
///
/// Only cells that changed are uploaded to the GPU, and when nothing changed
/// since the last frame, drawing does not render or commit anything.
pub struct WgpuWindow {
    // the gpu resources must go before the wayland surface they render to:
    // the wgpu surface is dropped by hand in `Drop`, before the wayland
    // surface is destroyed
    pub(crate) grid_renderer: GridRenderer,
    wgpu_surface: ManuallyDrop<wgpu::Surface<'static>>,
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

    /// The connection, shared with the window's [`EventReader`]s and the
    /// other windows of a session lock.
    wayland: Rc<RefCell<Wayland>>,
    surface: SurfaceId,
}

impl WindowBuilder {
    /// Connects to the compositor, creates the layer surface, waits for it
    /// to be configured and sets up a wgpu device rendering to it.
    ///
    /// The window becomes the source of the free [`event::poll`] and
    /// [`event::read`] functions on this thread.
    pub fn build(self) -> Result<WgpuWindow, Error> {
        let mut wayland = Wayland::connect(&self)?;
        let surface = wayland.create_layer_surface(&self)?;
        let wayland = Rc::new(RefCell::new(wayland));
        let (window, _) = WgpuWindow::new(wayland.clone(), surface, &self, None)?;
        // the free `event::poll` / `event::read` functions read this window
        event::set_current(&wayland);
        Ok(window)
    }
}

impl WgpuWindow {
    /// Sets up rendering to the configured surface `surface` of `wayland`,
    /// with the device of `gpu` or a new one. Returns the device used.
    pub(crate) fn new(
        wayland: Rc<RefCell<Wayland>>,
        surface: SurfaceId,
        builder: &WindowBuilder,
        gpu: Option<&Gpu>,
    ) -> Result<(Self, Gpu), Error> {
        let instance = gpu.map_or_else(Gpu::instance, |gpu| gpu.instance.clone());
        let (wgpu_surface, width, height) = {
            let wayland = wayland.borrow();
            let display_ptr = NonNull::new(wayland.conn.backend().display_ptr() as *mut c_void)
                .ok_or(Error::WgpuWindowError)?;
            let state = wayland.state.surface(surface).ok_or(Error::WaylandSurfaceConfigurationError)?;
            let surface_ptr = NonNull::new(state.surface.id().as_ptr() as *mut c_void)
                .ok_or(Error::WgpuWindowError)?;
            // SAFETY: the display and surface outlive the wgpu surface, which
            // is dropped before the wayland surface is destroyed (see `Drop`),
            // and the connection is kept alive by the `Rc` held by the window.
            let wgpu_surface = unsafe {
                instance.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
                    raw_display_handle: RawDisplayHandle::Wayland(WaylandDisplayHandle::new(display_ptr)),
                    raw_window_handle: RawWindowHandle::Wayland(WaylandWindowHandle::new(surface_ptr)),
                })
            }
            .map_err(|_| Error::WgpuWindowError)?;
            (wgpu_surface, state.width, state.height)
        };
        let gpu = match gpu {
            Some(gpu) => gpu.clone(),
            None => Gpu::new(instance, Some(&wgpu_surface))?,
        };

        let wgpu_config = utils::wgpu_get_surface_config(
            &wgpu_surface,
            &gpu.adapter,
            width.max(1),
            height.max(1),
            builder.incremental_rendering,
        )?;
        wgpu_surface.configure(&gpu.device, &wgpu_config);
        let view_format = wgpu_config.format.remove_srgb_suffix();

        let grid_renderer = GridRenderer::new(
            &gpu.device,
            &gpu.queue,
            view_format,
            wgpu_config.width,
            wgpu_config.height,
            builder,
        )?;

        let (r, g, b, a) = cell_colors(&Default::default()).1.set_alpha(builder.bg_alpha).to_rgba();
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
            .then(|| PersistentTarget::new(&gpu.device, &wgpu_config, view_format));

        wayland.borrow_mut().state.set_grid(surface, grid_metrics(&grid_renderer));

        let mut window = WgpuWindow {
            grid_renderer,
            wgpu_surface: ManuallyDrop::new(wgpu_surface),
            wgpu_device: gpu.device.clone(),
            wgpu_queue: gpu.queue.clone(),
            wgpu_config,
            view_format,
            clear_color,
            persistent,
            cursor: Position::ORIGIN,
            cursor_visible: false,
            wayland,
            surface,
        };
        // the surface may be scaled already
        window.sync_size();
        Ok((window, gpu))
    }

    /// Returns a handle reading this window's [`Event`](crate::event::Event)s.
    ///
    /// Only needed with several windows on one thread, otherwise use
    /// [`event::poll`] and [`event::read`]. Call this before moving the window
    /// into a ratatui `Terminal`.
    pub fn event_reader(&self) -> EventReader {
        EventReader { wayland: self.wayland.clone() }
    }

    /// Whether the compositor closed the window, e.g. because its output
    /// was unplugged. A closed window can't be drawn to anymore.
    pub fn is_closed(&self) -> bool {
        self.wayland.borrow().state.surface(self.surface).is_none_or(|s| s.closed)
    }

    /// Whether the window is hidden: the compositor stopped sending frame
    /// callbacks (the surface is covered, on a hidden workspace or the
    /// output is off). Known after a draw tried to render. Animations can
    /// slow down or pause while this is `true`; drawing keeps working and
    /// the last changes are shown once the window is visible again.
    pub fn is_hidden(&self) -> bool {
        self.wayland.borrow().state.surface(self.surface).is_some_and(|s| s.frame_stalled)
    }

    /// Window width in logical pixels.
    pub fn width(&self) -> u32 {
        self.wayland.borrow().state.surface(self.surface).map_or(0, |s| s.width)
    }

    /// Window height in logical pixels.
    pub fn height(&self) -> u32 {
        self.wayland.borrow().state.surface(self.surface).map_or(0, |s| s.height)
    }

    /// Number of `(columns, rows)` in the cell grid.
    ///
    /// Follows the size configured by the compositor, even before the next
    /// draw resizes the grid.
    pub fn grid_size(&self) -> (u32, u32) {
        let wayland = self.wayland.borrow();
        let Some(state) = wayland.state.surface(self.surface) else {
            return (self.grid_renderer.cols(), self.grid_renderer.rows());
        };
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
        self.wayland.borrow().state.surface(self.surface).map_or((0, 0), |s| s.physical_size())
    }

    /// Scale factor of the output the window is shown on, e.g. `1.25`.
    pub fn scale_factor(&self) -> f64 {
        let scale120 = self.wayland.borrow().state.surface(self.surface).map_or(SCALE_ONE, |s| s.scale120);
        f64::from(scale120) / f64::from(SCALE_ONE)
    }

    /// Changes the opacity of the background, like
    /// [`WindowBuilder::set_bg_alpha`] at runtime (to fade a bar out, for
    /// instance). Cells already drawn keep their opacity until they change:
    /// call ratatui's `Terminal::clear` after it to redraw everything.
    pub fn set_bg_alpha(&mut self, alpha: f32) {
        let alpha = alpha.clamp(0.0, 1.0);
        self.grid_renderer.set_bg_alpha(alpha);
        let (r, g, b, _) = cell_colors(&Default::default()).1.to_rgba();
        let a = f64::from(alpha);
        self.clear_color = wgpu::Color { r: f64::from(r) / 255.0 * a, g: f64::from(g) / 255.0 * a, b: f64::from(b) / 255.0 * a, a };
    }

    /// Size of a cell in physical pixels.
    pub fn cell_size(&self) -> (u32, u32) {
        self.grid_renderer.cell_size()
    }

    /// A [`Picker`](crate::widgets::image::Picker) making images for this
    /// window's cells. Get a new one after the output scale changed.
    #[cfg(feature = "image")]
    #[cfg_attr(docsrs, doc(cfg(feature = "image")))]
    pub fn picker(&self) -> crate::widgets::image::Picker {
        crate::widgets::image::Picker::from_fontsize(self.cell_size().into())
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
        let Some((logical, (width, height), scale120)) = ({
            let wayland = self.wayland.borrow();
            wayland
                .state
                .surface(self.surface)
                .map(|state| ((state.width, state.height), state.physical_size(), state.scale120))
        }) else {
            return;
        };
        let scale = scale120 as f32 / SCALE_ONE as f32;
        let rescaled = scale != self.grid_renderer.scale();
        let (width, height) = (width.max(1), height.max(1));
        if !rescaled && (width, height) == (self.wgpu_config.width, self.wgpu_config.height) {
            return;
        }
        if rescaled && let Err(e) = self.grid_renderer.set_scale(scale) {
            eprintln!("raclettui: unable to scale the font: {e}");
        }
        self.wgpu_config.width = width;
        self.wgpu_config.height = height;
        self.wgpu_surface.configure(&self.wgpu_device, &self.wgpu_config);
        self.grid_renderer.resize(width, height);
        if self.persistent.is_some() {
            self.persistent = Some(PersistentTarget::new(&self.wgpu_device, &self.wgpu_config, self.view_format));
        }

        let mut wayland = self.wayland.borrow_mut();
        let state = &mut wayland.state;
        let Some(surface) = state.surface(self.surface) else { return };
        // both take effect with the next commit, together with the new buffer
        if let Some(viewport) = &surface.viewport {
            viewport.set_destination(logical.0.max(1) as i32, logical.1.max(1) as i32);
        } else {
            surface.surface.set_buffer_scale((scale120 / SCALE_ONE).max(1) as i32);
        }
        let old = surface.grid;
        let new = grid_metrics(&self.grid_renderer);
        state.set_grid(self.surface, new);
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
        if self.is_closed() {
            return Err(Error::WindowClosed);
        }
        self.sync_size();
        if !self.grid_renderer.needs_render() {
            return Ok(());
        }
        if !self.wayland.borrow_mut().wait_for_frame(self.surface)? {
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
                if let Some(surface) = self.wayland.borrow_mut().state.surface_mut(self.surface) {
                    surface.needs_redraw = true;
                }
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
            wayland.state.request_frame(self.surface, &qh)?;
        }
        output.present();
        Ok(())
    }
}

impl Drop for WgpuWindow {
    fn drop(&mut self) {
        // SAFETY: the surface is not used after this, and dropped exactly once
        unsafe { ManuallyDrop::drop(&mut self.wgpu_surface) };
        // with a shared connection (session lock) the surface must be
        // destroyed explicitly, the connection stays open
        if let Ok(mut wayland) = self.wayland.try_borrow_mut() {
            wayland.destroy_surface(self.surface);
        }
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
pub(crate) fn draw_pass(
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
