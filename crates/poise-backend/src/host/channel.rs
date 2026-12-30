//! The control socket to `poise-host`.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::io;
use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use poise_host::control::{FromHost, FromPoise, Hello, MAX_FRAME, PROTOCOL, Welcome, Xwayland};
use poise_host::wire::{Conn, FdCount, Link};
use poise_shell::config::XwaylandMode;
use tracing::{error, warn};

use super::{Pretend, SeatSignal};
use crate::xwayland::find_satellite;

/// How long the host may take to open a device (one logind round trip, usually a millisecond).
const DEVICE_LIMIT: Duration = Duration::from_secs(5);

/// From here on the log says how long a device took.
const SLOW_DEVICE: Duration = Duration::from_secs(1);

/// How long the host may take to answer.
const WELCOME_LIMIT: Duration = Duration::from_secs(20);

/// The control socket. The host link and the seat session (`drm::host_session`) share it: libinput
/// opens devices in the middle of its own dispatch, where only the session is at hand.
pub struct Channel {
    pub(super) conn: Conn,
    /// Messages read while waiting for a device, with their descriptors, in order.
    pub(super) waiting: VecDeque<(FromHost, Vec<OwnedFd>)>,
    /// `Pause` and `Activate`, for the DRM backend.
    pub(super) seat: VecDeque<SeatSignal>,
    next_id: u64,
}

pub type SharedChannel = Rc<RefCell<Channel>>;

impl Channel {
    pub(super) fn new(conn: Conn) -> Self {
        Self {
            conn,
            waiting: VecDeque::new(),
            seat: VecDeque::new(),
            next_id: 0,
        }
    }

    pub(crate) fn send(&mut self, message: &FromPoise) {
        send(&mut self.conn, message);
    }

    pub(crate) fn flush(&mut self) -> Link {
        self.conn.flush()
    }

    /// The next message: one that waited, or the next whole frame.
    pub(super) fn next(&mut self) -> Result<Option<(FromHost, Vec<OwnedFd>)>, String> {
        if let Some(message) = self.waiting.pop_front() {
            return Ok(Some(message));
        }
        self.read_frame()
    }

    fn read_frame(&mut self) -> Result<Option<(FromHost, Vec<OwnedFd>)>, String> {
        let Some(frame) = self.conn.next_frame(MAX_FRAME).map_err(|e| e.to_string())? else {
            return Ok(None);
        };
        let message = serde_json::from_slice(&frame).unwrap_or_else(|err| {
            warn!("cannot read a message from poise-host: {err}");
            FromHost::Unknown
        });
        let mut fds = Vec::new();
        for _ in 0..descriptors(&message) {
            let held = self
                .conn
                .fds
                .pop_front()
                .ok_or("a message from poise-host came without its descriptor")?;
            // SAFETY: `held` is open until the end of this block.
            let fd = unsafe { BorrowedFd::borrow_raw(held.as_raw_fd()) }
                .try_clone_to_owned()
                .map_err(|e| e.to_string())?;
            fds.push(fd);
        }
        Ok(Some((message, fds)))
    }

    /// Ask the host to open a seat device, and wait for it.
    ///
    /// # Errors
    /// The host refused, does not answer or is gone.
    pub fn open_device(&mut self, path: &Path) -> io::Result<OwnedFd> {
        self.open_device_within(path, DEVICE_LIMIT)
    }

    pub(super) fn open_device_within(
        &mut self,
        path: &Path,
        limit: Duration,
    ) -> io::Result<OwnedFd> {
        let asked = Instant::now();
        let path = path.to_string_lossy().into_owned();
        let opened = self.wait_for_device(&path, asked + limit);
        // What came with the answer is out of the socket, so nothing would wake the loop for it:
        // a ping that lies there gets this Poise killed.
        while let Some(message) = self.read_frame().map_err(io::Error::other)? {
            self.waiting.push_back(message);
        }
        let took = asked.elapsed();
        if took >= SLOW_DEVICE {
            warn!(
                path,
                "poise-host needed {} ms for a device",
                took.as_millis()
            );
        }
        opened
    }

    fn wait_for_device(&mut self, path: &str, until: Instant) -> io::Result<OwnedFd> {
        self.next_id += 1;
        let id = self.next_id;
        self.send(&FromPoise::OpenDevice {
            id,
            path: path.to_owned(),
        });
        loop {
            while let Some((message, mut fds)) = self.read_frame().map_err(io::Error::other)? {
                match message {
                    FromHost::DeviceOpened { id: got, error, .. } if got == id => {
                        return match error {
                            Some(error) => Err(io::Error::other(format!("{path}: {error}"))),
                            None => fds
                                .pop()
                                .ok_or_else(|| io::Error::other("poise-host sent no descriptor")),
                        };
                    }
                    other => self.waiting.push_back((other, fds)),
                }
            }
            match wait(&mut self.conn, until) {
                Ok(Link::Open) => {}
                Ok(Link::Closed) => return Err(io::Error::other("poise-host is gone")),
                Err(err) => {
                    // logind may still give it to the host, which must not keep it for nobody.
                    self.send(&FromPoise::CloseDevice {
                        path: path.to_owned(),
                        gone: false,
                    });
                    return Err(err);
                }
            }
        }
    }

    /// `Pause` and `Activate` since the last call.
    pub fn take_seat_signals(&mut self) -> Vec<SeatSignal> {
        self.seat.drain(..).collect()
    }
}

/// How many descriptors come with `message`.
const fn descriptors(message: &FromHost) -> usize {
    match message {
        FromHost::Client(_) | FromHost::DeviceOpened { error: None, .. } => 1,
        _ => 0,
    }
}

/// A host that has accepted this Poise.
pub struct HostConnection {
    pub(super) channel: SharedChannel,
    pub welcome: Welcome,
}

impl HostConnection {
    /// The control socket, for a seat session when the host owns the seat.
    #[must_use]
    pub fn channel(&self) -> SharedChannel {
        Rc::clone(&self.channel)
    }
}

impl HostConnection {
    /// # Errors
    /// The host is gone, or cannot work with this build.
    pub fn connect(
        fd: &OwnedFd,
        config: &poise_shell::EngineConfig,
        pretend: &Pretend,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let sock = UnixStream::from(fd.try_clone()?);
        let mut conn = Conn::new(sock, FdCount::default())?;
        let satellite = match config.xwayland {
            XwaylandMode::Disable => None,
            _ => find_satellite().map(|p| p.to_string_lossy().into_owned()),
        };
        let mut interfaces = crate::protocols::tables::interfaces();
        interfaces.retain(|i| !pretend.without.contains(&i.name));
        let hello = Hello {
            protocol: pretend.protocol.unwrap_or(PROTOCOL),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            interfaces,
            xwayland: Xwayland {
                satellite,
                force: config.xwayland == XwaylandMode::Force,
            },
            snapshot_format: pretend.snapshot_format.unwrap_or(config.snapshot_format),
        };
        send(&mut conn, &FromPoise::Hello(hello));
        let until = Instant::now() + WELCOME_LIMIT;
        loop {
            let link = wait(&mut conn, until)?;
            if let Some(frame) = conn.next_frame(MAX_FRAME).map_err(|e| e.to_string())? {
                return match serde_json::from_slice(&frame)? {
                    FromHost::Welcome(welcome) => Ok(Self {
                        channel: Rc::new(RefCell::new(Channel::new(conn))),
                        welcome,
                    }),
                    FromHost::Refused { reason } => Err(format!("poise-host: {reason}").into()),
                    _ => Err("poise-host did not say welcome".into()),
                };
            }
            if link == Link::Closed {
                return Err("poise-host closed the control socket".into());
            }
        }
    }
}

fn send(conn: &mut Conn, message: &FromPoise) {
    match serde_json::to_vec(message) {
        Ok(frame) => conn.send_frame(&frame, Vec::new()),
        Err(err) => error!("cannot write a message for poise-host: {err}"),
    }
}

/// Write what is queued and read once, when there is something or the time is up.
pub(super) fn wait(conn: &mut Conn, until: Instant) -> io::Result<Link> {
    if conn.flush() == Link::Closed {
        return Ok(Link::Closed);
    }
    let left = until.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(io::Error::other("poise-host does not answer"));
    }
    let events = if conn.queued() > 0 {
        libc::POLLIN | libc::POLLOUT
    } else {
        libc::POLLIN
    };
    let mut fds = [libc::pollfd {
        fd: conn.raw_fd(),
        events,
        revents: 0,
    }];
    poise_host::sys::poll(&mut fds, Some(left));
    Ok(conn.read())
}
