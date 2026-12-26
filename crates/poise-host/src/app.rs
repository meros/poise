//! One app: relays its messages to Poise and back, and moves it to a new Poise.
//!
//! Ids differ on the two sides, so every message is decoded and its ids are mapped. The app's side is
//! *down* (ids are `cid`s), Poise's side is *up* (`sid`s).
//!
//! A move runs in steps, each ended by a `wl_display.sync` on the new connection:
//! globals ([`Stage::Globals`]), objects with their state and the initial commits
//! ([`Stage::Objects`]), then acks and buffers ([`Stage::Content`]). The app's own requests wait in
//! its socket until the last step is done.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::rc::Rc;

use crate::control::{ClientInfo, Sandbox};
use crate::ledger::{Content, DISPLAY, Full, Key, Ledger, Made, Object, Val};
use crate::table::{ArgType, Interface, Kind, MadeUp, Message, Table};
use crate::wire::{Arg, Conn, FdCount, HeldFd, Link, WireError, decode};

/// First id that the compositor gives out.
const SERVER_IDS: u32 = 0xff00_0000;
/// Stop reading one side while this much waits for the other.
const MAX_QUEUED: usize = 1024 * 1024;
/// Events an app has not read: past this it is closed, as a compositor closes a client whose
/// socket is full. Below it Poise is always read, or Poise would close the app itself.
pub const MAX_BACKLOG: usize = 16 * 1024 * 1024;
const MAX_CONFIGURES: usize = 4096;
/// How often to ask again for a configure that a surface needs before its content.
const CONFIGURE_TRIES: u32 = 500;

/// `wl_display.error` codes.
const INVALID_OBJECT: u32 = 0;
const INVALID_METHOD: u32 = 1;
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

    /// Read and relay what the app sent.
    ///
    /// # Errors
    /// The app must be disconnected.
    pub fn read_down(&mut self) -> Step {
        let link = self.down.read();
        self.relay_down()?;
        match link {
            Link::Open => Ok(()),
            Link::Closed => Err(End::Left),
        }
    }

    /// Relay complete messages that were read before.
    ///
    /// # Errors
    /// The app must be disconnected.
    pub fn relay_down(&mut self) -> Step {
        while self.wants_down() {
            match self.down.next_message() {
                Ok(None) => return Ok(()),
                Ok(Some((cid, op, body))) => self.request(cid, op, &body)?,
                Err(e) => return Err(self.fail(1, INVALID_METHOD, &e.to_string())),
            }
        }
        Ok(())
    }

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

    fn full(&mut self) -> End {
        self.fail(1, NO_MEMORY, "too many objects")
    }

    fn request(&mut self, cid: u32, op: u16, body: &[u8]) -> Step {
        let known = self.cids.get(&cid).copied();
        let Some((key, o)) = known
            .and_then(|k| Some((k, self.ledger.get(k)?)))
            .filter(|(_, o)| o.alive)
        else {
            return Err(self.fail(1, INVALID_OBJECT, &format!("invalid object {cid}")));
        };
        let (iface, version) = (o.iface.clone(), o.version);
        let Some(msg) = iface
            .requests
            .get(usize::from(op))
            .filter(|m| m.since <= version)
        else {
            let text = format!("invalid method {op}, object {}#{cid}", iface.name);
            return Err(self.fail(1, INVALID_METHOD, &text));
        };
        let args = match decode(body, &msg.args, &mut self.down.fds) {
            Ok(args) => args,
            Err(e) => {
                let text = format!("{}#{cid}.{}: {e}", iface.name, msg.name);
                return Err(self.fail(1, INVALID_METHOD, &text));
            }
        };
        if self.held.get() > self.max_held {
            return Err(self.fail(1, NO_MEMORY, "too many open file descriptors"));
        }
        let (vals, child) = self.take_args(key, &iface, msg, args)?;
        self.handle_request(key, &iface, op, msg, vals, child)
    }

    /// Turn ids into keys, and create the object that the message creates.
    fn take_args(
        &mut self,
        key: Key,
        iface: &Interface,
        msg: &Message,
        args: Vec<Arg>,
    ) -> Result<(Vec<Val>, Option<Key>), End> {
        let mut child = None;
        let mut vals = Vec::with_capacity(args.len());
        for arg in args {
            vals.push(match arg {
                Arg::Word(w) => Val::Word(w),
                Arg::Str(s) => Val::Str(s),
                Arg::Array(a) => Val::Array(a),
                Arg::Fd(fd) => Val::Fd(fd),
                Arg::Object(0) => Val::Obj(0),
                Arg::Object(id) => match self.cids.get(&id) {
                    Some(k) if self.ledger.get(*k).is_some_and(|o| o.alive) => Val::Obj(*k),
                    _ => {
                        let text = format!("{}.{}: unknown object {id}", iface.name, msg.name);
                        return Err(self.fail(1, INVALID_OBJECT, &text));
                    }
                },
                Arg::NewId(id) => {
                    if id >= SERVER_IDS || self.cids.contains_key(&id) {
                        let text = format!("{}.{}: invalid new id {id}", iface.name, msg.name);
                        return Err(self.fail(1, INVALID_OBJECT, &text));
                    }
                    let (name, version) = self.child_type(key, msg, &vals)?;
                    let Some(child_iface) = self.table.get(&name) else {
                        let text = format!("unknown interface {name}");
                        return Err(self.fail(1, IMPLEMENTATION, &text));
                    };
                    let object = Object::new(id, child_iface, version);
                    let new = self.ledger.insert(object).map_err(|Full| self.full())?;
                    self.cids.insert(id, new);
                    child = Some(new);
                    Val::New(new)
                }
            });
        }
        Ok((vals, child))
    }

    /// Interface and version of a new object, from the arguments before it.
    fn child_type(
        &mut self,
        key: Key,
        msg: &Message,
        before: &[Val],
    ) -> Result<(String, u32), End> {
        if let Some(name) = &msg.child {
            let version = self.ledger.get(key).map_or(1, |o| o.version);
            return Ok((name.clone(), version));
        }
        let [Val::Word(global), Val::Str(Some(name)), Val::Word(version)] = before else {
            return Err(self.fail(1, INVALID_METHOD, "bad wl_registry.bind"));
        };
        let g = self.globals.get(global);
        let fits =
            g.is_some_and(|g| g.interface.as_bytes() == name && (1..=g.version).contains(version));
        if !fits {
            let text = format!(
                "invalid global {} ({global})",
                String::from_utf8_lossy(name)
            );
            return Err(self.fail(1, INVALID_OBJECT, &text));
        }
        Ok((String::from_utf8_lossy(name).into_owned(), *version))
    }

    fn handle_request(
        &mut self,
        key: Key,
        iface: &Rc<Interface>,
        op: u16,
        msg: &Message,
        mut vals: Vec<Val>,
        child: Option<Key>,
    ) -> Step {
        match (&*iface.name, &*msg.name) {
            ("wp_security_context_manager_v1", "create_listener") => {
                return self.create_listener(vals, child);
            }
            ("wp_security_context_v1", _) => return self.context_request(key, msg, vals),
            _ => {}
        }
        if iface.shell.is_some_and(|s| s.ack == op) && !self.take_ack(key, &vals) {
            return Ok(());
        }
        if iface.name == "zwp_input_method_v2" && msg.name == "commit" {
            let before = self.ledger.get(key).map_or(0, |o| o.rounds_before);
            let Some(Val::Word(round)) = vals.first_mut() else {
                return Ok(());
            };
            // A commit for a state that the old Poise sent is out of date.
            let Some(now) = round.checked_sub(before) else {
                return Ok(());
            };
            *round = now;
        }

        if child.is_none_or(|c| self.can_create(key, msg, &vals, c))
            && self.ledger.sid(key) != 0
            && self.ledger.reachable(&msg.args, &vals)
            && !self.is_muted(key, msg)
        {
            self.send_up(key, op, &vals)?;
        } else {
            return self.swallow(key, op, msg, vals, child);
        }
        // Poise will say so too, but it can crash first, and then nobody is left to unlock.
        if iface.name == "ext_session_lock_v1" && msg.name == "unlock_and_destroy" {
            let held = iface.event("locked");
            let held = self
                .ledger
                .get(key)
                .is_some_and(|o| !o.inert && held.is_some_and(|op| o.seen.contains(&op)));
            if held {
                self.effects.push(Effect::Unlocked);
            }
        }
        self.note_request(key, op, msg, vals, child)?;
        if msg.destructor {
            self.destroyed_by_app(key);
        }
        Ok(())
    }

    /// Whether Poise can create `child`: it has the global, or the menu's parent.
    fn can_create(&self, key: Key, msg: &Message, vals: &[Val], child: Key) -> bool {
        let Some(c) = self.ledger.get(child) else {
            return false;
        };
        if msg.child.is_none() {
            return self.bound_upstream(vals).is_some();
        }
        // A nested menu whose parent was closed by the switch.
        if c.is("xdg_popup") {
            let gone = |v: &Val| v.object().is_some_and(|k| self.ledger.sid(k) == 0);
            return !vals.iter().any(gone);
        }
        self.ledger.sid(key) != 0
    }

    /// Poise's name for the global in `wl_registry.bind` arguments, if it can be bound.
    fn bound_upstream(&self, vals: &[Val]) -> Option<u32> {
        let (Val::Word(global), Val::Word(version)) = (vals.first()?, vals.get(2)?) else {
            return None;
        };
        let g = self.globals.get(global)?;
        g.upstream.filter(|_| *version <= g.upstream_version)
    }

    /// Content for a surface whose role ended at a switch, which would be a protocol error now.
    fn is_muted(&self, key: Key, msg: &Message) -> bool {
        self.ledger.surface(key).is_some_and(|s| s.muted)
            && matches!(
                &*msg.name,
                "attach" | "commit" | "damage" | "damage_buffer" | "offset" | "frame"
            )
    }

    /// Whether the running Poise waits for this ack. The host has already acked what it replayed.
    fn take_ack(&mut self, key: Key, vals: &[Val]) -> bool {
        let Some(Val::Word(serial)) = vals.first() else {
            return false;
        };
        let Some(o) = self.ledger.get_mut(key) else {
            return false;
        };
        let Some(i) = o.configures.iter().position(|s| s == serial) else {
            return false;
        };
        o.configures.drain(..=i);
        true
    }

    /// Handle a request without Poise: the object it is about ended at a switch.
    fn swallow(
        &mut self,
        key: Key,
        op: u16,
        msg: &Message,
        vals: Vec<Val>,
        child: Option<Key>,
    ) -> Step {
        if let Some(c) = child {
            let popup = self.ledger.get(c).is_some_and(|o| o.is("xdg_popup"));
            self.ledger.set_made(
                c,
                Made {
                    parent: key,
                    op,
                    args: vals,
                },
            );
            if popup {
                let surface = self.ledger.get(c).map_or(0, |o| o.tied_to);
                self.mute(surface);
            }
            self.cancel(c);
        }
        if msg.destructor {
            self.destroyed_by_app(key);
        }
        Ok(())
    }

    /// Close the role of a surface upstream, and ignore its content until it gets a new one.
    fn mute(&mut self, surface: Key) {
        let Some(s) = self.ledger.surface_mut(surface) else {
            return;
        };
        s.muted = true;
        let role = s.role;
        self.drop_upstream(role);
    }

    /// Destroy an object in Poise that lives on for the app.
    fn drop_upstream(&mut self, key: Key) {
        let Some(o) = self.ledger.get_mut(key) else {
            return;
        };
        let sid = std::mem::take(&mut o.sid);
        o.configures.clear();
        let (iface, version) = (o.iface.clone(), o.version);
        if sid == 0 {
            return;
        }
        if let Some(op) = iface.plain_destructor(version)
            && let Some(up) = &mut self.up
        {
            let _ = up.send(sid, op, &[]);
        }
        self.sids.insert(sid, (0, iface));
    }

    /// Update the ledger for a request that went to Poise.
    fn note_request(
        &mut self,
        key: Key,
        op: u16,
        msg: &Message,
        vals: Vec<Val>,
        child: Option<Key>,
    ) -> Step {
        if let Some(child) = child {
            let args = vals;
            self.ledger.set_made(
                child,
                Made {
                    parent: key,
                    op,
                    args,
                },
            );
            return Ok(());
        }
        let Some(o) = self.ledger.get_mut(key) else {
            return Ok(());
        };
        match (&*o.iface.name, &*msg.name) {
            ("wl_surface", "attach") => self.ledger.attach(key, vals),
            ("wl_surface", "commit") => self.ledger.commit(key),
            ("wl_data_device", "start_drag") => {
                let source = vals.first().and_then(Val::object).unwrap_or(0);
                if let Some(source) = self.ledger.get_mut(source) {
                    source.dragged = true;
                }
            }
            ("zwp_text_input_v3", "commit") => o.rounds = o.rounds.wrapping_add(1),
            _ if o.server || msg.destructor => {}
            _ => {
                let kept = self.ledger.record(key, op, &msg.kind, vals);
                kept.map_err(|Full| self.full())?;
            }
        }
        Ok(())
    }

    fn destroyed_by_app(&mut self, key: Key) {
        let Some(o) = self.ledger.get(key) else {
            return;
        };
        let (cid, sid, iface) = (o.cid, o.sid, o.iface.clone());
        let parent = o.made.as_ref().map_or(0, |m| m.parent);
        let closed_popup = o.is("xdg_popup") && sid == 0;
        self.ledger.destroyed(key);
        if closed_popup {
            self.revive(parent);
        }
        if sid == 0 {
            // Poise does not know the object, so the host confirms.
            self.forget_cid(key, cid);
        } else if cid >= SERVER_IDS {
            // These ids are free at once. Events that are under way still need the interface.
            self.forget_cid(key, cid);
            self.sids.insert(sid, (0, iface));
        }
    }

    /// The menu on this `xdg_surface` was closed by the switch and is now destroyed: the app may give
    /// the `xdg_surface` a new role.
    fn revive(&mut self, key: Key) {
        let Some(o) = self.ledger.get(key) else {
            return;
        };
        if o.sid != 0 || !o.alive {
            return;
        }
        let Some(made) = o.made.clone() else { return };
        if self.ledger.sid(made.parent) != 0 && self.ledger.sid(o.tied_to) != 0 {
            let _ = self.send_up(made.parent, made.op, &made.args);
        }
    }

    /// The app may use the id again.
    fn forget_cid(&mut self, key: Key, cid: u32) {
        self.cids.remove(&cid);
        self.ledger.unregister(key);
        if cid >= SERVER_IDS {
            self.free_server_cids.insert(cid);
        } else {
            let _ = self.down.send(1, 1, &[Arg::Word(cid)]);
        }
    }

    /// Send a request to Poise, with its ids.
    fn send_up(&mut self, key: Key, op: u16, vals: &[Val]) -> Step {
        let bind = self
            .ledger
            .get(key)
            .filter(|o| o.is("wl_registry"))
            .and_then(|_| self.bound_upstream(vals));
        let mut args = Vec::with_capacity(vals.len());
        let mut new = 0;
        for (i, v) in vals.iter().enumerate() {
            args.push(match v {
                Val::Word(_) if i == 0 && bind.is_some() => Arg::Word(bind.unwrap_or(0)),
                Val::Word(w) => Arg::Word(*w),
                Val::Str(s) => Arg::Str(s.clone()),
                Val::Array(a) => Arg::Array(a.clone()),
                Val::Fd(fd) => Arg::Fd(fd.clone()),
                Val::Obj(k) => Arg::Object(self.ledger.sid(*k)),
                Val::New(k) => {
                    new = self.new_sid();
                    let Some(o) = self.ledger.get_mut(*k) else {
                        return Ok(());
                    };
                    o.sid = new;
                    self.sids.insert(new, (*k, o.iface.clone()));
                    Arg::NewId(new)
                }
            });
        }
        let sid = self.ledger.sid(key);
        let sent = match &mut self.up {
            Some(up) => up.send(sid, op, &args),
            None => true,
        };
        if sent {
            return Ok(());
        }
        self.sids.remove(&new);
        Err(self.fail(1, INVALID_METHOD, "message too long"))
    }

    fn new_sid(&mut self) -> u32 {
        self.free_sids.pop_first().unwrap_or_else(|| {
            self.next_sid += 1;
            self.next_sid - 1
        })
    }

    // ---- Sandboxes ----------------------------------------------------------------------------

    fn create_listener(&mut self, vals: Vec<Val>, child: Option<Key>) -> Step {
        let mut fds = vals.iter().filter_map(|v| match v {
            Val::Fd(fd) => Some(fd.as_raw_fd()),
            _ => None,
        });
        let (Some(listen), Some(close), Some(child)) = (fds.next(), fds.next(), child) else {
            return Ok(());
        };
        let pair = dup(listen).and_then(|l| Ok((l, dup(close)?)));
        let Ok(pair) = pair else {
            return Err(self.fail(1, NO_MEMORY, "no file descriptors left"));
        };
        if !is_listening(listen) {
            let manager = self.cid_of("wp_security_context_manager_v1");
            return Err(self.fail(manager, 1, "listen_fd is not a listening socket"));
        }
        if let Some(o) = self.ledger.get_mut(child) {
            let mut context = Box::<crate::ledger::Context>::default();
            context.fds = Some(pair);
            o.context = Some(context);
        }
        Ok(())
    }

    fn cid_of(&self, interface: &str) -> u32 {
        let found = self
            .cids
            .iter()
            .find(|(_, k)| self.ledger.get(**k).is_some_and(|o| o.is(interface)));
        found.map_or(1, |(cid, _)| *cid)
    }

    fn context_request(&mut self, key: Key, msg: &Message, vals: Vec<Val>) -> Step {
        const ALREADY_USED: u32 = 1;
        const ALREADY_SET: u32 = 2;
        const INVALID_METADATA: u32 = 3;
        if msg.destructor {
            self.destroyed_by_app(key);
            return Ok(());
        }
        let Some(o) = self.ledger.get_mut(key) else {
            return Ok(());
        };
        let cid = o.cid;
        let Some(context) = o.context.as_mut() else {
            return Ok(());
        };
        if context.committed {
            return Err(self.fail(cid, ALREADY_USED, "security context is already in use"));
        }
        if msg.name == "commit" {
            if context.sandbox.engine.is_none() {
                return Err(self.fail(cid, INVALID_METADATA, "no sandbox engine"));
            }
            context.committed = true;
            let sandbox = context.sandbox.clone();
            if let Some((listen, close)) = context.fds.take() {
                self.effects.push(Effect::Listen {
                    sandbox,
                    listen,
                    close,
                });
            }
            return Ok(());
        }
        let Some(Val::Str(Some(value))) = vals.into_iter().next() else {
            return Ok(());
        };
        let value = String::from_utf8_lossy(&value).into_owned();
        let slot = match &*msg.name {
            "set_sandbox_engine" => &mut context.sandbox.engine,
            "set_app_id" => &mut context.sandbox.app_id,
            "set_instance_id" => &mut context.sandbox.instance_id,
            _ => return Ok(()),
        };
        if slot.is_some() {
            return Err(self.fail(cid, ALREADY_SET, "already set"));
        }
        *slot = Some(value);
        Ok(())
    }

    // ---- Poise to app -------------------------------------------------------------------------

    /// Read and relay what Poise sent.
    ///
    /// # Errors
    /// Poise has closed the connection ([`End::Upstream`]); the host decides whether Poise itself is
    /// gone. Other ends disconnect the app.
    pub fn read_up(&mut self) -> Step {
        let Some(up) = &mut self.up else {
            return Ok(());
        };
        let link = up.read();
        loop {
            let Some(up) = &mut self.up else {
                return Ok(());
            };
            match up.next_message() {
                Ok(None) => break,
                Ok(Some((sid, op, body))) => self.event(sid, op, &body)?,
                Err(e) => return Err(End::Upstream(e.to_string())),
            }
        }
        match link {
            Link::Open => Ok(()),
            Link::Closed => Err(End::Upstream("connection closed".into())),
        }
    }

    fn event(&mut self, sid: u32, op: u16, body: &[u8]) -> Step {
        let Some((key, iface)) = self.sids.get(&sid).cloned() else {
            return Err(End::Upstream(format!(
                "event {op} for unknown object {sid}"
            )));
        };
        let Some(msg) = iface.events.get(usize::from(op)) else {
            return Err(End::Upstream(format!("unknown event {}.{op}", iface.name)));
        };
        let Some(up) = &mut self.up else {
            return Ok(());
        };
        let args = decode(body, &msg.args, &mut up.fds).or_else(|e| match e {
            // Servers send a null for an object that is already gone.
            WireError::NullObject => Ok(Vec::new()),
            e => Err(End::Upstream(format!("{}.{}: {e}", iface.name, msg.name))),
        })?;
        if args.is_empty() && !msg.args.is_empty() {
            return Ok(());
        }
        match (&*iface.name, &*msg.name) {
            ("wl_display", "error") => return self.upstream_error(&args),
            ("wl_display", "delete_id") => {
                self.upstream_deleted(args.first().map_or(0, Arg::word));
                return Ok(());
            }
            ("wl_registry", "global") => return self.global(key, args),
            ("wl_registry", "global_remove") => {
                self.global_remove(args.first().map_or(0, Arg::word));
                return Ok(());
            }
            ("wl_callback", "done") if key == 0 => return self.synced(sid),
            _ => {}
        }
        let (vals, child) = self.take_event_args(key, msg, args)?;
        let known = self.ledger.get(key).is_some_and(|o| o.registered);
        let Some(vals) = vals.filter(|_| known) else {
            return Ok(());
        };
        self.handle_event(key, &iface, op, msg, vals, child)
    }

    /// Map an event's ids. `None` when it names something that the app cannot know.
    fn take_event_args(
        &mut self,
        key: Key,
        msg: &Message,
        args: Vec<Arg>,
    ) -> Result<(Option<Vec<Val>>, Option<Key>), End> {
        let known = self.ledger.get(key).is_some_and(|o| o.registered);
        let version = self.ledger.get(key).map_or(1, |o| o.version);
        let mut child = None;
        let mut complete = true;
        let mut vals = Vec::with_capacity(args.len());
        for (arg, ty) in args.into_iter().zip(&msg.args) {
            vals.push(match arg {
                Arg::Word(w) => Val::Word(w),
                Arg::Str(s) => Val::Str(s),
                Arg::Array(a) => Val::Array(a),
                Arg::Fd(fd) => Val::Fd(fd),
                Arg::Object(sid) => {
                    let k = self.sids.get(&sid).map_or(0, |(k, _)| *k);
                    let k = if self.ledger.get(k).is_some_and(|o| o.registered) {
                        k
                    } else {
                        0
                    };
                    complete &= k != 0 || *ty == ArgType::NullableObject;
                    Val::Obj(k)
                }
                Arg::NewId(sid) => {
                    let name = msg.child.as_deref().unwrap_or_default();
                    let Some(iface) = self.table.get(name) else {
                        return Err(End::Upstream(format!("unknown interface {name}")));
                    };
                    if !known {
                        self.sids.insert(sid, (0, iface));
                        return Ok((None, None));
                    }
                    let cid = self.free_server_cids.pop_first().unwrap_or_else(|| {
                        self.next_server_cid = self.next_server_cid.wrapping_add(1);
                        self.next_server_cid.wrapping_sub(1)
                    });
                    let mut object = Object::new(cid, iface.clone(), version);
                    object.server = true;
                    object.sid = sid;
                    let new = self.ledger.insert(object).map_err(|Full| self.full())?;
                    self.cids.insert(cid, new);
                    self.sids.insert(sid, (new, iface));
                    child = Some(new);
                    Val::New(new)
                }
            });
        }
        if !complete && let Some(new) = child.take() {
            // The app does not hear of the event, so it must not get the object either.
            if let Some(o) = self.ledger.get(new) {
                let (cid, sid, iface) = (o.cid, o.sid, o.iface.clone());
                self.cids.remove(&cid);
                self.ledger.unregister(new);
                self.free_server_cids.insert(cid);
                self.sids.insert(sid, (0, iface));
            }
        }
        Ok((complete.then_some(vals), child))
    }

    fn handle_event(
        &mut self,
        key: Key,
        iface: &Rc<Interface>,
        op: u16,
        msg: &Message,
        mut vals: Vec<Val>,
        child: Option<Key>,
    ) -> Step {
        if iface.quiet && !self.is_live() {
            return Ok(());
        }
        let Some(o) = self.ledger.get_mut(key) else {
            return Ok(());
        };
        if iface.once.contains(&op) && !o.seen.insert(op) {
            return Ok(());
        }
        if iface.ends.contains(&op) {
            o.inert = true;
        }
        if let (Some(shell), Some(Val::Word(serial))) = (iface.shell, vals.first())
            && shell.configure == op
        {
            if o.configures.len() >= MAX_CONFIGURES {
                o.configures.remove(0);
            }
            o.configures.push(*serial);
        }
        for (i, pair) in iface.pairs.iter().enumerate() {
            if pair.on == op {
                o.on.insert(i, vals.clone());
            } else if pair.off == op {
                o.on.remove(&i);
                // A pointer lock for one use is used up.
                let oneshot = matches!(
                    o.made.as_ref().and_then(|m| m.args.last()),
                    Some(Val::Word(1))
                );
                o.inert |= oneshot && is_constraint(iface);
            }
        }
        match (&*iface.name, &*msg.name) {
            ("ext_session_lock_v1", "locked") => self.effects.push(Effect::Locked),
            ("wl_buffer", "release") => {
                if o.extra_uses > 0 {
                    o.extra_uses -= 1;
                    return Ok(());
                }
                o.busy = false;
            }
            ("wl_surface", "enter" | "leave") => {
                let output = vals.first().and_then(Val::object).unwrap_or(0);
                if !self.surface_moved(key, output, msg.name == "enter") {
                    return Ok(());
                }
            }
            ("zwp_text_input_v3", "done") => {
                let before = o.rounds_before;
                if let Some(Val::Word(round)) = vals.first_mut() {
                    *round = round.wrapping_add(before);
                }
            }
            ("zwp_input_method_v2", "done") => o.rounds = o.rounds.wrapping_add(1),
            _ => {}
        }
        if let Some(args) = self.ledger.answered(key, op)
            && let Some(buffer) = child
        {
            self.adopt_buffer(key, buffer, args);
        }
        self.send_down(key, op, &vals);
        if msg.destructor {
            self.ended_by_event(key);
        }
        Ok(())
    }

    /// A buffer from `zwp_linux_buffer_params_v1.create` is replayed with `create_immed`, which has
    /// the same arguments after the new id.
    fn adopt_buffer(&mut self, params: Key, buffer: Key, mut args: Vec<Val>) {
        // Version 1 has no `create_immed`: the buffer then ends with this Poise.
        let op = self.ledger.get(params).and_then(|o| {
            let op = o.iface.request("create_immed")?;
            let since = o.iface.requests[usize::from(op)].since;
            (since <= o.version).then_some(op)
        });
        let Some(op) = op else { return };
        args.insert(0, Val::New(buffer));
        if let Some(o) = self.ledger.get_mut(buffer) {
            o.server = false;
        }
        self.ledger.set_made(
            buffer,
            Made {
                parent: params,
                op,
                args,
            },
        );
    }

    /// Whether the app must hear that a surface entered or left an output.
    fn surface_moved(&mut self, surface: Key, output: Key, enters: bool) -> bool {
        let Some(s) = self.ledger.surface_mut(surface) else {
            return true;
        };
        let was = s.entered.contains(&output);
        let before = s.entered_before.iter().position(|k| *k == output);
        if let Some(i) = before {
            s.entered_before.remove(i);
        }
        if enters {
            if !was {
                s.entered.push(output);
            }
            !was && before.is_none()
        } else {
            s.entered.retain(|k| *k != output);
            was || before.is_some()
        }
    }

    fn send_down(&mut self, key: Key, op: u16, vals: &[Val]) {
        // The app may already use the id of an object that it destroyed for another one.
        let Some(o) = self.ledger.get(key).filter(|o| o.registered) else {
            return;
        };
        let cid = o.cid;
        let cid_of = |k: &Key| self.ledger.get(*k).map_or(0, |o| o.cid);
        let args: Vec<Arg> = vals
            .iter()
            .map(|v| match v {
                Val::Word(w) => Arg::Word(*w),
                Val::Str(s) => Arg::Str(s.clone()),
                Val::Array(a) => Arg::Array(a.clone()),
                Val::Fd(fd) => Arg::Fd(fd.clone()),
                Val::Obj(k) => Arg::Object(cid_of(k)),
                Val::New(k) => Arg::NewId(cid_of(k)),
            })
            .collect();
        let _ = self.down.send(cid, op, &args);
    }

    /// An event destroyed the object.
    fn ended_by_event(&mut self, key: Key) {
        let Some(o) = self.ledger.get(key) else {
            return;
        };
        let (cid, sid, iface) = (o.cid, o.sid, o.iface.clone());
        self.ledger.destroyed(key);
        if cid >= SERVER_IDS || sid == 0 {
            self.forget_cid(key, cid);
            if sid != 0 {
                self.sids.insert(sid, (0, iface));
            }
        }
    }

    fn upstream_error(&mut self, args: &[Arg]) -> Step {
        let [Arg::Object(sid), Arg::Word(code), Arg::Str(text)] = args else {
            return Err(End::Upstream("bad wl_display.error".into()));
        };
        let text = String::from_utf8_lossy(text.as_deref().unwrap_or_default()).into_owned();
        let (key, name) = self
            .sids
            .get(sid)
            .map_or((0, String::new()), |(k, i)| (*k, i.name.clone()));
        let cid = self
            .ledger
            .get(key)
            .filter(|o| o.registered)
            .map_or(1, |o| o.cid);
        let when = if self.is_live() { "" } else { " during replay" };
        let end = self.fail(cid, *code, &text);
        drop(end);
        Err(fault(format!("{name}: error {code}{when}: {text}")))
    }

    fn upstream_deleted(&mut self, sid: u32) {
        if sid >= SERVER_IDS {
            return;
        }
        let Some((key, _)) = self.sids.remove(&sid) else {
            return;
        };
        self.free_sids.insert(sid);
        let Some(o) = self.ledger.get_mut(key).filter(|o| o.sid == sid) else {
            return;
        };
        o.sid = 0;
        if o.registered && !o.alive {
            let cid = o.cid;
            self.forget_cid(key, cid);
        }
    }

    fn global(&mut self, registry: Key, args: Vec<Arg>) -> Step {
        let [
            Arg::Word(name),
            Arg::Str(Some(interface)),
            Arg::Word(version),
        ] = &args[..]
        else {
            return Err(End::Upstream("bad wl_registry.global".into()));
        };
        let interface = String::from_utf8_lossy(interface).into_owned();
        // Poise hides this from sandboxed apps. Check it here too: the sandbox would be void.
        let nested = self.info.sandbox.is_some() && interface == "wp_security_context_manager_v1";
        if nested {
            return Ok(());
        }
        if !self.table.is_current(&interface) {
            if self.unknown_globals.insert(interface.clone()) {
                let text = format!("{interface} is not in Poise's tables; hidden from apps");
                self.effects.push(Effect::Log(text));
            }
            return Ok(());
        }
        let known = self.globals.iter().find(|(_, g)| g.upstream == Some(*name));
        let replaced = || {
            self.globals.iter().find(|(_, g)| {
                self.stage != Stage::Live
                    && g.upstream.is_none()
                    && !g.removed
                    && g.interface == interface
            })
        };
        let cname = match known.or_else(replaced).map(|(n, _)| *n) {
            Some(n) => n,
            None => {
                let n = self.globals.last_key_value().map_or(1, |(n, _)| n + 1);
                self.globals.insert(
                    n,
                    Global {
                        interface,
                        version: *version,
                        upstream: None,
                        upstream_version: 0,
                        removed: false,
                    },
                );
                n
            }
        };
        let Some(g) = self.globals.get_mut(&cname) else {
            return Ok(());
        };
        g.upstream = Some(*name);
        g.upstream_version = *version;
        let (interface, version) = (g.interface.clone().into_bytes(), g.version);
        let Some(o) = self.ledger.get_mut(registry) else {
            return Ok(());
        };
        if o.announced.insert(cname) {
            let vals = [
                Val::Word(cname),
                Val::Str(Some(interface)),
                Val::Word(version),
            ];
            self.send_down(registry, 0, &vals);
        }
        Ok(())
    }

    fn global_remove(&mut self, name: u32) {
        let gone = self
            .globals
            .iter()
            .find(|(_, g)| g.upstream == Some(name))
            .map(|(n, _)| *n);
        if let Some(n) = gone {
            self.remove_global(n);
        }
    }

    /// Tell every registry. Poise tells each registry too, but the first one ends the mapping.
    fn remove_global(&mut self, cname: u32) {
        if let Some(g) = self.globals.get_mut(&cname) {
            g.upstream = None;
            g.removed = true;
        }
        for key in self.registries() {
            let told = self
                .ledger
                .get_mut(key)
                .is_some_and(|o| o.announced.remove(&cname));
            if told {
                self.send_down(key, 1, &[Val::Word(cname)]);
            }
        }
    }

    fn registries(&self) -> Vec<Key> {
        let mut keys: Vec<Key> = self
            .cids
            .values()
            .copied()
            .filter(|k| self.ledger.get(*k).is_some_and(|o| o.is("wl_registry")))
            .collect();
        keys.sort_unstable();
        keys
    }

    // ---- The move to a new Poise --------------------------------------------------------------

    /// Poise is gone. End what cannot be moved, and let go of keys, pointers and menus.
    pub fn detach(&mut self) {
        self.up = None;
        self.stage = Stage::Offline;
        self.sids.clear();
        self.free_sids.clear();
        self.next_sid = 2;
        let mut keys = self.ledger.keys();
        for key in &keys {
            let Some(o) = self.ledger.get_mut(*key) else {
                continue;
            };
            o.sid = 0;
            o.configures.clear();
            o.extra_uses = 0;
            if let Some(s) = &mut o.surface {
                let entered = std::mem::take(&mut s.entered);
                s.entered_before.extend(entered);
            }
        }
        // Newest first, so that a nested menu closes before its parent.
        keys.reverse();
        for key in keys {
            let Some(o) = self.ledger.get(key).filter(|o| o.registered) else {
                continue;
            };
            if !o.alive {
                // The app waits for Poise to confirm that the object is gone.
                let cid = o.cid;
                self.forget_cid(key, cid);
                continue;
            }
            self.switch_off(key);
            let Some(o) = self.ledger.get_mut(key) else {
                continue;
            };
            let popup_on = if o.is("xdg_popup") { o.tied_to } else { 0 };
            let cancelled = o.iface.event("cancelled").filter(|_| o.dragged && !o.inert);
            if cancelled.is_some() {
                o.inert = true;
            }
            if let Some(op) = cancelled {
                self.send_down(key, op, &[]);
            }
            if popup_on != 0 {
                self.mute(popup_on);
            }
            // Callbacks wait for the new Poise: the app draws when one runs.
            if !self.ledger.get(key).is_some_and(|o| o.is("wl_callback")) {
                self.cancel(key);
            }
        }
        // The input method heard one more `done` from `switch_off`.
        for key in self.ledger.keys() {
            if let Some(o) = self.ledger.get_mut(key) {
                o.rounds_before = o.rounds;
            }
        }
        let _ = self.down.flush();
    }

    /// Undo enters, locks and the like.
    fn switch_off(&mut self, key: Key) {
        let Some(o) = self.ledger.get_mut(key) else {
            return;
        };
        let iface = o.iface.clone();
        let version = o.version;
        let on = std::mem::take(&mut o.on);
        for (i, started) in on {
            let Some(pair) = iface.pairs.get(i) else {
                continue;
            };
            let then = pair.then.as_ref().map(|(op, args)| (*op, args));
            for (op, args) in std::iter::once((pair.off, &pair.args)).chain(then) {
                let since = iface.events.get(usize::from(op)).map_or(1, |m| m.since);
                let vals: Option<Vec<Val>> = args
                    .iter()
                    .map(|a| match a {
                        MadeUp::Word(w) => Some(Val::Word(*w)),
                        MadeUp::Serial => Some(Val::Word(self.serial)),
                        MadeUp::Same(n) => match started.get(*n)? {
                            // Without the surface the app has already forgotten the focus.
                            Val::Obj(k) if !self.ledger.get(*k).is_some_and(|o| o.registered) => {
                                None
                            }
                            v => Some(v.clone()),
                        },
                    })
                    .collect();
                if let Some(vals) = vals.filter(|_| since <= version) {
                    self.send_down(key, op, &vals);
                    if iface.name == "zwp_input_method_v2"
                        && iface.event("done") == Some(op)
                        && let Some(o) = self.ledger.get_mut(key)
                    {
                        o.rounds = o.rounds.wrapping_add(1);
                    }
                }
            }
            if let Some(o) = self.ledger.get_mut(key) {
                let last = o.made.as_ref().and_then(|m| m.args.last());
                o.inert |= is_constraint(&iface) && matches!(last, Some(Val::Word(1)));
            }
        }
    }

    /// End an object that cannot be moved, as its protocol says.
    fn cancel(&mut self, key: Key) {
        let Some(o) = self.ledger.get(key) else {
            return;
        };
        let iface = o.iface.clone();
        let Some((op, args)) = &iface.cancel else {
            return;
        };
        let callback = iface.name == "wl_callback";
        let vals: Vec<Val> = args
            .iter()
            .map(|w| Val::Word(if callback { self.now_ms } else { *w }))
            .collect();
        if !o.inert {
            self.send_down(key, *op, &vals);
        }
        if let Some(o) = self.ledger.get_mut(key) {
            o.inert = true;
        }
        if iface
            .events
            .get(usize::from(*op))
            .is_some_and(|m| m.destructor)
        {
            self.ended_by_event(key);
        }
    }

    /// Connect to a new Poise over `up`.
    ///
    /// # Errors
    /// The socket is not usable.
    pub fn attach(&mut self, up: UnixStream, table: &Rc<Table>) -> io::Result<()> {
        self.up = Some(Conn::new(up, FdCount::default())?);
        self.table = table.clone();
        for key in self.ledger.keys() {
            if let Some(o) = self.ledger.get_mut(key)
                && let Some(iface) = table.get(&o.iface.name)
            {
                o.iface = iface;
            }
        }
        let display = self.ledger.get_mut(DISPLAY).map(|o| {
            o.sid = 1;
            o.iface.clone()
        });
        if let Some(iface) = display {
            self.sids.insert(1, (DISPLAY, iface));
        }
        if !std::mem::replace(&mut self.started, true) {
            self.stage = Stage::Live;
            return Ok(());
        }
        for g in self.globals.values_mut() {
            g.upstream = None;
        }
        for key in self.registries() {
            if let Some(made) = self.ledger.get(key).and_then(|o| o.made.clone()) {
                let _ = self.send_up(made.parent, made.op, &made.args);
            }
        }
        self.stage = Stage::Globals { sync: self.sync() };
        Ok(())
    }

    /// Ask Poise to answer when it has handled everything so far.
    fn sync(&mut self) -> u32 {
        let sid = self.new_sid();
        if let Some(iface) = self.table.get("wl_callback") {
            self.sids.insert(sid, (0, iface));
        }
        if let Some(up) = &mut self.up {
            let _ = up.send(1, 0, &[Arg::NewId(sid)]);
        }
        sid
    }

    fn synced(&mut self, sid: u32) -> Step {
        match self.stage {
            Stage::Globals { sync } if sync == sid => {
                let gone: Vec<u32> = self
                    .globals
                    .iter()
                    .filter(|(_, g)| g.upstream.is_none() && !g.removed)
                    .map(|(n, _)| *n)
                    .collect();
                for n in gone {
                    self.remove_global(n);
                }
                self.send_objects()?;
                let sync = self.sync();
                self.stage = Stage::Objects { sync, tries: 0 };
            }
            Stage::Objects { sync, tries } if sync == sid => {
                if !self.configured() {
                    if tries >= CONFIGURE_TRIES {
                        let text = "no configure for a surface during replay";
                        return Err(self.fail(1, IMPLEMENTATION, text));
                    }
                    let (sync, tries) = (self.sync(), tries + 1);
                    self.stage = Stage::Objects { sync, tries };
                    return Ok(());
                }
                self.send_content()?;
                let sync = self.sync();
                self.stage = Stage::Content { sync };
            }
            Stage::Content { sync } if sync == sid => {
                self.finish();
                return self.relay_down();
            }
            _ => {}
        }
        Ok(())
    }

    /// Whether `key` can exist in the new Poise, given that everything older was decided.
    fn movable(&self, key: Key, yes: &HashSet<Key>) -> bool {
        let Some(o) = self.ledger.get(key) else {
            return false;
        };
        if key == DISPLAY || yes.contains(&key) {
            return true;
        }
        if o.server || o.inert || o.iface.cancel.is_some() || o.context.is_some() {
            return false;
        }
        // An xdg_surface whose menu was closed has no use before the menu is destroyed.
        if o.child_role != 0
            && let Some(child) = self.ledger.get(o.child_role)
            && (child.inert || child.iface.cancel.is_some())
        {
            return false;
        }
        let Some(made) = &o.made else { return false };
        if !yes.contains(&made.parent) && made.parent != DISPLAY {
            return false;
        }
        let Some(parent) = self.ledger.get(made.parent) else {
            return false;
        };
        if parent.is("wl_registry") && self.bound_upstream(&made.args).is_none() {
            return false;
        }
        // It may name no screen, but one that named a screen does not go to another.
        if o.is("zwlr_layer_surface_v1") {
            let mut named = made.args.iter().filter_map(Val::object);
            if named.any(|k| k != 0 && !yes.contains(&k)) {
                return false;
            }
        }
        let types = parent.iface.requests.get(usize::from(made.op));
        types.is_some_and(|m| {
            m.args.iter().zip(&made.args).all(|(ty, v)| match (ty, v) {
                (ArgType::Object, Val::Obj(k)) => yes.contains(k),
                _ => true,
            })
        })
    }

    /// The objects to create, oldest first: those of the app, and destroyed ones that these need.
    fn plan(&self) -> Vec<Key> {
        let mut yes: HashSet<Key> = self.registries().into_iter().collect();
        let keys = self.ledger.keys();
        for key in &keys {
            if self.movable(*key, &yes) {
                yes.insert(*key);
            }
        }
        // Of the destroyed ones, only those that a living object leads to.
        let mut needed: HashSet<Key> = HashSet::new();
        let mut todo: Vec<Key> = keys
            .iter()
            .copied()
            .filter(|k| yes.contains(k) && self.ledger.get(*k).is_some_and(|o| o.alive))
            .collect();
        while let Some(key) = todo.pop() {
            if !yes.contains(&key) || !needed.insert(key) {
                continue;
            }
            if let Some(made) = self.ledger.get(key).and_then(|o| o.made.as_ref()) {
                todo.push(made.parent);
                todo.extend(made.args.iter().filter_map(Val::object));
            }
            todo.extend(self.ledger.contents(key));
        }
        let mut plan: Vec<Key> = needed.into_iter().collect();
        plan.sort_unstable();
        plan.retain(|k| *k != DISPLAY && self.ledger.sid(*k) == 0);
        plan
    }

    /// Whether replaying a request makes sense: what it names must still be there.
    fn applies(&self, key: Key, op: u16, vals: &[Val]) -> bool {
        let Some(msg) = self
            .ledger
            .get(key)
            .and_then(|o| o.iface.requests.get(usize::from(op)))
        else {
            return false;
        };
        msg.kind != Kind::Selection
            && vals
                .iter()
                .filter_map(Val::object)
                .all(|k| self.ledger.sid(k) != 0)
    }

    fn send_objects(&mut self) -> Step {
        let plan = self.plan();
        let mut steps: Vec<(u64, Key, Option<u16>)> = Vec::new();
        let mut args: HashMap<u64, Vec<Val>> = HashMap::new();
        for key in &plan {
            let Some(o) = self.ledger.get(*key) else {
                continue;
            };
            steps.push((*key, *key, None));
            for ((op, _), (time, vals)) in &o.state {
                steps.push((*time, *key, Some(*op)));
                args.insert(*time, vals.clone());
            }
        }
        steps.sort_unstable_by_key(|(time, ..)| *time);
        for (time, key, op) in steps {
            if let Some(op) = op {
                let vals = args.remove(&time).unwrap_or_default();
                if self.applies(key, op, &vals) {
                    rewind(&vals);
                    self.send_up(key, op, &vals)?;
                }
            } else if let Some(made) = self.ledger.get(key).and_then(|o| o.made.clone()) {
                rewind(&made.args);
                self.send_up(made.parent, made.op, &made.args)?;
            }
        }

        let mut ids = Vec::new();
        let mut initial = Vec::new();
        let mut muted = Vec::new();
        for key in self.ledger.keys() {
            let Some(s) = self.ledger.surface(key) else {
                continue;
            };
            let sid = self.ledger.sid(key);
            if let Some(old) = s.snapshot_ids.get(&self.snapshot_format)
                && sid != 0
            {
                ids.push((sid, *old));
            }
            if s.role != 0 && self.ledger.sid(s.role) == 0 {
                muted.push(key);
            } else if sid != 0 && s.committed && self.has_initial_commit(s.role) {
                initial.push(key);
            }
        }
        for key in muted {
            if let Some(s) = self.ledger.surface_mut(key) {
                s.muted = true;
            }
        }
        self.effects.push(Effect::Surfaces(ids));
        for key in initial {
            self.send_commit(key)?;
        }
        Ok(())
    }

    /// Whether the role is complete and starts with a commit without a buffer.
    fn has_initial_commit(&self, role: Key) -> bool {
        let Some(o) = self.ledger.get(role) else {
            return false;
        };
        o.iface.shell.is_some_and(|s| s.initial_commit)
            && (!o.is("xdg_surface") || self.ledger.sid(o.child_role) != 0)
    }

    fn request_on(&mut self, key: Key, name: &str, vals: &[Val]) -> Step {
        let op = self.ledger.get(key).and_then(|o| o.iface.request(name));
        match op {
            Some(op) => self.send_up(key, op, vals),
            None => Ok(()),
        }
    }

    fn send_commit(&mut self, surface: Key) -> Step {
        self.request_on(surface, "commit", &[])
    }

    /// Roles whose content must wait for a configure.
    fn shells(&self) -> Vec<Key> {
        let mut shells = Vec::new();
        for key in self.ledger.keys() {
            let Some(s) = self.ledger.surface(key) else {
                continue;
            };
            let complete = self.ledger.get(s.role).is_some_and(|o| {
                // A lock surface gets its configure at once, and the app may already act on it.
                let expected = s.committed || o.iface.shell.is_some_and(|s| !s.initial_commit);
                expected
                    && o.sid != 0
                    && (!o.is("xdg_surface") || self.ledger.sid(o.child_role) != 0)
            });
            if !s.muted && complete {
                shells.push(s.role);
            }
        }
        shells
    }

    fn configured(&self) -> bool {
        self.shells().iter().all(|k| {
            self.ledger
                .get(*k)
                .is_some_and(|o| !o.configures.is_empty())
        })
    }

    fn send_content(&mut self) -> Step {
        // Ack for the app. Its own acks for these come too late and are dropped.
        for key in self.shells() {
            let Some(o) = self.ledger.get_mut(key) else {
                continue;
            };
            let last = o.configures.last().copied();
            o.configures.clear();
            if let (Some(serial), Some(shell)) = (last, o.iface.shell) {
                self.send_up(key, shell.ack, &[Val::Word(serial)])?;
            }
        }
        for key in self.surfaces_children_first() {
            let Some(s) = self.ledger.surface(key) else {
                continue;
            };
            if !s.committed || s.muted {
                continue;
            }
            let earlier: Vec<Content> = s.earlier.iter().cloned().collect();
            let (current, role) = (s.current.clone(), s.role);
            for content in earlier {
                self.send_buffer(key, &content)?;
            }
            if !self.send_buffer(key, &current)? && role == 0 {
                self.send_commit(key)?;
            }
        }
        self.send_pending()?;
        self.send_selections()?;
        self.drop_ghosts();
        Ok(())
    }

    /// Subsurfaces before their parents, whose commit puts them on the screen.
    fn surfaces_children_first(&self) -> Vec<Key> {
        let mut parents: HashMap<Key, Key> = HashMap::new();
        let mut surfaces = Vec::new();
        for key in self.ledger.keys() {
            let Some(o) = self.ledger.get(key).filter(|o| o.sid != 0) else {
                continue;
            };
            if o.surface.is_some() {
                surfaces.push(key);
            } else if o.is("wl_subsurface") && o.alive {
                let mut args = o.made.iter().flat_map(|m| &m.args).filter_map(Val::object);
                if let (Some(child), Some(parent)) = (args.next(), args.next()) {
                    parents.insert(child, parent);
                }
            }
        }
        let depth = |key: &Key| {
            let (mut k, mut depth) = (*key, 0_usize);
            while let Some(p) = parents.get(&k).filter(|_| depth <= parents.len()) {
                k = *p;
                depth += 1;
            }
            depth
        };
        surfaces.sort_by_cached_key(|k| std::cmp::Reverse(depth(k)));
        surfaces
    }

    /// Attach and commit. `false` when there is no buffer to show.
    fn send_buffer(&mut self, surface: Key, content: &Content) -> Result<bool, End> {
        let (Some(attach), Some(buffer)) = (&content.attach, content.buffer()) else {
            return Ok(false);
        };
        if self.ledger.sid(buffer) == 0 {
            return Ok(false);
        }
        self.request_on(surface, "attach", attach)?;
        self.send_extra(content)?;
        let everything = [0, 0, i32::MAX as u32, i32::MAX as u32].map(Val::Word);
        self.request_on(surface, "damage", &everything)?;
        self.send_commit(surface)?;
        if let Some(b) = self.ledger.get_mut(buffer)
            && !b.busy
            && content.extra.is_empty()
        {
            b.extra_uses += 1;
        }
        Ok(true)
    }

    fn send_extra(&mut self, content: &Content) -> Step {
        for (key, op, vals) in &content.extra {
            let missing = vals
                .iter()
                .filter_map(Val::object)
                .any(|k| self.ledger.sid(k) == 0);
            if self.ledger.sid(*key) != 0 && !missing {
                self.send_up(*key, *op, vals)?;
            }
        }
        Ok(())
    }

    /// What the app had sent for its next commit.
    fn send_pending(&mut self) -> Step {
        for key in self.ledger.keys() {
            let Some(o) = self.ledger.get(key).filter(|o| o.sid != 0) else {
                continue;
            };
            let mut pending: Vec<(u64, u16, Vec<Val>)> = o
                .pending
                .iter()
                .map(|((op, _), (time, vals))| (*time, *op, vals.clone()))
                .collect();
            let next = o.surface.as_ref().map(|s| (s.pending.clone(), s.muted));
            pending.sort_unstable_by_key(|(time, ..)| *time);
            for (_, op, vals) in pending {
                if self.applies(key, op, &vals) {
                    self.send_up(key, op, &vals)?;
                }
            }
            if let Some((content, false)) = next {
                if let Some(attach) = &content.attach {
                    self.request_on(key, "attach", attach)?;
                    let everything = [0, 0, i32::MAX as u32, i32::MAX as u32].map(Val::Word);
                    self.request_on(key, "damage", &everything)?;
                }
                self.send_extra(&content)?;
            }
        }
        Ok(())
    }

    fn send_selections(&mut self) -> Step {
        for key in self.ledger.keys() {
            let Some(o) = self.ledger.get(key).filter(|o| o.sid != 0) else {
                continue;
            };
            let iface = o.iface.clone();
            let state = o.state.clone();
            for ((op, _), (_, vals)) in state {
                let selection = iface
                    .requests
                    .get(usize::from(op))
                    .is_some_and(|m| m.kind == Kind::Selection);
                let source = vals.iter().find_map(Val::object);
                let offered = source
                    .and_then(|k| self.ledger.get(k))
                    .is_some_and(|s| s.alive && !s.inert && s.sid != 0);
                if selection && offered {
                    self.send_up(key, op, &vals)?;
                }
            }
        }
        Ok(())
    }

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

    /// Destroy the objects that only had to exist so that others could be created.
    fn drop_ghosts(&mut self) {
        for key in self.ledger.keys().into_iter().rev() {
            if self.ledger.get(key).is_some_and(|o| !o.alive) {
                self.drop_upstream(key);
            }
        }
    }

    fn finish(&mut self) {
        self.stage = Stage::Live;
        let shown: HashSet<Key> = self
            .ledger
            .keys()
            .into_iter()
            .filter_map(|k| self.ledger.surface(k))
            .filter(|s| s.committed && !s.muted)
            .filter_map(|s| s.current.buffer())
            .collect();
        for key in self.ledger.keys() {
            let Some(o) = self.ledger.get_mut(key) else {
                continue;
            };
            if let Some(s) = &mut o.surface {
                let left = std::mem::take(&mut s.entered_before);
                let leave = o.iface.event("leave");
                for output in left {
                    let there = self.ledger.get(output).is_some_and(|o| o.registered);
                    if let Some(op) = leave.filter(|_| there) {
                        self.send_down(key, op, &[Val::Obj(output)]);
                    }
                }
            } else if o.is("wl_buffer") && o.busy && o.alive && !shown.contains(&key) {
                // Poise went away with this buffer, and no surface shows it now.
                o.busy = false;
                if let Some(op) = o.iface.event("release") {
                    self.send_down(key, op, &[]);
                }
            }
        }
        self.close_left_layers();
        // Frame callbacks and syncs that the old Poise owed. The app draws again now.
        for key in self.ledger.keys() {
            if self
                .ledger
                .get(key)
                .is_some_and(|o| o.is("wl_callback") && o.registered && o.alive)
            {
                self.cancel(key);
            }
        }
        self.effects.push(Effect::Replayed);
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

fn is_constraint(iface: &Interface) -> bool {
    matches!(
        &*iface.name,
        "zwp_locked_pointer_v1" | "zwp_confined_pointer_v1"
    )
}

/// Readers leave files like a gamma table at their end.
fn rewind(vals: &[Val]) {
    for v in vals {
        if let Val::Fd(fd) = v {
            seek_to_start(fd);
        }
    }
}

fn seek_to_start(fd: &HeldFd) {
    // SAFETY: lseek on an open descriptor; it fails harmlessly on pipes and sockets.
    unsafe {
        libc::lseek(fd.as_raw_fd(), 0, libc::SEEK_SET);
    }
}

fn dup(fd: i32) -> io::Result<OwnedFd> {
    // SAFETY: `fd` is open for the duration of the call.
    unsafe { std::os::fd::BorrowedFd::borrow_raw(fd) }.try_clone_to_owned()
}

fn is_listening(fd: i32) -> bool {
    let mut value: libc::c_int = 0;
    let mut len = size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: `value` and `len` are valid for the call.
    let rc = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_ACCEPTCONN,
            (&raw mut value).cast(),
            &raw mut len,
        )
    };
    rc == 0 && value != 0
}
