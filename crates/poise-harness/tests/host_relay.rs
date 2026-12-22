//! The relay of `poise-host` between a client that does random legal things and a strict server that
//! dies at random moments. Then both sides send garbage.

use std::collections::{BTreeMap, HashMap};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::rc::Rc;
use std::time::Duration;

use poise_backend::protocols::tables::interfaces;
use poise_harness::raw_client::{A, RawClient};
use poise_host::app::{App, End};
use poise_host::control::ClientInfo;
use poise_host::table::{ArgType, Interface, Table};
use poise_host::wire::{Arg, Conn, FdCount, HeldFd, decode};

const SERVER_IDS: u32 = 0xff00_0000;

/// Xorshift: the same seed gives the same run.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }

    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as usize % n.max(1)
    }

    fn pick<'a, T>(&mut self, from: &'a [T]) -> Option<&'a T> {
        from.get(self.below(from.len()))
    }

    fn word(&mut self) -> u32 {
        let small = self.below(1000) as u32;
        *self
            .pick(&[0, 1, small, small << 8, u32::MAX, 0x8000_0000])
            .unwrap()
    }

    fn text(&mut self) -> String {
        "äbc".repeat(self.below(5))
    }
}

fn some_fd() -> OwnedFd {
    UnixStream::pair().unwrap().0.into()
}

fn info() -> ClientInfo {
    ClientInfo {
        id: 1,
        pid: 1,
        uid: 0,
        gid: 0,
        xwayland: false,
        sandbox: None,
        replay: false,
        lock: false,
    }
}

/// A compositor that knows nothing but the rules of the wire, and keeps to them.
struct Server {
    conn: Conn,
    table: Rc<Table>,
    objects: BTreeMap<u32, (Rc<Interface>, u32)>,
    /// Ids the client may use next: those given back, or the one after the highest.
    highest: u32,
    next: u32,
    serial: u32,
    registry: Vec<u32>,
    globals: Vec<(String, u32)>,
    /// Roles by their surface.
    shells: HashMap<u32, Vec<u32>>,
    requests: usize,
    /// The last messages, to explain a failure.
    trace: Vec<String>,
}

impl Server {
    fn new(sock: UnixStream, table: Rc<Table>, globals: &[(String, u32)], serial: u32) -> Self {
        let display = table.get("wl_display").unwrap();
        Self {
            conn: Conn::new(sock, FdCount::default()).unwrap(),
            table,
            objects: BTreeMap::from([(1, (display, 1))]),
            highest: 1,
            next: SERVER_IDS,
            serial,
            registry: Vec::new(),
            globals: globals.to_vec(),
            shells: HashMap::new(),
            requests: 0,
            trace: Vec::new(),
        }
    }

    fn send(&mut self, object: u32, event: &str, args: &[Arg]) {
        let op = self.objects[&object].0.event(event).unwrap();
        assert!(self.conn.send(object, op, args));
    }

    fn pump(&mut self) {
        let _ = self.conn.read();
        while let Some((id, op, body)) = self.conn.next_message().expect("header") {
            self.request(id, op, &body);
        }
        let _ = self.conn.flush();
    }

    fn request(&mut self, id: u32, op: u16, body: &[u8]) {
        self.requests += 1;
        let (iface, version) =
            self.objects.get(&id).cloned().unwrap_or_else(|| {
                panic!("request {op} on unknown object {id}: {}", self.about(id))
            });
        let msg = iface.requests.get(usize::from(op)).expect("known request");
        let name = format!("{}.{}", iface.name, msg.name);
        assert!(msg.since <= version, "{name} is too new");
        let args =
            decode(body, &msg.args, &mut self.conn.fds).unwrap_or_else(|e| panic!("{name}: {e}"));
        self.trace.push(format!("{name} on #{id} {args:?}"));
        let mut new = 0;
        for arg in &args {
            match arg {
                Arg::Object(0) => {}
                Arg::Object(o) => {
                    let there = self.objects.contains_key(o);
                    assert!(there, "{name}: no object {o}: {}", self.about(*o));
                }
                Arg::NewId(n) => {
                    assert!(!self.objects.contains_key(n), "{name}: id {n} is in use");
                    assert!(*n <= self.highest + 1, "{name}: id {n} leaves a hole");
                    self.highest = self.highest.max(*n);
                    new = *n;
                }
                _ => {}
            }
        }
        if new != 0 {
            let (child, v) = match &msg.child {
                Some(child) => (child.clone(), version),
                None => {
                    let (Arg::Word(n), Arg::Str(Some(i)), Arg::Word(v)) =
                        (&args[0], &args[1], &args[2])
                    else {
                        panic!("bind");
                    };
                    let (known, newest) = &self.globals[*n as usize];
                    let i = String::from_utf8_lossy(i).into_owned();
                    assert!(*known == i && v <= newest, "bad bind of {i}");
                    (i, *v)
                }
            };
            let child = self.table.get(&child).unwrap();
            if child.shell.is_some()
                && let Some(surface) = args.iter().find_map(|a| match a {
                    Arg::Object(o) if self.is(*o, "wl_surface") => Some(*o),
                    _ => None,
                })
            {
                self.shells.entry(surface).or_default().push(new);
            }
            let at_once = child.shell.is_some_and(|s| !s.initial_commit);
            self.objects.insert(new, (child, v));
            if at_once {
                self.configure(new);
            }
        }
        match &*name {
            "wl_display.sync" => {
                self.send(new, "done", &[Arg::Word(0)]);
                self.gone(new);
            }
            "wl_display.get_registry" => {
                self.registry.push(new);
                for (n, (i, v)) in self.globals.clone().into_iter().enumerate() {
                    let i = Arg::Str(Some(i.into_bytes()));
                    self.send(new, "global", &[Arg::Word(n as u32), i, Arg::Word(v)]);
                }
            }
            "wl_surface.commit" => {
                for role in self.shells.get(&id).cloned().unwrap_or_default() {
                    self.configure(role);
                }
            }
            _ => {}
        }
        if msg.destructor {
            self.gone(id);
        }
    }

    fn configure(&mut self, role: u32) {
        let Some((iface, _)) = self.objects.get(&role) else {
            return;
        };
        self.serial += 1;
        let op = iface.shell.unwrap().configure;
        let mut args = vec![Arg::Word(self.serial)];
        args.resize(iface.events[usize::from(op)].args.len(), Arg::Word(10));
        assert!(self.conn.send(role, op, &args));
    }

    fn is(&self, id: u32, interface: &str) -> bool {
        self.objects
            .get(&id)
            .is_some_and(|(i, _)| i.name == interface)
    }

    /// What happened to an object.
    fn about(&self, id: u32) -> String {
        let names = [format!("#{id} "), format!("Id({id})"), format!("ct({id})")];
        let about = |t: &&String| names.iter().any(|n| t.contains(n));
        let lines: Vec<_> = self.trace.iter().filter(about).cloned().collect();
        lines.join("\n")
    }

    fn gone(&mut self, id: u32) {
        self.trace.push(format!("#{id} is gone"));
        self.objects.remove(&id);
        for roles in self.shells.values_mut() {
            roles.retain(|r| *r != id);
        }
        self.shells.remove(&id);
        if id < SERVER_IDS {
            self.send(1, "delete_id", &[Arg::Word(id)]);
        }
    }

    fn random_event(&mut self, rng: &mut Rng) {
        let ids: Vec<u32> = self.objects.keys().copied().skip(1).collect();
        let Some(&id) = rng.pick(&ids) else { return };
        let (iface, version) = self.objects[&id].clone();
        if iface.name == "wl_registry" {
            return;
        }
        let known: Vec<usize> = (0..iface.events.len())
            .filter(|i| iface.events[*i].since <= version)
            // An object that ends while the client uses it is an error without a host too.
            .filter(|i| !iface.events[*i].destructor || iface.requests.is_empty())
            .collect();
        let Some(&op) = rng.pick(&known) else { return };
        let msg = &iface.events[op];
        let mut args = Vec::new();
        for ty in &msg.args {
            args.push(match ty {
                ArgType::Word => Arg::Word(rng.word()),
                ArgType::Str => Arg::Str(Some(rng.text().into_bytes())),
                ArgType::Array => Arg::Array(vec![7; rng.below(40)]),
                ArgType::Fd => Arg::Fd(HeldFd::new(some_fd(), &FdCount::default())),
                ArgType::Object | ArgType::NullableObject => {
                    let Some(&o) = rng.pick(&ids) else { return };
                    Arg::Object(o)
                }
                ArgType::NewId => {
                    let child = self.table.get(msg.child.as_deref().unwrap()).unwrap();
                    self.next += 1;
                    self.objects.insert(self.next, (child, version));
                    Arg::NewId(self.next)
                }
            });
        }
        if iface.shell.is_some_and(|s| usize::from(s.configure) == op) {
            self.serial += 1;
            args[0] = Arg::Word(self.serial);
        }
        self.trace.push(format!(
            "event {}.{} on #{id} {args:?}",
            iface.name, msg.name
        ));
        assert!(self.conn.send(id, op as u16, &args));
        if msg.destructor {
            self.gone(id);
        }
        let _ = self.conn.flush();
    }
}

/// A request that a correct client could make. `false` when there is nothing to do with the pick.
fn random_request(client: &mut RawClient, rng: &mut Rng) -> bool {
    // New globals are the way to new interfaces.
    if rng.below(12) == 0 {
        let names: Vec<String> = client.globals.keys().cloned().collect();
        let Some(name) = rng.pick(&names).cloned() else {
            return false;
        };
        let (global, version) = client.globals[&name][0];
        let version = 1 + rng.below(version as usize) as u32;
        client.bind(&name, global, version);
        return true;
    }
    let live = client.live();
    let ids: Vec<u32> = live
        .keys()
        .copied()
        .filter(|id| *id != client.registry)
        .collect();
    let Some(&id) = rng.pick(&ids) else {
        return false;
    };
    let (iface, version) = &live[&id];
    // The host implements these itself and checks their rules.
    if iface.name.starts_with("wp_security_context") {
        return false;
    }
    let known: Vec<_> = iface
        .requests
        .iter()
        .filter(|m| m.since <= *version)
        .collect();
    let Some(msg) = rng.pick(&known) else {
        return false;
    };
    if iface.name == "wl_display" && msg.name == "get_registry" {
        return false;
    }
    // Destroy less often than create, so that something is left.
    if msg.destructor && rng.below(3) != 0 {
        return false;
    }
    // An object that an event ends can be gone already. No protocol takes one as an argument.
    let ids: Vec<u32> = ids
        .into_iter()
        .filter(|i| !live[i].0.events.iter().any(|m| m.destructor))
        .collect();
    let mut args = Vec::new();
    for ty in &msg.args {
        args.push(match ty {
            ArgType::Word => A::U(rng.word()),
            ArgType::Str => A::S("text"),
            ArgType::Array => A::Bytes(vec![1; rng.below(30)]),
            ArgType::Fd => A::Fd(some_fd()),
            ArgType::NullableObject if rng.below(3) == 0 => A::O(0),
            ArgType::Object | ArgType::NullableObject => {
                // Mostly surfaces and buffers, which carry the most state.
                let wanted = if rng.below(2) == 0 {
                    "wl_surface"
                } else {
                    "wl_buffer"
                };
                let good: Vec<u32> = ids
                    .iter()
                    .copied()
                    .filter(|i| live[i].0.name == wanted)
                    .collect();
                let Some(&o) = rng.pick(if good.is_empty() { &ids } else { &good }) else {
                    return false;
                };
                A::O(o)
            }
            ArgType::NewId => continue,
        });
    }
    client.call(id, &msg.name.clone(), args);
    true
}

struct World {
    app: App,
    client: RawClient,
    server: Server,
    table: Rc<Table>,
    globals: Vec<(String, u32)>,
}

impl World {
    fn new() -> Self {
        let table = Rc::new(Table::new(interfaces()).unwrap());
        let globals: Vec<(String, u32)> = poise_backend::protocols::tables::globals()
            .iter()
            .map(|i| (i.name.to_owned(), i.version))
            .collect();
        let (ours, theirs) = UnixStream::pair().unwrap();
        let mut app = App::new(info(), theirs, table.clone(), 1 << 20).unwrap();
        let (up, down) = UnixStream::pair().unwrap();
        app.attach(up, &table).unwrap();
        let mut client = RawClient::on(ours);
        client.strict = false;
        Self {
            app,
            client,
            server: Server::new(down, table.clone(), &globals, 1),
            table,
            globals,
        }
    }

    fn turn(&mut self) {
        self.pump_client();
        if self.app.wants_down() {
            match self.app.read_down() {
                Ok(()) => {}
                Err(e) => panic!("the app is disconnected: {e:?}"),
            }
        }
        self.flush();
        self.server.pump();
        match self.app.read_up() {
            Ok(()) => {}
            Err(e) => panic!("the app is disconnected: {e:?}"),
        }
        self.flush();
        self.pump_client();
        self.app.effects.clear();
        self.app.check();
    }

    fn pump_client(&mut self) {
        let pumped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.client.pump(Duration::ZERO);
        }));
        if pumped.is_err() {
            let from = self.server.trace.len().saturating_sub(40);
            panic!("the server did:\n{}", self.server.trace[from..].join("\n"));
        }
    }

    fn flush(&mut self) {
        let _ = self.app.down.flush();
        if let Some(up) = &mut self.app.up {
            let _ = up.flush();
        }
    }

    fn kill(&mut self, globals: &[(String, u32)]) {
        self.server.trace.push("---- killed ----".into());
        let _ = self.app.read_up();
        self.app.serial = self.server.serial + 10;
        self.app.detach();
        self.app.check();
        let (up, down) = UnixStream::pair().unwrap();
        self.app.attach(up, &self.table).unwrap();
        let trace = std::mem::take(&mut self.server.trace);
        self.server = Server::new(down, self.table.clone(), globals, self.server.serial + 20);
        self.server.trace = trace;
    }

    /// Run until the app is moved.
    fn arrive(&mut self) {
        for _ in 0..200 {
            self.turn();
            if self.app.is_live() {
                return;
            }
        }
        panic!("the move does not end: {:?}", self.app);
    }
}

fn run(seed: u64, steps: usize) {
    let mut rng = Rng::new(seed);
    let mut world = World::new();
    for _ in 0..4 {
        world.turn();
    }
    for _ in 0..steps {
        match rng.below(100) {
            0 => {
                // Another build: some globals are gone, and their order differs.
                let mut globals = world.globals.clone();
                if rng.below(2) == 0 {
                    for _ in 0..3 {
                        globals.remove(rng.below(globals.len()));
                    }
                    globals.reverse();
                }
                world.pump_client();
                world.kill(&globals);
                if rng.below(3) == 0 {
                    // Again, in the middle of the move.
                    for _ in 0..rng.below(4) {
                        world.turn();
                    }
                    let globals = world.globals.clone();
                    world.kill(&globals);
                }
                world.arrive();
            }
            1..=15 => world.server.random_event(&mut rng),
            16..=30 => world.turn(),
            _ => {
                random_request(&mut world.client, &mut rng);
            }
        }
    }
    let globals = world.globals.clone();
    world.kill(&globals);
    world.arrive();
    for _ in 0..4 {
        world.turn();
    }
    assert!(world.server.requests > 0);

    // When the app destroys everything, nothing stays behind.
    let held = world.app.objects();
    assert!(held < steps + 100, "{held} objects after {steps} steps");
}

/// How many times to run: more with `POISE_FUZZ=<n>`.
fn rounds(normal: u64) -> std::ops::Range<u64> {
    let var = |name| std::env::var(name).ok().and_then(|n| n.parse().ok());
    let first = var("POISE_SEED").unwrap_or(0);
    first..first + var("POISE_FUZZ").unwrap_or(normal)
}

#[test]
fn random_apps_survive_random_kills() {
    for seed in rounds(40) {
        println!("seed {seed}");
        run(seed, 400);
    }
}

#[test]
fn garbage_from_an_app_only_ends_that_app() {
    for seed in rounds(400) {
        println!("seed {seed}");
        let mut rng = Rng::new(seed);
        let mut world = World::new();
        for _ in 0..3 {
            world.turn();
        }
        for _ in 0..rng.below(40) {
            random_request(&mut world.client, &mut rng);
        }
        world.turn();
        // Then messages with a valid header and any body.
        let sock = world.client.socket();
        let mut raw = Conn::new(sock, FdCount::default()).unwrap();
        let mut ended = None;
        for _ in 0..200 {
            let ids: Vec<u32> = world.client.live().into_keys().collect();
            let id = if rng.below(10) == 0 {
                rng.word()
            } else {
                *rng.pick(&ids).unwrap()
            };
            let body: Vec<Arg> = (0..rng.below(5))
                .map(|_| match rng.below(4) {
                    0 => Arg::Str(Some(b"x".to_vec())),
                    1 => Arg::Fd(HeldFd::new(some_fd(), &FdCount::default())),
                    2 => Arg::Array(vec![3; rng.below(9)]),
                    _ => Arg::Word(if rng.below(2) == 0 {
                        rng.word()
                    } else {
                        *rng.pick(&ids).unwrap()
                    }),
                })
                .collect();
            let _ = raw.send(id, rng.below(12) as u16, &body);
            let _ = raw.flush();
            if let Err(end) = world.app.read_down() {
                ended = Some(end);
                break;
            }
            let _ = world.app.up.as_mut().unwrap().flush();
            world.app.effects.clear();
            world.app.check();
        }
        // Whatever it was, what Poise got is still well-formed up to the last message.
        let _ = world.app.up.as_mut().unwrap().flush();
        world.server.pump();
        assert!(matches!(ended, None | Some(End::Fault(_))), "{ended:?}");
    }
}

#[test]
fn garbage_from_poise_does_not_panic() {
    for seed in rounds(400) {
        println!("seed {seed}");
        let mut rng = Rng::new(seed);
        let mut world = World::new();
        for _ in 0..3 {
            world.turn();
        }
        for _ in 0..20 {
            random_request(&mut world.client, &mut rng);
        }
        world.turn();
        for _ in 0..200 {
            let ids: Vec<u32> = world.server.objects.keys().copied().collect();
            let args: Vec<Arg> = (0..rng.below(5))
                .map(|_| Arg::Word(*rng.pick(&ids).unwrap_or(&0) + rng.below(2) as u32))
                .collect();
            let id = *rng.pick(&ids).unwrap();
            let _ = world.server.conn.send(id, rng.below(8) as u16, &args);
            let _ = world.server.conn.flush();
            if world.app.read_up().is_err() {
                break;
            }
            world.app.effects.clear();
        }
        world.app.detach();
        world.app.check();
    }
}
