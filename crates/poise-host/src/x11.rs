//! The X display: its lock file and listening sockets, and how `xwayland-satellite` is started with
//! them. Poise uses this without a host; with one, the host does, so that X11 apps survive a switch.

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::os::fd::{AsRawFd, RawFd};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{SocketAddr, UnixListener};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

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

    /// Copies of the listening sockets, to wait for the first X11 app.
    #[must_use]
    pub fn listeners(&self) -> Vec<UnixListener> {
        std::iter::once(&self.unix)
            .chain(self.abstract_.as_ref())
            .filter_map(|l| l.try_clone().ok())
            .collect()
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
                // The socket in the file system is enough.
                Err(_) => None,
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
pub const QUICK_EXIT: Duration = Duration::from_secs(10);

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

/// `xwayland-satellite` with the X sockets, as a client of the Wayland socket `wayland_display`.
#[must_use]
pub fn satellite_command(bin: &Path, display: &XDisplay, wayland_display: &str) -> Command {
    let listen_fds = display.listener_fds();
    let mut cmd = Command::new(bin);
    cmd.arg(display.name());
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
    cmd.env("WAYLAND_DISPLAY", wayland_display)
        .env_remove("WAYLAND_SOCKET")
        .env_remove("DISPLAY");
    // SAFETY: runs in the forked child before exec; fcntl is async-signal-safe and only
    // touches descriptors this process owns.
    unsafe {
        cmd.pre_exec(move || {
            for &fd in &listen_fds {
                let flags = libc::fcntl(fd, libc::F_GETFD);
                if flags < 0 || libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    cmd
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
