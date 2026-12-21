//! Poise's side of `poise-host` (see `docs/LIVE_SWITCH.md`).
//!
//! The host owns the connections of all apps. It starts Poise with one end of a control socket
//! (`--host-fd`), hands over the apps, and replays their objects when Poise is not the first of the
//! session. Poise tells the host the protocols it speaks, and what the next Poise needs.

use std::collections::{HashMap, HashSet};
use std::io;
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::time::{Duration, Instant};

use calloop::generic::Generic;
use calloop::{Interest, LoopHandle, Mode, PostAction};
use poise_config::{FocusFollowsMouse, PoiseConfig, XwaylandMode};
use poise_host::control::{
    ClientInfo, FromHost, FromPoise, Hello, Lock, MAX_FRAME, PROTOCOL, Welcome, Xwayland,
};
use poise_host::wire::{Conn, FdCount, Link};
use poise_math::Point;
use poise_wm::{LayerEffects, SESSION_FORMAT, WindowId, WmSession};
use serde::{Deserialize, Serialize};
use smithay::reexports::wayland_server::backend::ClientId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, Resource};
use smithay::utils::SERIAL_COUNTER;
use tracing::{debug, error, info, warn};

use crate::state::{PoiseClientState, PoiseState, SessionLockStatus};
use crate::xwayland::find_satellite;

/// How long the host may take to answer.
const WELCOME_LIMIT: Duration = Duration::from_secs(20);
/// The first frame waits so long for the apps to be back.
const HOLD_LIMIT: Duration = Duration::from_millis(1500);
/// Least time between two looks at the session state.
const SNAPSHOT_EVERY: Duration = Duration::from_millis(16);
/// The same when only the pointer has moved.
const POINTER_EVERY: Duration = Duration::from_millis(250);
/// The host leaves room for more than this many between two reports.
const SERIAL_STEP: u32 = 1000;

/// What the next Poise gets. The host keeps it without looking inside.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Snapshot {
    wm: WmSession,
    /// Each window with its app and the id of its surface.
    windows: Vec<(WindowId, u64, u32)>,
    /// What `layer_effects` commands changed since the config was read.
    #[serde(default)]
    layer_effects: Vec<(String, LayerEffects)>,
    #[serde(default)]
    xkb_layout: u32,
    #[serde(default)]
    pointer: (f32, f32),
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

/// A host that has accepted this Poise.
pub struct HostConnection {
    conn: Conn,
    pub welcome: Welcome,
}

impl HostConnection {
    /// # Errors
    /// The host is gone, or cannot work with this build.
    pub fn connect(
        fd: &OwnedFd,
        config: &PoiseConfig,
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
            snapshot_format: pretend.snapshot_format.unwrap_or(SESSION_FORMAT),
        };
        send(&mut conn, &FromPoise::Hello(hello));
        let until = Instant::now() + WELCOME_LIMIT;
        loop {
            let link = wait(&mut conn, until)?;
            if let Some(frame) = conn.next_frame(MAX_FRAME).map_err(|e| e.to_string())? {
                return match serde_json::from_slice(&frame)? {
                    FromHost::Welcome(welcome) => Ok(Self { conn, welcome }),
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
    conn: Conn,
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
    /// `animate_layout` of the config; off while windows return to their places.
    animate: bool,
    gone: bool,
}

impl PoiseState {
    /// Whether startup commands must run: not when the apps are still there.
    #[must_use]
    pub fn is_first_start(&self) -> bool {
        self.host.as_ref().is_none_or(|h| h.first)
    }

    /// `DISPLAY` for apps when the host runs XWayland.
    pub(crate) fn host_x_display(&self) -> Option<String> {
        self.host.as_ref()?.x_display.clone()
    }

    /// Go on where the last Poise ended. Call this when the outputs are known.
    pub fn join_host(&mut self, host: HostConnection, handle: &LoopHandle<'static, Self>) {
        let HostConnection { conn, welcome } = host;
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
            animate: self.fx().is_some_and(|fx| fx.config.animate_layout),
            gone: false,
            conn,
        };
        if let Some(fx) = self.fx_mut() {
            fx.config.animate_layout = false;
        }
        if let Some(data) = welcome.snapshot {
            match serde_json::from_value::<Snapshot>(data) {
                Ok(snapshot) => link.windows = self.restore(snapshot),
                Err(err) => warn!("cannot read the last session, laying it out anew: {err}"),
            }
        }
        // SAFETY: the connection is open.
        let fd = unsafe { BorrowedFd::borrow_raw(link.conn.raw_fd()) }.try_clone_to_owned();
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

    fn restore(&mut self, snapshot: Snapshot) -> HashMap<(u64, u32), WindowId> {
        // Ids of the last Poise are never given to a new window, also when the tree is lost.
        self.world.raise_window_ids(snapshot.wm.next_window_id);
        let events = match self.wm.restore_session(snapshot.wm) {
            Ok(events) => events,
            Err(err) => {
                warn!("cannot restore the last session, laying it out anew: {err}");
                return HashMap::new();
            }
        };
        self.process_wm_events(events);
        for (namespace, effects) in snapshot.layer_effects {
            self.wm.layer_effects.insert(namespace, effects);
        }
        if snapshot.xkb_layout > 0
            && let Some(keyboard) = self.seat.get_keyboard()
        {
            keyboard.with_xkb_state(self, |mut xkb| {
                xkb.set_layout(smithay::input::keyboard::Layout(snapshot.xkb_layout));
            });
        }
        let pointer = Point::new(snapshot.pointer.0, snapshot.pointer.1);
        if self.wm.output_at(pointer).is_some() {
            self.pointer_pos = pointer;
        }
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
        HOLD_LIMIT
            .checked_sub(host.since.elapsed())
            .filter(|d| !d.is_zero())
    }

    fn read_host(&mut self) {
        let Some(host) = &mut self.host else { return };
        if host.gone {
            return;
        }
        let link = host.conn.read();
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

    fn host_frames(&mut self) {
        while let Some(host) = &mut self.host {
            let frame = match host.conn.next_frame(MAX_FRAME) {
                Ok(Some(frame)) => frame,
                Ok(None) => return,
                Err(err) => {
                    error!("bad frame from poise-host: {err}");
                    host.gone = true;
                    self.running = false;
                    return;
                }
            };
            match serde_json::from_slice(&frame) {
                Ok(FromHost::Client(info)) => self.add_app(info),
                Ok(FromHost::Surfaces { client, ids }) => {
                    if let Some(app) = host.apps.get_mut(&client) {
                        app.surfaces = ids.into_iter().collect();
                        app.known = true;
                    }
                }
                Ok(FromHost::Replayed { client }) => {
                    host.returning.remove(&client);
                }
                Ok(FromHost::Settled) => self.host_settled(),
                Ok(FromHost::Ping { id }) => {
                    send(&mut host.conn, &FromPoise::Pong { id });
                    let _ = host.conn.flush();
                }
                Ok(_) => {}
                Err(err) => warn!("cannot read a message from poise-host: {err}"),
            }
        }
    }

    fn add_app(&mut self, info: ClientInfo) {
        let Some(host) = &mut self.host else { return };
        let Some(fd) = host.conn.fds.pop_front() else {
            error!("poise-host sent an app without its connection");
            return;
        };
        // SAFETY: `fd` is open until the end of this function.
        let sock = unsafe { BorrowedFd::borrow_raw(fd.as_raw_fd()) }.try_clone_to_owned();
        let data = PoiseClientState {
            host: Some(info.clone()),
            ..PoiseClientState::default()
        };
        let client = sock.and_then(|sock| {
            let sock = UnixStream::from(sock);
            self.display_handle.insert_client(sock, Arc::new(data))
        });
        match client {
            Ok(client) => {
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
                let window = host.windows.remove(&(id, *old))?;
                return self
                    .wm
                    .window_to_node
                    .contains_key(&window)
                    .then_some(window);
            }
            // The host wrote the ids before the surfaces, but on another socket.
            match wait(&mut host.conn, until) {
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
        let lost: Vec<WindowId> = host.windows.drain().map(|(_, w)| w).collect();
        let pending = std::mem::take(&mut host.lock_pending);
        let animate = host.animate;
        let took = host.since.elapsed();
        // Also windows that the snapshot had without an app. They were never in `World`, so the WM
        // hears of them directly.
        let mut lost: HashSet<WindowId> = lost.into_iter().collect();
        lost.extend(
            self.wm
                .window_to_node
                .keys()
                .filter(|w| !self.window_toplevels.contains_key(w)),
        );
        info!(
            lost_windows = lost.len(),
            took_ms = took.as_millis(),
            "apps are back"
        );
        for window in lost {
            let events = self.wm.close_window(window);
            self.process_wm_events(events);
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
        if let Some(fx) = self.fx_mut() {
            fx.config.animate_layout = animate;
        }
        let now = self.now_ms() as u32;
        // The pointer enters what is under it, but the focus stays where it was.
        let follows =
            std::mem::replace(&mut self.config.focus_follows_mouse, FocusFollowsMouse::No);
        self.forward_pointer_motion_unconstrained(self.pointer_pos, now);
        self.config.focus_follows_mouse = follows;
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
            send(&mut host.conn, &FromPoise::Ready);
            let _ = host.conn.flush();
        }
    }

    /// Tell the host what the next Poise needs. Runs in every turn of the event loop, before the
    /// apps hear about it.
    pub(crate) fn report_to_host(&mut self) {
        let Some(host) = &mut self.host else { return };
        if host.gone {
            return;
        }
        let serial = next_serial();
        if serial.wrapping_sub(host.serial_told) >= SERIAL_STEP {
            host.serial_told = serial;
            send(&mut host.conn, &FromPoise::Serial { serial });
        }
        let locked = match &self.session_lock {
            SessionLockStatus::Locked { owner, .. } => owner.is_some() || !host.lock_pending,
            _ => false,
        };
        if locked != host.lock_told {
            host.lock_told = locked;
            send(&mut host.conn, &FromPoise::Locked { locked });
        }
        host.look_again = host.looked.elapsed() < SNAPSHOT_EVERY;
        if !host.look_again {
            self.send_snapshot(false);
        }
        if let Some(host) = &mut self.host {
            let _ = host.conn.flush();
        }
    }

    fn send_snapshot(&mut self, last: bool) {
        if !self.host.as_ref().is_some_and(|h| h.settled) {
            return;
        }
        let config = &self.config.layer_effects;
        let mut wm = self.wm.session();
        // The engine gives the window ids out; the next Poise goes on from its counter.
        wm.next_window_id = wm.next_window_id.max(self.world.next_window_id());
        let mut snapshot = Snapshot {
            wm,
            windows: self
                .window_toplevels
                .iter()
                .filter_map(|(window, toplevel)| {
                    let surface = toplevel.wl_surface();
                    let app = host_info(&surface.client()?)?.id;
                    Some((*window, app, surface.id().protocol_id()))
                })
                .collect(),
            layer_effects: self
                .wm
                .layer_effects
                .iter()
                .filter(|(name, fx)| !config.iter().any(|(n, f)| n == *name && f == *fx))
                .map(|(name, fx)| (name.clone(), fx.clone()))
                .collect(),
            xkb_layout: self.xkb_layout_names().1 as u32,
            pointer: (self.pointer_pos.x, self.pointer_pos.y),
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
            Ok(data) => send(&mut host.conn, &FromPoise::Snapshot { data }),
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
        if host.conn.queued() > 0 {
            return Some(Duration::from_millis(5));
        }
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
        send(&mut host.conn, &FromPoise::Serial { serial });
        if quit {
            send(&mut host.conn, &FromPoise::Quit);
        }
        let until = Instant::now() + Duration::from_secs(1);
        while host.conn.queued() > 0 && matches!(wait(&mut host.conn, until), Ok(Link::Open)) {}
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
