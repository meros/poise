//! A Wayland client without a toolkit: it speaks every protocol in [`crate::protocols`] by name, keeps
//! every event, and panics on events that would break a real client library.

use std::collections::{BTreeMap, HashMap};
use std::io::Write as _;
use std::os::fd::{AsFd as _, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use poise_wire::table::{ArgType, Interface, Table};
use poise_wire::wire::{Arg, Conn, FdCount, HeldFd, Link, decode};

const LIMIT: Duration = Duration::from_secs(20);

/// What a client says and hears, for somebody to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Way {
    Sent,
    Came,
}

/// Gets each message as it happens: the way, `interface.message`, and the arguments.
pub type Listener = Box<dyn FnMut(Way, &str, &str) + Send>;

/// An argument of a request. New ids are given out by [`RawClient::call`].
#[derive(Debug)]
pub enum A<'a> {
    U(u32),
    I(i32),
    /// `wl_fixed_t`
    F(f64),
    S(&'a str),
    /// An object; 0 is none.
    O(u32),
    Bytes(Vec<u8>),
    Fd(OwnedFd),
}

#[derive(Debug, Clone)]
pub struct Event {
    pub object: u32,
    pub interface: String,
    pub name: String,
    pub args: Vec<Arg>,
}

impl Event {
    /// Argument `i` as a number or object id.
    #[must_use]
    pub fn word(&self, i: usize) -> u32 {
        self.args[i].word()
    }

    /// Argument `i` as a `wl_fixed_t`.
    #[must_use]
    pub fn fixed(&self, i: usize) -> f64 {
        f64::from(self.word(i) as i32) / 256.0
    }

    /// Argument `i` as a signed number.
    #[must_use]
    pub fn int(&self, i: usize) -> i32 {
        self.word(i) as i32
    }

    /// Argument `i` as a list of numbers.
    #[must_use]
    pub fn list(&self, i: usize) -> Vec<u32> {
        let Some(Arg::Array(bytes)) = self.args.get(i) else {
            return Vec::new();
        };
        let word = |b: &[u8]| u32::from_ne_bytes([b[0], b[1], b[2], b[3]]);
        bytes.chunks_exact(4).map(word).collect()
    }

    /// Argument `i` as an array.
    #[must_use]
    pub fn bytes(&self, i: usize) -> &[u8] {
        match &self.args[i] {
            Arg::Array(bytes) => bytes,
            _ => &[],
        }
    }

    /// Argument `i` as an open file. It is another handle of the same.
    ///
    /// # Panics
    ///
    /// If it is none.
    #[must_use]
    pub fn file(&self, i: usize) -> OwnedFd {
        let Arg::Fd(fd) = &self.args[i] else {
            panic!("{self:?} has no file at {i}");
        };
        fd.as_fd().try_clone_to_owned().expect("a handle")
    }

    /// Argument `i` as text.
    #[must_use]
    pub fn text(&self, i: usize) -> String {
        match &self.args[i] {
            Arg::Str(Some(s)) => String::from_utf8_lossy(s).into_owned(),
            _ => String::new(),
        }
    }
}

struct Object {
    iface: Rc<Interface>,
    version: u32,
    /// Destroyed by this client, and not yet confirmed.
    dead: bool,
}

pub struct RawClient {
    conn: Conn,
    table: Table,
    objects: HashMap<u32, Object>,
    free: Vec<u32>,
    next: u32,
    pub registry: u32,
    /// Interface to names and versions.
    pub globals: BTreeMap<String, Vec<(u32, u32)>>,
    pub events: Vec<Event>,
    /// Why the server disconnected this client.
    pub error: Option<String>,
    pub closed: bool,
    bound: HashMap<String, u32>,
    /// Answer `ping`, and ack configures. Real clients always do.
    pub polite: bool,
    /// Check serials, and that each `enter` has its `leave`. Off for servers that send nonsense.
    pub strict: bool,
    /// Check that serials only grow, which Poise promises. In wlroots a configure can carry an
    /// older one than the key before it, and libraries do not mind.
    pub ordered: bool,
    last_serial: u32,
    /// `enter` events without a `leave`: the device, and its surface. `None`: the app has destroyed
    /// that since, and nobody can be told that it is left.
    inside: HashMap<u32, Option<u32>>,
    /// What happened last, to explain a failure.
    trace: std::collections::VecDeque<String>,
    listener: Option<Listener>,
}

/// A window made by [`RawClient::window`].
#[derive(Debug, Clone, Copy)]
pub struct Window {
    pub surface: u32,
    pub xdg: u32,
    pub role: u32,
}

impl RawClient {
    /// # Panics
    /// No connection.
    #[must_use]
    pub fn connect(path: &Path) -> Self {
        let sock = UnixStream::connect(path).expect("connect wayland socket");
        let mut client = Self::on(sock);
        client.roundtrip();
        client
    }

    /// Speak over `sock`, without waiting for an answer.
    ///
    /// # Panics
    /// The socket is not usable.
    #[must_use]
    pub fn on(sock: UnixStream) -> Self {
        Self::heard_by(sock, None)
    }

    /// Like [`Self::on`], and `listener` hears of every message.
    ///
    /// # Panics
    /// The socket is not usable.
    #[must_use]
    pub fn heard_by(sock: UnixStream, listener: Option<Listener>) -> Self {
        let mut client = Self {
            conn: Conn::new(sock, FdCount::default()).expect("connection"),
            table: crate::protocols::table(),
            objects: HashMap::new(),
            free: Vec::new(),
            next: 2,
            registry: 0,
            globals: BTreeMap::new(),
            events: Vec::new(),
            error: None,
            closed: false,
            bound: HashMap::new(),
            polite: true,
            strict: true,
            ordered: true,
            last_serial: 0,
            inside: HashMap::new(),
            trace: std::collections::VecDeque::new(),
            listener,
        };
        client.add(1, "wl_display", 1);
        client.registry = client.call(1, "get_registry", vec![]);
        client
    }

    /// A copy of the socket, to write what no library would.
    ///
    /// # Panics
    /// No descriptors are left.
    #[must_use]
    pub fn socket(&self) -> UnixStream {
        // SAFETY: the socket is open as long as `self`.
        let fd = unsafe { std::os::fd::BorrowedFd::borrow_raw(self.conn.raw_fd()) };
        fd.try_clone_to_owned().expect("socket").into()
    }

    /// The objects that requests may name, by id: interface and version.
    #[must_use]
    pub fn live(&self) -> BTreeMap<u32, (Rc<Interface>, u32)> {
        let alive = self.objects.iter().filter(|(_, o)| !o.dead);
        alive
            .map(|(id, o)| (*id, (o.iface.clone(), o.version)))
            .collect()
    }

    /// The surface that a keyboard or a pointer is on.
    #[must_use]
    pub fn focus_of(&self, device: u32) -> Option<u32> {
        *self.inside.get(&device)?
    }

    fn note(&mut self, what: String) {
        if self.trace.len() > 60 {
            self.trace.pop_front();
        }
        self.trace.push_back(what);
    }

    fn add(&mut self, id: u32, interface: &str, version: u32) {
        self.note(format!("new {interface}#{id}"));
        let iface = self.table.get(interface).expect("interface");
        let object = Object {
            iface,
            version,
            dead: false,
        };
        let old = self.objects.insert(id, object);
        assert!(old.is_none_or(|o| o.dead), "id {id} is used twice");
    }

    /// Queue a request by name. Returns the id of the object it creates, or 0.
    ///
    /// # Panics
    /// The protocol has no such request.
    pub fn call(&mut self, object: u32, request: &str, args: Vec<A<'_>>) -> u32 {
        let o = self.objects.get(&object).expect("object");
        assert!(!o.dead, "request on a destroyed object");
        let op = o
            .iface
            .request(request)
            .unwrap_or_else(|| panic!("{} has no {request}", o.iface.name));
        let msg = o.iface.requests[usize::from(op)].clone();
        assert!(msg.since <= o.version, "{request} is newer than the object");
        let (version, name) = (o.version, o.iface.name.clone());
        let mut new = 0;
        let mut args = args.into_iter();
        let mut wire = Vec::new();
        for ty in &msg.args {
            if *ty == ArgType::NewId {
                new = self.free.pop().unwrap_or_else(|| {
                    self.next += 1;
                    self.next - 1
                });
                // An id that comes back is another object: what the old one heard is not its own.
                self.events.retain(|e| e.object != new);
                wire.push(Arg::NewId(new));
                continue;
            }
            wire.push(match args.next().expect("too few arguments") {
                A::U(w) => Arg::Word(w),
                A::I(i) => Arg::Word(i as u32),
                A::F(f) => Arg::Word((f * 256.0) as i32 as u32),
                A::S(s) => Arg::Str(Some(s.as_bytes().to_vec())),
                A::O(0) if *ty == ArgType::Str => Arg::Str(None),
                A::O(id) => Arg::Object(id),
                A::Bytes(b) => Arg::Array(b),
                A::Fd(fd) => Arg::Fd(HeldFd::new(fd, &FdCount::default())),
            });
        }
        assert!(args.next().is_none(), "too many arguments for {request}");
        if new != 0 {
            if let Some(child) = &msg.child {
                self.add(new, child, version);
            } else {
                let Arg::Str(Some(child)) = &wire[1] else {
                    panic!("bind");
                };
                let child = String::from_utf8_lossy(child).into_owned();
                self.add(new, &child, wire[2].word());
            }
        }
        self.note(format!("{name}#{object}.{request} {wire:?}"));
        if let Some(listener) = &mut self.listener {
            let args = crate::protocols::show(&name, true, request, &wire);
            listener(Way::Sent, &format!("{name}.{request}"), &args);
        }
        assert!(self.conn.send(object, op, &wire), "{name}.{request}");
        if msg.destructor {
            self.destroyed(object);
        }
        new
    }

    fn destroyed(&mut self, id: u32) {
        self.inside.remove(&id);
        for surface in self.inside.values_mut() {
            surface.take_if(|s| *s == id);
        }
        // Like libwayland: events for it are dropped until the id names a new object.
        if let Some(o) = self.objects.get_mut(&id) {
            o.dead = true;
        }
    }

    /// The object for a global, bound once with the newest version that both sides know.
    ///
    /// # Panics
    /// The global is not there.
    pub fn global(&mut self, interface: &str) -> u32 {
        if let Some(id) = self.bound.get(interface) {
            return *id;
        }
        let found = self.globals.get(interface).and_then(|g| g.first());
        let (name, version) = *found.unwrap_or_else(|| panic!("no global {interface}"));
        let known = self.table.get(interface).expect("interface").version;
        let id = self.bind(interface, name, version.min(known));
        self.bound.insert(interface.to_owned(), id);
        id
    }

    /// Bind one global by its name.
    pub fn bind(&mut self, interface: &str, name: u32, version: u32) -> u32 {
        let args = vec![A::U(name), A::S(interface), A::U(version)];
        self.call(self.registry, "bind", args)
    }

    pub fn flush(&mut self) {
        if self.conn.flush() == Link::Closed {
            self.closed = true;
        }
    }

    /// Send what is queued and handle what has arrived, waiting at most `limit` for something.
    pub fn pump(&mut self, limit: Duration) {
        self.flush();
        let mut events = libc::POLLIN;
        if self.conn.queued() > 0 {
            events |= libc::POLLOUT;
        }
        let mut fds = [libc::pollfd {
            fd: self.conn.raw_fd(),
            events,
            revents: 0,
        }];
        let ms = i32::try_from(limit.as_micros().div_ceil(1000)).unwrap_or(i32::MAX);
        // SAFETY: one valid pollfd.
        if unsafe { libc::poll(fds.as_mut_ptr(), 1, ms) } < 0 {
            fds[0].revents = 0;
        }
        if fds[0].revents & (libc::POLLIN | libc::POLLHUP) != 0 && self.conn.read() == Link::Closed
        {
            self.closed = true;
        }
        while let Some((id, op, body)) = self.conn.next_message().expect("message") {
            self.event(id, op, &body);
        }
        self.flush();
    }

    /// Pump until `done`. Returns whether that happened.
    pub fn wait(&mut self, mut done: impl FnMut(&Self) -> bool) -> bool {
        let until = Instant::now() + LIMIT;
        while !done(self) {
            if self.closed || Instant::now() > until {
                return false;
            }
            self.pump(Duration::from_millis(20));
        }
        true
    }

    /// Handle events for a while.
    pub fn idle(&mut self, time: Duration) {
        let until = Instant::now() + time;
        while Instant::now() < until && !self.closed {
            self.pump(until.saturating_duration_since(Instant::now()));
        }
    }

    /// Wait until the server has handled everything so far. `false` when it has disconnected.
    pub fn try_roundtrip(&mut self) -> bool {
        if self.closed {
            return false;
        }
        let callback = self.call(1, "sync", vec![]);
        let from = self.events.len();
        self.wait(|c| c.events[from..].iter().any(|e| e.object == callback))
    }

    /// # Panics
    /// The server has disconnected this client.
    pub fn roundtrip(&mut self) {
        assert!(
            self.try_roundtrip(),
            "disconnected: {:?}",
            self.error.as_deref().unwrap_or("no reason")
        );
    }

    fn event(&mut self, id: u32, op: u16, body: &[u8]) {
        let o = self.objects.get(&id).unwrap_or_else(|| {
            let trace: Vec<_> = self.trace.iter().cloned().collect();
            panic!("event {op} for unknown object {id}:\n{}", trace.join("\n"))
        });
        let iface = o.iface.clone();
        let msg = iface.events.get(usize::from(op)).unwrap_or_else(|| {
            let trace: Vec<_> = self.trace.iter().cloned().collect();
            panic!("event {op} for {}#{id}:\n{}", iface.name, trace.join("\n"))
        });
        assert!(
            msg.since <= o.version,
            "{}.{} is newer than the object",
            iface.name,
            msg.name
        );
        let (version, dead) = (o.version, o.dead);
        let args = decode(body, &msg.args, &mut self.conn.fds)
            .unwrap_or_else(|e| panic!("{}.{}: {e}", iface.name, msg.name));
        for (arg, ty) in args.iter().zip(&msg.args) {
            match arg {
                Arg::NewId(new) => {
                    assert!(*new >= 0xff00_0000, "server id {new}");
                    let child = msg.child.as_deref().expect("typed object");
                    self.add(*new, child, version);
                    self.objects.get_mut(new).expect("new").dead = false;
                }
                // An error may be about an object that the server has never seen.
                Arg::Object(0) if *ty == ArgType::NullableObject => {}
                Arg::Object(other) if iface.name != "wl_display" => {
                    assert!(
                        self.objects.contains_key(other),
                        "{}.{}: unknown object {other}",
                        iface.name,
                        msg.name
                    );
                }
                _ => {}
            }
        }
        self.note(format!("event {}#{id}.{} {args:?}", iface.name, msg.name));
        if let Some(listener) = &mut self.listener
            && !dead
        {
            let shown = crate::protocols::show(&iface.name, false, &msg.name, &args);
            let what = format!("{}.{}", iface.name, msg.name);
            listener(Way::Came, &what, &shown);
        }
        let event = Event {
            object: id,
            interface: iface.name.clone(),
            name: msg.name.clone(),
            args,
        };
        if !dead {
            if self.strict {
                self.check(&event);
            }
            self.react(&event);
        }
        if msg.destructor {
            self.destroyed(id);
        }
        if iface.name == "wl_display" && msg.name == "delete_id" {
            let gone = event.word(0);
            self.note(format!("delete_id {gone}"));
            let old = self.objects.remove(&gone);
            // An app cannot end an object without a destructor, so only the server does.
            let over = |o: &Object| o.dead || o.iface.requests.iter().all(|r| !r.destructor);
            assert!(old.is_some_and(|o| over(&o)), "id {gone} is in use");
            self.free.push(gone);
            return;
        }
        if !dead {
            self.events.push(event);
        }
    }

    /// What every client library relies on.
    fn check(&mut self, e: &Event) {
        let serial = match (&*e.interface, &*e.name) {
            ("wl_keyboard" | "wl_pointer", "enter" | "key" | "button" | "leave" | "modifiers")
            | (
                "xdg_surface" | "zwlr_layer_surface_v1" | "ext_session_lock_surface_v1",
                "configure",
            )
            | ("xdg_wm_base", "ping") => e.word(0),
            _ => 0,
        };
        if serial != 0 && self.ordered {
            assert!(
                serial >= self.last_serial,
                "serial {serial} after {} in {}.{}",
                self.last_serial,
                e.interface,
                e.name
            );
            self.last_serial = serial;
        }
        if matches!(
            &*e.interface,
            "wl_keyboard" | "wl_pointer" | "wl_data_device" | "zwp_text_input_v3"
        ) {
            match &*e.name {
                "enter" => {
                    let surface = e.word(usize::from(&*e.interface != "zwp_text_input_v3"));
                    let before = self.inside.insert(e.object, Some(surface));
                    let left = before.flatten().is_none();
                    assert!(left, "{}: second enter without leave", e.interface);
                }
                "leave" => {
                    self.inside.remove(&e.object);
                }
                "key" | "motion" | "button" => assert!(
                    self.inside.contains_key(&e.object),
                    "{}.{} without enter",
                    e.interface,
                    e.name
                ),
                _ => {}
            }
        }
    }

    fn react(&mut self, e: &Event) {
        match (&*e.interface, &*e.name) {
            ("wl_registry", "global") => {
                let entry = (e.word(0), e.word(2));
                let names = self.globals.entry(e.text(1)).or_default();
                assert!(names.iter().all(|(n, _)| *n != entry.0), "global twice");
                names.push(entry);
            }
            ("wl_registry", "global_remove") => {
                let mut found = false;
                for names in self.globals.values_mut() {
                    let before = names.len();
                    names.retain(|(n, _)| *n != e.word(0));
                    found |= names.len() != before;
                }
                assert!(found, "unknown global removed");
                self.globals.retain(|_, names| !names.is_empty());
            }
            ("wl_display", "error") => {
                let o = self.objects.get(&e.word(0));
                let name = o.map_or("?", |o| &*o.iface.name);
                self.error = Some(format!("{name} error {}: {}", e.word(1), e.text(2)));
            }
            ("xdg_wm_base", "ping") if self.polite => {
                self.call(e.object, "pong", vec![A::U(e.word(0))]);
            }
            (
                "xdg_surface" | "zwlr_layer_surface_v1" | "ext_session_lock_surface_v1",
                "configure",
            ) if self.polite => {
                self.call(e.object, "ack_configure", vec![A::U(e.word(0))]);
            }
            _ => {}
        }
    }

    // ---- What tests look for ------------------------------------------------------------------

    /// Events `name` on `object`, oldest first.
    pub fn of<'a>(&'a self, object: u32, name: &'a str) -> impl Iterator<Item = &'a Event> + 'a {
        self.events
            .iter()
            .filter(move |e| e.object == object && e.name == name)
    }

    #[must_use]
    pub fn count(&self, object: u32, name: &str) -> usize {
        self.of(object, name).count()
    }

    /// Wait for event `name` on `object`, and return the last one.
    ///
    /// # Panics
    /// It does not come.
    #[track_caller]
    pub fn expect(&mut self, object: u32, name: &str) -> Event {
        let came = self.wait(|c| c.count(object, name) > 0);
        assert!(came, "no {name}; error: {:?}", self.error);
        self.of(object, name).last().cloned().expect("event")
    }

    // ---- Building blocks ----------------------------------------------------------------------

    pub fn surface(&mut self) -> u32 {
        let compositor = self.global("wl_compositor");
        self.call(compositor, "create_surface", vec![])
    }

    /// A solid `wl_shm` buffer.
    ///
    /// # Panics
    /// No memory file.
    pub fn buffer(&mut self, w: i32, h: i32, argb: u32) -> u32 {
        self.buffer_of(w, h, &vec![argb; (w * h) as usize])
    }

    /// A `wl_shm` buffer with these pixels, `0xAARRGGBB` and premultiplied.
    ///
    /// # Panics
    /// No memory file.
    pub fn buffer_of(&mut self, w: i32, h: i32, pixels: &[u32]) -> u32 {
        assert_eq!(pixels.len(), (w * h) as usize, "a buffer of {w}x{h}");
        let mut file = tempfile::tempfile().expect("shm file");
        let bytes: Vec<u8> = pixels.iter().flat_map(|p| p.to_ne_bytes()).collect();
        file.write_all(&bytes).expect("write shm");
        let shm = self.global("wl_shm");
        let pool = self.call(
            shm,
            "create_pool",
            vec![A::Fd(file.into()), A::I(w * h * 4)],
        );
        let args = vec![A::I(0), A::I(w), A::I(h), A::I(w * 4), A::U(0)];
        let buffer = self.call(pool, "create_buffer", args);
        self.call(pool, "destroy", vec![]);
        buffer
    }

    /// Attach a new solid buffer and commit.
    pub fn draw(&mut self, surface: u32, w: i32, h: i32, argb: u32) -> u32 {
        self.draw_pixels(surface, w, h, &vec![argb; (w * h) as usize])
    }

    /// Attach a new buffer with these pixels and commit.
    pub fn draw_pixels(&mut self, surface: u32, w: i32, h: i32, pixels: &[u32]) -> u32 {
        let buffer = self.buffer_of(w, h, pixels);
        self.call(surface, "attach", vec![A::O(buffer), A::I(0), A::I(0)]);
        // Before version 4 of wl_surface damage is in points.
        let new = self.objects.get(&surface).is_some_and(|o| o.version >= 4);
        let request = if new { "damage_buffer" } else { "damage" };
        let all = vec![A::I(0), A::I(0), A::I(w), A::I(h)];
        self.call(surface, request, all);
        self.call(surface, "commit", vec![]);
        buffer
    }

    /// A mapped toplevel.
    pub fn window(&mut self, title: &str) -> Window {
        let shell = self.global("xdg_wm_base");
        let surface = self.surface();
        let xdg = self.call(shell, "get_xdg_surface", vec![A::O(surface)]);
        let role = self.call(xdg, "get_toplevel", vec![]);
        self.call(role, "set_title", vec![A::S(title)]);
        self.call(role, "set_app_id", vec![A::S(title)]);
        self.call(surface, "commit", vec![]);
        self.expect(xdg, "configure");
        self.draw(surface, 200, 100, 0xff33_66aa);
        self.roundtrip();
        Window { surface, xdg, role }
    }

    /// A popup on `parent` (an `xdg_surface`), mapped unless the server closes it at once.
    pub fn popup(&mut self, parent: u32) -> Window {
        let shell = self.global("xdg_wm_base");
        let positioner = self.call(shell, "create_positioner", vec![]);
        self.call(positioner, "set_size", vec![A::I(60), A::I(40)]);
        let rect = vec![A::I(5), A::I(5), A::I(10), A::I(10)];
        self.call(positioner, "set_anchor_rect", rect);
        let surface = self.surface();
        let xdg = self.call(shell, "get_xdg_surface", vec![A::O(surface)]);
        let role = self.call(xdg, "get_popup", vec![A::O(parent), A::O(positioner)]);
        self.call(positioner, "destroy", vec![]);
        self.call(surface, "commit", vec![]);
        let came = self.wait(|c| c.count(xdg, "configure") + c.count(role, "popup_done") > 0);
        assert!(came, "no configure; error: {:?}", self.error);
        self.draw(surface, 60, 40, 0xff00_ff00);
        self.roundtrip();
        Window { surface, xdg, role }
    }

    pub fn close_window(&mut self, w: Window) {
        self.call(w.role, "destroy", vec![]);
        self.call(w.xdg, "destroy", vec![]);
        self.call(w.surface, "destroy", vec![]);
    }
}
