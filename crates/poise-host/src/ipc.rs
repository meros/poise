//! `SWAYSOCK`: relays the i3 IPC of the session, so that a client stays connected over a switch.
//!
//! A login session hangs on such a connection: Home Manager's startup line for sway runs
//! `swaymsg -mt subscribe '[]'` and stops the session target, with every service of it, when that
//! returns. Poise listens on a socket of its own ([`Relay::poise_listens`]) and each client gets
//! one connection to it. The host only looks at the message headers and keeps the subscriptions,
//! which it asks for again at the next Poise.
//!
//! A request that Poise took but did not answer is not asked again: it may be what ended Poise.
//! Its client is disconnected, as it would be without the host.

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::io;
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::sys::{self, log};
use crate::wire::{Conn, FdCount, Link, WireError};

const MAGIC: &[u8; 6] = b"i3-ipc";
const HEADER: usize = 14;
/// Requests are short, but a reply such as `get_tree` can be long.
const MAX_IPC: usize = 16 * 1024 * 1024;
/// Stop reading one side while this much waits for the other. Poise itself closes a client that
/// does not read.
const MAX_QUEUED: usize = 1024 * 1024;
const MAX_CLIENTS: usize = 512;
const MAX_SUBSCRIBES: usize = 64;
/// A client whose connection Poise closed waits this long, to see whether Poise itself is gone.
const GRACE: Duration = Duration::from_millis(500);

const SUBSCRIBE: u32 = 2;
const GET_BINDING_STATE: u32 = 12;
const EVENT: u32 = 1 << 31;
const MODE: u32 = EVENT | 2;
const SHUTDOWN: u32 = EVENT | 6;

/// What a client may have missed during a switch, by event name: sway's own way to say "read the
/// state again". The binding mode has no such event, so the host asks Poise for it
/// ([`Client::catch_up`]).
const CAUGHT_UP: [(&str, u32, &str); 2] = [
    (
        "workspace",
        EVENT,
        r#"{"change":"reload","old":null,"current":null}"#,
    ),
    ("output", EVENT | 1, r#"{"change":"unspecified"}"#),
];

/// The `mode` event for Poise's answer to `GET_BINDING_STATE`.
fn mode_event(state: &[u8]) -> Vec<u8> {
    let state: Value = serde_json::from_slice(state).unwrap_or_default();
    let mode = state["name"].as_str().unwrap_or("default");
    let event = json!({ "change": mode, "pango_markup": false });
    message(MODE, event.to_string().as_bytes())
}

/// A message as it is on the wire, header included.
struct Message {
    ty: u32,
    bytes: Vec<u8>,
}

fn message(ty: u32, payload: &[u8]) -> Vec<u8> {
    let mut bytes = MAGIC.to_vec();
    bytes.extend_from_slice(&(payload.len() as u32).to_ne_bytes());
    bytes.extend_from_slice(&ty.to_ne_bytes());
    bytes.extend_from_slice(payload);
    bytes
}

/// The size and the type of the message that `data` starts with. `None` until the header is whole.
fn header(data: &[u8]) -> Result<Option<(usize, u32)>, WireError> {
    let Some(head) = data.first_chunk::<HEADER>() else {
        return Ok(None);
    };
    let word = |i: usize| u32::from_ne_bytes([head[i], head[i + 1], head[i + 2], head[i + 3]]);
    let len = word(6) as usize;
    if &head[..6] != MAGIC || len > MAX_IPC {
        return Err(WireError::Header);
    }
    Ok(Some((HEADER + len, word(10))))
}

fn next_message(conn: &mut Conn) -> Result<Option<Message>, WireError> {
    let Some((size, ty)) = header(conn.unread())? else {
        return Ok(None);
    };
    Ok(conn.take(size).map(|bytes| Message { ty, bytes }))
}

/// A request that Poise has not answered yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Asked {
    ty: u32,
    /// By the host, after a switch: the client does not hear of the answer.
    by_host: bool,
}

struct Client {
    down: Conn,
    up: Option<Conn>,
    /// Poise closed `up` at this time.
    lost: Option<Instant>,
    /// The client sends no more. It stays until it has its replies.
    done: bool,
    asked: VecDeque<Asked>,
    /// Payloads of its subscribe requests.
    subscribed: Vec<Vec<u8>>,
}

impl Client {
    /// Whether to read from the client now.
    fn wants_down(&self) -> bool {
        !self.done && self.up.as_ref().is_some_and(|u| u.queued() < MAX_QUEUED)
    }

    fn wants_up(&self) -> bool {
        self.up.is_some() && self.down.queued() < MAX_QUEUED
    }

    fn hears(&self, event: &str) -> bool {
        self.subscribed.iter().any(|payload| {
            serde_json::from_slice::<Vec<String>>(payload)
                .is_ok_and(|names| names.iter().any(|n| n == event))
        })
    }

    /// Read from the client and pass its whole requests on.
    fn read_down(&mut self) -> Link {
        if self.down.read() == Link::Closed {
            self.done = true;
        }
        self.pass_requests()
    }

    fn pass_requests(&mut self) -> Link {
        let Some(up) = &mut self.up else {
            return Link::Open;
        };
        loop {
            let Message { ty, bytes } = match next_message(&mut self.down) {
                Ok(None) => break,
                Ok(Some(message)) => message,
                Err(_) => return Link::Closed,
            };
            if ty == SUBSCRIBE {
                let payload = bytes[HEADER..].to_vec();
                // The newest last: those without an answer are at the end.
                self.subscribed.retain(|p| *p != payload);
                self.subscribed.push(payload);
                if self.subscribed.len() > MAX_SUBSCRIBES {
                    return Link::Closed;
                }
            }
            self.asked.push_back(Asked { ty, by_host: false });
            up.send_raw(&bytes);
        }
        self.finished()
    }

    /// `Closed` once a client that sends no more has all its replies.
    fn finished(&self) -> Link {
        if self.done && self.asked.is_empty() && self.down.queued() == 0 {
            Link::Closed
        } else {
            Link::Open
        }
    }

    /// Read from Poise and pass replies and events on.
    fn read_up(&mut self) -> Link {
        let Some(up) = &mut self.up else {
            return Link::Open;
        };
        let mut link = up.read();
        while let Some(up) = &mut self.up {
            let Message { ty, bytes } = match next_message(up) {
                Ok(None) => break,
                Ok(Some(message)) => message,
                Err(_) => {
                    link = Link::Closed;
                    break;
                }
            };
            if ty & EVENT != 0 {
                // Poise says this at every end; the host knows when the session ends ([`Relay::end`]).
                if ty != SHUTDOWN {
                    self.down.send_raw(&bytes);
                }
                continue;
            }
            let answered = self.asked.iter().position(|a| a.ty == ty);
            let by_host = answered
                .and_then(|i| self.asked.remove(i))
                .is_some_and(|a| a.by_host);
            if !by_host {
                self.down.send_raw(&bytes);
            } else if ty == GET_BINDING_STATE {
                self.down.send_raw(&mode_event(&bytes[HEADER..]));
            } else if !self.asked.iter().any(|a| a.by_host) {
                self.catch_up();
            }
        }
        if link == Link::Closed {
            self.up = None;
            self.lost = Some(Instant::now());
        }
        self.finished()
    }

    /// The subscriptions hold again.
    fn catch_up(&mut self) {
        for (name, ty, payload) in CAUGHT_UP {
            if self.hears(name) {
                self.down.send_raw(&message(ty, payload.as_bytes()));
            }
        }
        if self.hears("mode")
            && let Some(up) = &mut self.up
        {
            up.send_raw(&message(GET_BINDING_STATE, b""));
            self.asked.push_back(Asked {
                ty: GET_BINDING_STATE,
                by_host: true,
            });
        }
    }

    /// Connect to the Poise that listens on `path`, and subscribe again.
    fn attach(&mut self, path: &Path) -> io::Result<()> {
        let mut up = Conn::new(sys::connect_now(path)?, FdCount::default())?;
        // Those that the last Poise did not answer are still the client's own requests.
        let answered = self.subscribed.len().saturating_sub(self.asked.len());
        self.asked.clear();
        for (i, payload) in self.subscribed.iter().enumerate() {
            up.send_raw(&message(SUBSCRIBE, payload));
            self.asked.push_back(Asked {
                ty: SUBSCRIBE,
                by_host: i < answered,
            });
        }
        self.up = Some(up);
        self.lost = None;
        Ok(())
    }

    /// Poise is gone: pass on what it still said. `Closed` when a request is lost with it.
    fn detach(&mut self) -> Link {
        while self.up.as_ref().is_some_and(Conn::readable) {
            let _ = self.read_up();
        }
        self.up = None;
        self.lost = None;
        // Asked by the host and not answered: ask again, still for itself.
        self.asked.retain(|a| !a.by_host);
        if self.asked.iter().all(|a| a.ty == SUBSCRIBE) {
            self.finished()
        } else {
            Link::Closed
        }
    }
}

/// What became readable or writable.
#[derive(Debug, Clone, Copy)]
pub enum Source {
    Listener,
    Down(u64),
    Up(u64),
}

/// The public socket and its clients.
pub struct Relay {
    path: PathBuf,
    listener: UnixListener,
    /// Device and inode of the socket file, to see when another program replaced it.
    file: Option<(u64, u64)>,
    /// Where the running Poise listens; `None` until it takes connections.
    poise: Option<PathBuf>,
    clients: BTreeMap<u64, Client>,
    last_id: u64,
    paused_until: Option<Instant>,
}

fn file_id(path: &Path) -> Option<(u64, u64)> {
    fs::symlink_metadata(path).ok().map(|m| (m.dev(), m.ino()))
}

fn bind(path: &Path) -> io::Result<UnixListener> {
    let _ = fs::remove_file(path);
    let listener = UnixListener::bind(path)?;
    listener.set_nonblocking(true)?;
    Ok(listener)
}

impl Relay {
    /// # Errors
    /// The socket cannot be created.
    pub fn new(path: PathBuf) -> io::Result<Self> {
        Ok(Self {
            listener: bind(&path)?,
            file: file_id(&path),
            path,
            poise: None,
            clients: BTreeMap::new(),
            last_id: 0,
            paused_until: None,
        })
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    #[must_use]
    pub fn clients(&self) -> usize {
        self.clients.len()
    }

    /// Have the socket at its path again, when a Poise that does not know the relay took the path.
    ///
    /// # Errors
    /// The socket cannot be created.
    pub fn claim(&mut self) -> io::Result<()> {
        if self.file.is_none() || file_id(&self.path) != self.file {
            self.accept();
            self.listener = bind(&self.path)?;
            self.file = file_id(&self.path);
        }
        Ok(())
    }

    /// Poise answers on `path` from now on: give it every client.
    pub fn poise_listens(&mut self, path: &Path) {
        self.poise = Some(path.to_path_buf());
        self.clients.retain(|_, c| match c.attach(path) {
            Ok(()) => true,
            Err(e) => {
                log(&format!("cannot connect an IPC client to Poise: {e}"));
                false
            }
        });
    }

    /// Whether the clients are at the running Poise.
    #[must_use]
    pub const fn attached(&self) -> bool {
        self.poise.is_some()
    }

    /// Poise has ended. Its clients wait for the next one.
    pub fn poise_gone(&mut self) {
        self.poise = None;
        self.clients.retain(|_, c| {
            let link = c.detach();
            let sent = c.down.flush();
            link == Link::Open && sent == Link::Open
        });
    }

    /// The session ends.
    pub fn end(&mut self) {
        let event = message(SHUTDOWN, br#"{"change":"exit"}"#);
        for c in self.clients.values_mut() {
            if c.hears("shutdown") {
                c.down.send_raw(&event);
            }
            let _ = c.down.flush();
        }
        self.clients.clear();
        if file_id(&self.path) == self.file {
            let _ = fs::remove_file(&self.path);
        }
    }

    /// Descriptors to poll, with their events.
    pub fn sources(&self, mut add: impl FnMut(RawFd, i16, Source)) {
        let io = |read: bool, write: bool| {
            (if read { libc::POLLIN } else { 0 }) | (if write { libc::POLLOUT } else { 0 })
        };
        if self.paused_until.is_none() && self.clients.len() < MAX_CLIENTS {
            add(self.listener.as_raw_fd(), libc::POLLIN, Source::Listener);
        }
        for (id, c) in &self.clients {
            // Without events the poll still tells when the client is gone.
            let down = io(c.wants_down(), c.down.queued() > 0);
            add(c.down.raw_fd(), down, Source::Down(*id));
            if let Some(up) = &c.up {
                let events = io(c.wants_up(), up.queued() > 0);
                if events != 0 {
                    add(up.raw_fd(), events, Source::Up(*id));
                }
            }
        }
    }

    pub fn handle(&mut self, source: Source, events: i16) {
        let hung_up = events & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0;
        let readable = hung_up || events & libc::POLLIN != 0;
        let (id, link) = match source {
            Source::Listener => return self.accept(),
            Source::Down(id) => {
                let Some(c) = self.clients.get_mut(&id) else {
                    return;
                };
                if readable && c.wants_down() {
                    (id, c.read_down())
                } else if hung_up {
                    (id, Link::Closed)
                } else {
                    return;
                }
            }
            Source::Up(id) => {
                let Some(c) = self.clients.get_mut(&id) else {
                    return;
                };
                if !readable {
                    return;
                }
                (id, c.read_up())
            }
        };
        if link == Link::Closed
            && let Some(mut c) = self.clients.remove(&id)
        {
            let _ = c.down.flush();
        }
    }

    fn accept(&mut self) {
        while self.clients.len() < MAX_CLIENTS {
            let sock = match self.listener.accept() {
                Ok((sock, _)) => sock,
                Err(e) => {
                    let empty = matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock
                            | io::ErrorKind::Interrupted
                            | io::ErrorKind::ConnectionAborted
                    );
                    if !empty {
                        // Out of descriptors: the socket stays readable, so wait.
                        log(&format!("cannot accept an IPC client: {e}"));
                        self.paused_until = Some(Instant::now() + Duration::from_secs(1));
                    }
                    return;
                }
            };
            let Ok(down) = Conn::new(sock, FdCount::default()) else {
                continue;
            };
            let mut client = Client {
                down,
                up: None,
                lost: None,
                done: false,
                asked: VecDeque::new(),
                subscribed: Vec::new(),
            };
            if let Some(path) = &self.poise
                && let Err(e) = client.attach(path)
            {
                log(&format!("cannot connect an IPC client to Poise: {e}"));
                continue;
            }
            self.last_id += 1;
            self.clients.insert(self.last_id, client);
        }
    }

    #[must_use]
    pub const fn deadline(&self) -> Option<Instant> {
        self.paused_until
    }

    /// For each client whose connection Poise closed, how long it waits to see whether Poise
    /// itself is gone.
    pub fn lost_until(&self) -> impl Iterator<Item = Instant> + '_ {
        let lost = self.clients.values().filter_map(|c| c.lost);
        lost.map(|t| t + GRACE)
    }

    /// Poise was not ending at `alive`: what it closed before that, it closed for good.
    pub fn timers(&mut self, now: Instant, alive: Option<Instant>) {
        self.paused_until = self.paused_until.filter(|t| *t > now);
        self.clients
            .retain(|_, c| c.lost.is_none_or(|t| now < t + GRACE || alive < Some(t)));
    }

    /// Write what is queued.
    pub fn flush(&mut self) {
        self.clients.retain(|_, c| {
            if let Some(up) = &mut c.up {
                // A closed one is dealt with when it is read.
                let _ = up.flush();
            }
            c.down.flush() == Link::Open && c.finished() == Link::Open
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_header_is_checked_before_its_length_is_used() {
        let whole = message(SUBSCRIBE, b"[]");
        assert_eq!(header(&whole), Ok(Some((HEADER + 2, SUBSCRIBE))));
        assert_eq!(header(&whole[..13]), Ok(None));
        assert_eq!(header(&[7; 20]), Err(WireError::Header));
        let mut long = whole;
        long[6..10].copy_from_slice(&u32::MAX.to_ne_bytes());
        assert_eq!(header(&long), Err(WireError::Header));
    }
}
