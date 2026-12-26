//! What an app asks: each request is read, noted where the next Poise must know it, and sent on.

use std::rc::Rc;

use super::{App, Effect, End, IMPLEMENTATION, NO_MEMORY, SERVER_IDS, Step};
use crate::ledger::{Full, Key, Made, Object, Val};
use crate::table::{Interface, Message};
use crate::wire::{Arg, Link, decode};

const INVALID_METHOD: u32 = 1;

/// `wl_display.error` codes.
const INVALID_OBJECT: u32 = 0;

impl App {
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
    pub(super) fn bound_upstream(&self, vals: &[Val]) -> Option<u32> {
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
    pub(super) fn mute(&mut self, surface: Key) {
        let Some(s) = self.ledger.surface_mut(surface) else {
            return;
        };
        s.muted = true;
        let role = s.role;
        self.drop_upstream(role);
    }

    /// Destroy an object in Poise that lives on for the app.
    pub(super) fn drop_upstream(&mut self, key: Key) {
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
    pub(super) fn forget_cid(&mut self, key: Key, cid: u32) {
        self.cids.remove(&cid);
        self.ledger.unregister(key);
        if cid >= SERVER_IDS {
            self.free_server_cids.insert(cid);
        } else {
            let _ = self.down.send(1, 1, &[Arg::Word(cid)]);
        }
    }

    /// Send a request to Poise, with its ids.
    pub(super) fn send_up(&mut self, key: Key, op: u16, vals: &[Val]) -> Step {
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

    pub(super) fn new_sid(&mut self) -> u32 {
        self.free_sids.pop_first().unwrap_or_else(|| {
            self.next_sid += 1;
            self.next_sid - 1
        })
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
}
