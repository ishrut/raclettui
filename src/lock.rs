//! Lock screens with the `ext-session-lock-v1` protocol.
//!
//! A [`SessionLock`] locks the session and gives one [`WgpuWindow`] per
//! output, each a lock surface covering that output. Draw into them with
//! ratatui like into any other window. Unlike a layer surface, a session lock
//! is enforced by the compositor: if the locker crashes or exits without
//! calling [`SessionLock::unlock`], the session stays locked.
//!
//! ```no_run
//! use raclettui::{WindowBuilder, lock::SessionLock, event::{Event, KeyCode}};
//! use ratatui::{Terminal, widgets::Paragraph};
//! use std::time::Duration;
//!
//! let mut lock = SessionLock::lock(WindowBuilder::new().set_font_size(20.0))?;
//! let events = lock.event_reader();
//! let mut terminals = Vec::new();
//! loop {
//!     // outputs plugged in while locked need a lock surface too
//!     for (_output, window) in lock.new_windows()? {
//!         terminals.push(Terminal::new(window)?);
//!     }
//!     // windows of unplugged outputs are closed
//!     terminals.retain(|t| !t.backend().is_closed());
//!     for terminal in &mut terminals {
//!         terminal.draw(|f| f.render_widget(Paragraph::new("locked, press enter"), f.area()))?;
//!     }
//!     if events.poll(Duration::from_millis(500))?
//!         && let Event::Key(key) = events.read()?
//!         && key.code == KeyCode::Enter
//!     {
//!         break;
//!     }
//! }
//! drop(terminals);
//! lock.unlock()?;
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

use std::cell::RefCell;
use std::rc::Rc;

use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_v1::ExtSessionLockV1;

use crate::event::{self, EventReader};
use crate::render::GridRenderer;
use crate::wayland::{LockState, OutputInfo, SurfaceId, Wayland};
use crate::window::Gpu;
use crate::{Error, WgpuWindow, WindowBuilder};

/// A locked session, see the [module documentation](self).
pub struct SessionLock {
    wayland: Rc<RefCell<Wayland>>,
    lock: Option<ExtSessionLockV1>,
    builder: WindowBuilder,
    gpu: Gpu,
    /// `(output global, surface)` of the outputs that have a lock surface.
    covered: Vec<(u32, SurfaceId)>,
    /// Lock surfaces not handed out as windows yet.
    pending: Vec<(u32, SurfaceId)>,
}

impl std::fmt::Debug for SessionLock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionLock").field("outputs", &self.covered.len()).finish_non_exhaustive()
    }
}

impl SessionLock {
    /// Locks the session and creates a lock surface on every output.
    ///
    /// Font and GPU are set up before locking, so that a failure leaves the
    /// session unlocked. Fails with [`Error::LockRefused`] when the
    /// compositor refuses the lock, e.g. because another locker is running.
    /// The layer shell settings of `builder` are ignored.
    ///
    /// The lock becomes the source of the free [`event::poll`] and
    /// [`event::read`] functions on this thread.
    pub fn lock(builder: WindowBuilder) -> Result<Self, Error> {
        let mut wayland = Wayland::connect(&builder)?;
        let gpu = Gpu::new(Gpu::instance(), None)?;
        // load the font now: nothing should fail once the session is locked
        GridRenderer::new(&gpu.device, &gpu.queue, wgpu::TextureFormat::Bgra8Unorm, 1, 1, &builder)?;

        let lock = wayland.lock()?;
        let globals: Vec<u32> = wayland.state.outputs.iter().map(|o| o.global).collect();
        let mut pending = Vec::new();
        for global in globals {
            pending.push((global, wayland.create_lock_surface(&lock, global)?));
        }
        if let Err(e) = wayland.wait_locked() {
            for (_, surface) in &pending {
                wayland.destroy_surface(*surface);
            }
            lock.destroy();
            let _ = wayland.conn.flush();
            return Err(e);
        }
        let wayland = Rc::new(RefCell::new(wayland));
        event::set_current(&wayland);
        Ok(Self { wayland, lock: Some(lock), builder, gpu, covered: pending.clone(), pending })
    }

    /// Returns the windows not handed out yet: on the first call one per
    /// output, later ones for outputs plugged in since.
    ///
    /// Call it regularly while locked, an output without a lock surface
    /// shows nothing (or an error color, depending on the compositor). The
    /// window of an unplugged output reports [`WgpuWindow::is_closed`] and
    /// should be dropped.
    pub fn new_windows(&mut self) -> Result<Vec<(OutputInfo, WgpuWindow)>, Error> {
        {
            let mut wayland = self.wayland.borrow_mut();
            wayland.dispatch_pending()?;
            let outputs: Vec<u32> = wayland.state.outputs.iter().map(|o| o.global).collect();
            // outputs that went away
            self.covered.retain(|(global, _)| outputs.contains(global));
            // and new ones
            if let Some(lock) = &self.lock {
                for global in outputs {
                    if !self.covered.iter().any(|(g, _)| *g == global) {
                        let surface = wayland.create_lock_surface(lock, global)?;
                        self.covered.push((global, surface));
                        self.pending.push((global, surface));
                    }
                }
            }
        }
        let mut windows = Vec::new();
        for (global, surface) in std::mem::take(&mut self.pending) {
            let configured = self.wayland.borrow_mut().wait_configured(surface);
            match configured {
                Ok(()) => {}
                // the output went away before the surface was configured
                Err(Error::WindowClosed) => continue,
                Err(e) => return Err(e),
            }
            let info = self.wayland.borrow().state.output_info(global).unwrap_or_default();
            let (window, _) = WgpuWindow::new(self.wayland.clone(), surface, &self.builder, Some(&self.gpu))?;
            windows.push((info, window));
        }
        Ok(windows)
    }

    /// Returns a handle reading the keyboard and pointer events of the lock
    /// screen, whichever output they happen on.
    pub fn event_reader(&self) -> EventReader {
        EventReader { wayland: self.wayland.clone() }
    }

    /// Whether the session is still locked by this lock. `false` when the
    /// compositor ended the lock on its own.
    pub fn is_locked(&self) -> bool {
        self.wayland.borrow().state.lock == LockState::Locked
    }

    /// Unlocks the session. Drop the windows first.
    ///
    /// Dropping a `SessionLock` without unlocking leaves the session locked,
    /// which is what should happen when the locker fails.
    pub fn unlock(mut self) -> Result<(), Error> {
        let Some(lock) = self.lock.take() else { return Ok(()) };
        let mut wayland = self.wayland.borrow_mut();
        // surfaces of handed out windows are destroyed when they are dropped,
        // the wgpu surface has to go first
        for (_, surface) in std::mem::take(&mut self.pending) {
            wayland.destroy_surface(surface);
        }
        if wayland.state.lock == LockState::Locked {
            lock.unlock_and_destroy();
        } else {
            lock.destroy();
        }
        let Wayland { queue, state, .. } = &mut *wayland;
        queue.roundtrip(state).map_err(Error::WaylandDispatchError)?;
        Ok(())
    }
}
