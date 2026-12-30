//! The process: accepts apps, runs Poise, and moves the apps to the next Poise when one ends.

mod admin;
mod apps;
mod listen;
mod pace;
mod poise;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, File};
use std::io;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::app::{App, End};
use crate::control::{Ended, FromHost, Sandbox, Xwayland};
use crate::ipc::{self, Relay};
use crate::seat::{self, LibSeat, Seat};
use crate::steady;
use crate::sys::{self, Bell, Signals, log};
use crate::table::Table;
use crate::wire::{Conn, HeldFd, Link};
use crate::x11::{QUICK_EXIT, XDisplay, restart_backoff, satellite_command};
use listen::{bind, bind_wayland, lock_path};
use pace::Pace;
use poise::Poise;

/// An app whose connection Poise closed waits this long, to see whether Poise itself is gone. Then
/// Poise must answer a ping: one that ends closes its apps first and may take seconds until it is
/// gone (a busy machine, a slow GPU driver), and those apps belong to the next Poise.
const GRACE: Duration = Duration::from_millis(500);
/// How long a Poise that was asked to stop may take.
const STOP_LIMIT: Duration = Duration::from_secs(3);
const MAX_APPS: usize = 2_000;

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

/// A Poise that ended while it took back only one app. How it ended is not known yet: somebody may
/// have killed it.
struct Trial {
    pid: i32,
    app: u64,
    /// It closed its socket while it lived, so nobody killed it.
    gave_up: bool,
}

struct X11 {
    display: XDisplay,
    wake: Vec<UnixListener>,
    satellite: PathBuf,
    pid: Option<i32>,
    /// The pid of the program that a thread starts now: until it runs, a start waits for the disk.
    starting: Option<Receiver<io::Result<u32>>>,
    /// Children that ended meanwhile; it may be one of them.
    ended: Vec<(i32, i32)>,
    started: Instant,
    failures: u32,
    start_after: Option<Instant>,
}

impl X11 {
    fn failed(&mut self) {
        self.failures += 1;
        self.start_after = Some(Instant::now() + restart_backoff(self.failures));
    }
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
    /// How the last Poise ended ([`Welcome::ended`]).
    ended: Ended,
    /// When Poises of this session crashed or hung, in the last [`poise::BAD_ENDS`].
    bad_ends: Vec<Instant>,
    /// A Poise of this session got as far as running the startup commands.
    was_ready: bool,
    /// Apps that were not back when Poise ended: one of them may be why. The next Poise gets them
    /// one at a time, to find out which.
    suspects: BTreeSet<u64>,
    on_trial: Option<Trial>,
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
    pace: Pace,
    /// Real-time priority was taken away and comes back then.
    go_on_at: Option<Instant>,
    /// Rung by the thread that starts a program.
    started_bell: Arc<Bell>,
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
    Started,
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
        let seat = if options.seat {
            let seat = Seat::new(LibSeat::open, options.seat_rules.clone())?;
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
            ended: Ended::Unknown,
            bad_ends: Vec::new(),
            was_ready: false,
            suspects: BTreeSet::new(),
            on_trial: None,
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
            pace: Pace::default(),
            go_on_at: None,
            started_bell: Arc::new(Bell::new()?),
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
        let timeout = self.deadline(now).map(|d| d.saturating_duration_since(now));
        sys::poll(&mut fds, timeout);
        self.pace.woke(now, timeout, Instant::now());
        let ready: Vec<(i16, Source)> = fds
            .iter()
            .map(|p| p.revents)
            .zip(sources)
            .filter(|(e, _)| *e != 0)
            .collect();
        // The X11 helper connects as an app and is known by its pid.
        if ready.iter().any(|(_, s)| matches!(s, Source::Started)) {
            self.satellite_started();
        }
        // What Poise sent to apps first: relaying an app's requests can take a while, and Poise
        // closes an app whose events nobody reads.
        let (up, rest): (Vec<_>, Vec<_>) = ready
            .into_iter()
            .partition(|(_, s)| matches!(s, Source::AppUp(_)));
        for (events, source) in up.into_iter().chain(rest) {
            self.handle(source, events);
            self.pace.did(Instant::now(), || format!("{source:?}"));
        }
        self.reap();
        self.pace
            .did(Instant::now(), || "children that ended".into());
        self.timers();
        self.pace.did(Instant::now(), || "what was due".into());
        self.flush();
        let now = Instant::now();
        self.pace.did(now, || "writing".into());
        if let Some(text) = self.pace.slept(now) {
            log(&text);
        }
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
        if let Some(seat) = &self.seat {
            add(seat.poll_fd(), libc::POLLIN, Source::Seat);
        }
        add(self.started_bell.raw_fd(), libc::POLLIN, Source::Started);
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
            && x.starting.is_none()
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
            Source::Started => {}
        }
    }

    // ---- Apps ---------------------------------------------------------------------------------

    fn now_ms(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX)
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

    // ---- Poise --------------------------------------------------------------------------------

    // ---- Seat ---------------------------------------------------------------------------------

    // ---- Time ---------------------------------------------------------------------------------

    /// When something must happen without an event.
    fn deadline(&self, now: Instant) -> Option<Instant> {
        let mut times: Vec<Instant> = self.lost.values().map(|t| *t + GRACE).collect();
        times.extend(self.ipc.as_ref().into_iter().flat_map(Relay::lost_until));
        if self.poise.as_ref().is_some_and(Poise::owes_answer) {
            // What is overdue waits for the answer.
            times.retain(|t| *t > now);
        }
        // While the session is away nothing starts, and coming back is an event.
        times.extend(self.restart_at.filter(|_| self.may_start()));
        times.extend(self.go_on_at);
        times.extend(self.x11.as_ref().and_then(|x| x.start_after));
        times.extend(self.listeners.iter().filter_map(|l| l.paused_until));
        times.extend(self.ipc.as_ref().and_then(Relay::deadline));
        if let Some(seat) = &self.seat {
            times.extend(seat.deadline(now));
        }
        if let Some(p) = &self.poise {
            times.extend(p.stopping);
            times.extend(self.start_deadline(p));
            times.extend(self.probation_end(p));
            times.extend(self.next_look(p));
        }
        times.into_iter().min()
    }

    fn timers(&mut self) {
        let now = Instant::now();
        if steady::stepped_back() {
            log("busy for too long without a pause: ordinary priority for a while");
            self.go_on_at = Some(now + steady::STEP_BACK);
        }
        if self.go_on_at.is_some_and(|t| now >= t) {
            self.go_on_at = None;
            steady::go_on();
        }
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
        if let Some(seat) = &mut self.seat {
            seat.timers(now);
        }
        if self.seat.as_ref().is_some_and(Seat::has_waiting) {
            self.seat_events();
        }
        if let Some(relay) = &mut self.ipc {
            relay.timers(now, alive);
        }
        self.check_poise(now);
        if self.restart_at.is_some_and(|t| now >= t) && self.exit.is_none() && self.may_start() {
            self.start_poise();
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
                    starting: None,
                    ended: Vec::new(),
                    started: Instant::now(),
                    failures: 0,
                    start_after: None,
                });
            }
            Err(e) => log(&format!("no X display for X11 apps: {e}")),
        }
    }

    fn start_satellite(&mut self) {
        let idle = |x: &&mut X11| x.pid.is_none() && x.starting.is_none();
        let Some(x) = self.x11.as_mut().filter(idle) else {
            return;
        };
        let mut cmd = satellite_command(&x.satellite, &x.display, &self.display_name);
        sys::prepare_child(&mut cmd, self.child_files, None);
        x.started = Instant::now();
        // A start lasts until the program is read from the disk. The apps do not wait for that.
        let (tell, started) = channel();
        x.starting = Some(started);
        let bell = Arc::clone(&self.started_bell);
        let start = move || {
            let _ = tell.send(cmd.spawn().map(|child| child.id()));
            bell.ring();
        };
        if let Err(e) = sys::thread("host-start", start) {
            log(&format!("cannot start xwayland-satellite: {e}"));
            x.starting = None;
            x.failed();
        }
    }

    fn satellite_started(&mut self) {
        self.started_bell.clear();
        let Some(x) = &mut self.x11 else { return };
        let Some(result) = x.starting.as_ref().and_then(|s| s.try_recv().ok()) else {
            return;
        };
        x.starting = None;
        let ended = std::mem::take(&mut x.ended);
        match result {
            Ok(pid) => {
                x.pid = i32::try_from(pid).ok();
                for (pid, status) in ended {
                    self.satellite_ended(pid, status);
                }
            }
            Err(e) => {
                log(&format!("cannot start xwayland-satellite: {e}"));
                x.failed();
            }
        }
    }

    /// A child other than Poise has ended.
    fn satellite_ended(&mut self, pid: i32, status: i32) {
        let Some(x) = &mut self.x11 else { return };
        if x.starting.is_some() {
            x.ended.push((pid, status));
        }
        if x.pid != Some(pid) {
            return;
        }
        x.pid = None;
        if x.started.elapsed() < QUICK_EXIT {
            x.failed();
        } else {
            x.failures = 0;
            x.start_after = None;
        }
        log(&format!("xwayland-satellite: {}", sys::describe(status)));
    }

    // ---- poise-host ctl -----------------------------------------------------------------------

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

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::path::Path;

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
