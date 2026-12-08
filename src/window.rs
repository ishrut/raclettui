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

use super::render::GridRenderer;
use super::utils;
use crate::colors::RaclettuiColor;
use crate::event::{self, Event, EventReader};
use crate::input::GridMetrics;
use crate::wayland::{self, Wayland};
use crate::Error;
use crate::WindowBuilder;

/// A layer-shell window rendered on the GPU with `wgpu`.
///
/// Create it with [`WindowBuilder::build`], pass it to ratatui's
/// `Terminal::new` and read input with [`event::poll`] / [`event::read`].
pub struct WgpuWindow {
    // fields are dropped in declaration order: gpu resources first, then the
    // wgpu surface and finally the wayland objects it points to
    pub(crate) grid_renderer: GridRenderer,
    wgpu_surface: wgpu::Surface<'static>,
    wgpu_device: wgpu::Device,
    wgpu_queue: wgpu::Queue,
    wgpu_config: wgpu::SurfaceConfiguration,
    pub(crate) cursor: Position,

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
        let font_system = self.get_font_system()?;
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

        let grid_renderer = GridRenderer::new(
            &wgpu_config,
            &wgpu_device,
            &wgpu_queue,
            &self,
        )?;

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
            cursor: Position::ORIGIN,
            wayland,
        })
    }
}

impl WgpuWindow {
    /// Returns a handle reading this window's [`Event`]s.
    ///
    /// Only needed with several windows on one thread, otherwise use
    /// [`event::poll`] and [`event::read`]. Call this before moving the window
    /// into a ratatui `Terminal`.
    pub fn event_reader(&self) -> EventReader {
        EventReader { wayland: self.wayland.clone() }
    }

    /// Window width in pixels.
    pub fn width(&self) -> u32 {
        self.wgpu_config.width
    }

    /// Window height in pixels.
    pub fn height(&self) -> u32 {
        self.wgpu_config.height
    }

    /// Number of `(columns, rows)` in the cell grid.
    pub fn grid_size(&self) -> (u32, u32) {
        (self.grid_renderer.grid.cols, self.grid_renderer.grid.rows)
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
        let grid = &mut self.grid_renderer.grid;
        grid.set_bg(y, x, bg)?;
        grid.set_ch(y, x, ch, fg, Modifier::empty(), &mut self.grid_renderer.font_system)
    }

    /// Waits until the compositor is ready for a new frame and renders the grid.
    ///
    /// If the compositor resized the surface in the meantime, the grid is
    /// resized and cleared and, if the number of cells changed, an
    /// [`Event::Resize`] is emitted. ratatui then redraws everything on its
    /// next draw.
    pub fn render(&mut self) -> Result<(), Error> {
        let mut wayland = self.wayland.borrow_mut();
        wayland.wait_for_frame()?;

        let (width, height) = (wayland.state.width, wayland.state.height);
        if (width, height) != (self.wgpu_config.width, self.wgpu_config.height) {
            self.wgpu_config.width = width;
            self.wgpu_config.height = height;
            self.wgpu_surface.configure(&self.wgpu_device, &self.wgpu_config);
            self.grid_renderer.resize(width, height);

            let old = wayland.state.input.grid;
            let new = grid_metrics(&self.grid_renderer);
            wayland.state.input.grid = new;
            // like a terminal, only a change of the cell grid is reported
            if (old.cols, old.rows) != (new.cols, new.rows) {
                wayland.state.input.push(Event::Resize(new.cols, new.rows));
            }
        }

        let output = match self.wgpu_surface.get_current_texture() {
            Ok(output) => output,
            Err(wgpu::SurfaceError::Outdated | wgpu::SurfaceError::Lost) => {
                self.wgpu_surface.configure(&self.wgpu_device, &self.wgpu_config);
                self.wgpu_surface
                    .get_current_texture()
                    .map_err(Error::WgpuSurfaceError)?
            }
            Err(wgpu::SurfaceError::Timeout) => {
                // nothing was committed so no frame callback will fire, retry on the next frame
                wayland.state.needs_redraw = true;
                return Ok(());
            }
            Err(e) => return Err(Error::WgpuSurfaceError(e)),
        };
        let view = output
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());

        let mut encoder = self.wgpu_device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("Render Encoder"),
        });

        {
            let window_bg = RaclettuiColor::DEFAULT_BG
                .set_alpha(self.grid_renderer.grid.bg_alpha)
                .to_linear();
            let mut render_pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Render Pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: window_bg[0] as f64,
                            g: window_bg[1] as f64,
                            b: window_bg[2] as f64,
                            a: window_bg[3] as f64,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            self.grid_renderer.render_background(&self.wgpu_device, &mut render_pass);
            self.grid_renderer.render_text(&self.wgpu_queue, &self.wgpu_device, &mut render_pass)?;
        }
        self.wgpu_queue.submit(std::iter::once(encoder.finish()));

        // the frame callback must be requested before present() commits the surface
        let qh = wayland.queue.handle();
        wayland.state.request_frame(&qh)?;
        output.present();
        Ok(())
    }
}

/// Cell geometry of the renderer, used to map pointer positions to cells.
fn grid_metrics(renderer: &GridRenderer) -> GridMetrics {
    let grid = &renderer.grid;
    GridMetrics {
        cell_width: f64::from(grid.cell_width),
        cell_height: f64::from(grid.cell_height),
        cols: grid.cols.min(u32::from(u16::MAX)) as u16,
        rows: grid.rows.min(u32::from(u16::MAX)) as u16,
    }
}
