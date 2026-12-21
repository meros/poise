//! The objects of one app, with what it takes to create them again.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::os::fd::OwnedFd;
use std::rc::Rc;

use crate::control::Sandbox;
use crate::table::{ArgType, Interface, Kind};
use crate::wire::HeldFd;

/// Names an object for the life of the host: ids on the wire are reused, keys are not. Keys rise, so
/// their order is the order of creation. 0 is no object.
pub type Key = u64;

pub const DISPLAY: Key = 1;

/// An argument as the ledger keeps it: object ids are replaced by keys.
#[derive(Debug, Clone)]
pub enum Val {
    Word(u32),
    Str(Option<Vec<u8>>),
    Array(Vec<u8>),
    Fd(Rc<HeldFd>),
    Obj(Key),
    New(Key),
}

impl Val {
    #[must_use]
    pub const fn object(&self) -> Option<Key> {
        match self {
            Self::Obj(k) if *k != 0 => Some(*k),
            _ => None,
        }
    }
}

/// The request that created an object.
#[derive(Debug, Clone)]
pub struct Made {
    pub parent: Key,
    pub op: u16,
    pub args: Vec<Val>,
}

/// Requests to replay: opcode (and a number for [`Kind::Each`]) to the time and the arguments.
pub type State = BTreeMap<(u16, u64), (u64, Vec<Val>)>;

/// A buffer with what goes with it in the same commit.
#[derive(Debug, Clone, Default)]
pub struct Content {
    /// `wl_surface.attach` arguments.
    pub attach: Option<Vec<Val>>,
    /// Explicit sync points: object, opcode, arguments.
    pub extra: Vec<(Key, u16, Vec<Val>)>,
}

impl Content {
    #[must_use]
    pub fn buffer(&self) -> Option<Key> {
        self.attach.as_ref()?.first()?.object()
    }

    fn refs(&self) -> impl Iterator<Item = Key> + '_ {
        let extra = self.extra.iter().flat_map(|(_, _, args)| args);
        self.attach
            .iter()
            .flatten()
            .chain(extra)
            .filter_map(Val::object)
    }
}

#[derive(Debug, Default)]
pub struct Surface {
    pub pending: Content,
    pub current: Content,
    /// Earlier contents with a release point that nobody may have signalled yet, oldest first.
    pub earlier: VecDeque<Content>,
    /// The app has committed since the surface got its role or was unmapped.
    pub committed: bool,
    /// Objects whose state takes effect with a commit of this surface.
    pub tied: Vec<Key>,
    /// The `xdg_surface`, layer surface or lock surface.
    pub role: Key,
    /// Outputs the app was told this surface is on.
    pub entered: Vec<Key>,
    /// Outputs from before the switch that the new Poise has not named yet.
    pub entered_before: Vec<Key>,
    /// The role is gone upstream but not for the app (a closed menu): content is dropped until the
    /// surface gets a new role.
    pub muted: bool,
    /// Protocol id in the last window manager snapshot of each format.
    pub snapshot_ids: BTreeMap<u32, u32>,
}

/// A `wp_security_context_v1`. The host implements it itself, because the listener must outlive Poise.
#[derive(Debug, Default)]
pub struct Context {
    pub sandbox: Sandbox,
    pub fds: Option<(OwnedFd, OwnedFd)>,
    pub committed: bool,
}

#[derive(Debug)]
pub struct Object {
    /// Id on the app's side.
    pub cid: u32,
    /// Id on Poise's side, 0 when the running Poise does not have the object.
    pub sid: u32,
    pub iface: Rc<Interface>,
    pub version: u32,
    /// The app has not destroyed it.
    pub alive: bool,
    /// `cid` still names it.
    pub registered: bool,
    /// Created by Poise (an offer, a toplevel handle): it cannot be replayed.
    pub server: bool,
    /// Got an event after which it does nothing.
    pub inert: bool,
    /// [`Interface::value`] at creation, so that a new table cannot upset the counts.
    pub value: bool,
    /// How many other entries need it to be replayed.
    pub refs: u32,
    pub made: Option<Made>,
    pub state: State,
    /// State that takes effect with the next commit of `tied_to`.
    pub pending: State,
    pub tied_to: Key,
    /// The toplevel or popup of an `xdg_surface`.
    pub child_role: Key,
    /// Pairs that are on, with the event's arguments (objects as keys).
    pub on: BTreeMap<usize, Vec<Val>>,
    /// Events from [`Interface::once`] that it has had.
    pub seen: HashSet<u16>,
    /// Configure serials that the app may still ack.
    pub configures: Vec<u32>,
    pub surface: Option<Box<Surface>>,
    pub context: Option<Box<Context>>,
    /// `wl_buffer`: committed, and no release sent to the app since.
    pub busy: bool,
    /// `wl_buffer`: releases to come for uses that only the replay made.
    pub extra_uses: u32,
    /// `wl_buffer`: surfaces that keep it in [`Surface::earlier`].
    pub earlier_on: Vec<Key>,
    /// `wl_data_source`: a drag was started with it.
    pub dragged: bool,
    /// `wl_registry`: names that the app has been told.
    pub announced: HashSet<u32>,
    /// Text input and input method: rounds in the whole session, and in those before this Poise.
    pub rounds: u32,
    pub rounds_before: u32,
}

impl Object {
    #[must_use]
    pub fn new(cid: u32, iface: Rc<Interface>, version: u32) -> Self {
        let surface = (iface.name == "wl_surface").then(Box::default);
        let value = iface.value;
        Self {
            cid,
            sid: 0,
            iface,
            version,
            alive: true,
            registered: true,
            server: false,
            inert: false,
            value,
            refs: 0,
            made: None,
            state: State::new(),
            pending: State::new(),
            tied_to: 0,
            child_role: 0,
            on: BTreeMap::new(),
            seen: HashSet::new(),
            configures: Vec::new(),
            surface,
            context: None,
            busy: false,
            extra_uses: 0,
            earlier_on: Vec::new(),
            dragged: false,
            announced: HashSet::new(),
            rounds: 0,
            rounds_before: 0,
        }
    }

    #[must_use]
    pub fn is(&self, interface: &str) -> bool {
        self.iface.name == interface
    }

    fn made_refs(&self) -> impl Iterator<Item = Key> + '_ {
        self.made
            .iter()
            .flat_map(|m| std::iter::once(m.parent).chain(m.args.iter().filter_map(Val::object)))
    }
}

/// How many objects one app may have. Each also costs memory in Poise.
const MAX_OBJECTS: usize = 400_000;
/// How often an app may add to one object (rectangles in a region).
const MAX_EACH: usize = 65_536;
/// Contents with explicit sync that are kept: one more than the buffers apps usually have in flight.
const MAX_EARLIER: usize = 3;

/// The app asks for more than the host keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Full;

#[derive(Debug, Default)]
pub struct Ledger {
    objects: HashMap<Key, Object>,
    /// Order of requests; also gives out keys, so that both sort together.
    clock: u64,
}

impl Ledger {
    /// A number above every key and time so far.
    pub fn tick(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.objects.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.objects.is_empty()
    }

    #[must_use]
    pub fn get(&self, key: Key) -> Option<&Object> {
        self.objects.get(&key)
    }

    pub fn get_mut(&mut self, key: Key) -> Option<&mut Object> {
        self.objects.get_mut(&key)
    }

    #[must_use]
    pub fn surface(&self, key: Key) -> Option<&Surface> {
        self.get(key)?.surface.as_deref()
    }

    pub fn surface_mut(&mut self, key: Key) -> Option<&mut Surface> {
        self.get_mut(key)?.surface.as_deref_mut()
    }

    /// All keys, oldest first.
    #[must_use]
    pub fn keys(&self) -> Vec<Key> {
        let mut keys: Vec<Key> = self.objects.keys().copied().collect();
        keys.sort_unstable();
        keys
    }

    /// Id on Poise's side, 0 when there is none.
    #[must_use]
    pub fn sid(&self, key: Key) -> u32 {
        self.get(key).map_or(0, |o| o.sid)
    }

    /// # Errors
    /// The app has too many objects.
    pub fn insert(&mut self, object: Object) -> Result<Key, Full> {
        if self.objects.len() >= MAX_OBJECTS {
            return Err(Full);
        }
        let key = self.tick();
        self.objects.insert(key, object);
        Ok(key)
    }

    /// Remember how `key` was made, and tie it to the surface it belongs to.
    pub fn set_made(&mut self, key: Key, made: Made) {
        let objects = made.args.iter().filter_map(Val::object);
        let surfaces: Vec<Key> = objects.filter(|k| self.surface(*k).is_some()).collect();
        let tied_to = if self.get(key).is_some_and(|o| o.is("wl_surface")) {
            key
        } else if self.get(key).is_some_and(|o| o.is("wl_subsurface")) {
            // Position and order take effect with the parent.
            surfaces.get(1).copied().unwrap_or(0)
        } else {
            let parent = self.get(made.parent).map_or(0, |p| p.tied_to);
            surfaces.first().copied().unwrap_or(parent)
        };
        let shell = self.get(key).is_some_and(|o| o.iface.shell.is_some());
        // A frame callback has nothing to apply, and there can be very many.
        let stateful = self.get(key).is_some_and(|o| !o.iface.requests.is_empty());
        if let Some(s) = self.surface_mut(tied_to) {
            if stateful {
                s.tied.push(key);
            }
            if shell {
                s.role = key;
                s.committed = false;
                s.muted = false;
            }
        }
        let role = self
            .get(key)
            .is_some_and(|o| o.is("xdg_toplevel") || o.is("xdg_popup"));
        if role {
            let parent = made.parent;
            if let Some(p) = self.get_mut(parent) {
                p.child_role = key;
            }
            if let Some(s) = self.surface_mut(tied_to) {
                s.committed = false;
                s.muted = false;
            }
        }
        let Some(o) = self.get_mut(key) else { return };
        o.tied_to = tied_to;
        o.made = Some(made);
        let refs: Vec<Key> = o.made_refs().collect();
        self.retain(&refs);
    }

    fn retain(&mut self, keys: &[Key]) {
        for k in keys {
            if let Some(o) = self.get_mut(*k) {
                o.refs += 1;
            }
        }
    }

    fn release(&mut self, keys: Vec<Key>) {
        let mut todo = keys;
        while let Some(k) = todo.pop() {
            let Some(o) = self.objects.get_mut(&k) else {
                continue;
            };
            o.refs = o.refs.saturating_sub(1);
            if o.refs == 0 && !o.registered {
                todo.extend(self.take(k));
            }
        }
    }

    /// Remove an object and return what it referred to.
    fn take(&mut self, key: Key) -> Vec<Key> {
        let Some(o) = self.objects.remove(&key) else {
            return Vec::new();
        };
        let mut refs: Vec<Key> = o.made_refs().collect();
        for (_, args) in o.state.values().chain(o.pending.values()) {
            refs.extend(self.values(args));
        }
        if let Some(s) = &o.surface {
            let contents = s.earlier.iter().chain([&s.pending, &s.current]);
            refs.extend(contents.flat_map(Content::refs));
        }
        if o.tied_to != key
            && !o.iface.requests.is_empty()
            && let Some(s) = self.surface_mut(o.tied_to)
        {
            s.tied.retain(|k| *k != key);
        }
        refs
    }

    /// The id no longer names the object. It stays while others need it.
    pub fn unregister(&mut self, key: Key) {
        let Some(o) = self.get_mut(key) else { return };
        o.registered = false;
        o.alive = false;
        if o.refs == 0 {
            let refs = self.take(key);
            self.release(refs);
        }
    }

    /// Objects among `args` whose content the request copied: they must be recreated for it.
    fn values(&self, args: &[Val]) -> Vec<Key> {
        args.iter()
            .filter_map(Val::object)
            .filter(|k| self.get(*k).is_some_and(|o| o.value))
            .collect()
    }

    /// Keep a request that creates nothing.
    ///
    /// # Errors
    /// The app added too much to one object.
    pub fn record(&mut self, key: Key, op: u16, kind: &Kind, args: Vec<Val>) -> Result<(), Full> {
        let time = self.tick();
        let slot = match kind {
            Kind::Once => return Ok(()),
            Kind::PerCommit => {
                let tied = self.get(key).map_or(0, |o| o.tied_to);
                let refs: Vec<Key> = args.iter().filter_map(Val::object).collect();
                let Some(s) = self.surface_mut(tied) else {
                    return Ok(());
                };
                let old = s
                    .pending
                    .extra
                    .iter()
                    .position(|(k, o, _)| (*k, *o) == (key, op))
                    .map(|i| s.pending.extra.remove(i));
                s.pending.extra.push((key, op, args));
                self.retain(&refs);
                if let Some((_, _, args)) = old {
                    self.release(args.iter().filter_map(Val::object).collect());
                }
                return Ok(());
            }
            Kind::Each => (op, time),
            Kind::State | Kind::Until(_) | Kind::Selection => (op, 0),
        };
        let refs = self.values(&args);
        self.retain(&refs);
        let Some(o) = self.get_mut(key) else {
            return Ok(());
        };
        let state = if o.tied_to == 0 {
            &mut o.state
        } else {
            &mut o.pending
        };
        let old = state.insert(slot, (time, args));
        let full = state.len() > MAX_EACH;
        if let Some((_, args)) = old {
            let refs = self.values(&args);
            self.release(refs);
        }
        if full { Err(Full) } else { Ok(()) }
    }

    /// Forget requests that `event` on `key` answers, and return the arguments of the last one.
    pub fn answered(&mut self, key: Key, event: u16) -> Option<Vec<Val>> {
        let o = self.get_mut(key)?;
        let iface = o.iface.clone();
        let mut found = None;
        for (op, m) in iface.requests.iter().enumerate() {
            let Kind::Until(events) = &m.kind else {
                continue;
            };
            if events.contains(&event) {
                found = o.state.remove(&(op as u16, 0)).or(found);
            }
        }
        found.map(|(_, args)| args)
    }

    /// `wl_surface.attach`.
    pub fn attach(&mut self, surface: Key, args: Vec<Val>) {
        let new: Vec<Key> = args.iter().filter_map(Val::object).collect();
        self.retain(&new);
        let Some(s) = self.surface_mut(surface) else {
            return;
        };
        if let Some(old) = s.pending.attach.replace(args) {
            self.release(old.iter().filter_map(Val::object).collect());
        }
    }

    /// `wl_surface.commit`.
    pub fn commit(&mut self, surface: Key) {
        let Some(s) = self.surface_mut(surface) else {
            return;
        };
        s.committed = true;
        let tied = s.tied.clone();
        let mut dropped: Vec<Key> = Vec::new();
        if s.pending.attach.is_some() {
            let explicit = !s.pending.extra.is_empty();
            let mut kept = None;
            let mut too_old = None;
            let next = std::mem::take(&mut s.pending);
            let buffer = next.buffer();
            let last = std::mem::replace(&mut s.current, next);
            if explicit && last.buffer().is_some() && !last.extra.is_empty() {
                kept = last.buffer();
                s.earlier.push_back(last);
                if s.earlier.len() > MAX_EARLIER {
                    too_old = s.earlier.pop_front();
                }
            } else {
                dropped.extend(last.refs());
            }
            if buffer.is_none() && s.role != 0 {
                // Unmapped: the next commit is an initial commit again.
                s.committed = false;
            }
            if let Some(b) = kept.and_then(|b| self.get_mut(b)) {
                b.earlier_on.push(surface);
            }
            if let Some(content) = too_old {
                let b = content.buffer().and_then(|b| self.get_mut(b));
                if let Some(b) = b
                    && let Some(i) = b.earlier_on.iter().position(|k| *k == surface)
                {
                    b.earlier_on.swap_remove(i);
                }
                dropped.extend(content.refs());
            }
            if !explicit && let Some(b) = buffer.and_then(|b| self.get_mut(b)) {
                b.busy = true;
            }
        }
        self.release(dropped);
        for key in tied {
            let Some(o) = self.get_mut(key) else { continue };
            let pending = std::mem::take(&mut o.pending);
            let mut old = Vec::new();
            for (slot, (time, args)) in pending {
                old.extend(o.state.insert(slot, (time, args)).map(|(_, args)| args));
            }
            let refs = old.iter().flat_map(|args| self.values(args)).collect();
            self.release(refs);
        }
    }

    /// The app destroyed `key`.
    pub fn destroyed(&mut self, key: Key) {
        let Some(o) = self.get_mut(key) else { return };
        o.alive = false;
        o.on.clear();
        let tied_to = o.tied_to;
        let was_role = o.is("xdg_toplevel") || o.is("xdg_popup");
        let parent = o.made.as_ref().map_or(0, |m| m.parent);
        if let Some(p) = self.get_mut(parent)
            && p.child_role == key
        {
            p.child_role = 0;
        }
        if let Some(s) = self.surface_mut(tied_to) {
            // Without its role the surface is not on the screen.
            if s.role == key {
                s.role = 0;
                s.committed = false;
            } else if s.role == parent && parent != 0 && was_role {
                s.committed = false;
            }
        }
        self.forget_earlier(key);
    }

    /// Do not keep the memory of a destroyed buffer for its release point.
    fn forget_earlier(&mut self, buffer: Key) {
        let Some(o) = self.get_mut(buffer) else {
            return;
        };
        let surfaces = std::mem::take(&mut o.earlier_on);
        let mut dropped = Vec::new();
        for surface in surfaces {
            let Some(s) = self.surface_mut(surface) else {
                continue;
            };
            s.earlier.retain(|c| {
                let keep = c.buffer() != Some(buffer);
                if !keep {
                    dropped.extend(c.refs());
                }
                keep
            });
        }
        self.release(dropped);
    }

    /// Objects that must exist for `key` to be replayed, besides those it was made from: contents
    /// that its state copied.
    #[must_use]
    pub fn contents(&self, key: Key) -> Vec<Key> {
        let Some(o) = self.get(key) else {
            return Vec::new();
        };
        let mut keys = Vec::new();
        for (_, args) in o.state.values().chain(o.pending.values()) {
            keys.extend(self.values(args));
        }
        if let Some(s) = &o.surface {
            let contents = s.earlier.iter().chain([&s.pending, &s.current]);
            keys.extend(contents.flat_map(Content::refs));
        }
        keys
    }

    /// Whether every object in `args` that the protocol requires has an id on Poise's side.
    #[must_use]
    pub fn reachable(&self, types: &[ArgType], args: &[Val]) -> bool {
        types.iter().zip(args).all(|(ty, v)| match (ty, v) {
            (ArgType::Object, Val::Obj(k)) => self.sid(*k) != 0,
            _ => true,
        })
    }

    /// For tests: no reference count is too high or too low, and nothing unused is kept.
    ///
    /// # Panics
    /// The ledger contradicts itself.
    #[doc(hidden)]
    pub fn check(&self) {
        let mut refs: HashMap<Key, u32> = HashMap::new();
        for (key, o) in &self.objects {
            assert!(
                o.registered || o.refs > 0,
                "{} is kept for nothing",
                o.iface.name
            );
            for k in o.made_refs().chain(self.contents(*key)) {
                assert!(self.objects.contains_key(&k), "dangling reference");
                *refs.entry(k).or_default() += 1;
            }
            for s in &o.earlier_on {
                let there = self.surface(*s).is_some_and(|s| {
                    let mut earlier = s.earlier.iter();
                    earlier.any(|c| c.buffer() == Some(*key))
                });
                assert!(there || self.surface(*s).is_none(), "stale earlier_on");
            }
        }
        for (key, o) in &self.objects {
            let counted = refs.get(key).copied().unwrap_or(0);
            assert_eq!(o.refs, counted, "{}", o.iface.name);
        }
    }
}
