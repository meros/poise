//! Small wrappers around system calls that the standard library does not have.

use std::io;
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::process::Command;
use std::time::Duration;

pub use crate::logger::log;

/// Stack of the host's helper threads: it is locked into memory with the rest.
const HELPER_STACK: usize = 256 * 1024;

/// Start a helper thread that never gets the signals that the host's loop reads.
///
/// # Errors
/// No thread can be made.
pub fn thread(name: &str, f: impl FnOnce() + Send + 'static) -> io::Result<()> {
    let builder = std::thread::Builder::new()
        .name(name.into())
        .stack_size(HELPER_STACK);
    // SAFETY: plain signal set calls on local sets. The new thread inherits the mask; SIGXCPU is
    // the watchdog of `steady` and stays open.
    unsafe {
        let mut all: libc::sigset_t = std::mem::zeroed();
        let mut old: libc::sigset_t = std::mem::zeroed();
        libc::sigfillset(&raw mut all);
        libc::sigdelset(&raw mut all, libc::SIGXCPU);
        libc::pthread_sigmask(libc::SIG_SETMASK, &raw const all, &raw mut old);
        let made = builder.spawn(f);
        libc::pthread_sigmask(libc::SIG_SETMASK, &raw const old, std::ptr::null_mut());
        made.map(drop)
    }
}

/// Wakes a thread that waits in [`poll`]. Rings until it is cleared.
#[derive(Debug)]
pub struct Bell(OwnedFd);

impl Bell {
    /// # Errors
    /// Out of descriptors.
    pub fn new() -> io::Result<Self> {
        // SAFETY: the new descriptor is ours.
        unsafe {
            let fd = libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC);
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(OwnedFd::from_raw_fd(fd)))
        }
    }

    pub fn ring(&self) {
        let one = 1u64;
        // SAFETY: writes 8 bytes from a local. A full counter rings already.
        unsafe { libc::write(self.0.as_raw_fd(), (&raw const one).cast(), 8) };
    }

    pub fn clear(&self) {
        let mut count = 0u64;
        // SAFETY: reads 8 bytes into a local, and does not wait.
        unsafe { libc::read(self.0.as_raw_fd(), (&raw mut count).cast(), 8) };
    }

    #[must_use]
    pub fn raw_fd(&self) -> RawFd {
        self.0.as_raw_fd()
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Peer {
    pub pid: i32,
    pub uid: u32,
    pub gid: u32,
}

/// # Errors
/// The socket has no peer credentials.
pub fn peer(sock: &UnixStream) -> io::Result<Peer> {
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `cred` and `len` are valid for the call.
    let rc = unsafe {
        libc::getsockopt(
            sock.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut cred).cast(),
            &raw mut len,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(Peer {
        pid: cred.pid,
        uid: cred.uid,
        gid: cred.gid,
    })
}

#[must_use]
pub fn uid() -> u32 {
    // SAFETY: always succeeds.
    unsafe { libc::getuid() }
}

/// Raise the limit of open files to the maximum. Returns the old limit (for children, because old
/// programs use `select`) and the new one.
#[must_use]
pub fn raise_file_limit() -> (libc::rlimit, u64) {
    let mut old = libc::rlimit {
        rlim_cur: 1024,
        rlim_max: 1024,
    };
    // SAFETY: valid pointers to a local struct.
    unsafe {
        libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut old);
        let new = libc::rlimit {
            rlim_cur: old.rlim_max,
            rlim_max: old.rlim_max,
        };
        if libc::setrlimit(libc::RLIMIT_NOFILE, &raw const new) == 0 {
            return (old, new.rlim_cur);
        }
    }
    (old, old.rlim_cur)
}

/// Connect to a Unix socket without waiting for the other side to accept: a full queue is an error.
///
/// # Errors
/// Nobody listens there, or too many wait already.
pub fn connect_now(path: &std::path::Path) -> io::Result<UnixStream> {
    use std::os::unix::ffi::OsStrExt;
    // SAFETY: an all-zero sockaddr_un is valid.
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    let bytes = path.as_os_str().as_bytes();
    // The last byte stays zero.
    if bytes.len() >= addr.sun_path.len() {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    for (to, from) in addr.sun_path.iter_mut().zip(bytes) {
        *to = *from as libc::c_char;
    }
    // SAFETY: the new descriptor is ours, and `addr` is a whole sockaddr_un.
    unsafe {
        let kind = libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC;
        let fd = libc::socket(libc::AF_UNIX, kind, 0);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let sock = UnixStream::from_raw_fd(fd);
        let len = size_of::<libc::sockaddr_un>() as libc::socklen_t;
        if libc::connect(fd, (&raw const addr).cast(), len) < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(sock)
    }
}

/// Give a child the normal limits and signal mask, and let it inherit `keep`. A child with `keep`
/// is a Poise, which dies with the host: it must not hold on to the devices when the login goes
/// on without a host.
pub fn prepare_child(cmd: &mut Command, files: libc::rlimit, keep: Option<RawFd>) {
    let busy = crate::steady::busy_limit_of_children();
    // SAFETY: runs in the forked child before exec and only makes async-signal-safe calls.
    unsafe {
        cmd.pre_exec(move || {
            libc::setrlimit(libc::RLIMIT_NOFILE, &raw const files);
            if let Some(busy) = &busy {
                libc::setrlimit(libc::RLIMIT_RTTIME, busy);
            }
            let mut none: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&raw mut none);
            libc::sigprocmask(libc::SIG_SETMASK, &raw const none, std::ptr::null_mut());
            if let Some(fd) = keep
                && (libc::fcntl(fd, libc::F_SETFD, 0) < 0
                    || libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) < 0)
            {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// A descriptor that becomes readable for SIGCHLD, SIGTERM, SIGINT and SIGHUP.
#[derive(Debug)]
pub struct Signals(OwnedFd);

impl Signals {
    /// # Errors
    /// The kernel refused.
    pub fn new() -> io::Result<Self> {
        // SAFETY: plain signal set calls on a local set; the new descriptor is ours.
        unsafe {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&raw mut set);
            for s in [libc::SIGCHLD, libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
                libc::sigaddset(&raw mut set, s);
            }
            libc::sigprocmask(libc::SIG_BLOCK, &raw const set, std::ptr::null_mut());
            let fd = libc::signalfd(-1, &raw const set, libc::SFD_NONBLOCK | libc::SFD_CLOEXEC);
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(OwnedFd::from_raw_fd(fd)))
        }
    }

    #[must_use]
    pub fn raw_fd(&self) -> RawFd {
        self.0.as_raw_fd()
    }

    /// Whether the host was told to stop.
    #[must_use]
    pub fn stop_requested(&self) -> bool {
        let mut stop = false;
        loop {
            // SAFETY: reads one struct into a local one of that size.
            let n = unsafe {
                let mut info: libc::signalfd_siginfo = std::mem::zeroed();
                let size = size_of::<libc::signalfd_siginfo>();
                let n = libc::read(self.raw_fd(), (&raw mut info).cast(), size);
                stop |= n > 0 && info.ssi_signo != libc::SIGCHLD as u32;
                n
            };
            if n <= 0 {
                return stop;
            }
        }
    }
}

/// Children that have ended: pid and wait status.
#[must_use]
pub fn reap() -> Vec<(i32, i32)> {
    let mut ended = Vec::new();
    loop {
        let mut status = 0;
        // SAFETY: valid pointer, does not wait.
        let pid = unsafe { libc::waitpid(-1, &raw mut status, libc::WNOHANG) };
        if pid <= 0 {
            return ended;
        }
        ended.push((pid, status));
    }
}

/// It ended by a fault of its own: not in order, and nobody killed it.
#[must_use]
pub const fn failed(status: i32) -> bool {
    if libc::WIFSIGNALED(status) {
        libc::WTERMSIG(status) != libc::SIGKILL
    } else {
        libc::WEXITSTATUS(status) != 0
    }
}

/// `status` in words.
#[must_use]
pub fn describe(status: i32) -> String {
    if libc::WIFSIGNALED(status) {
        format!("killed by signal {}", libc::WTERMSIG(status))
    } else {
        format!("exit code {}", libc::WEXITSTATUS(status))
    }
}

/// Wait at most `limit` for `pid` to have ended (a zombie or gone), so nothing it started in the
/// kernel can still land. A killed process ends at once unless it is inside a long syscall.
pub fn wait_dead(pid: i32, limit: Duration) {
    let until = std::time::Instant::now() + limit;
    loop {
        let ended = crate::diagnose::state(pid).is_none_or(|s| s == 'Z' || s == 'X');
        if ended || std::time::Instant::now() >= until {
            return;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

pub fn kill(pid: i32, signal: i32) {
    if pid > 1 {
        // SAFETY: plain kill(2) on a child that was not reaped yet.
        unsafe {
            libc::kill(pid, signal);
        }
    }
}

/// Wait for events. `None` waits for ever.
pub fn poll(fds: &mut [libc::pollfd], timeout: Option<Duration>) {
    let ms = timeout.map_or(-1, |t| {
        // Round up, so that a deadline has passed when this returns.
        i32::try_from(t.as_micros().div_ceil(1000)).unwrap_or(i32::MAX)
    });
    // SAFETY: a valid slice of pollfd.
    let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, ms) };
    if n < 0 {
        for p in fds {
            p.revents = 0;
        }
    }
}

/// Take an input device away from everybody who has this open file, for good, as logind does.
///
/// # Errors
/// It is no input device, or it is gone.
pub fn revoke_input(fd: BorrowedFd<'_>) -> io::Result<()> {
    /// `_IOW('E', 0x91, int)`
    const EVIOCREVOKE: libc::c_ulong = 0x4004_4591;
    // SAFETY: the call takes a number, 0, and touches no memory of ours.
    if unsafe { libc::ioctl(fd.as_raw_fd(), EVIOCREVOKE, 0) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Take an exclusive lock on a file without waiting.
#[must_use]
pub fn lock_file(file: &std::fs::File) -> bool {
    // SAFETY: an open descriptor.
    unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 }
}
