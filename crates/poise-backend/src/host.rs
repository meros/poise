//! Poise's side of `poise-host` (see `docs/LIVE_SWITCH.md`).
//!
//! The host owns the connections of all apps. It starts Poise with one end of a control socket
//! (`--host-fd`), hands over the apps, and replays their objects when Poise is not the first of the
//! session. Poise tells the host the protocols it speaks, and what the next Poise needs.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::io;
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use calloop::generic::Generic;
use calloop::{Interest, LoopHandle, Mode, PostAction};
use poise_host::control::{
    ClientInfo, FromHost, FromPoise, Hello, Lock, MAX_FRAME, PROTOCOL, Welcome, Xwayland,
};
use poise_host::wire::{Conn, FdCount, Link};
use poise_math::Point;
use poise_shell::config::XwaylandMode;
use poise_types::WindowId;
use serde::{Deserialize, Serialize};
use smithay::reexports::wayland_server::backend::ClientId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, Resource};
use smithay::utils::SERIAL_COUNTER;
use tracing::{debug, error, info, warn};

use crate::runtime_settings::EngineSettings;
use crate::state::{PoiseClientState, PoiseState, SessionLockStatus};
use crate::xwayland::find_satellite;

/// How long the host may take to answer.
const WELCOME_LIMIT: Duration = Duration::from_secs(20);
/// How long the host may take to open a device (one logind round trip, usually a millisecond).
const DEVICE_LIMIT: Duration = Duration::from_secs(5);
/// The first frame waits so long for the apps to be back.
const HOLD_LIMIT: Duration = Duration::from_millis(1500);
/// Least time between two looks at the session state.
const SNAPSHOT_EVERY: Duration = Duration::from_millis(16);
/// The same when only the pointer has moved.
const POINTER_EVERY: Duration = Duration::from_millis(250);
/// The host leaves room for more than this many between two reports.
const SERIAL_STEP: u32 = 1000;
/// What Poise holds for an app under the host while the host does not read (a busy machine).
/// The same as the host's own limit (`poise_host::app::MAX_BACKLOG`), past which it closes an app
/// that reads too little; the default 4 KiB had Poise close apps that did nothing wrong.
const HOST_CLIENT_BUFFER: usize = 16 * 1024 * 1024;

/// The keys of the engine's part of [`Snapshot`], which a shell's part must not have.
const ENGINE_KEYS: &[&str] = &[
    "windows",
    "next_window_id",
    "window_token",
    "xkb_layout",
    "pointer",
    "outputs_off",
    "suspended",
    "settings",
];

/// What the next Poise gets. The host keeps it without looking inside.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Snapshot {
    /// Each window with its app and the id of its surface.
    windows: Vec<(WindowId, u64, u32)>,
    /// Where the engine's window ids go on from. Older snapshots have it in the i3 shell's
    /// `wm` only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    next_window_id: Option<u64>,
    /// `World::window_token`. Without it (Poise 0.9.0 and older) every window gets a new
    /// identifier; the clients of the foreign toplevel list hear that the old handle closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    window_token: Option<String>,
    /// The shell's part (`Shell::snapshot`, a JSON object), its keys beside the engine's: for
    /// the i3 shell `wm` and `layer_effects`, as before step 8, so that a live switch to and
    /// from an older Poise keeps the session.
    #[serde(flatten)]
    shell: serde_json::Map<String, serde_json::Value>,
    #[serde(default)]
    xkb_layout: u32,
    #[serde(default)]
    pointer: (f32, f32),
    /// Outputs that were powered off (`output X power off`, idle), by connector name, also those
    /// that are unplugged now. On DRM a powered-off CRTC looks like an unused one, so the next
    /// Poise learns it from here.
    #[serde(default)]
    outputs_off: Vec<String>,
    /// Apps were told that there is touch. The device may be away now, or come back a moment after
    /// they ask: see `screen_device_removed` for why the capability must not go.
    #[serde(default)]
    touchscreen: bool,
    /// Windows that were told that nobody sees them.
    #[serde(default)]
    suspended: Vec<WindowId>,
    /// What else commands and clients changed since the config was read.
    #[serde(default, deserialize_with = "poise_shell::config::or_default")]
    settings: EngineSettings,
}

/// Outputs powered off in the last Poise, from the snapshot in the welcome. Read before the
/// outputs are enabled, which is before the snapshot itself is restored.
#[must_use]
pub fn outputs_off(welcome: &Welcome) -> Vec<String> {
    welcome
        .snapshot
        .as_ref()
        .and_then(|s| s.get("outputs_off"))
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default()
}

/// Take the control socket over from the command line. Programs that Poise starts must not get it.
///
/// # Errors
/// `fd` is not open.
pub fn take_host_fd(fd: RawFd) -> io::Result<Arc<OwnedFd>> {
    // SAFETY: fcntl has no memory preconditions and fails on a descriptor that is not open.
    if fd < 3 || unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
        return Err(io::Error::other(format!("--host-fd {fd} is not open")));
    }
    // SAFETY: open (checked above), and the host handed it to this process to own.
    Ok(Arc::new(unsafe { OwnedFd::from_raw_fd(fd) }))
}

/// Pid of the host, which stays the same over switches.
#[must_use]
pub fn host_pid(fd: &OwnedFd) -> Option<i32> {
    let sock = UnixStream::from(fd.try_clone().ok()?);
    poise_host::sys::peer(&sock).ok().map(|p| p.pid)
}

/// For tests of version skew: what this Poise says about itself.
#[derive(Debug, Clone, Default)]
pub struct Pretend {
    /// Interfaces that this build does not have.
    pub without: Vec<String>,
    pub snapshot_format: Option<u32>,
    pub protocol: Option<u32>,
}

/// What the seat session hears from the host, for the DRM backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeatSignal {
    Pause,
    Activate,
}

/// The control socket. The host link and the seat session (`drm::host_session`) share it: libinput
/// opens devices in the middle of its own dispatch, where only the session is at hand.
pub struct Channel {
    conn: Conn,
    /// Messages read while waiting for a device, with their descriptors, in order.
    waiting: VecDeque<(FromHost, Vec<OwnedFd>)>,
    /// `Pause` and `Activate`, for the DRM backend.
    seat: VecDeque<SeatSignal>,
    next_id: u64,
}

pub type SharedChannel = Rc<RefCell<Channel>>;

impl Channel {
    fn new(conn: Conn) -> Self {
        Self {
            conn,
            waiting: VecDeque::new(),
            seat: VecDeque::new(),
            next_id: 0,
        }
    }

    pub(crate) fn send(&mut self, message: &FromPoise) {
        send(&mut self.conn, message);
    }

    pub(crate) fn flush(&mut self) -> Link {
        self.conn.flush()
    }

    /// The next message: one that waited, or the next whole frame.
    fn next(&mut self) -> Result<Option<(FromHost, Vec<OwnedFd>)>, String> {
        if let Some(message) = self.waiting.pop_front() {
            return Ok(Some(message));
        }
        self.read_frame()
    }

    fn read_frame(&mut self) -> Result<Option<(FromHost, Vec<OwnedFd>)>, String> {
        let Some(frame) = self.conn.next_frame(MAX_FRAME).map_err(|e| e.to_string())? else {
            return Ok(None);
        };
        let message = serde_json::from_slice(&frame).unwrap_or_else(|err| {
            warn!("cannot read a message from poise-host: {err}");
            FromHost::Unknown
        });
        let mut fds = Vec::new();
        for _ in 0..descriptors(&message) {
            let held = self
                .conn
                .fds
                .pop_front()
                .ok_or("a message from poise-host came without its descriptor")?;
            // SAFETY: `held` is open until the end of this block.
            let fd = unsafe { BorrowedFd::borrow_raw(held.as_raw_fd()) }
                .try_clone_to_owned()
                .map_err(|e| e.to_string())?;
            fds.push(fd);
        }
        Ok(Some((message, fds)))
    }

    /// Ask the host to open a seat device, and wait for it.
    ///
    /// # Errors
    /// The host refused or is gone.
    pub fn open_device(&mut self, path: &Path) -> io::Result<OwnedFd> {
        self.next_id += 1;
        let id = self.next_id;
        let path = path.to_string_lossy().into_owned();
        self.send(&FromPoise::OpenDevice {
            id,
            path: path.clone(),
        });
        let until = Instant::now() + DEVICE_LIMIT;
        loop {
            while let Some((message, mut fds)) = self.read_frame().map_err(io::Error::other)? {
                match message {
                    FromHost::DeviceOpened { id: got, error, .. } if got == id => {
                        return match error {
                            Some(error) => Err(io::Error::other(format!("{path}: {error}"))),
                            None => fds
                                .pop()
                                .ok_or_else(|| io::Error::other("poise-host sent no descriptor")),
                        };
                    }
                    other => self.waiting.push_back((other, fds)),
                }
            }
            if wait(&mut self.conn, until)? == Link::Closed {
                return Err(io::Error::other("poise-host is gone"));
            }
        }
    }

    /// `Pause` and `Activate` since the last call.
    pub fn take_seat_signals(&mut self) -> Vec<SeatSignal> {
        self.seat.drain(..).collect()
    }
}

/// How many descriptors come with `message`.
const fn descriptors(message: &FromHost) -> usize {
    match message {
        FromHost::Client(_) | FromHost::DeviceOpened { error: None, .. } => 1,
        _ => 0,
    }
}

/// A host that has accepted this Poise.
pub struct HostConnection {
    channel: SharedChannel,
    pub welcome: Welcome,
}

impl HostConnection {
    /// The control socket, for a seat session when the host owns the seat.
    #[must_use]
    pub fn channel(&self) -> SharedChannel {
        Rc::clone(&self.channel)
    }
}

impl HostConnection {
    /// # Errors
    /// The host is gone, or cannot work with this build.
    pub fn connect(
        fd: &OwnedFd,
        config: &poise_shell::EngineConfig,
        pretend: &Pretend,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let sock = UnixStream::from(fd.try_clone()?);
        let mut conn = Conn::new(sock, FdCount::default())?;
        let satellite = match config.xwayland {
            XwaylandMode::Disable => None,
            _ => find_satellite().map(|p| p.to_string_lossy().into_owned()),
        };
        let mut interfaces = crate::protocols::tables::interfaces();
        interfaces.retain(|i| !pretend.without.contains(&i.name));
        let hello = Hello {
            protocol: pretend.protocol.unwrap_or(PROTOCOL),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            interfaces,
            xwayland: Xwayland {
                satellite,
                force: config.xwayland == XwaylandMode::Force,
            },
            snapshot_format: pretend.snapshot_format.unwrap_or(config.snapshot_format),
        };
        send(&mut conn, &FromPoise::Hello(hello));
        let until = Instant::now() + WELCOME_LIMIT;
        loop {
            let link = wait(&mut conn, until)?;
            if let Some(frame) = conn.next_frame(MAX_FRAME).map_err(|e| e.to_string())? {
                return match serde_json::from_slice(&frame)? {
                    FromHost::Welcome(welcome) => Ok(Self {
                        channel: Rc::new(RefCell::new(Channel::new(conn))),
                        welcome,
                    }),
                    FromHost::Refused { reason } => Err(format!("poise-host: {reason}").into()),
                    _ => Err("poise-host did not say welcome".into()),
                };
            }
            if link == Link::Closed {
                return Err("poise-host closed the control socket".into());
            }
        }
    }
}

fn send(conn: &mut Conn, message: &FromPoise) {
    match serde_json::to_vec(message) {
        Ok(frame) => conn.send_frame(&frame, Vec::new()),
        Err(err) => error!("cannot write a message for poise-host: {err}"),
    }
}

/// Write what is queued and read once, when there is something or the time is up.
fn wait(conn: &mut Conn, until: Instant) -> io::Result<Link> {
    if conn.flush() == Link::Closed {
        return Ok(Link::Closed);
    }
    let left = until.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(io::Error::other("poise-host does not answer"));
    }
    let events = if conn.queued() > 0 {
        libc::POLLIN | libc::POLLOUT
    } else {
        libc::POLLIN
    };
    let mut fds = [libc::pollfd {
        fd: conn.raw_fd(),
        events,
        revents: 0,
    }];
    poise_host::sys::poll(&mut fds, Some(left));
    Ok(conn.read())
}

/// An app as the host knows it.
struct HostApp {
    client: ClientId,
    /// Surface ids now, and in the last Poise.
    surfaces: HashMap<u32, u32>,
    /// `surfaces` has arrived.
    known: bool,
}

/// The host while Poise runs.
pub struct HostLink {
    channel: SharedChannel,
    /// No Poise has run in this session before.
    first: bool,
    x_display: Option<String>,
    since: Instant,
    apps: HashMap<u64, HostApp>,
    /// Apps whose objects are still being replayed, and whether they hold the screen lock.
    returning: HashMap<u64, bool>,
    /// Windows that wait for their surface.
    windows: HashMap<(u64, u32), WindowId>,
    settled: bool,
    /// The lock was asked for but not confirmed when the last Poise ended.
    lock_pending: bool,
    lock_told: bool,
    serial_told: u32,
    last: Option<Snapshot>,
    looked: Instant,
    moved: Instant,
    look_again: bool,
    gone: bool,
}

impl PoiseState {
    /// Whether startup commands must run: not when the apps are still there.
    #[must_use]
    pub fn is_first_start(&self) -> bool {
        self.host.as_ref().is_none_or(|h| h.first)
    }

    /// At the end of the event loop: the host stops this Poise and runs the next one in the same
    /// login. False without a host, after a log-out and when the host is gone.
    #[must_use]
    pub(crate) const fn host_goes_on(&self) -> bool {
        self.host.is_some() && self.running
    }

    /// `DISPLAY` for apps when the host runs XWayland.
    pub(crate) fn host_x_display(&self) -> Option<String> {
        self.host.as_ref()?.x_display.clone()
    }

    /// Take the mode, scale, position and power of the outputs from the last Poise. Call this
    /// before the outputs light up: they must not first show what the config says. HDR stays off
    /// unless the last Poise ended for a switch. Whether there was a last Poise.
    pub(crate) fn restore_outputs(&mut self, welcome: &Welcome) -> bool {
        // The first Poise of a session has nobody before it.
        let failed = welcome.generation > 1 && !welcome.after_switch;
        if welcome.snapshot.is_none() && !failed {
            return false;
        }
        let settings = welcome
            .snapshot
            .as_ref()
            .map(EngineSettings::of_snapshot)
            .unwrap_or_default();
        self.output_mgmt.hdr_dimming = settings.hdr_dimming;
        let mut overrides = settings.outputs;
        if failed && crate::outputs::hold_hdr_off(&self.engine_config, &mut overrides) {
            warn!(
                "HDR starts off: the last Poise crashed or hung, or the host does not say how it \
                 ended, and HDR may be why; `output <name> hdr on` or a reload that changes \
                 outputs turns it on again"
            );
        }
        self.output_mgmt.overrides = overrides;
        // On DRM no output is there yet: each stays dark when it is enabled.
        for name in outputs_off(welcome) {
            if let Some(output) = self.world.output_named(&name) {
                self.report_output_power(output, false);
            }
        }
        true
    }

    /// Go on where the last Poise ended. Call this when the outputs are known.
    pub fn join_host(&mut self, host: HostConnection, handle: &LoopHandle<'static, Self>) {
        let HostConnection { channel, welcome } = host;
        // Event times and serials go on rising for the apps.
        let uptime = Duration::from_millis(welcome.uptime_ms);
        self.start_time = Instant::now()
            .checked_sub(uptime)
            .unwrap_or(self.start_time);
        let behind = welcome.serial.wrapping_sub(next_serial());
        if behind < u32::MAX / 2 {
            for _ in 0..behind {
                SERIAL_COUNTER.next_serial();
            }
        }
        info!(
            generation = welcome.generation,
            uptime_ms = welcome.uptime_ms,
            lock = ?welcome.lock,
            snapshot = welcome.snapshot.is_some(),
            "joined poise-host"
        );
        if welcome.lock != Lock::Unlocked {
            self.session_lock = SessionLockStatus::Locked {
                owner: None,
                surfaces: HashMap::new(),
            };
            self.sync_world_lock();
        }
        let now = Instant::now();
        let mut link = HostLink {
            first: welcome.first,
            x_display: welcome.x_display,
            since: now,
            apps: HashMap::new(),
            returning: HashMap::new(),
            windows: HashMap::new(),
            settled: false,
            lock_pending: welcome.lock == Lock::Pending,
            lock_told: welcome.lock == Lock::Locked,
            serial_told: welcome.serial,
            last: None,
            looked: now,
            moved: now,
            look_again: false,
            gone: false,
            channel,
        };
        let snapshot = welcome.snapshot.and_then(|data| {
            serde_json::from_value::<Snapshot>(data)
                .inspect_err(|err| warn!("cannot read the last session, laying it out anew: {err}"))
                .ok()
        });
        link.windows = self.restore(snapshot);
        // SAFETY: the connection is open.
        let fd = unsafe { BorrowedFd::borrow_raw(link.channel.borrow().conn.raw_fd()) }
            .try_clone_to_owned();
        self.host = Some(link);
        let added = fd.map_err(calloop::Error::from).and_then(|fd| {
            let source = Generic::new(fd, Interest::READ, Mode::Level);
            let added = handle.insert_source(source, |_, _, state| {
                state.read_host();
                Ok(if state.host.as_ref().is_some_and(|h| !h.gone) {
                    PostAction::Continue
                } else {
                    PostAction::Remove
                })
            });
            added.map_err(|e| e.error)
        });
        if let Err(err) = added {
            error!("cannot watch poise-host: {err}");
        }
        // Apps that came right after the welcome are already in the buffer.
        self.host_frames();
    }

    /// Carry on from the last Poise's snapshot. The shell restores its part (with nothing when
    /// there is none) and holds back what would animate until the apps are back.
    fn restore(&mut self, snapshot: Option<Snapshot>) -> HashMap<(u64, u32), WindowId> {
        let Some(snapshot) = snapshot else {
            self.call_shell(|shell, me, fx| shell.restore(me, &[], fx));
            return HashMap::new();
        };
        // Ids of the last Poise are never given to a new window, also when the tree is lost.
        let next = snapshot.next_window_id.or_else(|| {
            let wm = snapshot.shell.get("wm")?;
            wm.get("next_window_id")?.as_u64()
        });
        if let Some(next) = next {
            self.world.raise_window_ids(next);
        }
        if let Some(token) = &snapshot.window_token {
            self.world.keep_window_token(token);
        }
        let bytes = serde_json::to_vec(&snapshot.shell).unwrap_or_default();
        self.call_shell(|shell, me, fx| shell.restore(me, &bytes, fx));
        if snapshot.touchscreen {
            self.expect_touchscreen();
        }
        self.suspension.restore(snapshot.suspended);
        self.restore_keyboard_locks(snapshot.settings.caps_lock, snapshot.settings.num_lock);
        if snapshot.xkb_layout > 0
            && let Some(keyboard) = self.seat.get_keyboard()
        {
            keyboard.with_xkb_state(self, |mut xkb| {
                xkb.set_layout(smithay::input::keyboard::Layout(snapshot.xkb_layout));
            });
        }
        let pointer = Point::new(snapshot.pointer.0, snapshot.pointer.1);
        // The screen it was on may be gone by now.
        self.pointer_pos = self.on_screens(pointer);
        snapshot
            .windows
            .into_iter()
            .map(|(window, app, surface)| ((app, surface), window))
            .collect()
    }

    /// Frames wait until the apps are back, so that nobody sees them arrive one by one.
    #[must_use]
    pub fn hold_frames(&self) -> Option<Duration> {
        let host = self.host.as_ref()?;
        if host.settled || host.gone {
            return None;
        }
        // Locked, only the lock colour or lock surfaces show: draw at once, so the frame left by
        // the last Poise (or the dark screen the host left) is covered as soon as possible.
        if matches!(self.session_lock, SessionLockStatus::Locked { .. }) {
            return None;
        }
        HOLD_LIMIT
            .checked_sub(host.since.elapsed())
            .filter(|d| !d.is_zero())
    }

    fn read_host(&mut self) {
        let Some(host) = &mut self.host else { return };
        if host.gone {
            return;
        }
        let link = host.channel.borrow_mut().conn.read();
        self.host_frames();
        if link == Link::Closed
            && let Some(host) = &mut self.host
        {
            // The apps were connected to it, so nothing is left to show.
            error!("poise-host is gone; ending the session");
            host.gone = true;
            self.running = false;
        }
    }

    pub(crate) fn host_frames(&mut self) {
        while let Some(host) = &mut self.host {
            let next = host.channel.borrow_mut().next();
            let (message, mut fds) = match next {
                Ok(Some(message)) => message,
                Ok(None) => return,
                Err(err) => {
                    error!("bad frame from poise-host: {err}");
                    host.gone = true;
                    self.running = false;
                    return;
                }
            };
            match message {
                FromHost::Client(info) => self.add_app(info, fds.pop()),
                FromHost::Surfaces { client, ids } => {
                    if let Some(app) = host.apps.get_mut(&client) {
                        app.surfaces = ids.into_iter().collect();
                        app.known = true;
                    }
                }
                FromHost::Replayed { client } => {
                    host.returning.remove(&client);
                }
                FromHost::Settled => self.host_settled(),
                FromHost::Ping { id } => {
                    let mut channel = host.channel.borrow_mut();
                    channel.send(&FromPoise::Pong { id });
                    let _ = channel.flush();
                }
                FromHost::Pause => host.channel.borrow_mut().seat.push_back(SeatSignal::Pause),
                FromHost::Activate => {
                    host.channel
                        .borrow_mut()
                        .seat
                        .push_back(SeatSignal::Activate);
                }
                FromHost::DeviceOpened { path, .. } => {
                    warn!(path, "poise-host opened a device nobody waits for");
                }
                _ => {}
            }
        }
    }

    fn add_app(&mut self, info: ClientInfo, fd: Option<OwnedFd>) {
        let Some(host) = &mut self.host else { return };
        let Some(sock) = fd else {
            error!("poise-host sent an app without its connection");
            return;
        };
        let data = PoiseClientState {
            host: Some(info.clone()),
            ..PoiseClientState::default()
        };
        let client = self
            .display_handle
            .insert_client(UnixStream::from(sock), Arc::new(data));
        match client {
            Ok(client) => {
                // The host reads for the app and decides itself when an app reads too little;
                // a busy host must not get the app closed by Poise's own small buffer.
                self.display_handle
                    .backend_handle()
                    .set_client_max_buffer_size(client.id(), HOST_CLIENT_BUFFER);
                let app = HostApp {
                    client: client.id(),
                    surfaces: HashMap::new(),
                    known: !info.replay,
                };
                host.apps.insert(info.id, app);
                if info.replay {
                    host.returning.insert(info.id, info.lock);
                }
            }
            Err(err) => error!("cannot add a Wayland client: {err}"),
        }
    }

    /// Whether the host is replaying the objects of `client`.
    pub(crate) fn is_returning(&self, client: &Client) -> bool {
        let Some(host) = &self.host else { return false };
        host_info(client).is_some_and(|i| host.returning.contains_key(&i.id))
    }

    /// The window that `surface` was in the last Poise.
    pub(crate) fn take_returning_window(&mut self, surface: &WlSurface) -> Option<WindowId> {
        let id = host_info(&surface.client()?)?.id;
        let until = Instant::now() + Duration::from_secs(1);
        loop {
            let host = self.host.as_mut()?;
            if host.windows.is_empty() || host.settled {
                return None;
            }
            let app = host.apps.get(&id)?;
            if app.known {
                let old = app.surfaces.get(&surface.id().protocol_id())?;
                // A window the shell's session lost opens anew, with the id it had
                // (`Event::WindowReturned`).
                return host.windows.remove(&(id, *old));
            }
            // The host wrote the ids before the surfaces, but on another socket.
            let waited = wait(&mut host.channel.borrow_mut().conn, until);
            match waited {
                Ok(Link::Open) => self.host_frames(),
                _ => return None,
            }
        }
    }

    /// All apps are back, or have gone.
    fn host_settled(&mut self) {
        let Some(host) = &mut self.host else { return };
        host.settled = true;
        host.returning.clear();
        self.primary_offers.clear();
        let lost = host.windows.drain().count();
        let pending = std::mem::take(&mut host.lock_pending);
        let took = host.since.elapsed();
        info!(
            lost_windows = lost,
            took_ms = took.as_millis(),
            "apps are back"
        );
        // A window that came back without content (it unmapped while Poise was gone) gives its
        // place back, as any toplevel that is not mapped: it opens again when it draws.
        let blank: Vec<(WindowId, WlSurface)> = self
            .window_toplevels
            .iter()
            .filter_map(|(&window, toplevel)| {
                let surface = toplevel.wl_surface();
                let sid = self.surface_to_id.get(&surface.id())?;
                let drawn = self.scene.surfaces.get(*sid).and_then(|s| s.live_buffer);
                drawn.is_none().then(|| (window, surface.clone()))
            })
            .collect();
        for (window, surface) in blank {
            if let Some(toplevel) = self.unmap_toplevel(window, &surface) {
                self.pending_toplevels.insert(surface.id(), toplevel);
            }
        }
        if pending
            && matches!(
                &self.session_lock,
                SessionLockStatus::Locked { owner: None, .. }
            )
        {
            // The app that wanted the lock has gone before it held.
            self.session_lock = SessionLockStatus::Unlocked;
            self.sync_world_lock();
        }
        if !self.is_session_locked() {
            self.refresh_keyboard_focus();
        }
        self.sync_scene(0.0);
        // Windows of the session that never came back (they were never in `World`) go; the
        // shell animates again, and the pointer entering what is under it moves no focus.
        self.deliver(&poise_shell::Event::Restored);
        let now = self.now_ms() as u32;
        self.forward_pointer_motion_unconstrained(self.pointer_pos, now);
        self.refresh_pointer_constraint();
        self.scene.damage.mark_full();
    }

    /// Whether `client` may lock the screen: while an app that holds the lock is on its way back,
    /// only that one.
    pub(crate) fn may_lock(&self, client: Option<&Client>) -> bool {
        let Some(host) = &self.host else { return true };
        if !host.returning.values().any(|lock| *lock) {
            return true;
        }
        client
            .and_then(host_info)
            .is_some_and(|i| host.returning.get(&i.id) == Some(&true))
    }

    /// Whether the screen was locked before this Poise and that lock has no owner yet.
    pub(crate) fn inherits_confirmed_lock(&self) -> bool {
        matches!(
            &self.session_lock,
            SessionLockStatus::Locked { owner: None, .. }
        ) && self.host.as_ref().is_some_and(|h| !h.lock_pending)
    }

    /// Poise takes input and shows its outputs.
    pub(crate) fn host_ready(&mut self) {
        if let Some(host) = &mut self.host {
            let mut channel = host.channel.borrow_mut();
            channel.send(&FromPoise::Ready);
            let _ = channel.flush();
        }
    }

    /// Tell the host what the next Poise needs. Runs in every turn of the event loop, before the
    /// apps hear about it.
    pub(crate) fn report_to_host(&mut self) {
        // Messages that came while a device was being opened.
        if self
            .host
            .as_ref()
            .is_some_and(|h| !h.gone && !h.channel.borrow().waiting.is_empty())
        {
            self.host_frames();
        }
        let new_touchscreen = self.has_unsaved_touchscreen();
        let Some(host) = &mut self.host else { return };
        if host.gone {
            return;
        }
        let serial = next_serial();
        if serial.wrapping_sub(host.serial_told) >= SERIAL_STEP {
            host.serial_told = serial;
            host.channel
                .borrow_mut()
                .send(&FromPoise::Serial { serial });
        }
        let locked = match &self.session_lock {
            SessionLockStatus::Locked { owner, .. } => owner.is_some() || !host.lock_pending,
            _ => false,
        };
        if locked != host.lock_told {
            host.lock_told = locked;
            host.channel
                .borrow_mut()
                .send(&FromPoise::Locked { locked });
        }
        host.look_again = !new_touchscreen && host.looked.elapsed() < SNAPSHOT_EVERY;
        if !host.look_again {
            self.send_snapshot(false);
        }
        if let Some(host) = &mut self.host {
            let _ = host.channel.borrow_mut().flush();
        }
    }

    /// The seat got touch, and the saved state does not say so. That does not wait for its turn:
    /// the next Poise would take the capability away from apps that heard of it
    /// (`screen_device_removed` says why it must not go).
    fn has_unsaved_touchscreen(&self) -> bool {
        self.seat.get_touch().is_some()
            && self.host.as_ref().is_some_and(|h| {
                h.settled && !h.gone && h.last.as_ref().is_none_or(|last| !last.touchscreen)
            })
    }

    /// Save a new touchscreen before the apps hear of it.
    pub(crate) fn save_new_touchscreen(&mut self) {
        if self.has_unsaved_touchscreen() {
            self.report_to_host();
        }
    }

    fn send_snapshot(&mut self, last: bool) {
        if !self.host.as_ref().is_some_and(|h| h.settled) {
            return;
        }
        let shell = self.shell.get().snapshot();
        let mut shell = match serde_json::from_slice::<serde_json::Value>(&shell) {
            Ok(serde_json::Value::Object(shell)) => shell,
            Ok(_) | Err(_) => serde_json::Map::new(),
        };
        for key in ENGINE_KEYS {
            if shell.remove(*key).is_some() {
                warn!("the shell's snapshot has the engine's key {key:?}; it is left out");
            }
        }
        let mut snapshot = Snapshot {
            windows: self
                .window_toplevels
                .iter()
                .filter_map(|(window, toplevel)| {
                    let surface = toplevel.wl_surface();
                    let app = host_info(&surface.client()?)?.id;
                    Some((*window, app, surface.id().protocol_id()))
                })
                .collect(),
            // The engine gives the window ids out; the next Poise goes on from its counter.
            next_window_id: Some(self.world.next_window_id()),
            window_token: Some(self.world.window_token().to_owned()),
            shell,
            xkb_layout: self.xkb_layout_names().1 as u32,
            pointer: (self.pointer_pos.x, self.pointer_pos.y),
            touchscreen: self.seat.get_touch().is_some(),
            suspended: self.suspension.told(),
            outputs_off: self
                .world
                .outputs()
                .filter(|(id, _)| {
                    self.plan.outputs_off.contains(id) && !self.failed_to_light.contains(id)
                })
                .map(|(_, o)| o.name.clone())
                .collect(),
            settings: self.engine_settings(),
        };
        snapshot.windows.sort_unstable_by_key(|(w, ..)| *w);
        let dh = self.display_handle.backend_handle();
        let Some(host) = &mut self.host else { return };
        host.looked = Instant::now();
        if let Some(old) = &host.last {
            if *old == snapshot {
                return;
            }
            let pointer = std::mem::replace(&mut snapshot.pointer, old.pointer);
            let only_pointer = *old == snapshot;
            snapshot.pointer = pointer;
            if only_pointer && !last && host.moved.elapsed() < POINTER_EVERY {
                host.look_again = true;
                return;
            }
        }
        host.moved = host.looked;
        match serde_json::to_value(&snapshot) {
            Ok(data) => host
                .channel
                .borrow_mut()
                .send(&FromPoise::Snapshot { data }),
            Err(err) => error!("cannot write the session: {err}"),
        }
        host.last = Some(snapshot);
        host.apps
            .retain(|_, app| dh.get_client_data(app.client.clone()).is_ok());
    }

    /// When to look at the session state again although nothing happens.
    pub(crate) fn next_host_deadline(&self) -> Option<Duration> {
        let host = self.host.as_ref()?;
        if host.gone {
            return None;
        }
        let channel = host.channel.borrow();
        if !channel.waiting.is_empty() {
            return Some(Duration::ZERO);
        }
        if channel.conn.queued() > 0 {
            return Some(Duration::from_millis(5));
        }
        drop(channel);
        host.look_again
            .then(|| SNAPSHOT_EVERY.saturating_sub(host.looked.elapsed()))
    }

    /// Poise stops. `quit` ends the session; otherwise the host starts Poise again.
    pub(crate) fn leave_host(&mut self, quit: bool) {
        if self.host.as_ref().is_none_or(|h| h.gone) {
            return;
        }
        self.report_to_host();
        self.send_snapshot(true);
        let Some(host) = &mut self.host else { return };
        let serial = next_serial();
        let mut channel = host.channel.borrow_mut();
        channel.send(&FromPoise::Serial { serial });
        if quit {
            channel.send(&FromPoise::Quit);
        }
        let until = Instant::now() + Duration::from_secs(1);
        while channel.conn.queued() > 0 && matches!(wait(&mut channel.conn, until), Ok(Link::Open))
        {
        }
        drop(channel);
        debug!(quit, "left poise-host");
        host.gone = true;
    }
}

fn next_serial() -> u32 {
    SERIAL_COUNTER.next_serial().into()
}

/// What the host says about `client`. `None` when the client connected to Poise itself.
pub(crate) fn host_info(client: &Client) -> Option<&ClientInfo> {
    client.get_data::<PoiseClientState>()?.host.as_ref()
}

#[cfg(test)]
mod tests {
    use super::*;
    use poise_host::wire::HeldFd;

    fn pair() -> (Channel, Conn) {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let channel = Channel::new(Conn::new(ours, FdCount::default()).unwrap());
        (channel, Conn::new(theirs, FdCount::default()).unwrap())
    }

    fn host_says(host: &mut Conn, message: &FromHost, file: Option<&str>) {
        let fds = file
            .map(|f| {
                vec![HeldFd::new(
                    std::fs::File::open(f).unwrap().into(),
                    &FdCount::default(),
                )]
            })
            .unwrap_or_default();
        host.send_frame(&serde_json::to_vec(message).unwrap(), fds);
        while host.queued() > 0 {
            assert_eq!(host.flush(), Link::Open);
        }
    }

    fn target(fd: &OwnedFd) -> String {
        std::fs::read_link(format!("/proc/self/fd/{}", fd.as_raw_fd()))
            .unwrap()
            .to_string_lossy()
            .into_owned()
    }

    fn app(id: u64) -> ClientInfo {
        ClientInfo {
            id,
            pid: 1,
            uid: 0,
            gid: 0,
            sandbox: None,
            xwayland: false,
            replay: false,
            lock: false,
        }
    }

    #[test]
    fn a_device_arrives_after_other_messages_and_their_descriptors() {
        let (mut channel, mut host) = pair();
        host_says(&mut host, &FromHost::Client(app(7)), Some("/dev/null"));
        host_says(&mut host, &FromHost::Pause, None);
        let opened = FromHost::DeviceOpened {
            id: 1,
            path: "/dev/dri/card9".into(),
            error: None,
        };
        host_says(&mut host, &opened, Some("/dev/zero"));
        let fd = channel.open_device(Path::new("/dev/dri/card9")).unwrap();
        assert_eq!(target(&fd), "/dev/zero");
        // The host got the request.
        host.read();
        let frame = host.next_frame(MAX_FRAME).unwrap().unwrap();
        let request: FromPoise = serde_json::from_slice(&frame).unwrap();
        assert!(
            matches!(request, FromPoise::OpenDevice { id: 1, ref path } if path == "/dev/dri/card9")
        );
        // What came before waits, in order, with its own descriptor.
        let (message, fds) = channel.next().unwrap().unwrap();
        assert!(matches!(message, FromHost::Client(ref i) if i.id == 7));
        assert_eq!(target(&fds[0]), "/dev/null");
        assert!(matches!(
            channel.next().unwrap().unwrap().0,
            FromHost::Pause
        ));
        assert!(channel.next().unwrap().is_none());
    }

    #[test]
    fn a_refused_device_is_an_error() {
        let (mut channel, mut host) = pair();
        let refused = FromHost::DeviceOpened {
            id: 1,
            path: "/dev/dri/card0".into(),
            error: Some("not an allowed card".into()),
        };
        host_says(&mut host, &refused, None);
        let err = channel
            .open_device(Path::new("/dev/dri/card0"))
            .unwrap_err();
        assert!(err.to_string().contains("not an allowed card"), "{err}");
    }

    #[test]
    fn a_host_that_is_gone_is_an_error() {
        let (mut channel, host) = pair();
        drop(host);
        assert!(channel.open_device(Path::new("/dev/dri/card0")).is_err());
    }

    #[test]
    fn a_snapshot_of_a_build_before_the_settings_reads() {
        let old = serde_json::json!({
            "windows": [], "wm": {}, "layer_effects": [], "xkb_layout": 1,
            "pointer": [3.0, 4.0], "outputs_off": ["DP-1"],
        });
        let read: Snapshot = serde_json::from_value(old).unwrap();
        assert_eq!(read.settings, EngineSettings::default());
        assert_eq!(read.outputs_off, ["DP-1"]);
        assert!(read.shell.contains_key("wm"));
    }
}
