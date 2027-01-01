//! Who has the seat: this session, or another one in front of it.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::path::Path;
use std::rc::Rc;

use tracing::warn;

use crate::master;

/// What the seat says of the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    /// Another session has the seat, or the computer goes to sleep. The devices must be let go.
    Pause,
    Activate,
}

/// Opens devices, and says when the session goes away and comes back.
///
/// What it says can be late, or missing ([`crate::Devices`]).
pub trait Session {
    /// The udev seat of the session.
    fn seat(&self) -> String;

    /// Opens a device. While another session has the seat this may fail, or give a device that is dead
    /// already.
    fn open(&mut self, path: &Path) -> io::Result<OwnedFd>;

    fn close(&mut self, fd: OwnedFd);

    fn switch_vt(&mut self, vt: i32) -> io::Result<()>;

    /// What the seat has said, in order. It must not wait.
    fn take_signal(&mut self) -> Option<Signal>;

    /// The answer to [`Signal::Pause`]: no device is in use any more.
    fn let_go(&mut self);

    /// Takes the DRM master lock of a card that was opened here. logind and seatd take and give it
    /// themselves, and then the kernel refuses us: what counts is [`Self::has_card`].
    fn take_card(&mut self, card: BorrowedFd<'_>) -> io::Result<()> {
        master::take(card)
    }

    fn give_card(&mut self, card: BorrowedFd<'_>) -> io::Result<()> {
        master::give(card)
    }

    /// Whether the card takes what we show.
    fn has_card(&self, card: BorrowedFd<'_>) -> bool {
        master::has(card)
    }
}

/// The reader of the devices opens and closes them in the middle of its own work.
pub type SharedSession = Rc<RefCell<dyn Session>>;

/// The session through libseat, which speaks to logind or seatd.
#[derive(Debug)]
pub struct LibSeat {
    seat: libseat::Seat,
    said: Rc<RefCell<VecDeque<Signal>>>,
    devices: HashMap<RawFd, libseat::Device>,
    name: String,
    /// The seat has not yet said that the session is here, as it does first. That is no return.
    starts: bool,
}

impl LibSeat {
    /// The session has to be in front.
    pub fn open() -> io::Result<Self> {
        let said = Rc::new(RefCell::new(VecDeque::new()));
        let sink = Rc::clone(&said);
        let seat = libseat::Seat::open(move |_, event| {
            sink.borrow_mut().push_back(match event {
                libseat::SeatEvent::Enable => Signal::Activate,
                libseat::SeatEvent::Disable => Signal::Pause,
            });
        })
        .map_err(from_libseat)?;
        let mut this = Self {
            seat,
            said,
            devices: HashMap::new(),
            name: String::new(),
            starts: true,
        };
        this.seat.name().clone_into(&mut this.name);
        this.dispatch();
        Ok(this)
    }

    /// Readable when the seat has something to say: then [`Self::dispatch`].
    pub fn poll_fd(&mut self) -> io::Result<OwnedFd> {
        self.seat
            .get_fd()
            .map_err(from_libseat)?
            .try_clone_to_owned()
    }

    /// Reads what came. libseat also reads while it waits for an answer, and then the descriptor has
    /// nothing more to tell, so every call that waits is followed by this.
    pub fn dispatch(&mut self) {
        if let Err(err) = self.seat.dispatch(0) {
            warn!("the seat does not answer: {err}");
        }
        if self.starts && !self.said.borrow().is_empty() {
            self.starts = false;
            let mut said = self.said.borrow_mut();
            if said.front() == Some(&Signal::Activate) {
                said.pop_front();
            }
        }
    }
}

impl Session for LibSeat {
    fn seat(&self) -> String {
        self.name.clone()
    }

    fn open(&mut self, path: &Path) -> io::Result<OwnedFd> {
        let opened = self.seat.open_device(&path).map_err(from_libseat);
        self.dispatch();
        let device = opened?;
        let raw = device.as_fd().as_raw_fd();
        self.devices.insert(raw, device);
        // SAFETY: libseat hands the descriptor over. `close_device` does not close it.
        Ok(unsafe { OwnedFd::from_raw_fd(raw) })
    }

    fn close(&mut self, fd: OwnedFd) {
        // libseat finds the device by the number of its descriptor, which stays open until then.
        if let Some(device) = self.devices.remove(&fd.as_raw_fd())
            && let Err(err) = self.seat.close_device(device)
        {
            warn!("the seat does not take a device back: {err}");
        }
        drop(fd);
        self.dispatch();
    }

    fn switch_vt(&mut self, vt: i32) -> io::Result<()> {
        let asked = self.seat.switch_session(vt).map_err(from_libseat);
        self.dispatch();
        asked
    }

    fn take_signal(&mut self) -> Option<Signal> {
        self.said.borrow_mut().pop_front()
    }

    fn let_go(&mut self) {
        if let Err(err) = self.seat.disable() {
            warn!("the seat does not hear that the session has let go: {err}");
        }
        self.dispatch();
    }
}

fn from_libseat(err: impl Into<i32>) -> io::Error {
    io::Error::from_raw_os_error(err.into())
}

/// Whether a device can still be read: not unplugged, and not revoked for another session.
#[must_use]
pub fn is_alive(fd: BorrowedFd<'_>) -> bool {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    let mut fds = [PollFd::new(&fd, PollFlags::empty())];
    poll(&mut fds, Some(&Timespec::default())).is_ok()
        && !fds[0].revents().intersects(PollFlags::HUP | PollFlags::ERR)
}
