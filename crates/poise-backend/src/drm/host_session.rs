//! The seat when `poise-host` owns it: devices come from the host over the control socket.
//!
//! The host opened the libseat session and keeps it when Poise ends, so a DRM card stays open
//! (with the last frame on the screen) while the next Poise starts. See `docs/LIVE_SWITCH.md`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use poise_devices::{Session, Signal};
use poise_host::control::{FromPoise, SeatInfo};
use tracing::{debug, warn};

use crate::host::SharedChannel;

/// The session of a Poise under `poise-host --seat`.
#[derive(Clone)]
pub struct HostSession {
    channel: SharedChannel,
    seat: String,
    /// What each descriptor that Poise holds was opened as, to tell the host on close.
    opened: Rc<RefCell<HashMap<RawFd, PathBuf>>>,
}

impl fmt::Debug for HostSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostSession")
            .field("seat", &self.seat)
            .finish_non_exhaustive()
    }
}

impl HostSession {
    #[must_use]
    pub fn new(channel: SharedChannel, seat: &SeatInfo) -> Self {
        Self {
            channel,
            seat: seat.name.clone(),
            opened: Rc::new(RefCell::new(HashMap::new())),
        }
    }

    /// A card was unplugged. The host keeps its cards for the next Poise, and so must be told: an
    /// open file keeps a dead card's driver, memory and name taken.
    pub fn card_gone(&self, path: &Path) {
        self.opened.borrow_mut().retain(|_, opened| opened != path);
        self.tell(&FromPoise::CloseDevice {
            path: path.to_string_lossy().into_owned(),
            gone: true,
        });
    }

    /// With a test seat (`LIBSEAT_BACKEND=noop` in the host): act as if the session went away or
    /// came back. The host answers as the seat does.
    pub fn test_session(&self, active: bool) {
        self.tell(&FromPoise::TestSession { active });
    }

    fn tell(&self, what: &FromPoise) {
        let mut channel = self.channel.borrow_mut();
        channel.send(what);
        let _ = channel.flush();
    }
}

impl Session for HostSession {
    fn seat(&self) -> String {
        self.seat.clone()
    }

    fn open(&mut self, path: &Path) -> io::Result<OwnedFd> {
        debug!(path = %path.display(), "opening a device through poise-host");
        let fd = self.channel.borrow_mut().open_device(path)?;
        self.opened
            .borrow_mut()
            .insert(fd.as_raw_fd(), path.to_owned());
        Ok(fd)
    }

    fn close(&mut self, fd: OwnedFd) {
        let path = self.opened.borrow_mut().remove(&fd.as_raw_fd());
        drop(fd);
        match path {
            Some(path) => self.tell(&FromPoise::CloseDevice {
                path: path.to_string_lossy().into_owned(),
                gone: false,
            }),
            None => warn!("closing a device that did not come from poise-host"),
        }
    }

    fn switch_vt(&mut self, vt: i32) -> io::Result<()> {
        self.tell(&FromPoise::SwitchVt { vt });
        Ok(())
    }

    fn take_signal(&mut self) -> Option<Signal> {
        self.channel.borrow_mut().take_seat_signal()
    }

    fn let_go(&mut self) {
        self.tell(&FromPoise::Paused);
    }
}
