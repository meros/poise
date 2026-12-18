//! XWayland through `xwayland-satellite`, started lazily on the first X11 connection.
//!
//! Poise reserves an X display (`/tmp/.X<n>-lock`, the `/tmp/.X11-unix/X<n>` socket and its
//! abstract twin) at startup and exports `DISPLAY=:<n>` to everything it spawns. Nothing runs
//! until an X11 client connects: the first connection wakes a calloop source, which starts
//! `xwayland-satellite :<n> -listenfd <fd> -listenfd <fd>` with the listening sockets inherited,
//! so satellite (and the Xwayland it launches) accepts that very connection. If satellite exits,
//! the sources are re-armed and the next X11 client starts it again.
//!
//! Satellite connects like any Wayland client and Poise recognises it by its peer pid (the process
//! Poise spawned): every toplevel from that client is an X11 window
//! (`shell: "xwayland"`, `class` = `WM_CLASS`). See `docs/ARCHITECTURE.md` (XWayland) for why
//! Poise uses satellite instead of Smithay's built-in `X11Wm`.

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::os::fd::{AsRawFd, RawFd};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{SocketAddr, UnixListener};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::time::{Duration, Instant};

use calloop::channel::{Event as ChannelEvent, Sender, channel};
use calloop::generic::Generic;
use calloop::timer::{TimeoutAction, Timer};
use calloop::{Interest, LoopHandle, Mode, PostAction, RegistrationToken};
use poise_config::XwaylandMode;
use serde_json::json;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use tracing::{debug, info, warn};

use crate::state::PoiseState;

/// Environment variable naming the `xwayland-satellite` binary (default: found on `PATH`).
pub const SATELLITE_ENV: &str = "POISE_XWAYLAND_SATELLITE";

const X11_SOCKET_DIR: &str = "/tmp/.X11-unix";
const MAX_DISPLAY: u32 = 64;

/// A reserved X display: lock file plus listening sockets, released on drop.
pub struct XDisplay {
    pub number: u32,
    lock_path: PathBuf,
    socket_path: PathBuf,
    unix: UnixListener,
    abstract_: Option<UnixListener>,
}

impl XDisplay {
    /// `:<n>`
    #[must_use]
    pub fn name(&self) -> String {
        format!(":{}", self.number)
    }

    fn listener_fds(&self) -> Vec<RawFd> {
        std::iter::once(self.unix.as_raw_fd())
            .chain(self.abstract_.as_ref().map(AsRawFd::as_raw_fd))
            .collect()
    }

    /// Reserve the first free display number at or above `start`.
    pub fn reserve(start: u32) -> std::io::Result<Self> {
        ensure_socket_dir();
        let mut last_err = std::io::Error::other("no free X display");
        for n in start..MAX_DISPLAY {
            match Self::try_reserve(n) {
                Ok(d) => return Ok(d),
                Err(err) => last_err = err,
            }
        }
        Err(last_err)
    }

    fn try_reserve(n: u32) -> std::io::Result<Self> {
        let lock_path = PathBuf::from(format!("/tmp/.X{n}-lock"));
        let socket_path = PathBuf::from(format!("{X11_SOCKET_DIR}/X{n}"));
        acquire_lock(&lock_path)?;
        let release = |e: std::io::Error| {
            let _ = fs::remove_file(&lock_path);
            e
        };
        // Abstract socket first: if another X server owns it, the number is taken.
        let abstract_ =
            match SocketAddr::from_abstract_name(socket_path.as_os_str().as_encoded_bytes())
                .and_then(|addr| UnixListener::bind_addr(&addr))
            {
                Ok(l) => Some(l),
                Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => return Err(release(e)),
                Err(e) => {
                    debug!(
                        "abstract X11 socket unavailable ({e}); using the filesystem socket only"
                    );
                    None
                }
            };
        // The lock is ours, so a socket file left behind is stale.
        let _ = fs::remove_file(&socket_path);
        let unix = UnixListener::bind(&socket_path).map_err(release)?;
        for l in std::iter::once(&unix).chain(abstract_.as_ref()) {
            l.set_nonblocking(true).map_err(release)?;
        }
        Ok(Self {
            number: n,
            lock_path,
            socket_path,
            unix,
            abstract_,
        })
    }
}

impl Drop for XDisplay {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.socket_path);
        let _ = fs::remove_file(&self.lock_path);
    }
}

fn ensure_socket_dir() {
    let dir = Path::new(X11_SOCKET_DIR);
    if !dir.exists() && fs::create_dir_all(dir).is_ok() {
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o1777));
    }
}

/// Create `/tmp/.X<n>-lock` exclusively (X.org format: pid right-aligned in 10 columns), taking
/// over a lock whose owner is gone.
fn acquire_lock(path: &Path) -> std::io::Result<()> {
    for _ in 0..2 {
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o444)
            .open(path)
        {
            Ok(mut f) => {
                writeln!(f, "{:>10}", std::process::id())?;
                return Ok(());
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let owner = fs::read_to_string(path)
                    .ok()
                    .and_then(|s| s.trim().parse::<i32>().ok());
                let alive = owner.is_some_and(|pid| {
                    // SAFETY: signal 0 only checks that the process exists.
                    let rc = unsafe { libc::kill(pid, 0) };
                    rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
                });
                if alive {
                    return Err(e);
                }
                fs::remove_file(path)?;
            }
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other("X lock file keeps reappearing"))
}

/// An exit sooner than this after start counts as a failed start.
const QUICK_EXIT: Duration = Duration::from_secs(10);

/// Delay before re-arming lazy start after `failures` quick exits in a row: 1 s doubling to 60 s.
#[must_use]
pub fn restart_backoff(failures: u32) -> Duration {
    Duration::from_secs(1u64 << failures.saturating_sub(1).min(6)).min(Duration::from_secs(60))
}

/// A `0700` runtime dir for satellite when the session has no `XDG_RUNTIME_DIR` (CI sandboxes).
fn private_runtime_dir() -> Option<PathBuf> {
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc::getuid() };
    let dir = std::env::temp_dir().join(format!("poise-runtime-{uid}"));
    fs::create_dir_all(&dir).ok()?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).ok()?;
    Some(dir)
}

/// Find `xwayland-satellite`: `$POISE_XWAYLAND_SATELLITE`, else the first match on `PATH`.
#[must_use]
pub fn find_satellite() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os(SATELLITE_ENV) {
        let p = PathBuf::from(p);
        return p.is_file().then_some(p);
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join("xwayland-satellite"))
        .find(|p| p.is_file())
}

/// XWayland integration state held by `PoiseState`.
#[derive(Default)]
pub struct XwaylandState {
    pub mode: XwaylandMode,
    pub display: Option<XDisplay>,
    satellite_bin: Option<PathBuf>,
    /// Pid of the running satellite; toplevels of the Wayland client with this pid are X11 windows.
    satellite_pid: Option<u32>,
    started_at: Option<Instant>,
    /// Satellite exits in a row that came soon after its start (crash loop guard).
    quick_failures: u32,
    wake_sources: Vec<RegistrationToken>,
    exit_tx: Option<Sender<ExitStatus>>,
    loop_handle: Option<LoopHandle<'static, PoiseState>>,
    /// How many times satellite has been started (for IPC and tests).
    pub starts: u32,
}

impl XwaylandState {
    /// `DISPLAY` for spawned commands, when XWayland is enabled.
    #[must_use]
    pub fn display_name(&self) -> Option<String> {
        self.display.as_ref().map(XDisplay::name)
    }

    #[must_use]
    pub fn is_running(&self) -> bool {
        self.satellite_pid.is_some()
    }
}

impl Drop for XwaylandState {
    fn drop(&mut self) {
        if let Some(pid) = self.satellite_pid.take() {
            // SAFETY: plain kill(2) on the child we spawned.
            unsafe {
                libc::kill(pid as i32, libc::SIGTERM);
            }
        }
    }
}

impl PoiseState {
    /// Reserve the X display and arm lazy start (or start now for `xwayland force`).
    ///
    /// Call once per backend, after `PoiseState` exists and before startup `exec`s run, so they
    /// inherit `DISPLAY`.
    pub fn start_xwayland(&mut self, handle: &LoopHandle<'static, Self>) {
        let mode = self.config.xwayland;
        self.xwayland.mode = mode;
        if mode == XwaylandMode::Disable {
            info!("xwayland disabled by config");
            return;
        }
        let Some(bin) = find_satellite() else {
            warn!("xwayland-satellite not found (PATH or ${SATELLITE_ENV}); X11 apps will not run");
            return;
        };
        let display = match XDisplay::reserve(0) {
            Ok(d) => d,
            Err(err) => {
                warn!("could not reserve an X display ({err}); X11 apps will not run");
                return;
            }
        };
        let display_name = display.name();
        info!(display = %display_name, satellite = %bin.display(), ?mode, "xwayland ready (lazy)");

        let (tx, rx) = channel::<ExitStatus>();
        if let Err(err) = handle.insert_source(rx, |event, _, state| {
            if let ChannelEvent::Msg(status) = event {
                state.on_satellite_exit(status);
            }
        }) {
            warn!("xwayland: cannot watch satellite exits: {err}");
            return;
        }

        let mut tokens = Vec::new();
        let listeners: Vec<UnixListener> = std::iter::once(&display.unix)
            .chain(display.abstract_.as_ref())
            .filter_map(|l| l.try_clone().ok())
            .collect();
        for listener in listeners {
            match handle.insert_source(
                Generic::new(listener, Interest::READ, Mode::Level),
                |_, _, state| {
                    state.spawn_satellite();
                    Ok(PostAction::Disable)
                },
            ) {
                Ok(t) => tokens.push(t),
                Err(err) => warn!("xwayland: cannot watch X socket: {err}"),
            }
        }

        self.xwayland.display = Some(display);
        self.xwayland.satellite_bin = Some(bin);
        self.xwayland.wake_sources = tokens;
        self.xwayland.exit_tx = Some(tx);
        self.xwayland.loop_handle = Some(handle.clone());

        if mode == XwaylandMode::Force {
            self.spawn_satellite();
        }
    }

    fn set_wake_sources(&self, enabled: bool) {
        let Some(handle) = &self.xwayland.loop_handle else {
            return;
        };
        for token in &self.xwayland.wake_sources {
            let res = if enabled {
                handle.enable(token)
            } else {
                handle.disable(token)
            };
            if let Err(err) = res {
                warn!("xwayland: cannot re-arm X socket source: {err}");
            }
        }
    }

    /// Start xwayland-satellite with the X sockets and a private Wayland connection.
    fn spawn_satellite(&mut self) {
        if self.xwayland.is_running() {
            return;
        }
        let (Some(display), Some(bin), Some(tx)) = (
            self.xwayland.display.as_ref(),
            self.xwayland.satellite_bin.clone(),
            self.xwayland.exit_tx.clone(),
        ) else {
            return;
        };
        let display_name = display.name();
        let listen_fds = display.listener_fds();

        let mut cmd = Command::new(&bin);
        cmd.arg(&display_name);
        for fd in &listen_fds {
            cmd.arg("-listenfd").arg(fd.to_string());
        }
        // Satellite binds its own socket for Xwayland in $XDG_RUNTIME_DIR and panics without it.
        if std::env::var_os("XDG_RUNTIME_DIR").is_none()
            && let Some(dir) = private_runtime_dir()
        {
            cmd.env("XDG_RUNTIME_DIR", dir);
        }
        // Xwayland loaded against Poise's Mesa build segfaults at startup.
        crate::child_env::sanitize_child_env(&mut cmd);
        // Never hand satellite a connection through WAYLAND_SOCKET: it starts Xwayland before it
        // connects itself, so Xwayland would inherit the variable and steal the connection.
        cmd.env("WAYLAND_DISPLAY", &self.wayland_display_name)
            .env_remove("WAYLAND_SOCKET")
            .env_remove("DISPLAY");
        let inherit = listen_fds;
        // SAFETY: runs in the forked child before exec; fcntl is async-signal-safe and only
        // touches descriptors this process owns.
        unsafe {
            cmd.pre_exec(move || {
                for &fd in &inherit {
                    let flags = libc::fcntl(fd, libc::F_GETFD);
                    if flags < 0 || libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }

        match cmd.spawn() {
            Ok(mut child) => {
                let pid = child.id();
                info!(display = %display_name, pid, "started xwayland-satellite");
                self.xwayland.satellite_pid = Some(pid);
                self.xwayland.started_at = Some(Instant::now());
                self.xwayland.starts += 1;
                self.set_wake_sources(false);
                let spawned = std::thread::Builder::new()
                    .name("poise-xwayland-wait".into())
                    .spawn(move || {
                        if let Ok(status) = child.wait() {
                            let _ = tx.send(status);
                        }
                    });
                if let Err(err) = spawned {
                    warn!("xwayland: cannot watch satellite: {err}");
                }
            }
            Err(err) => {
                warn!("xwayland: failed to start {}: {err}", bin.display());
            }
        }
    }

    fn on_satellite_exit(&mut self, status: ExitStatus) {
        self.xwayland.satellite_pid = None;
        let uptime = self
            .xwayland
            .started_at
            .take()
            .map_or(Duration::MAX, |t| t.elapsed());
        if uptime >= QUICK_EXIT {
            self.xwayland.quick_failures = 0;
            warn!(%status, "xwayland-satellite exited; restarting on the next X11 connection");
            self.set_wake_sources(true);
            return;
        }
        self.xwayland.quick_failures += 1;
        let delay = restart_backoff(self.xwayland.quick_failures);
        warn!(
            %status,
            failures = self.xwayland.quick_failures,
            delay_secs = delay.as_secs(),
            "xwayland-satellite exited right after starting; backing off before re-arming"
        );
        let Some(handle) = self.xwayland.loop_handle.clone() else {
            return;
        };
        if let Err(err) = handle.insert_source(Timer::from_duration(delay), |_, _, state| {
            if !state.xwayland.is_running() {
                state.set_wake_sources(true);
            }
            TimeoutAction::Drop
        }) {
            warn!("xwayland: cannot schedule re-arm: {err}");
            self.set_wake_sources(true);
        }
    }

    /// Whether a surface belongs to the xwayland-satellite client (an X11 window).
    #[must_use]
    pub fn is_xwayland_surface(&self, surface: &WlSurface) -> bool {
        let Some(satellite_pid) = self.xwayland.satellite_pid else {
            return false;
        };
        self.display_handle
            .get_client(surface.id())
            .ok()
            .and_then(|c| c.get_credentials(&self.display_handle).ok())
            .is_some_and(|creds| u32::try_from(creds.pid) == Ok(satellite_pid))
    }

    /// `DISPLAY` to set (or remove) on a spawned command.
    pub(crate) fn apply_display_env(&self, cmd: &mut Command) {
        match self.xwayland.display_name() {
            Some(d) => cmd.env("DISPLAY", d),
            None => cmd.env_remove("DISPLAY"),
        };
    }

    /// `poise_xwayland` IPC command: report the X display and satellite state.
    pub(crate) fn xwayland_ipc_status(&self) -> String {
        json!([{
            "success": true,
            "mode": self.xwayland.mode,
            "display": self.xwayland.display_name(),
            "running": self.xwayland.is_running(),
            "starts": self.xwayland.starts,
        }])
        .to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crash_loop_backoff_doubles_and_caps() {
        assert_eq!(restart_backoff(1), Duration::from_secs(1));
        assert_eq!(restart_backoff(2), Duration::from_secs(2));
        assert_eq!(restart_backoff(4), Duration::from_secs(8));
        assert_eq!(restart_backoff(7), Duration::from_secs(60));
        assert_eq!(restart_backoff(50), Duration::from_secs(60));
    }

    #[test]
    fn reserves_distinct_displays_and_releases_them() {
        let a = XDisplay::reserve(40).expect("reserve first display");
        let b = XDisplay::reserve(40).expect("reserve second display");
        assert_ne!(a.number, b.number);
        let lock = a.lock_path.clone();
        let sock = a.socket_path.clone();
        assert!(lock.exists() && sock.exists());
        assert_eq!(a.name(), format!(":{}", a.number));
        drop(a);
        assert!(
            !lock.exists() && !sock.exists(),
            "drop releases the display"
        );
    }
}
