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
use crate::wayland::{self, Wayland};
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

        let wgpu_config = utils::wgpu_get_surface_config(&wgpu_surface, &adapter, wayland.state.width, wayland.state.height)?;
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

    /// Window width in pixels.
    pub fn width(&self) -> u32 {
        self.wayland.borrow().state.width
    }

    /// Window height in pixels.
    pub fn height(&self) -> u32 {
        self.wayland.borrow().state.height
    }

    /// Number of `(columns, rows)` in the cell grid.
    ///
    /// Follows the size configured by the compositor, even before the next
    /// draw resizes the grid.
    pub fn grid_size(&self) -> (u32, u32) {
        render::grid_size(self.width(), self.height(), self.grid_renderer.cell_size())
    }

    /// Size of a cell in pixels.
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

    /// Applies a size change from the compositor to the surface and the grid.
    pub(crate) fn sync_size(&mut self) {
        let (width, height) = {
            let wayland = self.wayland.borrow();
            (wayland.state.width, wayland.state.height)
        };
        if (width, height) == (self.wgpu_config.width, self.wgpu_config.height) {
            return;
        }
        self.wgpu_config.width = width;
        self.wgpu_config.height = height;
        self.wgpu_surface.configure(&self.wgpu_device, &self.wgpu_config);
        self.grid_renderer.resize(width, height);
        self.wayland.borrow_mut().state.input.grid = grid_metrics(&self.grid_renderer);
    }

    /// Renders the grid if anything changed since the last frame.
    ///
    /// Waits until the compositor is ready for a new frame first, which paces
    /// rendering to the refresh rate of the output. When nothing changed this
    /// returns immediately without rendering.
    pub fn render(&mut self) -> Result<(), Error> {
        self.sync_size();
        if !self.grid_renderer.needs_render() {
            return Ok(());
        }
        self.wayland.borrow_mut().wait_for_frame()?;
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
        let view = output.texture.create_view(&wgpu::TextureViewDescriptor {
            format: Some(self.view_format),
            ..Default::default()
        });

        self.grid_renderer.prepare();
        let mut encoder = self.wgpu_device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("Grid Encoder"),
        });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Grid Pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        // the grid covers everything but the padding strips
                        load: wgpu::LoadOp::Clear(self.clear_color),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            self.grid_renderer.draw(&mut pass);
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

/// Cell geometry of the renderer, used to map pointer positions to cells.
fn grid_metrics(renderer: &GridRenderer) -> GridMetrics {
    let (cell_width, cell_height) = renderer.cell_size();
    GridMetrics {
        cell_width: f64::from(cell_width),
        cell_height: f64::from(cell_height),
        cols: renderer.cols().min(u32::from(u16::MAX)) as u16,
        rows: renderer.rows().min(u32::from(u16::MAX)) as u16,
    }
}
