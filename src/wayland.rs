//! Wayland connection and layer-shell surface handling.
//!
//! Keyboard and pointer input is handled in [`crate::input`].

use std::io;
use std::time::{Duration, Instant};

use wayland_backend::client::WaylandError;
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop,
    protocol::{wl_callback, wl_compositor, wl_registry, wl_seat, wl_surface},
};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::ZwlrLayerShellV1,
    zwlr_layer_surface_v1::{self, ZwlrLayerSurfaceV1},
};

use crate::{builder::WindowBuilder, event::Event, input::Input, Error};

/// Highest `wl_seat` version used. Version 10 lets the compositor send key
/// repeats itself, keys are always repeated on the client side instead.
const SEAT_VERSION: u32 = 9;

/// The Wayland connection, its event queue and the state events are
/// dispatched to. Shared by the window and its [`EventReader`](crate::event::EventReader)s.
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
    seat: Option<wl_seat::WlSeat>,

    // surface
    pub surface: Option<wl_surface::WlSurface>,
    layer_surface: Option<ZwlrLayerSurfaceV1>,

    /// Set once the compositor sent the first configure event.
    configured: bool,
    /// Set when a frame callback fired and the compositor is ready for a new frame.
    pub needs_redraw: bool,
    /// Set when the compositor closed the layer surface.
    pub closed: bool,

    /// Size requested through the [`WindowBuilder`].
    requested_width: u32,
    requested_height: u32,
    /// Size of the surface as configured by the compositor.
    pub width: u32,
    pub height: u32,

    /// Keyboard / pointer state and the queue of translated events.
    pub input: Input,
}

impl WaylandState {
    fn new(builder: &WindowBuilder) -> Self {
        Self {
            compositor: None,
            layer_shell: None,
            seat: None,
            surface: None,
            layer_surface: None,
            configured: false,
            needs_redraw: true,
            closed: false,
            requested_width: builder.width,
            requested_height: builder.height,
            width: builder.width,
            height: builder.height,
            input: Input::new(builder.keyboard_enhancement_flags),
        }
    }

    /// Requests a frame callback on the surface. Must be called before the
    /// commit it should be attached to.
    pub fn request_frame(&mut self, qh: &QueueHandle<Self>) -> Result<(), Error> {
        let surface = self.surface.as_ref().ok_or(Error::WaylandFrameCallbackError)?;
        surface.frame(qh, ());
        Ok(())
    }
}

/// Connects to the Wayland compositor, creates the layer surface described by
/// `builder` and waits for its first configure event.
pub(crate) fn connect(builder: &WindowBuilder) -> Result<Wayland, Error> {
    validate(builder)?;

    let conn = Connection::connect_to_env().map_err(Error::WaylandConnectError)?;
    let mut event_queue = conn.new_event_queue();
    let qh = event_queue.handle();
    conn.display().get_registry(&qh, ());

    let mut state = WaylandState::new(builder);

    // bind globals
    event_queue.roundtrip(&mut state).map_err(Error::WaylandDispatchError)?;

    let compositor = state
        .compositor
        .as_ref()
        .ok_or(Error::MissingGlobal("wl_compositor"))?;
    let layer_shell = state
        .layer_shell
        .as_ref()
        .ok_or(Error::MissingGlobal("zwlr_layer_shell_v1"))?;

    // create the layer surface, globals may be advertised in any order
    // so this can only happen once all of them are bound.
    let surface = compositor.create_surface(&qh, ());
    let layer_surface = layer_shell.get_layer_surface(
        &surface,
        None,
        builder.layer,
        builder.namespace.clone(),
        &qh,
        (),
    );
    configure_layer_surface(&layer_surface, builder);

    // initial commit without a buffer attached, the compositor answers with a configure event
    surface.commit();
    state.surface = Some(surface);
    state.layer_surface = Some(layer_surface);

    while !state.configured {
        if state.closed {
            return Err(Error::WindowClosed);
        }
        event_queue
            .blocking_dispatch(&mut state)
            .map_err(Error::WaylandDispatchError)?;
    }

    Ok(Wayland { state, queue: event_queue, conn })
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

impl Wayland {
    /// Dispatches already queued events, then blocks until the compositor is
    /// ready for a new frame.
    ///
    /// Returns [`Error::WindowClosed`] if the compositor closed the surface.
    pub fn wait_for_frame(&mut self) -> Result<(), Error> {
        let state = &mut self.state;
        self.queue.dispatch_pending(state).map_err(Error::WaylandDispatchError)?;
        while !state.needs_redraw && !state.closed {
            self.queue.blocking_dispatch(state).map_err(Error::WaylandDispatchError)?;
        }
        if state.closed {
            return Err(Error::WindowClosed);
        }
        state.needs_redraw = false;
        Ok(())
    }

    /// Dispatches Wayland events until an [`Event`] is queued or `timeout`
    /// elapsed (`None` waits forever). Returns whether an event is queued.
    pub fn poll_events(&mut self, timeout: Option<Duration>) -> io::Result<bool> {
        // a timeout too large for `Instant` waits forever
        let deadline = timeout.and_then(|timeout| Instant::now().checked_add(timeout));
        loop {
            self.queue.dispatch_pending(&mut self.state).map_err(io::Error::other)?;
            let now = Instant::now();
            self.state.input.fire_repeats(now);
            if !self.state.input.events.is_empty() {
                return Ok(true);
            }
            if deadline.is_some_and(|deadline| now >= deadline) {
                return Ok(false);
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
            }
        }
    }
}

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
        if let wl_registry::Event::Global { name, interface, version } = event {
            match interface.as_str() {
                "wl_compositor" => state.compositor = Some(bind(registry, name, version, qh, ())),
                "zwlr_layer_shell_v1" => state.layer_shell = Some(bind(registry, name, version, qh, ())),
                // only the first seat is used
                "wl_seat" if state.seat.is_none() => {
                    state.seat = Some(bind(registry, name, version.min(SEAT_VERSION), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, ()> for WaylandState {
    fn event(
        state: &mut Self,
        layer_surface: &ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_layer_surface_v1::Event::Configure { serial, width, height } => {
                layer_surface.ack_configure(serial);
                // a zero size means the client is free to pick its own size
                state.width = if width == 0 { state.requested_width } else { width };
                state.height = if height == 0 { state.requested_height } else { height };
                state.configured = true;
                // like a terminal, report a change of the cell grid right away;
                // the grid itself is resized on the next draw
                let grid = &mut state.input.grid;
                if grid.cell_width > 0.0 && grid.cell_height > 0.0 {
                    let cols = (f64::from(state.width) / grid.cell_width).floor().min(f64::from(u16::MAX)) as u16;
                    let rows = (f64::from(state.height) / grid.cell_height).floor().min(f64::from(u16::MAX)) as u16;
                    if (cols, rows) != (grid.cols, grid.rows) {
                        grid.cols = cols;
                        grid.rows = rows;
                        state.input.push(Event::Resize(cols, rows));
                    }
                }
            }
            zwlr_layer_surface_v1::Event::Closed => {
                state.closed = true;
                state.input.push(Event::Closed);
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for WaylandState {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        event: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            state.needs_redraw = true;
        }
    }
}

// ignore unused
delegate_noop!(WaylandState: ignore wl_compositor::WlCompositor);
delegate_noop!(WaylandState: ignore wl_surface::WlSurface);
delegate_noop!(WaylandState: ignore ZwlrLayerShellV1);
