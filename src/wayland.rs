//! Wayland connection, outputs and surface handling.
//!
//! One connection can hold several surfaces: a [`WgpuWindow`](crate::WgpuWindow)
//! built with [`WindowBuilder::build`] owns a connection with a single layer
//! surface, a [`SessionLock`](crate::lock::SessionLock) owns one connection
//! with a lock surface per output. Per surface state lives in
//! [`SurfaceState`], indexed by a [`SurfaceId`] that is also the user data of
//! the surface's Wayland objects.
//!
//! Keyboard and pointer input is handled in [`crate::input`].

use std::io;
use std::time::{Duration, Instant};

use wayland_backend::client::WaylandError;
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop,
    protocol::{wl_callback, wl_compositor, wl_data_device_manager, wl_output, wl_region, wl_registry, wl_seat, wl_surface},
};
use wayland_protocols::ext::session_lock::v1::client::{
    ext_session_lock_manager_v1::ExtSessionLockManagerV1,
    ext_session_lock_surface_v1::{self, ExtSessionLockSurfaceV1},
    ext_session_lock_v1::{self, ExtSessionLockV1},
};
use wayland_protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
    wp_fractional_scale_v1::{self, WpFractionalScaleV1},
};
use wayland_protocols::wp::viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::ZwlrLayerShellV1,
    zwlr_layer_surface_v1::{self, ZwlrLayerSurfaceV1},
};

use crate::{builder::WindowBuilder, event::Event, input::{GridMetrics, Input}, Error};

/// Scale factor 1 in the units of `wp_fractional_scale_v1` (1/120).
pub(crate) const SCALE_ONE: u32 = 120;

/// Highest `wl_seat` version used. Version 10 lets the compositor send key
/// repeats itself, keys are always repeated on the client side instead.
const SEAT_VERSION: u32 = 9;

/// Highest `wl_output` version used, 4 adds the output name.
const OUTPUT_VERSION: u32 = 4;

/// Index of a surface in [`WaylandState::surfaces`].
pub(crate) type SurfaceId = usize;

/// Information about a monitor, see [`outputs`](crate::outputs).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OutputInfo {
    /// Connector name such as `DP-1` or `eDP-1` (`wl_output` version 4).
    /// Use it with [`WindowBuilder::set_output`].
    pub name: Option<String>,
    /// Human readable description, usually make, model and connector.
    pub description: Option<String>,
    /// Manufacturer.
    pub make: String,
    /// Model name.
    pub model: String,
    /// Position of the output in the global compositor space.
    pub x: i32,
    /// Position of the output in the global compositor space.
    pub y: i32,
    /// Width of the current mode in physical pixels.
    pub width: i32,
    /// Height of the current mode in physical pixels.
    pub height: i32,
    /// Refresh rate of the current mode in mHz.
    pub refresh: i32,
    /// Integer scale factor of the output.
    pub scale: i32,
}

/// A bound `wl_output` and what is known about it.
pub(crate) struct OutputState {
    /// Registry name of the global.
    pub global: u32,
    pub output: wl_output::WlOutput,
    pub info: OutputInfo,
}

/// The role object of a surface.
enum Role {
    Layer(ZwlrLayerSurfaceV1),
    Lock(ExtSessionLockSurfaceV1),
}

/// State of one surface.
pub(crate) struct SurfaceState {
    pub surface: wl_surface::WlSurface,
    role: Role,
    /// Set once the compositor sent the first configure event.
    configured: bool,
    /// Set when a frame callback fired and the compositor is ready for a new frame.
    pub needs_redraw: bool,
    /// Set when no frame callback arrived in time, see [`Wayland::wait_for_frame`].
    pub frame_stalled: bool,
    /// Set when the compositor closed the surface or its output went away.
    pub closed: bool,
    /// Size requested through the [`WindowBuilder`].
    requested_width: u32,
    requested_height: u32,
    /// Size of the surface as configured by the compositor, in logical pixels.
    pub width: u32,
    pub height: u32,
    /// Preferred scale of the surface in 1/120, see [`SCALE_ONE`].
    pub scale120: u32,
    /// Maps the scaled buffer to the surface size with fractional scaling.
    pub viewport: Option<WpViewport>,
    fractional_scale: Option<WpFractionalScaleV1>,
    /// Cell geometry of the window drawing to this surface.
    pub grid: GridMetrics,
    /// Registry name of the output of a lock surface.
    pub output: Option<u32>,
}

impl SurfaceState {
    /// Size of the buffer in physical pixels: the surface size times the scale.
    pub fn physical_size(&self) -> (u32, u32) {
        let scale = |v: u32| ((u64::from(v) * u64::from(self.scale120) + 60) / 120) as u32;
        (scale(self.width), scale(self.height))
    }
}

/// State of the session lock of a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LockState {
    /// No lock was requested.
    None,
    /// Waiting for the compositor to confirm the lock.
    Pending,
    /// The session is locked.
    Locked,
    /// The compositor refused or ended the lock.
    Finished,
}

/// The Wayland connection, its event queue and the state events are
/// dispatched to. Shared by the windows of a connection and their
/// [`EventReader`](crate::event::EventReader)s.
pub(crate) struct Wayland {
    pub state: WaylandState,
    pub queue: EventQueue<WaylandState>,
    pub conn: Connection,
}

/// Wayland objects and window state.
pub(crate) struct WaylandState {
    // globals
    compositor: Option<wl_compositor::WlCompositor>,
    layer_shell: Option<ZwlrLayerShellV1>,
    lock_manager: Option<ExtSessionLockManagerV1>,
    seat: Option<wl_seat::WlSeat>,
    data_device_manager: Option<wl_data_device_manager::WlDataDeviceManager>,
    fractional_scale_manager: Option<WpFractionalScaleManagerV1>,
    viewporter: Option<WpViewporter>,
    pub outputs: Vec<OutputState>,

    /// Surfaces by [`SurfaceId`], `None` once destroyed.
    pub surfaces: Vec<Option<SurfaceState>>,
    pub lock: LockState,
    /// The surface the pointer is over.
    pointer_surface: Option<SurfaceId>,

    /// Keyboard / pointer state and the queue of translated events.
    pub input: Input,
}

impl WaylandState {
    pub fn surface(&self, id: SurfaceId) -> Option<&SurfaceState> {
        self.surfaces.get(id).and_then(Option::as_ref)
    }

    pub fn surface_mut(&mut self, id: SurfaceId) -> Option<&mut SurfaceState> {
        self.surfaces.get_mut(id).and_then(Option::as_mut)
    }

    /// Updates the cell geometry of a surface, and of pointer input when the
    /// pointer is over it (or not over any surface yet).
    pub fn set_grid(&mut self, id: SurfaceId, grid: GridMetrics) {
        if let Some(surface) = self.surface_mut(id) {
            surface.grid = grid;
        }
        if self.pointer_surface == Some(id) || self.pointer_surface.is_none() {
            self.input.grid = grid;
        }
    }

    fn set_scale(&mut self, id: SurfaceId, scale120: u32) {
        let Some(surface) = self.surface_mut(id) else { return };
        if surface.scale120 != scale120 {
            surface.scale120 = scale120;
            // like a terminal changing its font size: report a resize, so the
            // application draws and the window re-renders at the new scale
            let grid = surface.grid;
            if grid.cols > 0 && grid.rows > 0 {
                self.input.push(Event::Resize(grid.cols, grid.rows));
            }
        }
    }

    /// Requests a frame callback on a surface. Must be called before the
    /// commit it should be attached to.
    pub fn request_frame(&mut self, id: SurfaceId, qh: &QueueHandle<Self>) -> Result<(), Error> {
        let surface = self.surface(id).ok_or(Error::WaylandFrameCallbackError)?;
        surface.surface.frame(qh, id);
        Ok(())
    }

    /// Info of the output with registry name `global`.
    pub fn output_info(&self, global: u32) -> Option<OutputInfo> {
        self.outputs.iter().find(|o| o.global == global).map(|o| o.info.clone())
    }

    fn new_surface(
        &mut self,
        qh: &QueueHandle<Self>,
        role: impl FnOnce(&wl_surface::WlSurface, SurfaceId) -> Role,
    ) -> Result<SurfaceId, Error> {
        let compositor = self.compositor.as_ref().ok_or(Error::MissingGlobal("wl_compositor"))?;
        let id = self.surfaces.len();
        let surface = compositor.create_surface(qh, id);
        let role = role(&surface, id);
        // fractional scaling needs a viewport to map the scaled buffer back to
        // the surface size, otherwise the integer preferred_buffer_scale is used
        let (fractional_scale, viewport) = match (&self.fractional_scale_manager, &self.viewporter) {
            (Some(manager), Some(viewporter)) => (
                Some(manager.get_fractional_scale(&surface, qh, id)),
                Some(viewporter.get_viewport(&surface, qh, ())),
            ),
            _ => (None, None),
        };
        self.surfaces.push(Some(SurfaceState {
            surface,
            role,
            configured: false,
            needs_redraw: true,
            frame_stalled: false,
            closed: false,
            requested_width: 0,
            requested_height: 0,
            width: 0,
            height: 0,
            scale120: SCALE_ONE,
            viewport,
            fractional_scale,
            grid: GridMetrics::default(),
            output: None,
        }));
        Ok(id)
    }

    /// Applies a configure event of surface `id`.
    fn configured(&mut self, id: SurfaceId, width: u32, height: u32) {
        let Some(surface) = self.surface_mut(id) else { return };
        // a zero size means the client is free to pick its own size
        surface.width = if width == 0 { surface.requested_width } else { width };
        surface.height = if height == 0 { surface.requested_height } else { height };
        surface.configured = true;
        // a configure without a frame in flight must still get drawn
        surface.needs_redraw = true;
        // like a terminal, report a change of the cell grid right away;
        // the grid itself is resized on the next draw
        let grid = surface.grid;
        if grid.cell_width > 0.0 && grid.cell_height > 0.0 {
            let cols = (f64::from(surface.width) / grid.cell_width).floor().min(f64::from(u16::MAX)) as u16;
            let rows = (f64::from(surface.height) / grid.cell_height).floor().min(f64::from(u16::MAX)) as u16;
            if (cols, rows) != (grid.cols, grid.rows) {
                let grid = GridMetrics { cols, rows, ..grid };
                self.set_grid(id, grid);
                self.input.push(Event::Resize(cols, rows));
            }
        }
    }

    /// Called by input dispatching when the pointer enters a surface.
    pub(crate) fn pointer_entered(&mut self, surface: &wl_surface::WlSurface) {
        let Some(&id) = surface.data::<SurfaceId>() else { return };
        self.pointer_surface = Some(id);
        if let Some(grid) = self.surface(id).map(|s| s.grid) {
            self.input.grid = grid;
        }
    }
}

impl Wayland {
    /// Connects to the compositor and binds the globals and outputs.
    pub fn connect(builder: &WindowBuilder) -> Result<Self, Error> {
        let conn = Connection::connect_to_env().map_err(Error::WaylandConnectError)?;
        let mut queue = conn.new_event_queue();
        let qh = queue.handle();
        conn.display().get_registry(&qh, ());

        let mut state = WaylandState {
            compositor: None,
            layer_shell: None,
            lock_manager: None,
            seat: None,
            data_device_manager: None,
            fractional_scale_manager: None,
            viewporter: None,
            outputs: Vec::new(),
            surfaces: Vec::new(),
            lock: LockState::None,
            pointer_surface: None,
            input: Input::new(builder.keyboard_enhancement_flags),
        };
        // bind globals, then receive the output properties
        queue.roundtrip(&mut state).map_err(Error::WaylandDispatchError)?;
        queue.roundtrip(&mut state).map_err(Error::WaylandDispatchError)?;
        // clipboard access, for pasting
        if let (Some(manager), Some(seat)) = (&state.data_device_manager, &state.seat) {
            state.input.data_device = Some(manager.get_data_device(seat, &qh, ()));
        }
        Ok(Self { state, queue, conn })
    }

    /// Creates the layer surface described by `builder` and waits for its
    /// first configure event.
    pub fn create_layer_surface(&mut self, builder: &WindowBuilder) -> Result<SurfaceId, Error> {
        validate(builder)?;
        let qh = self.queue.handle();
        let layer_shell = self.state.layer_shell.clone().ok_or(Error::MissingGlobal("zwlr_layer_shell_v1"))?;
        let output = match &builder.output {
            Some(name) => Some(
                self.state
                    .outputs
                    .iter()
                    .find(|o| o.info.name.as_deref() == Some(name.as_str()))
                    .map(|o| o.output.clone())
                    .ok_or_else(|| Error::OutputNotFound(name.clone()))?,
            ),
            None => None,
        };
        let id = self.state.new_surface(&qh, |surface, id| {
            let layer_surface =
                layer_shell.get_layer_surface(surface, output.as_ref(), builder.layer, builder.namespace.clone(), &qh, id);
            configure_layer_surface(&layer_surface, builder);
            Role::Layer(layer_surface)
        })?;
        // an empty input region: pointer events go to what is below
        if builder.click_through
            && let Some(region) = self.state.compositor.as_ref().map(|c| c.create_region(&qh, ()))
        {
            if let Some(surface) = self.state.surface_mut(id) {
                surface.surface.set_input_region(Some(&region));
            }
            region.destroy();
        }
        if let Some(surface) = self.state.surface_mut(id) {
            surface.requested_width = builder.width;
            surface.requested_height = builder.height;
            surface.width = builder.width;
            surface.height = builder.height;
            // initial commit without a buffer attached, the compositor answers with a configure event
            surface.surface.commit();
        }
        self.wait_configured(id)?;
        Ok(id)
    }

    /// Asks the compositor to lock the session. Lock surfaces are created
    /// with [`create_lock_surface`](Self::create_lock_surface).
    pub fn lock(&mut self) -> Result<ExtSessionLockV1, Error> {
        let manager = self
            .state
            .lock_manager
            .as_ref()
            .ok_or(Error::MissingGlobal("ext_session_lock_manager_v1"))?;
        let lock = manager.lock(&self.queue.handle(), ());
        self.state.lock = LockState::Pending;
        Ok(lock)
    }

    /// Creates a lock surface on the output with registry name `global`,
    /// without waiting for it to be configured.
    pub fn create_lock_surface(&mut self, lock: &ExtSessionLockV1, global: u32) -> Result<SurfaceId, Error> {
        let qh = self.queue.handle();
        let output = self
            .state
            .outputs
            .iter()
            .find(|o| o.global == global)
            .map(|o| o.output.clone())
            .ok_or(Error::OutputNotFound(global.to_string()))?;
        let id = self
            .state
            .new_surface(&qh, |surface, id| Role::Lock(lock.get_lock_surface(surface, &output, &qh, id)))?;
        if let Some(surface) = self.state.surface_mut(id) {
            surface.output = Some(global);
        }
        Ok(id)
    }

    /// Dispatches events until the lock is confirmed or refused.
    pub fn wait_locked(&mut self) -> Result<(), Error> {
        while self.state.lock == LockState::Pending {
            self.queue.blocking_dispatch(&mut self.state).map_err(Error::WaylandDispatchError)?;
        }
        match self.state.lock {
            LockState::Locked => Ok(()),
            _ => Err(Error::LockRefused),
        }
    }

    /// Dispatches events until surface `id` is configured.
    pub fn wait_configured(&mut self, id: SurfaceId) -> Result<(), Error> {
        loop {
            let surface = self.state.surface(id).ok_or(Error::WaylandSurfaceConfigurationError)?;
            if surface.closed {
                return Err(Error::WindowClosed);
            }
            if surface.configured {
                return Ok(());
            }
            self.queue.blocking_dispatch(&mut self.state).map_err(Error::WaylandDispatchError)?;
        }
    }

    /// Destroys a surface and its role. Does nothing for destroyed surfaces.
    pub fn destroy_surface(&mut self, id: SurfaceId) {
        let Some(surface) = self.state.surfaces.get_mut(id).and_then(Option::take) else { return };
        match surface.role {
            Role::Layer(layer) => layer.destroy(),
            Role::Lock(lock) => lock.destroy(),
        }
        if let Some(viewport) = surface.viewport {
            viewport.destroy();
        }
        if let Some(fractional) = surface.fractional_scale {
            fractional.destroy();
        }
        surface.surface.destroy();
        if self.state.pointer_surface == Some(id) {
            self.state.pointer_surface = None;
        }
        let _ = self.conn.flush();
    }

    /// Waits until the compositor is ready for a new frame of surface `id`.
    ///
    /// Returns `Ok(false)` without rendering if no frame callback arrives
    /// within [`FRAME_TIMEOUT`]: the surface is probably hidden. Later calls
    /// then don't wait at all until a frame callback arrives, so drawing
    /// never blocks the application while the surface is hidden; the damage
    /// is kept and rendered once the surface is shown again.
    ///
    /// Returns [`Error::WindowClosed`] if the compositor closed the surface.
    pub fn wait_for_frame(&mut self, id: SurfaceId) -> Result<bool, Error> {
        let stalled = self.state.surface(id).ok_or(Error::WindowClosed)?.frame_stalled;
        let timeout = if stalled { Duration::ZERO } else { FRAME_TIMEOUT };
        let deadline = Instant::now() + timeout;
        self.dispatch_until(Some(deadline), |state, _| state.surface(id).is_none_or(|s| s.needs_redraw || s.closed))
            .map_err(Error::IoError)?;
        let surface = self.state.surface_mut(id).ok_or(Error::WindowClosed)?;
        if surface.closed {
            return Err(Error::WindowClosed);
        }
        if !surface.needs_redraw {
            surface.frame_stalled = true;
            return Ok(false);
        }
        surface.frame_stalled = false;
        surface.needs_redraw = false;
        Ok(true)
    }

    /// Dispatches Wayland events until an [`Event`] is queued or `timeout`
    /// elapsed (`None` waits forever). Returns whether an event is queued.
    pub fn poll_events(&mut self, timeout: Option<Duration>) -> io::Result<bool> {
        // a timeout too large for `Instant` waits forever
        let deadline = timeout.and_then(|timeout| Instant::now().checked_add(timeout));
        self.dispatch_until(deadline, |state, now| {
            state.input.fire_repeats(now);
            !state.input.events.is_empty()
        })
    }

    /// Reads and dispatches the events that already arrived, without waiting.
    pub fn dispatch_pending(&mut self) -> Result<(), Error> {
        self.dispatch_until(Some(Instant::now()), |_, _| false).map_err(Error::IoError)?;
        Ok(())
    }

    /// Dispatches Wayland events until `done` returns `true` or `deadline`
    /// passed (`None` waits forever). Returns the last result of `done`.
    fn dispatch_until(
        &mut self,
        deadline: Option<Instant>,
        mut done: impl FnMut(&mut WaylandState, Instant) -> bool,
    ) -> io::Result<bool> {
        loop {
            self.queue.dispatch_pending(&mut self.state).map_err(io::Error::other)?;
            let now = Instant::now();
            if done(&mut self.state, now) {
                return Ok(true);
            }
            match self.queue.flush() {
                Err(WaylandError::Io(e)) if e.kind() != io::ErrorKind::WouldBlock => return Err(e),
                Err(WaylandError::Protocol(e)) => return Err(io::Error::other(e)),
                _ => {}
            }
            // `None` means events are already queued and must be dispatched first
            let Some(guard) = self.queue.prepare_read() else {
                continue;
            };

            // wake up for key repeats too, they are generated client side
            let wake = match (deadline, self.state.input.next_repeat()) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            let timespec = wake
                .map(|wake| rustix::event::Timespec::try_from(wake.saturating_duration_since(now)))
                .transpose()
                .map_err(io::Error::other)?;
            let readable = {
                let fd = guard.connection_fd();
                let mut fds = [rustix::event::PollFd::new(&fd, rustix::event::PollFlags::IN)];
                match rustix::event::poll(&mut fds, timespec.as_ref()) {
                    Ok(ready) => ready > 0,
                    Err(rustix::io::Errno::INTR) => false,
                    Err(e) => return Err(e.into()),
                }
            };
            // dropping the guard without reading cancels the read
            if readable {
                match guard.read() {
                    Ok(_) => {}
                    Err(WaylandError::Io(e)) if e.kind() == io::ErrorKind::WouldBlock => {}
                    Err(WaylandError::Io(e)) => return Err(e),
                    Err(WaylandError::Protocol(e)) => return Err(io::Error::other(e)),
                }
            } else if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                return Ok(false);
            }
        }
    }
}

/// Lists the outputs (monitors) of the compositor.
///
/// Opens a short lived connection of its own. The names can be passed to
/// [`WindowBuilder::set_output`].
pub fn outputs() -> Result<Vec<OutputInfo>, Error> {
    let wayland = Wayland::connect(&WindowBuilder::default())?;
    Ok(wayland.state.outputs.iter().map(|o| o.info.clone()).collect())
}

/// Rejects configurations the compositor would answer with a protocol error.
fn validate(builder: &WindowBuilder) -> Result<(), Error> {
    use zwlr_layer_surface_v1::Anchor;
    let anchor = builder.anchors;
    if builder.width == 0 && !anchor.contains(Anchor::Left | Anchor::Right) {
        return Err(Error::InvalidConfiguration(
            "width is 0 but the surface is not anchored to both the left and right edges",
        ));
    }
    if builder.height == 0 && !anchor.contains(Anchor::Top | Anchor::Bottom) {
        return Err(Error::InvalidConfiguration(
            "height is 0 but the surface is not anchored to both the top and bottom edges",
        ));
    }
    Ok(())
}

fn configure_layer_surface(layer_surface: &ZwlrLayerSurfaceV1, builder: &WindowBuilder) {
    // set_anchor replaces the previous anchor, so all anchors are sent at once
    layer_surface.set_anchor(builder.anchors);
    layer_surface.set_size(builder.width, builder.height);
    if let Some(zone) = builder.exclusive_zone {
        layer_surface.set_exclusive_zone(zone);
    }
    if let Some((top, right, bottom, left)) = builder.margin {
        layer_surface.set_margin(top, right, bottom, left);
    }
    if let Some(keyboard_interactivity) = builder.keyboard_interactivity {
        if keyboard_interactivity == zwlr_layer_surface_v1::KeyboardInteractivity::OnDemand
            && layer_surface.version() < 4
        {
            eprintln!("raclettui: compositor does not support on-demand keyboard interactivity, ignoring");
        } else {
            layer_surface.set_keyboard_interactivity(keyboard_interactivity);
        }
    }
    if let Some(edge) = builder.exclusive_edge {
        if layer_surface.version() >= 5 {
            layer_surface.set_exclusive_edge(edge);
        } else {
            eprintln!("raclettui: compositor does not support exclusive edges, ignoring");
        }
    }
}

/// How long `render` waits for a frame callback before assuming the surface
/// is hidden (occluded, on another workspace, ...). Compositors stop sending
/// frame callbacks to hidden surfaces.
const FRAME_TIMEOUT: Duration = Duration::from_millis(100);

/// Binds a global, clamping the version to the one this crate was built with.
fn bind<I, U>(
    registry: &wl_registry::WlRegistry,
    name: u32,
    version: u32,
    qh: &QueueHandle<WaylandState>,
    udata: U,
) -> I
where
    I: Proxy + 'static,
    U: Send + Sync + 'static,
    WaylandState: Dispatch<I, U>,
{
    registry.bind::<I, U, WaylandState>(name, version.min(I::interface().version), qh, udata)
}

impl Dispatch<wl_registry::WlRegistry, ()> for WaylandState {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global { name, interface, version } => match interface.as_str() {
                "wl_compositor" => state.compositor = Some(bind(registry, name, version, qh, ())),
                "zwlr_layer_shell_v1" => state.layer_shell = Some(bind(registry, name, version, qh, ())),
                "ext_session_lock_manager_v1" => state.lock_manager = Some(bind(registry, name, version, qh, ())),
                // only the first seat is used
                "wl_seat" if state.seat.is_none() => {
                    state.seat = Some(bind(registry, name, version.min(SEAT_VERSION), qh, ()));
                }
                "wl_output" => {
                    let output = bind(registry, name, version.min(OUTPUT_VERSION), qh, name);
                    state.outputs.push(OutputState {
                        global: name,
                        output,
                        info: OutputInfo { scale: 1, ..Default::default() },
                    });
                }
                "wp_fractional_scale_manager_v1" => {
                    state.fractional_scale_manager = Some(bind(registry, name, version, qh, ()));
                }
                "wp_viewporter" => state.viewporter = Some(bind(registry, name, version, qh, ())),
                "wl_data_device_manager" => {
                    state.data_device_manager = Some(bind(registry, name, version.min(3), qh, ()));
                }
                _ => {}
            },
            wl_registry::Event::GlobalRemove { name } => {
                if let Some(index) = state.outputs.iter().position(|o| o.global == name) {
                    let output = state.outputs.remove(index);
                    if output.output.version() >= 3 {
                        output.output.release();
                    }
                    // a lock surface can't outlive its output; layer surfaces
                    // get a `closed` event from the compositor instead
                    for surface in state.surfaces.iter_mut().flatten() {
                        if surface.output == Some(name) {
                            surface.closed = true;
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_output::WlOutput, u32> for WaylandState {
    fn event(
        state: &mut Self,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        global: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(output) = state.outputs.iter_mut().find(|o| o.global == *global) else { return };
        let info = &mut output.info;
        match event {
            wl_output::Event::Geometry { x, y, make, model, .. } => {
                info.x = x;
                info.y = y;
                info.make = make;
                info.model = model;
            }
            wl_output::Event::Mode { flags: WEnum::Value(flags), width, height, refresh } => {
                if flags.contains(wl_output::Mode::Current) {
                    info.width = width;
                    info.height = height;
                    info.refresh = refresh;
                }
            }
            wl_output::Event::Scale { factor } => info.scale = factor,
            wl_output::Event::Name { name } => info.name = Some(name),
            wl_output::Event::Description { description } => info.description = Some(description),
            _ => {}
        }
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, SurfaceId> for WaylandState {
    fn event(
        state: &mut Self,
        layer_surface: &ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        id: &SurfaceId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_layer_surface_v1::Event::Configure { serial, width, height } => {
                layer_surface.ack_configure(serial);
                state.configured(*id, width, height);
            }
            zwlr_layer_surface_v1::Event::Closed => {
                if let Some(surface) = state.surface_mut(*id) {
                    surface.closed = true;
                }
                state.input.push(Event::Closed);
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtSessionLockSurfaceV1, SurfaceId> for WaylandState {
    fn event(
        state: &mut Self,
        lock_surface: &ExtSessionLockSurfaceV1,
        event: ext_session_lock_surface_v1::Event,
        id: &SurfaceId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_session_lock_surface_v1::Event::Configure { serial, width, height } = event {
            lock_surface.ack_configure(serial);
            state.configured(*id, width, height);
        }
    }
}

impl Dispatch<ExtSessionLockV1, ()> for WaylandState {
    fn event(
        state: &mut Self,
        _: &ExtSessionLockV1,
        event: ext_session_lock_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_session_lock_v1::Event::Locked => state.lock = LockState::Locked,
            ext_session_lock_v1::Event::Finished => state.lock = LockState::Finished,
            _ => {}
        }
    }
}

impl Dispatch<wl_callback::WlCallback, SurfaceId> for WaylandState {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        event: wl_callback::Event,
        id: &SurfaceId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event
            && let Some(surface) = state.surface_mut(*id)
        {
            surface.needs_redraw = true;
        }
    }
}

// ignore unused
delegate_noop!(WaylandState: ignore wl_compositor::WlCompositor);
delegate_noop!(WaylandState: ignore wl_region::WlRegion);
delegate_noop!(WaylandState: ignore WpFractionalScaleManagerV1);
delegate_noop!(WaylandState: ignore WpViewporter);
delegate_noop!(WaylandState: ignore WpViewport);
delegate_noop!(WaylandState: ignore ZwlrLayerShellV1);
delegate_noop!(WaylandState: ignore ExtSessionLockManagerV1);
delegate_noop!(WaylandState: ignore wl_data_device_manager::WlDataDeviceManager);

impl Dispatch<wl_surface::WlSurface, SurfaceId> for WaylandState {
    fn event(
        state: &mut Self,
        _: &wl_surface::WlSurface,
        event: wl_surface::Event,
        id: &SurfaceId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // integer scale (wl_compositor v6), unless fractional scaling is used
        if let wl_surface::Event::PreferredBufferScale { factor } = event
            && state.surface(*id).is_some_and(|s| s.fractional_scale.is_none())
            && factor > 0
        {
            state.set_scale(*id, factor as u32 * SCALE_ONE);
        }
    }
}

impl Dispatch<WpFractionalScaleV1, SurfaceId> for WaylandState {
    fn event(
        state: &mut Self,
        _: &WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        id: &SurfaceId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event
            && scale > 0
        {
            state.set_scale(*id, scale);
        }
    }
}
