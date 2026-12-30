//! One app: relays its messages to Poise and back, and moves it to a new Poise.
//!
//! Ids differ on the two sides, so every message is decoded and its ids are mapped. The app's side is
//! *down* (ids are `cid`s), Poise's side is *up* (`sid`s).
//!
//! A move runs in steps, each ended by a `wl_display.sync` on the new connection:
//! globals ([`Stage::Globals`]), objects with their state and the initial commits
//! ([`Stage::Objects`]), then acks and buffers ([`Stage::Content`]). The app's own requests wait in
//! its socket until the last step is done.

mod events;
mod moving;
mod requests;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::rc::Rc;

use crate::control::{ClientInfo, Sandbox};
use crate::ledger::{DISPLAY, Full, Key, Ledger, Object};
use crate::table::{Interface, Table};
use crate::wire::{Arg, Conn, FdCount};

/// First id that the compositor gives out.
const SERVER_IDS: u32 = 0xff00_0000;
/// Stop reading one side while this much waits for the other.
const MAX_QUEUED: usize = 1024 * 1024;
/// Events an app has not read: past this it is closed, as a compositor closes a client whose
/// socket is full. Below it Poise is always read, or Poise would close the app itself.
pub const MAX_BACKLOG: usize = 16 * 1024 * 1024;

const NO_MEMORY: u32 = 2;
const IMPLEMENTATION: u32 = 3;

/// Why an app is disconnected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum End {
    /// The app closed its connection.
    Left,
    /// The app broke the protocol; it has been told so.
    Fault(String),
    /// Poise ended the connection or sent nonsense.
    Upstream(String),
}

/// What the host must do after a message.
#[derive(Debug)]
pub enum Effect {
    /// A sandbox asks for a socket whose clients are sandboxed.
    Listen {
        sandbox: Sandbox,
        listen: OwnedFd,
        close: OwnedFd,
    },
    /// The screen is locked by this app.
    Locked,
    /// The app that held the lock has ended it.
    Unlocked,
    /// New surface ids, as (new, at the last snapshot).
    Surfaces(Vec<(u32, u32)>),
    /// The app has been moved.
    Replayed,
    Log(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// No Poise.
    Offline,
    Globals {
        sync: u32,
    },
    Objects {
        sync: u32,
        tries: u32,
    },
    Content {
        sync: u32,
    },
    Live,
}

#[derive(Debug)]
struct Global {
    interface: String,
    version: u32,
    /// Name in the running Poise.
    upstream: Option<u32>,
    upstream_version: u32,
    removed: bool,
}

#[derive(Debug)]
pub struct App {
    pub info: ClientInfo,
    pub down: Conn,
    pub up: Option<Conn>,
    pub held: FdCount,
    max_held: usize,
    table: Rc<Table>,
    ledger: Ledger,
    cids: HashMap<u32, Key>,
    /// Ids on Poise's side. Key 0: an object that the app does not know (any more).
    sids: HashMap<u32, (Key, Rc<Interface>)>,
    next_sid: u32,
    free_sids: BTreeSet<u32>,
    free_server_cids: BTreeSet<u32>,
    next_server_cid: u32,
    globals: BTreeMap<u32, Global>,
    stage: Stage,
    /// Poise was connected at least once.
    started: bool,
    unknown_globals: HashSet<String>,
    snapshot_format: u32,
    pub effects: Vec<Effect>,
    /// Session time for callbacks, set by the host.
    pub now_ms: u32,
    /// Serial for events that the host makes up at a switch.
    pub serial: u32,
}

type Step = Result<(), End>;

fn fault(text: impl Into<String>) -> End {
    End::Fault(text.into())
}

impl App {
    /// # Errors
    /// The socket is not usable.
    pub fn new(
        info: ClientInfo,
        sock: UnixStream,
        table: Rc<Table>,
        max_held: usize,
    ) -> io::Result<Self> {
        let held = FdCount::default();
        let mut ledger = Ledger::default();
        let display = table
            .get("wl_display")
            .ok_or_else(|| io::Error::other("no wl_display in the table"))?;
        let key = ledger
            .insert(Object::new(1, display, 1))
            .map_err(|Full| io::Error::other("full"))?;
        debug_assert_eq!(key, DISPLAY);
        Ok(Self {
            info,
            down: Conn::new(sock, held.clone())?,
            up: None,
            held,
            max_held,
            table,
            ledger,
            cids: HashMap::from([(1, DISPLAY)]),
            sids: HashMap::new(),
            next_sid: 2,
            free_sids: BTreeSet::new(),
            free_server_cids: BTreeSet::new(),
            next_server_cid: SERVER_IDS,
            globals: BTreeMap::new(),
            stage: Stage::Offline,
            started: false,
            unknown_globals: HashSet::new(),
            snapshot_format: 0,
            effects: Vec::new(),
            now_ms: 0,
            serial: 0,
        })
    }

    #[must_use]
    pub fn is_live(&self) -> bool {
        self.stage == Stage::Live
    }

    #[must_use]
    pub fn objects(&self) -> usize {
        self.ledger.len()
    }

    /// Whether to read from the app now.
    #[must_use]
    pub fn wants_down(&self) -> bool {
        self.is_live()
            && self.down.queued() < MAX_QUEUED
            && self.up.as_ref().is_some_and(|u| u.queued() < MAX_QUEUED)
    }

    /// Whether to read from Poise now: always, see [`MAX_BACKLOG`].
    #[must_use]
    pub fn wants_up(&self) -> bool {
        self.up.is_some()
    }

    /// The app has not read so much that it must be closed.
    #[must_use]
    pub fn backlogged(&self) -> bool {
        self.down.queued() > MAX_BACKLOG
    }

    /// A lock object that was not refused: (holds the screen, waits for it).
    #[must_use]
    pub fn wants_lock(&self) -> bool {
        self.cids.values().any(|k| {
            self.ledger
                .get(*k)
                .is_some_and(|o| o.is("ext_session_lock_v1") && o.alive && !o.inert)
        })
    }

    /// Poise saved its state: remember which surfaces its ids mean.
    pub fn snapshot_taken(&mut self, format: u32) {
        for key in self.ledger.keys() {
            let sid = self.ledger.sid(key);
            if let Some(s) = self.ledger.surface_mut(key) {
                s.snapshot_ids.insert(format, sid);
            }
        }
    }

    /// The next Poise reads snapshots of this format.
    pub const fn use_snapshot(&mut self, format: u32) {
        self.snapshot_format = format;
    }

    // ---- App to Poise -------------------------------------------------------------------------

    /// Tell the app about its protocol error.
    fn fail(&mut self, cid: u32, code: u32, text: &str) -> End {
        let args = [
            Arg::Object(cid),
            Arg::Word(code),
            Arg::Str(Some(text.as_bytes().to_vec())),
        ];
        let _ = self.down.send(1, 0, &args);
        fault(text)
    }

    /// Poise cannot live with what this app did.
    pub fn drop_as_culprit(&mut self) -> End {
        let name = std::fs::read_to_string(format!("/proc/{}/comm", self.info.pid));
        let name = name.unwrap_or_default();
        let text = format!("{} ended Poise twice in a row", name.trim());
        self.fail(1, IMPLEMENTATION, text.trim())
    }

    fn full(&mut self) -> End {
        self.fail(1, NO_MEMORY, "too many objects")
    }

    // ---- Sandboxes ----------------------------------------------------------------------------

    // ---- Poise to app -------------------------------------------------------------------------

    // ---- The move to a new Poise --------------------------------------------------------------

    /// A panel whose screen the new Poise does not have was not created again. Its app hears what it
    /// hears when a screen is unplugged.
    fn close_left_layers(&mut self) {
        for key in self.ledger.keys() {
            let Some(o) = self.ledger.get_mut(key) else {
                continue;
            };
            let left = o.is("zwlr_layer_surface_v1") && o.alive && !o.inert && o.sid == 0;
            if let Some(op) = o.iface.event("closed").filter(|_| left) {
                o.inert = true;
                self.send_down(key, op, &[]);
            }
        }
    }

    /// For tests.
    ///
    /// # Panics
    /// The bookkeeping contradicts itself.
    #[doc(hidden)]
    pub fn check(&self) {
        self.ledger.check();
        for (cid, key) in &self.cids {
            let o = self.ledger.get(*key).expect("registered object");
            assert_eq!((o.cid, o.registered), (*cid, true));
        }
    }
}
