//! The seat when `poise-host` owns it: devices come from the host over the control socket.
//!
//! The host opened the libseat session and keeps it when Poise ends, so a DRM card stays open
//! (with the last frame on the screen) while the next Poise starts. This type implements Smithay's
//! `Session` over the host, so libinput and the DRM backend open devices the same way as with
//! libseat. See `docs/LIVE_SWITCH.md`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fmt;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use poise_host::control::{FromPoise, SeatInfo};
use smithay::backend::session::{AsErrno, Session};
use smithay::reexports::rustix::fs::OFlags;
use tracing::{debug, warn};

use crate::host::{SeatSignal, SharedChannel};

/// An error from the host, with an errno for libinput.
#[derive(Debug)]
pub struct HostSessionError(io::Error);

impl fmt::Display for HostSessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for HostSessionError {}

impl AsErrno for HostSessionError {
    fn as_errno(&self) -> Option<i32> {
        Some(self.0.raw_os_error().unwrap_or(libc::EPERM))
    }
}

/// The session of a Poise under `poise-host --seat`.
#[derive(Clone)]
pub struct HostSession {
    channel: SharedChannel,
    seat: String,
    active: Rc<Cell<bool>>,
    /// What each descriptor that Poise holds was opened as, to tell the host on close.
    opened: Rc<RefCell<HashMap<RawFd, PathBuf>>>,
}

impl fmt::Debug for HostSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostSession")
            .field("seat", &self.seat)
            .field("active", &self.active.get())
            .finish_non_exhaustive()
    }
}

impl HostSession {
    #[must_use]
    pub fn new(channel: SharedChannel, seat: &SeatInfo) -> Self {
        Self {
            channel,
            seat: seat.name.clone(),
            active: Rc::new(Cell::new(seat.active)),
            opened: Rc::new(RefCell::new(HashMap::new())),
        }
    }

    /// `Pause` and `Activate` from the host since the last call, in order. Updates `is_active`.
    pub fn take_signals(&self) -> Vec<SeatSignal> {
        let signals = self.channel.borrow_mut().take_seat_signals();
        for signal in &signals {
            self.active.set(*signal == SeatSignal::Activate);
        }
        signals
    }

    /// Poise has stopped using the devices after a `Pause`: the host may let the session go.
    pub fn paused(&self) {
        let mut channel = self.channel.borrow_mut();
        channel.send(&FromPoise::Paused);
        let _ = channel.flush();
    }

    /// A card was unplugged. The host keeps its cards for the next Poise, and so must be told: an
    /// open file keeps a dead card's driver, memory and name taken.
    pub fn card_gone(&self, path: &Path) {
        self.opened.borrow_mut().retain(|_, opened| opened != path);
        let mut channel = self.channel.borrow_mut();
        channel.send(&FromPoise::CloseDevice {
            path: path.to_string_lossy().into_owned(),
            gone: true,
        });
        let _ = channel.flush();
    }

    /// With a test seat (`LIBSEAT_BACKEND=noop` in the host): act as if the session went away or
    /// came back. The host answers with `Pause` or `Activate`.
    pub fn test_session(&self, active: bool) {
        let mut channel = self.channel.borrow_mut();
        channel.send(&FromPoise::TestSession { active });
        let _ = channel.flush();
    }
}

impl Session for HostSession {
    type Error = HostSessionError;

    fn open(&mut self, path: &Path, _flags: OFlags) -> Result<OwnedFd, Self::Error> {
        debug!(path = %path.display(), "opening a device through poise-host");
        let fd = self
            .channel
            .borrow_mut()
            .open_device(path)
            .map_err(HostSessionError)?;
        self.opened
            .borrow_mut()
            .insert(fd.as_raw_fd(), path.to_owned());
        Ok(fd)
    }

    fn close(&mut self, fd: OwnedFd) -> Result<(), Self::Error> {
        let path = self.opened.borrow_mut().remove(&fd.as_raw_fd());
        drop(fd);
        match path {
            Some(path) => {
                let mut channel = self.channel.borrow_mut();
                channel.send(&FromPoise::CloseDevice {
                    path: path.to_string_lossy().into_owned(),
                    gone: false,
                });
                let _ = channel.flush();
            }
            None => warn!("closing a device that did not come from poise-host"),
        }
        Ok(())
    }

    fn change_vt(&mut self, vt: i32) -> Result<(), Self::Error> {
        let mut channel = self.channel.borrow_mut();
        channel.send(&FromPoise::SwitchVt { vt });
        let _ = channel.flush();
        Ok(())
    }

    fn is_active(&self) -> bool {
        self.active.get()
    }

    fn seat(&self) -> String {
        self.seat.clone()
    }
}

/// The DRM backend's session: libseat directly, or the host's seat.
#[derive(Debug, Clone)]
pub enum SeatSession {
    Libseat(smithay::backend::session::libseat::LibSeatSession),
    Host(HostSession),
}

/// An error from either session.
#[derive(Debug)]
pub enum SeatSessionError {
    Libseat(smithay::backend::session::libseat::Error),
    Host(HostSessionError),
}

impl fmt::Display for SeatSessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Libseat(e) => e.fmt(f),
            Self::Host(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for SeatSessionError {}

impl AsErrno for SeatSessionError {
    fn as_errno(&self) -> Option<i32> {
        match self {
            Self::Libseat(e) => e.as_errno(),
            Self::Host(e) => e.as_errno(),
        }
    }
}

impl SeatSession {
    #[must_use]
    pub const fn host(&self) -> Option<&HostSession> {
        match self {
            Self::Host(h) => Some(h),
            Self::Libseat(_) => None,
        }
    }
}

impl Session for SeatSession {
    type Error = SeatSessionError;

    fn open(&mut self, path: &Path, flags: OFlags) -> Result<OwnedFd, Self::Error> {
        match self {
            Self::Libseat(s) => s.open(path, flags).map_err(SeatSessionError::Libseat),
            Self::Host(s) => s.open(path, flags).map_err(SeatSessionError::Host),
        }
    }

    fn close(&mut self, fd: OwnedFd) -> Result<(), Self::Error> {
        match self {
            Self::Libseat(s) => s.close(fd).map_err(SeatSessionError::Libseat),
            Self::Host(s) => s.close(fd).map_err(SeatSessionError::Host),
        }
    }

    fn change_vt(&mut self, vt: i32) -> Result<(), Self::Error> {
        match self {
            Self::Libseat(s) => s.change_vt(vt).map_err(SeatSessionError::Libseat),
            Self::Host(s) => s.change_vt(vt).map_err(SeatSessionError::Host),
        }
    }

    fn is_active(&self) -> bool {
        match self {
            Self::Libseat(s) => s.is_active(),
            Self::Host(s) => s.is_active(),
        }
    }

    fn seat(&self) -> String {
        match self {
            Self::Libseat(s) => s.seat(),
            Self::Host(s) => s.seat(),
        }
    }
}
