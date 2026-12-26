//! What Poise answers: each event is read, its ids are mapped, and it goes to the app.

use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::rc::Rc;

use super::moving::is_constraint;
use super::{App, Effect, End, Global, NO_MEMORY, SERVER_IDS, Stage, Step, fault};
use crate::ledger::{Full, Key, Made, Object, Val};
use crate::table::{ArgType, Interface, Message};
use crate::wire::{Arg, Link, WireError, decode};

const MAX_CONFIGURES: usize = 4096;

impl App {
    pub(super) fn create_listener(&mut self, vals: Vec<Val>, child: Option<Key>) -> Step {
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

    pub(super) fn send_down(&mut self, key: Key, op: u16, vals: &[Val]) {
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
    pub(super) fn ended_by_event(&mut self, key: Key) {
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
    pub(super) fn remove_global(&mut self, cname: u32) {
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

    pub(super) fn registries(&self) -> Vec<Key> {
        let mut keys: Vec<Key> = self
            .cids
            .values()
            .copied()
            .filter(|k| self.ledger.get(*k).is_some_and(|o| o.is("wl_registry")))
            .collect();
        keys.sort_unstable();
        keys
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
