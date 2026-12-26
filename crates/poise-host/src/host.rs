//! The process: accepts apps, runs Poise, and moves the apps to the next Poise when one ends.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::app::{App, Effect, End};
use crate::control::{
    ClientInfo, FromHost, FromPoise, Hello, Lock, MAX_FRAME, PROTOCOL, Sandbox, SeatInfo, Welcome,
    Xwayland,
};
use crate::ipc::{self, Relay};
use crate::seat::{self, LibSeat, Seat, Tell};
use crate::sys::{self, Signals, log};
use crate::table::Table;
use crate::wire::{Conn, FdCount, HeldFd, Link};
use crate::x11::{QUICK_EXIT, XDisplay, restart_backoff, satellite_command};

/// Serials that Poise may have used since it last told.
const SERIAL_MARGIN: u32 = 10_000;
/// An app whose connection Poise closed waits this long, to see whether Poise itself is gone. Then
/// Poise must answer a ping: one that ends closes its apps first and may take seconds until it is
/// gone (a busy machine, a slow GPU driver), and those apps belong to the next Poise.
const GRACE: Duration = Duration::from_millis(500);
/// How long a restarted Poise may take until it is ready, and the apps until they are moved.
const START_LIMIT: Duration = Duration::from_secs(60);
const MOVE_LIMIT: Duration = Duration::from_secs(15);
const PING_EVERY: Duration = Duration::from_secs(5);
/// How long a Poise that was asked to stop may take.
const STOP_LIMIT: Duration = Duration::from_secs(3);
/// Failed starts in a row of one build.
const MAX_FAILURES: u32 = 4;
const MAX_APPS: usize = 2_000;
const MAX_LISTENERS: usize = 256;
const MAX_ADMINS: usize = 16;

/// Exit codes, see the usage text in `cli.rs`.
const CRASHED: i32 = 1;
const NEVER_WORKED: i32 = 3;

#[derive(Debug, Clone)]
pub struct Options {
    /// Name in `$XDG_RUNTIME_DIR` or a path; `None` takes the first free `wayland-<n>`.
    pub socket: Option<String>,
    /// Socket for `poise-host ctl`; `None` puts it beside the Wayland socket.
    pub admin: Option<PathBuf>,
    /// Restart Poise when it does not answer for this long. Zero turns that off.
    pub hang_limit: Duration,
    /// How long a new build may take until it is ready: the old one is better than a long wait.
    pub switch_limit: Duration,
    /// How long the first Poise may take until it is ready, before the host gives up: whoever
    /// started it can try without a host.
    pub start_limit: Duration,
    /// A build that runs this long after it was ready is good.
    pub probation: Duration,
    /// The command that runs Poise. `--host-fd <n>` is added.
    pub command: Vec<String>,
    /// Own the libseat session and hand its devices to Poise (`poise --drm`).
    pub seat: bool,
    /// Which devices the seat may open.
    pub seat_rules: seat::Rules,
}

struct Listener {
    sock: UnixListener,
    sandbox: Option<Sandbox>,
    /// When its other end closes, the listener goes away.
    close: Option<OwnedFd>,
    paused_until: Option<Instant>,
    closed: bool,
}

struct Poise {
    pid: i32,
    /// `pid` may belong to another program by now.
    reaped: bool,
    conn: Conn,
    started: Instant,
    /// Its hello was accepted.
    welcomed: bool,
    ready: Option<Instant>,
    /// Apps that are being moved to it.
    moving: BTreeSet<u64>,
    settled: bool,
    ping: u64,
    ping_sent: Option<Instant>,
    pong: Instant,
    /// When the last ping that it answered was sent: it was not ending then.
    alive: Option<Instant>,
    /// Format of the snapshots it reads and writes.
    snapshot_format: u32,
    quit: bool,
    /// Where it listens for the clients of `SWAYSOCK`.
    ipc: Option<PathBuf>,
    /// Asked to stop; killed at this time.
    stopping: Option<Instant>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Build {
    /// What runs: the program with links and `PATH` followed when the build was chosen, so a
    /// restart after a crash runs the same build even when the file it was named by has changed.
    pub command: Vec<String>,
    /// The command as it was given. A switch without a command looks it up again, so that it
    /// starts what a stable path such as `~/.nix-profile/bin/poise` names now (after
    /// `nix profile upgrade`), not the store path the session started with.
    pub given: Vec<String>,
}

impl Build {
    fn new(given: &[String]) -> Self {
        Self {
            command: resolve(given),
            given: given.to_vec(),
        }
    }
}

/// A switch that was asked for.
struct Switch {
    /// Goes back to this if the new build fails.
    from: Build,
    /// Who waits for the result.
    admin: Option<u64>,
}

struct X11 {
    display: XDisplay,
    wake: Vec<UnixListener>,
    satellite: PathBuf,
    pid: Option<i32>,
    started: Instant,
    failures: u32,
    start_after: Option<Instant>,
}

pub struct Host {
    options: Options,
    signals: Signals,
    child_files: libc::rlimit,
    max_held: usize,
    started: Instant,
    display_name: String,
    listeners: Vec<Listener>,
    admin_listener: UnixListener,
    admins: BTreeMap<u64, Conn>,
    cleanup: Vec<PathBuf>,
    _lock: Option<File>,
    table: Option<Rc<Table>>,
    apps: BTreeMap<u64, App>,
    /// Apps whose connection Poise closed.
    lost: HashMap<u64, Instant>,
    last_id: u64,
    poise: Option<Poise>,
    generation: u32,
    /// The last Poise ended because it was asked to ([`Welcome::after_switch`]).
    after_switch: bool,
    /// A Poise of this session got as far as running the startup commands.
    was_ready: bool,
    /// A Poise of this session has run for as long as the probation.
    was_good: bool,
    restart_at: Option<Instant>,
    current: Build,
    previous: Option<Build>,
    switch: Option<Switch>,
    failures: u32,
    /// By format, so that an older Poise still finds its own after a newer one ran.
    snapshots: BTreeMap<u32, Value>,
    serial: u32,
    locked: bool,
    ipc: Option<Relay>,
    x11: Option<X11>,
    x11_tried: bool,
    /// How long the last move took, from the end of the old Poise.
    gone_at: Option<Instant>,
    last_move: Option<Duration>,
    exit: Option<i32>,
    seat: Option<Seat>,
    /// libseat's descriptor, to poll.
    seat_fd: Option<RawFd>,
}

/// What became readable or writable.
#[derive(Debug, Clone, Copy)]
enum Source {
    Signals,
    Listener(usize),
    ListenerClose(usize),
    AdminListener,
    Admin(u64),
    Poise,
    Seat,
    AppDown(u64),
    AppUp(u64),
    Ipc(ipc::Source),
    X11,
}

impl Host {
    /// # Errors
    /// No socket could be created.
    pub fn new(options: Options) -> io::Result<Self> {
        if options.command.is_empty() {
            return Err(io::Error::other("no command to run Poise"));
        }
        let signals = Signals::new()?;
        let (child_files, files) = sys::raise_file_limit();
        let mut seat = if options.seat {
            let seat = Seat::new(Box::new(LibSeat::open()?), options.seat_rules.clone());
            log(&format!(
                "seat {} ({})",
                seat.name(),
                if seat.active() {
                    "active"
                } else {
                    "not active yet"
                }
            ));
            Some(seat)
        } else {
            None
        };
        let seat_fd = seat.as_mut().and_then(Seat::poll_fd);
        let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
        let (sock, display_name, path, lock) = bind_wayland(options.socket.as_deref(), runtime)?;
        let admin_path = options
            .admin
            .clone()
            .unwrap_or_else(|| path.with_extension("host"));
        let admin_listener = bind(&admin_path)?;
        fs::set_permissions(&admin_path, fs::Permissions::from_mode(0o600))?;
        let current = Build::new(&options.command);
        let mut cleanup = vec![path.clone(), admin_path];
        if lock.is_some() {
            cleanup.push(lock_path(&path));
        }
        Ok(Self {
            signals,
            child_files,
            // Leave room for all apps when one of them is broken.
            max_held: usize::try_from(files / 8).unwrap_or(1024).clamp(64, 16_384),
            started: Instant::now(),
            display_name,
            listeners: vec![Listener {
                sock,
                sandbox: None,
                close: None,
                paused_until: None,
                closed: false,
            }],
            admin_listener,
            admins: BTreeMap::new(),
            cleanup,
            _lock: lock,
            table: None,
            apps: BTreeMap::new(),
            lost: HashMap::new(),
            last_id: 0,
            poise: None,
            generation: 0,
            after_switch: false,
            was_ready: false,
            was_good: false,
            restart_at: Some(Instant::now()),
            current,
            previous: None,
            switch: None,
            failures: 0,
            snapshots: BTreeMap::new(),
            serial: 0,
            locked: false,
            ipc: None,
            x11: None,
            x11_tried: false,
            gone_at: None,
            last_move: None,
            exit: None,
            seat,
            seat_fd,
            options,
        })
    }

    /// Value of `WAYLAND_DISPLAY` for apps.
    #[must_use]
    pub fn display_name(&self) -> &str {
        &self.display_name
    }

    /// Run until the session ends. Returns the exit code.
    pub fn run(&mut self) -> i32 {
        let mut panics = 0;
        while self.exit.is_none() {
            // A bug must not close every app. Each app is also guarded on its own (`with_app`).
            if catch_unwind(AssertUnwindSafe(|| self.turn())).is_err() {
                panics += 1;
                log("internal error; the session goes on");
                if panics > 20 {
                    self.exit = Some(70);
                }
            }
        }
        self.shut_down();
        self.exit.unwrap_or(0)
    }

    fn turn(&mut self) {
        let (mut fds, sources) = self.sources();
        let now = Instant::now();
        let timeout = self.deadline().map(|d| d.saturating_duration_since(now));
        sys::poll(&mut fds, timeout);
        let ready: Vec<(i16, Source)> = fds
            .iter()
            .map(|p| p.revents)
            .zip(sources)
            .filter(|(e, _)| *e != 0)
            .collect();
        // What Poise sent to apps first: relaying an app's requests can take a while, and Poise
        // closes an app whose events nobody reads.
        let (up, rest): (Vec<_>, Vec<_>) = ready
            .into_iter()
            .partition(|(_, s)| matches!(s, Source::AppUp(_)));
        for (events, source) in up.into_iter().chain(rest) {
            self.handle(source, events);
        }
        self.reap();
        self.timers();
        self.flush();
    }

    fn sources(&self) -> (Vec<libc::pollfd>, Vec<Source>) {
        let mut fds = Vec::with_capacity(8 + self.apps.len() * 2);
        let mut sources = Vec::with_capacity(fds.capacity());
        let mut add = |fd: RawFd, events: i16, source: Source| {
            fds.push(libc::pollfd {
                fd,
                events,
                revents: 0,
            });
            sources.push(source);
        };
        let io = |read: bool, write: bool| {
            (if read { libc::POLLIN } else { 0 }) | (if write { libc::POLLOUT } else { 0 })
        };
        add(self.signals.raw_fd(), libc::POLLIN, Source::Signals);
        for (i, l) in self.listeners.iter().enumerate() {
            if l.paused_until.is_none() && self.apps.len() < MAX_APPS {
                add(l.sock.as_raw_fd(), libc::POLLIN, Source::Listener(i));
            }
            if let Some(fd) = &l.close {
                add(fd.as_raw_fd(), 0, Source::ListenerClose(i));
            }
        }
        add(
            self.admin_listener.as_raw_fd(),
            libc::POLLIN,
            Source::AdminListener,
        );
        for (id, conn) in &self.admins {
            add(
                conn.raw_fd(),
                io(true, conn.queued() > 0),
                Source::Admin(*id),
            );
        }
        if let Some(p) = &self.poise {
            add(
                p.conn.raw_fd(),
                io(true, p.conn.queued() > 0),
                Source::Poise,
            );
        }
        if let Some(fd) = self.seat_fd {
            add(fd, libc::POLLIN, Source::Seat);
        }
        for (id, app) in &self.apps {
            let lost = self.lost.contains_key(id);
            let down = io(!lost && app.wants_down(), app.down.queued() > 0);
            add(app.down.raw_fd(), down, Source::AppDown(*id));
            if let Some(up) = app.up.as_ref().filter(|_| !lost) {
                let events = io(app.wants_up(), up.queued() > 0);
                if events != 0 {
                    add(up.raw_fd(), events, Source::AppUp(*id));
                }
            }
        }
        if let Some(relay) = &self.ipc {
            relay.sources(|fd, events, source| add(fd, events, Source::Ipc(source)));
        }
        if let Some(x) = &self.x11
            && x.pid.is_none()
            && x.start_after.is_none()
        {
            for l in &x.wake {
                add(l.as_raw_fd(), libc::POLLIN, Source::X11);
            }
        }
        (fds, sources)
    }

    fn handle(&mut self, source: Source, events: i16) {
        let readable = events & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0;
        let hung_up = events & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0;
        match source {
            Source::Signals => {
                if self.signals.stop_requested() {
                    log("asked to stop");
                    self.exit = Some(0);
                }
            }
            Source::Listener(i) => self.accept(i),
            Source::ListenerClose(i) => {
                // Indices shift, so mark it and remove it in `timers`.
                if let Some(l) = self.listeners.get_mut(i) {
                    l.closed = true;
                }
            }
            Source::AdminListener => self.accept_admin(),
            Source::Admin(id) => self.read_admin(id),
            Source::Poise => {
                if readable {
                    self.read_poise();
                }
            }
            Source::AppDown(id) => {
                let wants = self.apps.get(&id).is_some_and(App::wants_down);
                if readable && wants && !self.lost.contains_key(&id) {
                    self.with_app(id, App::read_down);
                } else if hung_up {
                    self.remove_app(id, &End::Left);
                }
            }
            Source::AppUp(id) => {
                if readable {
                    self.with_app(id, App::read_up);
                }
            }
            Source::Ipc(source) => {
                if let Some(relay) = &mut self.ipc {
                    relay.handle(source, events);
                }
            }
            Source::X11 => self.start_satellite(),
            Source::Seat => self.seat_events(),
        }
    }

    // ---- Apps ---------------------------------------------------------------------------------

    fn now_ms(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    fn accept(&mut self, i: usize) {
        let Some(l) = self.listeners.get_mut(i) else {
            return;
        };
        let sandbox = l.sandbox.clone();
        let sock = match l.sock.accept() {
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
                    log(&format!("cannot accept an app: {e}"));
                    l.paused_until = Some(Instant::now() + Duration::from_secs(1));
                }
                return;
            }
        };
        self.add_app(sock, sandbox);
    }

    fn add_app(&mut self, sock: UnixStream, sandbox: Option<Sandbox>) {
        let Ok(peer) = sys::peer(&sock) else { return };
        let satellite = self.x11.as_ref().and_then(|x| x.pid);
        self.last_id += 1;
        let id = self.last_id;
        let info = ClientInfo {
            id,
            pid: peer.pid,
            uid: peer.uid,
            gid: peer.gid,
            xwayland: sandbox.is_none() && satellite == Some(peer.pid),
            sandbox,
            replay: false,
            lock: false,
        };
        // Without a Poise there is no table yet; every app starts with the core one.
        let table = self
            .table
            .clone()
            .or_else(|| Table::new(Vec::new()).ok().map(Rc::new));
        let Some(table) = table else { return };
        match App::new(info, sock, table, self.max_held) {
            Ok(app) => {
                self.apps.insert(id, app);
                if self.poise.as_ref().is_some_and(|p| p.welcomed) {
                    self.connect_app(id);
                }
            }
            Err(e) => log(&format!("cannot add an app: {e}")),
        }
    }

    /// Give an app a connection to the running Poise.
    fn connect_app(&mut self, id: u64) {
        let Some(table) = self.table.clone() else {
            return;
        };
        let (Some(app), Some(poise)) = (self.apps.get_mut(&id), self.poise.as_mut()) else {
            return;
        };
        let pair = UnixStream::pair();
        let attached = pair.and_then(|(ours, theirs)| {
            catch_unwind(AssertUnwindSafe(|| app.attach(ours, &table)))
                .unwrap_or_else(|_| Err(io::Error::other("internal error")))?;
            Ok(theirs)
        });
        match attached {
            Ok(theirs) => {
                let mut info = app.info.clone();
                info.replay = !app.is_live();
                info.lock = info.replay && app.wants_lock();
                if info.replay {
                    poise.moving.insert(id);
                }
                let fd = HeldFd::new(theirs.into(), &FdCount::default());
                send(&mut poise.conn, &FromHost::Client(info), vec![fd]);
            }
            Err(e) => self.remove_app(id, &End::Upstream(e.to_string())),
        }
    }

    /// Run `f` on an app, and then do what it asks for. An error or a panic disconnects only it.
    fn with_app(&mut self, id: u64, f: impl FnOnce(&mut App) -> Result<(), End>) {
        let now_ms = self.now_ms() as u32;
        let Some(app) = self.apps.get_mut(&id) else {
            return;
        };
        app.now_ms = now_ms;
        let result = catch_unwind(AssertUnwindSafe(|| f(app)))
            .unwrap_or_else(|_| Err(End::Fault("internal error".into())));
        let effects = std::mem::take(&mut app.effects);
        for effect in effects {
            self.apply(id, effect);
        }
        match result {
            Ok(()) => {}
            Err(End::Upstream(why)) if why == "connection closed" => self.upstream_closed(id),
            Err(end) => self.remove_app(id, &end),
        }
    }

    fn upstream_closed(&mut self, id: u64) {
        if self.poise.as_ref().is_some_and(|p| p.conn.hung_up()) {
            self.poise_gone();
        } else {
            self.lost.entry(id).or_insert_with(Instant::now);
        }
    }

    fn apply(&mut self, id: u64, effect: Effect) {
        match effect {
            Effect::Listen {
                sandbox,
                listen,
                close,
            } => {
                let sock = UnixListener::from(listen);
                if self.listeners.len() < MAX_LISTENERS && sock.set_nonblocking(true).is_ok() {
                    self.listeners.push(Listener {
                        sock,
                        sandbox: Some(sandbox),
                        close: Some(close),
                        paused_until: None,
                        closed: false,
                    });
                }
            }
            Effect::Locked => self.locked = true,
            Effect::Unlocked => self.locked = false,
            Effect::Surfaces(ids) => {
                if let Some(p) = &mut self.poise {
                    send(&mut p.conn, &FromHost::Surfaces { client: id, ids }, vec![]);
                }
            }
            Effect::Replayed => self.moved(id),
            Effect::Log(text) => log(&text),
        }
    }

    /// An app has arrived at the new Poise, or will not.
    fn moved(&mut self, id: u64) {
        let Some(p) = &mut self.poise else { return };
        if p.moving.remove(&id) {
            send(&mut p.conn, &FromHost::Replayed { client: id }, vec![]);
            self.check_settled();
        }
    }

    fn check_settled(&mut self) {
        let Some(p) = &mut self.poise else { return };
        if p.settled || !p.welcomed || !p.moving.is_empty() {
            return;
        }
        p.settled = true;
        send(&mut p.conn, &FromHost::Settled, vec![]);
        if let Some(gone) = self.gone_at.take() {
            let took = gone.elapsed();
            self.last_move = Some(took);
            log(&format!(
                "{} apps moved to the new Poise, {} ms after the old one ended",
                self.apps.len(),
                took.as_millis()
            ));
        }
        self.connect_ipc();
    }

    // ---- SWAYSOCK -----------------------------------------------------------------------------

    /// Poise takes IPC at `listens`; its clients come to `path`, which the host has.
    fn ipc_socket(&mut self, path: PathBuf, listens: PathBuf) {
        let ready = match &mut self.ipc {
            Some(relay) if relay.path() == path => relay.claim(),
            _ => Relay::new(path.clone()).map(|relay| self.ipc = Some(relay)),
        };
        if let Err(e) = ready {
            log(&format!("cannot listen on {}: {e}", path.display()));
        }
        if !self.cleanup.contains(&listens) {
            self.cleanup.push(listens.clone());
        }
        if let Some(p) = &mut self.poise {
            p.ipc = Some(listens);
        }
    }

    /// Give the IPC clients to Poise once it runs and the windows are back: before that, events
    /// would tell of every window that returns.
    fn connect_ipc(&mut self) {
        let Some(p) = self
            .poise
            .as_ref()
            .filter(|p| p.ready.is_some() && p.settled)
        else {
            return;
        };
        match (&p.ipc, &mut self.ipc) {
            (Some(path), Some(relay)) if !relay.attached() => relay.poise_listens(path),
            // This Poise does not know the relay and has taken the path itself.
            (None, relay) => *relay = None,
            _ => {}
        }
    }

    fn remove_app(&mut self, id: u64, end: &End) {
        let Some(mut app) = self.apps.remove(&id) else {
            return;
        };
        self.lost.remove(&id);
        let _ = app.down.flush();
        let why = match end {
            End::Left => None,
            End::Fault(why) => Some(why),
            End::Upstream(why) => Some(why),
        };
        if let Some(why) = why {
            log(&format!(
                "app {id} (pid {}) disconnected: {why}",
                app.info.pid
            ));
        }
        drop(app);
        self.moved(id);
    }

    // ---- Poise --------------------------------------------------------------------------------

    fn start_poise(&mut self) {
        self.restart_at = None;
        let spawned = self.spawn();
        match spawned {
            Ok(poise) => {
                log(&format!(
                    "started {} (pid {})",
                    self.current.command.join(" "),
                    poise.pid
                ));
                self.poise = Some(poise);
            }
            Err(e) => {
                log(&format!("cannot start {}: {e}", self.current.command[0]));
                self.poise_failed();
            }
        }
    }

    fn spawn(&self) -> io::Result<Poise> {
        let (ours, theirs) = UnixStream::pair()?;
        let mut cmd = Command::new(&self.current.command[0]);
        cmd.args(&self.current.command[1..])
            .arg("--host-fd")
            .arg(theirs.as_raw_fd().to_string());
        sys::prepare_child(&mut cmd, self.child_files, Some(theirs.as_raw_fd()));
        let child = cmd.spawn()?;
        let now = Instant::now();
        Ok(Poise {
            pid: i32::try_from(child.id()).unwrap_or(0),
            reaped: false,
            conn: Conn::new(ours, FdCount::default())?,
            started: now,
            welcomed: false,
            ready: None,
            moving: BTreeSet::new(),
            settled: false,
            ping: 0,
            ping_sent: None,
            alive: None,
            pong: now,
            snapshot_format: 0,
            quit: false,
            ipc: None,
            stopping: None,
        })
    }

    fn read_poise(&mut self) {
        let Some(p) = &mut self.poise else { return };
        let link = p.conn.read();
        self.poise_frames();
        if link == Link::Closed {
            self.poise_gone();
        }
    }

    fn poise_frames(&mut self) {
        loop {
            let Some(p) = &mut self.poise else { return };
            match p.conn.next_frame(MAX_FRAME) {
                Ok(None) => return,
                Ok(Some(frame)) => match serde_json::from_slice(&frame) {
                    Ok(message) => self.on_message(message),
                    Err(e) => log(&format!("cannot read a message from Poise: {e}")),
                },
                Err(e) => {
                    log(&format!("bad frame from Poise: {e}"));
                    self.kill_poise();
                    return;
                }
            }
        }
    }

    fn on_message(&mut self, message: FromPoise) {
        let Some(p) = &mut self.poise else { return };
        let seat_message = matches!(
            message,
            FromPoise::OpenDevice { .. }
                | FromPoise::CloseDevice { .. }
                | FromPoise::SwitchVt { .. }
                | FromPoise::Paused
                | FromPoise::TestSession { .. }
        );
        if seat_message && !p.welcomed {
            log("Poise used the seat before saying hello; ignored");
            return;
        }
        match message {
            FromPoise::Hello(hello) => self.hello(hello),
            FromPoise::Ready => {
                self.was_ready = true;
                p.ready = p.ready.or_else(|| Some(Instant::now()));
                self.connect_ipc();
            }
            FromPoise::Serial { serial } => self.serial = serial,
            FromPoise::Snapshot { data } => {
                // Before that, windows are missing in it.
                if p.settled {
                    let format = p.snapshot_format;
                    self.snapshots.insert(format, data);
                    for app in self.apps.values_mut() {
                        app.snapshot_taken(format);
                    }
                }
            }
            FromPoise::Locked { locked } => self.locked = locked,
            FromPoise::Pong { id } => {
                if id == p.ping {
                    p.pong = Instant::now();
                    p.alive = p.ping_sent;
                    p.ping_sent = None;
                }
            }
            FromPoise::Quit => p.quit = true,
            FromPoise::OpenDevice { id, path } => self.open_device(id, path),
            FromPoise::CloseDevice { path, gone } => {
                if let Some(seat) = &mut self.seat {
                    seat.close(&path, gone);
                }
            }
            FromPoise::SwitchVt { vt } => {
                if let Some(Err(e)) = self.seat.as_mut().map(|s| s.switch_vt(vt)) {
                    log(&format!("cannot switch to VT {vt}: {e}"));
                }
            }
            FromPoise::IpcSocket { path, listens } => {
                self.ipc_socket(path.into(), listens.into());
            }
            FromPoise::Paused => {
                if let Some(seat) = &mut self.seat {
                    seat.poise_paused();
                }
            }
            FromPoise::TestSession { active } => {
                if let Some(Err(e)) = self.seat.as_mut().map(|s| s.simulate(active)) {
                    log(&format!("test session switch refused: {e}"));
                }
            }
            FromPoise::Unknown => {}
        }
    }

    // ---- Seat ---------------------------------------------------------------------------------

    fn open_device(&mut self, id: u64, path: String) {
        let opened = match &mut self.seat {
            Some(seat) => seat.open(&path),
            None => Err("the host does not own the seat (start it with --seat)".into()),
        };
        let Some(p) = &mut self.poise else { return };
        match opened {
            Ok(fd) => {
                let held = HeldFd::new(fd, &FdCount::default());
                let reply = FromHost::DeviceOpened {
                    id,
                    path,
                    error: None,
                };
                send(&mut p.conn, &reply, vec![held]);
            }
            Err(error) => {
                log(&format!("refused to open {path} for Poise: {error}"));
                let reply = FromHost::DeviceOpened {
                    id,
                    path,
                    error: Some(error),
                };
                send(&mut p.conn, &reply, vec![]);
            }
        }
    }

    fn seat_events(&mut self) {
        let welcomed = self.poise.as_ref().is_some_and(|p| p.welcomed);
        let Some(seat) = &mut self.seat else { return };
        let tells = seat.dispatch(welcomed, Instant::now());
        for tell in tells {
            log(match tell {
                Tell::Pause => "the session goes away; Poise lets go of the devices",
                Tell::Activate => "the session is back",
            });
            if let Some(p) = self.poise.as_mut().filter(|p| p.welcomed) {
                let message = match tell {
                    Tell::Pause => FromHost::Pause,
                    Tell::Activate => FromHost::Activate,
                };
                send(&mut p.conn, &message, vec![]);
            }
        }
    }

    /// Poise ended while a lock was asked for and not yet shown: the frame on the screen may show
    /// the desktop until the next Poise draws, which can take seconds. Take the planes off.
    /// `pid` was just killed: a flip it had already in the kernel must not land after ours.
    fn blank_for_lock(&self, pid: libc::pid_t) {
        if self.lock_state() != Lock::Pending {
            return;
        }
        // While pausing the host still holds the devices; only once paused they are gone.
        let Some(seat) = self.seat.as_ref().filter(|s| s.holds_devices()) else {
            return;
        };
        sys::wait_dead(pid, Duration::from_millis(500));
        for (path, fd) in seat.cards() {
            // SAFETY: the seat keeps `fd` open while it is borrowed here.
            let fd = unsafe { std::os::fd::BorrowedFd::borrow_raw(fd) };
            match crate::kms::planes_off(fd) {
                Ok(dark) if dark.crtcs_off > 0 => log(&format!(
                    "lock pending at the end of Poise: {} planes and {} screens of {} off (the driver refused the planes alone)",
                    dark.planes,
                    dark.crtcs_off,
                    path.display()
                )),
                Ok(dark) => log(&format!(
                    "lock pending at the end of Poise: {} planes of {} off",
                    dark.planes,
                    path.display()
                )),
                Err(e) => log(&format!(
                    "lock pending at the end of Poise: cannot take the planes of {} off: {e}",
                    path.display()
                )),
            }
        }
    }

    /// Poise may run: without a seat always, with one while the session has the devices.
    fn seat_active(&self) -> bool {
        self.seat.as_ref().is_none_or(Seat::active)
    }

    fn lock_state(&self) -> Lock {
        if self.locked {
            Lock::Locked
        } else if self.apps.values().any(App::wants_lock) {
            Lock::Pending
        } else {
            Lock::Unlocked
        }
    }

    fn hello(&mut self, hello: Hello) {
        if self.poise.as_ref().is_none_or(|p| p.welcomed) {
            return;
        }
        let table = if hello.protocol == PROTOCOL {
            Table::new(hello.interfaces)
        } else {
            Err(format!(
                "host speaks version {PROTOCOL}, Poise {}; log in again to update the host",
                hello.protocol
            ))
        };
        let table = match table {
            Ok(mut table) => {
                if let Some(old) = &self.table {
                    table.keep_from(old);
                }
                Rc::new(table)
            }
            Err(reason) => {
                log(&format!("refused Poise {}: {reason}", hello.version));
                if let Some(p) = &mut self.poise {
                    send(&mut p.conn, &FromHost::Refused { reason }, vec![]);
                    let _ = p.conn.flush();
                }
                self.kill_poise();
                return;
            }
        };
        self.table = Some(table);
        self.prepare_x11(&hello.xwayland);
        self.generation += 1;
        let welcome = Welcome {
            protocol: PROTOCOL,
            generation: self.generation,
            first: !self.was_ready,
            after_switch: self.after_switch,
            wayland_display: self.display_name.clone(),
            serial: self.serial.wrapping_add(SERIAL_MARGIN),
            uptime_ms: self.now_ms(),
            lock: self.lock_state(),
            snapshot: self.snapshots.get(&hello.snapshot_format).cloned(),
            x_display: self.x11.as_ref().map(|x| x.display.name()),
            seat: self.seat.as_ref().map(|s| SeatInfo {
                name: s.name().to_owned(),
                active: s.active(),
            }),
            relays_ipc: true,
        };
        // A second crash before the next report must not go back.
        self.serial = welcome.serial;
        let Some(p) = &mut self.poise else { return };
        p.welcomed = true;
        p.snapshot_format = hello.snapshot_format;
        send(&mut p.conn, &FromHost::Welcome(welcome), vec![]);
        let format = hello.snapshot_format;
        let ids: Vec<u64> = self.apps.keys().copied().collect();
        for id in ids {
            if let Some(app) = self.apps.get_mut(&id) {
                app.use_snapshot(format);
            }
            self.connect_app(id);
        }
        self.check_settled();
        if hello.xwayland.force {
            self.start_satellite();
        }
    }

    fn kill_poise(&self) {
        if let Some(p) = self.poise.as_ref().filter(|p| !p.reaped) {
            sys::kill(p.pid, libc::SIGKILL);
        }
    }

    /// Poise has ended, or its end of the control socket has.
    fn poise_gone(&mut self) {
        // Its last words are still in the sockets, among them the last snapshot.
        while let Some(p) = &mut self.poise {
            let link = p.conn.read();
            self.poise_frames();
            if link == Link::Closed || !self.poise.as_ref().is_some_and(|p| p.conn.hung_up()) {
                break;
            }
        }
        self.kill_poise();
        let Some(p) = self.poise.take() else { return };
        self.after_switch = p.stopping.is_some();
        // Before the seat lets go: while it is pausing the host still holds the cards.
        self.blank_for_lock(p.pid);
        if let Some(seat) = &mut self.seat {
            seat.poise_gone();
        }
        if let Some(relay) = &mut self.ipc {
            relay.poise_gone();
        }
        self.gone_at = Some(Instant::now());
        self.lost.clear();
        let now_ms = self.now_ms() as u32;
        // Below the first serial of the next Poise.
        let serial = self.serial.wrapping_add(SERIAL_MARGIN - 1);
        let mut failed = Vec::new();
        for (id, app) in &mut self.apps {
            app.now_ms = now_ms;
            app.serial = serial;
            let result = catch_unwind(AssertUnwindSafe(|| {
                let last = loop {
                    match app.read_up() {
                        Ok(()) if app.up.as_ref().is_some_and(Conn::hung_up) => {}
                        other => break other,
                    }
                };
                app.detach();
                match last {
                    Err(end @ End::Fault(_)) => Err(end),
                    _ => Ok(()),
                }
            }));
            match result {
                Ok(Ok(())) => {}
                Ok(Err(end)) => failed.push((*id, end)),
                Err(_) => failed.push((*id, End::Fault("internal error".into()))),
            }
        }
        let effects: Vec<(u64, Vec<Effect>)> = self
            .apps
            .iter_mut()
            .map(|(id, app)| (*id, std::mem::take(&mut app.effects)))
            .collect();
        for (id, effects) in effects {
            for effect in effects {
                self.apply(id, effect);
            }
        }
        for (id, end) in failed {
            self.remove_app(id, &end);
        }
        let good = p
            .ready
            .is_some_and(|r| r.elapsed() >= self.options.probation)
            && p.settled;
        self.was_good |= good;
        if p.quit {
            log("Poise ended the session");
            self.exit = Some(0);
            return;
        }
        if p.stopping.is_some() || !self.seat_active() {
            // Asked for, or the session went away under it: not a failure. While the session is
            // away the next one starts when it comes back.
            self.restart_at = Some(Instant::now());
            return;
        }
        log(&format!(
            "Poise (pid {}) ended after {:.1} s",
            p.pid,
            p.started.elapsed().as_secs_f32()
        ));
        if good {
            self.failures = 0;
            self.restart_at = Some(Instant::now());
        } else {
            self.poise_failed();
        }
    }

    /// The current build did not get as far as running well.
    fn poise_failed(&mut self) {
        self.after_switch = false;
        if let Some(switch) = self.switch.take() {
            log("the new build failed; going back to the old one");
            let failed = std::mem::replace(&mut self.current, switch.from);
            self.failures = 0;
            self.restart_at = Some(Instant::now());
            self.answer(
                switch.admin,
                &json!({"ok": false, "fell_back": true, "failed": failed.command}),
            );
            return;
        }
        self.failures += 1;
        if self.failures >= MAX_FAILURES {
            let Some(previous) = self.previous.take() else {
                log("Poise does not start; ending the session");
                self.exit = Some(if self.was_good { CRASHED } else { NEVER_WORKED });
                return;
            };
            log("Poise does not start; trying the build before it");
            self.current = previous;
            self.failures = 0;
        }
        let wait = [0, 200, 1000, 2000][self.failures.min(3) as usize];
        self.restart_at = Some(Instant::now() + Duration::from_millis(wait));
    }

    fn reap(&mut self) {
        for (pid, status) in sys::reap() {
            if self.poise.as_ref().is_some_and(|p| p.pid == pid) {
                log(&format!("Poise: {}", sys::describe(status)));
                if let Some(p) = &mut self.poise {
                    p.reaped = true;
                }
                self.poise_gone();
            }
            let Some(x) = self.x11.as_mut().filter(|x| x.pid == Some(pid)) else {
                continue;
            };
            x.pid = None;
            let quick = x.started.elapsed() < QUICK_EXIT;
            x.failures = if quick { x.failures + 1 } else { 0 };
            x.start_after = quick.then(|| Instant::now() + restart_backoff(x.failures));
            log(&format!("xwayland-satellite: {}", sys::describe(status)));
        }
    }

    // ---- Time ---------------------------------------------------------------------------------

    /// When something must happen without an event.
    fn deadline(&self) -> Option<Instant> {
        let mut times: Vec<Instant> = self.lost.values().map(|t| *t + GRACE).collect();
        times.extend(self.ipc.as_ref().into_iter().flat_map(Relay::lost_until));
        if self.poise.as_ref().is_some_and(|p| p.ping_sent.is_some()) {
            // What is overdue waits for the answer.
            let now = Instant::now();
            times.retain(|t| *t > now);
        }
        times.extend(self.restart_at);
        times.extend(self.x11.as_ref().and_then(|x| x.start_after));
        times.extend(self.listeners.iter().filter_map(|l| l.paused_until));
        times.extend(self.ipc.as_ref().and_then(Relay::deadline));
        if let Some(seat) = &self.seat {
            times.extend(seat.deadline());
            if seat.has_simulated() {
                times.push(Instant::now());
            }
        }
        if let Some(p) = &self.poise {
            times.extend(p.stopping);
            times.extend(self.start_deadline(p));
            times.extend(self.probation_end(p));
            if !self.options.hang_limit.is_zero() && p.ready.is_some() {
                times.push(match p.ping_sent {
                    Some(t) => p.ready.map_or(t, |r| r.max(t)) + self.options.hang_limit,
                    None => p.pong + self.ping_interval(),
                });
            }
        }
        times.into_iter().min()
    }

    const fn on_probation(&self) -> bool {
        self.switch.is_some() || self.failures > 0
    }

    /// When a build that is on probation counts as good.
    fn probation_end(&self, p: &Poise) -> Option<Instant> {
        let counts = self.on_probation() && p.settled && p.stopping.is_none();
        p.ready
            .filter(|_| counts)
            .map(|r| r + self.options.probation)
    }

    /// When Poise must be ready and have all apps.
    fn start_deadline(&self, p: &Poise) -> Option<Instant> {
        if !self.seat_active() {
            // Nothing can be shown while the session is away.
            return None;
        }
        match p.ready {
            None => {
                let limit = if self.switch.is_some() {
                    self.options.switch_limit
                } else if self.was_ready {
                    START_LIMIT
                } else {
                    self.options.start_limit
                };
                Some(p.started + limit)
            }
            Some(ready) => (!p.settled).then_some(ready + MOVE_LIMIT),
        }
    }

    fn ping_interval(&self) -> Duration {
        PING_EVERY.min(self.options.hang_limit / 2)
    }

    fn timers(&mut self) {
        let now = Instant::now();
        self.listeners.retain(|l| !l.closed);
        for l in &mut self.listeners {
            l.paused_until = l.paused_until.filter(|t| *t > now);
        }
        // Without a Poise nothing can be waited for.
        let alive = self.poise.as_ref().map_or(Some(now), |p| p.alive);
        let expired: Vec<u64> = self
            .lost
            .iter()
            .filter(|(_, t)| now >= **t + GRACE && alive >= Some(**t))
            .map(|(id, _)| *id)
            .collect();
        for id in expired {
            self.remove_app(id, &End::Upstream("closed by Poise".into()));
        }
        if let Some(x) = &mut self.x11 {
            x.start_after = x.start_after.filter(|t| *t > now);
        }
        if self.seat.as_ref().is_some_and(Seat::has_simulated) {
            self.seat_events();
        }
        if let Some(seat) = &mut self.seat {
            seat.timers(now);
        }
        if let Some(relay) = &mut self.ipc {
            relay.timers(now, alive);
        }
        self.check_poise(now);
        if self.restart_at.is_some_and(|t| now >= t) && self.exit.is_none() && self.seat_active() {
            self.start_poise();
        }
    }

    fn check_poise(&mut self, now: Instant) {
        let Some(p) = &self.poise else { return };
        let hang_limit = self.options.hang_limit;
        if p.stopping.is_some_and(|t| now >= t) {
            self.kill_poise();
            self.poise_gone();
            return;
        }
        if self.start_deadline(p).is_some_and(|t| now >= t) {
            if p.ready.is_some() {
                // Poise runs. Give up on the apps that did not arrive, not on all of them.
                for id in p.moving.clone() {
                    self.remove_app(id, &End::Upstream("replay took too long".into()));
                }
                self.check_settled();
            } else {
                log("Poise did not become ready in time");
                self.kill_poise();
                self.poise_gone();
                if !self.was_ready {
                    // Another try would only keep the screen black for as long again.
                    self.exit = Some(NEVER_WORKED);
                }
            }
            return;
        }
        let ready = p.ready;
        if self.probation_end(p).is_some_and(|t| now >= t) {
            self.failures = 0;
            if let Some(switch) = self.switch.take() {
                self.previous = Some(switch.from);
                let took = self.last_move.map_or(0, |d| d.as_millis() as u64);
                self.answer(switch.admin, &json!({"ok": true, "freeze_ms": took}));
            }
        }
        let overdue = self.lost.values().any(|t| now >= *t + GRACE)
            || self
                .ipc
                .as_ref()
                .is_some_and(|r| r.lost_until().any(|t| now >= t));
        if overdue {
            self.ping(now);
        }
        let Some(ready) = ready.filter(|_| !hang_limit.is_zero()) else {
            return;
        };
        let interval = self.ping_interval();
        let Some(p) = &self.poise else { return };
        match p.ping_sent {
            // One that was sent while it started is answered when it gets to it.
            Some(sent) if now >= sent.max(ready) + hang_limit => {
                log("Poise does not answer; restarting it");
                self.kill_poise();
                self.poise_gone();
            }
            None if now >= p.pong + interval => self.ping(now),
            _ => {}
        }
    }

    /// Ask Poise for a sign of life, unless it owes one.
    fn ping(&mut self, now: Instant) {
        if let Some(p) = self.poise.as_mut().filter(|p| p.ping_sent.is_none()) {
            p.ping += 1;
            p.ping_sent = Some(now);
            send(&mut p.conn, &FromHost::Ping { id: p.ping }, vec![]);
        }
    }

    fn flush(&mut self) {
        // Poise first: it must hear about surface ids before it sees the surfaces.
        if let Some(p) = &mut self.poise
            && p.conn.flush() == Link::Closed
        {
            self.poise_gone();
        }
        let mut closed = Vec::new();
        for (id, app) in &mut self.apps {
            if app.down.queued() > 0 && app.down.flush() == Link::Closed {
                closed.push((*id, true));
            } else if let Some(up) = &mut app.up
                && up.queued() > 0
                && up.flush() == Link::Closed
            {
                closed.push((*id, false));
            }
        }
        for (id, left) in closed {
            if left {
                self.remove_app(id, &End::Left);
            } else if !self.lost.contains_key(&id) {
                // Read the reason that Poise gave first.
                self.with_app(id, App::read_up);
                if self.apps.get(&id).is_some_and(|a| a.up.is_some()) {
                    self.upstream_closed(id);
                }
            }
        }
        let backlogged: Vec<u64> = self
            .apps
            .iter()
            .filter(|(_, a)| a.backlogged())
            .map(|(id, _)| *id)
            .collect();
        for id in backlogged {
            self.remove_app(id, &End::Fault("does not read its events".into()));
        }
        self.admins.retain(|_, c| c.flush() == Link::Open);
        if let Some(relay) = &mut self.ipc {
            relay.flush();
        }
    }

    // ---- X11 ----------------------------------------------------------------------------------

    fn prepare_x11(&mut self, xwayland: &Xwayland) {
        let Some(satellite) = &xwayland.satellite else {
            return;
        };
        if let Some(x) = &mut self.x11 {
            x.satellite = satellite.into();
            return;
        }
        if std::mem::replace(&mut self.x11_tried, true) {
            return;
        }
        match XDisplay::reserve(0) {
            Ok(display) => {
                self.x11 = Some(X11 {
                    wake: display.listeners(),
                    display,
                    satellite: satellite.into(),
                    pid: None,
                    started: Instant::now(),
                    failures: 0,
                    start_after: None,
                });
            }
            Err(e) => log(&format!("no X display for X11 apps: {e}")),
        }
    }

    fn start_satellite(&mut self) {
        let Some(x) = self.x11.as_mut().filter(|x| x.pid.is_none()) else {
            return;
        };
        let mut cmd = satellite_command(&x.satellite, &x.display, &self.display_name);
        sys::prepare_child(&mut cmd, self.child_files, None);
        x.started = Instant::now();
        match cmd.spawn() {
            Ok(child) => x.pid = i32::try_from(child.id()).ok(),
            Err(e) => {
                log(&format!("cannot start xwayland-satellite: {e}"));
                x.failures += 1;
                x.start_after = Some(Instant::now() + restart_backoff(x.failures));
            }
        }
    }

    // ---- poise-host ctl -----------------------------------------------------------------------

    fn accept_admin(&mut self) {
        let Ok((sock, _)) = self.admin_listener.accept() else {
            return;
        };
        let ours = sys::peer(&sock).is_ok_and(|p| p.uid == sys::uid());
        if ours
            && self.admins.len() < MAX_ADMINS
            && let Ok(conn) = Conn::new(sock, FdCount::default())
        {
            self.last_id += 1;
            self.admins.insert(self.last_id, conn);
        }
    }

    fn read_admin(&mut self, id: u64) {
        let Some(conn) = self.admins.get_mut(&id) else {
            return;
        };
        let link = conn.read();
        while let Some(conn) = self.admins.get_mut(&id) {
            match conn.next_frame(1024 * 1024) {
                Ok(Some(frame)) => {
                    let request = serde_json::from_slice(&frame).unwrap_or(Value::Null);
                    self.admin_request(id, &request);
                }
                Ok(None) => break,
                Err(_) => {
                    self.admins.remove(&id);
                }
            }
        }
        if link == Link::Closed {
            self.admins.remove(&id);
        }
    }

    fn answer(&mut self, admin: Option<u64>, value: &Value) {
        if let Some(conn) = admin.and_then(|id| self.admins.get_mut(&id)) {
            conn.send_frame(value.to_string().as_bytes(), vec![]);
        }
    }

    fn admin_request(&mut self, id: u64, request: &Value) {
        let reply = match request["cmd"].as_str() {
            Some("status") => Some(self.status()),
            Some("switch") => self
                .start_switch(id, request)
                .err()
                .map(|why| json!({"ok": false, "error": why})),
            Some("vt") => Some(self.admin_vt(request)),
            Some("session") => Some(self.admin_session(request)),
            _ => Some(json!({"ok": false, "error": "unknown command"})),
        };
        if let Some(reply) = reply {
            self.answer(Some(id), &reply);
        }
    }

    fn admin_vt(&mut self, request: &Value) -> Value {
        let vt = request["vt"].as_i64().and_then(|v| i32::try_from(v).ok());
        match (&mut self.seat, vt) {
            (None, _) => json!({"ok": false, "error": "the host does not own the seat"}),
            (_, None) => json!({"ok": false, "error": "vt needs a number"}),
            (Some(seat), Some(vt)) => match seat.switch_vt(vt) {
                Ok(()) => json!({"ok": true}),
                Err(e) => json!({"ok": false, "error": e}),
            },
        }
    }

    fn admin_session(&mut self, request: &Value) -> Value {
        let active = request["active"].as_bool();
        match (&mut self.seat, active) {
            (None, _) => json!({"ok": false, "error": "the host does not own the seat"}),
            (_, None) => json!({"ok": false, "error": "session needs away or back"}),
            (Some(seat), Some(active)) => match seat.simulate(active) {
                Ok(()) => json!({"ok": true}),
                Err(e) => json!({"ok": false, "error": e}),
            },
        }
    }

    fn status(&self) -> Value {
        let p = self.poise.as_ref();
        json!({
            "ok": true,
            "host_pid": std::process::id(),
            "host_version": env!("CARGO_PKG_VERSION"),
            "wayland_display": self.display_name,
            "x_display": self.x11.as_ref().map(|x| x.display.name()),
            "satellite_pid": self.x11.as_ref().and_then(|x| x.pid),
            "generation": self.generation,
            "poise_pid": p.map(|p| p.pid),
            "ready": p.is_some_and(|p| p.ready.is_some() && p.settled),
            "locked": self.lock_state() != Lock::Unlocked,
            "lock": self.lock_state(),
            "switching": self.switch.is_some(),
            "command": self.current.command,
            "given": self.current.given,
            "ipc_clients": self.ipc.as_ref().map(Relay::clients),
            "previous": self.previous.as_ref().map(|b| &b.command),
            "last_freeze_ms": self.last_move.map(|d| d.as_millis() as u64),
            "seat": self.seat.as_ref().map(|s| {
                let (cards, inputs) = s.counts();
                json!({"name": s.name(), "active": s.active(), "cards": cards, "inputs": inputs})
            }),
            "apps": self.apps.values().map(|a| json!({
                "id": a.info.id,
                "pid": a.info.pid,
                "sandboxed": a.info.sandbox.is_some(),
                "objects": a.objects(),
                "fds": a.held.get(),
            })).collect::<Vec<_>>(),
        })
    }

    /// Replace Poise: by `command`, by the build before this one (`back`), or by the same build.
    fn start_switch(&mut self, admin: u64, request: &Value) -> Result<(), String> {
        // A lock that holds is handed on, as after a crash. One that is not shown yet must not wait
        // for another Poise: the screen may still show the desktop.
        if self.lock_state() == Lock::Pending {
            return Err("the screen is being locked; try again when it is".into());
        }
        if self.switch.is_some() {
            return Err("a switch is already running".into());
        }
        if !self
            .poise
            .as_ref()
            .is_some_and(|p| p.ready.is_some() && p.settled)
        {
            return Err("Poise is still starting".into());
        }
        let next = if request["back"].as_bool() == Some(true) {
            self.previous
                .clone()
                .ok_or("there is no earlier build in this session")?
        } else if let Some(command) = request["command"].as_array() {
            let command: Option<Vec<String>> = command
                .iter()
                .map(|v| v.as_str().map(ToOwned::to_owned))
                .collect();
            let command = command.filter(|c| !c.is_empty()).ok_or("bad command")?;
            Build::new(&command)
        } else {
            // The same command, looked up again: a rebuilt or upgraded Poise.
            Build::new(&self.current.given)
        };
        log(&format!("switching to {}", next.command.join(" ")));
        self.switch = Some(Switch {
            from: std::mem::replace(&mut self.current, next),
            admin: Some(admin),
        });
        self.failures = 0;
        self.stop_poise();
        Ok(())
    }

    fn stop_poise(&mut self) {
        if let Some(p) = &mut self.poise {
            p.stopping = Some(Instant::now() + STOP_LIMIT);
            sys::kill(p.pid, libc::SIGTERM);
        }
    }

    // ---- The end ------------------------------------------------------------------------------

    fn shut_down(&mut self) {
        self.stop_poise();
        let until = Instant::now() + STOP_LIMIT;
        while let Some(p) = &self.poise {
            let gone = sys::reap().iter().any(|(pid, _)| *pid == p.pid);
            if gone {
                break;
            }
            if Instant::now() >= until {
                self.kill_poise();
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        if let Some(relay) = &mut self.ipc {
            relay.end();
        }
        self.apps.clear();
        if let Some(pid) = self.x11.as_ref().and_then(|x| x.pid) {
            sys::kill(pid, libc::SIGTERM);
        }
        self.x11 = None;
        for path in self.cleanup.drain(..) {
            let _ = fs::remove_file(path);
        }
    }
}

fn send(conn: &mut Conn, message: &FromHost, fds: Vec<Rc<HeldFd>>) {
    match serde_json::to_vec(message) {
        Ok(frame) => conn.send_frame(&frame, fds),
        Err(e) => log(&format!("cannot write a message: {e}")),
    }
}

/// Follow links and `PATH` now, so that a restart after a crash runs the same build after an
/// upgrade (a switch looks the given command up again: [`Build::given`]).
fn resolve(command: &[String]) -> Vec<String> {
    let mut command = command.to_vec();
    let Some(program) = command.first_mut() else {
        return command;
    };
    let found = if program.contains('/') {
        Some(PathBuf::from(&*program))
    } else {
        std::env::var_os("PATH").and_then(|path| {
            std::env::split_paths(&path)
                .map(|d| d.join(&*program))
                .find(|p| p.is_file())
        })
    };
    if let Some(path) = found.and_then(|p| p.canonicalize().ok())
        && let Some(path) = path.to_str()
    {
        *program = path.to_owned();
    }
    command
}

fn lock_path(socket: &Path) -> PathBuf {
    let mut path = socket.as_os_str().to_owned();
    path.push(".lock");
    path.into()
}

fn bind(path: &Path) -> io::Result<UnixListener> {
    let _ = fs::remove_file(path);
    let sock = UnixListener::bind(path)?;
    sock.set_nonblocking(true)?;
    Ok(sock)
}

type Bound = (UnixListener, String, PathBuf, Option<File>);

/// Bind the Wayland socket, with a lock file as libwayland does.
fn bind_wayland(name: Option<&str>, runtime: Option<PathBuf>) -> io::Result<Bound> {
    let no_runtime = || io::Error::other("XDG_RUNTIME_DIR is not set");
    let try_bind = |path: PathBuf, label: String| -> io::Result<Bound> {
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o660)
            .open(lock_path(&path))?;
        if !sys::lock_file(&lock) {
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                format!("{} is in use", path.display()),
            ));
        }
        Ok((bind(&path)?, label, path, Some(lock)))
    };
    if let Some(name) = name {
        let path = if name.starts_with('/') {
            PathBuf::from(name)
        } else {
            runtime.ok_or_else(no_runtime)?.join(name)
        };
        return try_bind(path, name.to_owned());
    }
    let runtime = runtime.ok_or_else(no_runtime)?;
    let mut last = io::Error::other("no free Wayland socket name");
    for n in 1..33 {
        let name = format!("wayland-{n}");
        match try_bind(runtime.join(&name), name) {
            Ok(bound) => return Ok(bound),
            Err(e) => last = e,
        }
    }
    Err(last)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    /// A profile link that `nix profile upgrade` moves to a new store path: a restart keeps the
    /// build it resolved, a new `Build` from the given command finds the new one.
    #[test]
    fn a_build_follows_the_profile_only_when_chosen_again() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (old, new) = (dir.path().join("old"), dir.path().join("new"));
        fs::write(&old, "").expect("old");
        fs::write(&new, "").expect("new");
        let link = dir.path().join("profile-poise");
        symlink(&old, &link).expect("link");

        let given = vec![link.to_string_lossy().into_owned(), "--drm".to_owned()];
        let build = Build::new(&given);
        let canonical = |p: &Path| p.canonicalize().unwrap().to_string_lossy().into_owned();
        assert_eq!(build.command, [canonical(&old), "--drm".to_owned()]);
        assert_eq!(build.given, given);

        fs::remove_file(&link).expect("unlink");
        symlink(&new, &link).expect("relink");
        assert_eq!(
            build.command[0],
            canonical(&old),
            "a restart keeps its build"
        );
        let again = Build::new(&build.given);
        assert_eq!(again.command, [canonical(&new), "--drm".to_owned()]);
    }
}
