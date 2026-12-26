//! The move of an app to another Poise: leave the old one, and make its objects again at the new
//! one, step by step.

use std::collections::{HashMap, HashSet};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::rc::Rc;

use super::{App, Effect, End, IMPLEMENTATION, Stage, Step};
use crate::ledger::{Content, DISPLAY, Key, Val};
use crate::table::{ArgType, Interface, Kind, MadeUp, Table};
use crate::wire::{Arg, Conn, FdCount, HeldFd};

/// How often to ask again for a configure that a surface needs before its content.
const CONFIGURE_TRIES: u32 = 500;

impl App {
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
    pub(super) fn cancel(&mut self, key: Key) {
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

    pub(super) fn synced(&mut self, sid: u32) -> Step {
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
}

pub(super) fn is_constraint(iface: &Interface) -> bool {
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
