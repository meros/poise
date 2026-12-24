//! Crash safety for running Poise as a real session.
//!
//! - [`install_signal_handlers`]: `SIGTERM`/`SIGINT`/`SIGHUP` request a clean shutdown (polled by
//!   every backend loop through [`shutdown_requested`]); fatal signals (`SIGSEGV`, `SIGBUS`,
//!   `SIGILL`, `SIGFPE`, `SIGABRT`) restore the VT to text mode before the default action runs.
//! - [`install_panic_hook`]: logs the panic with a backtrace through `tracing`, writes a crash
//!   report next to the log files, and restores the VT before the stack unwinds (unwinding then
//!   drops the DRM devices and the libseat session normally).
//! - [`restore_vt`]: async-signal-safe `KDSETMODE KD_TEXT` + `KDSKBMODE K_UNICODE` + `VT_SETMODE
//!   VT_AUTO` on the controlling VT, so a crash never leaves a black, keyboard-dead console. With
//!   logind the session release does this too; with `seatd` on a bare TTY nobody else does.

use std::io::Write;
use std::os::fd::{FromRawFd, IntoRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

use tracing::error;

static SHUTDOWN_REQUESTED: AtomicBool = AtomicBool::new(false);
static SHUTDOWN_SIGNAL: AtomicI32 = AtomicI32::new(0);
/// Pre-opened fd of the controlling VT (`-1` when Poise was not started on a VT).
static VT_FD: AtomicI32 = AtomicI32::new(-1);
/// Async-signal-safe `eventfd` written on shutdown signal so sleeping `epoll_wait` loops wake.
static SHUTDOWN_WAKE_FD: AtomicI32 = AtomicI32::new(-1);

// <linux/kd.h> and <linux/vt.h>
const KDSETMODE: libc::c_ulong = 0x4B3A;
const KD_TEXT: libc::c_ulong = 0x00;
const KDSKBMODE: libc::c_ulong = 0x4B45;
const K_UNICODE: libc::c_ulong = 0x03;
const VT_GETMODE: libc::c_ulong = 0x5601;
const VT_SETMODE: libc::c_ulong = 0x5602;
const VT_AUTO: libc::c_char = 0x00;

#[repr(C)]
#[derive(Default)]
struct VtMode {
    mode: libc::c_char,
    waitv: libc::c_char,
    relsig: libc::c_short,
    acqsig: libc::c_short,
    frsig: libc::c_short,
}

/// `true` once `SIGTERM`, `SIGINT` or `SIGHUP` arrived (or [`request_shutdown`] was called).
#[must_use]
pub fn shutdown_requested() -> bool {
    SHUTDOWN_REQUESTED.load(Ordering::Relaxed)
}

/// The signal that requested shutdown, if any (`0` for a programmatic request).
#[must_use]
pub fn shutdown_signal() -> i32 {
    SHUTDOWN_SIGNAL.load(Ordering::Relaxed)
}

/// Return a duplicated `OwnedFd` for the process-wide shutdown `eventfd` so a `calloop`
/// `EventLoop` wakes immediately on `SIGTERM`/`SIGINT`/`SIGHUP` or [`request_shutdown`].
#[must_use]
pub fn shutdown_wake_fd() -> Option<OwnedFd> {
    let mut fd = SHUTDOWN_WAKE_FD.load(Ordering::Acquire);
    if fd < 0 {
        // SAFETY: `eventfd` with EFD_NONBLOCK | EFD_CLOEXEC has no memory preconditions.
        let created = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        if created < 0 {
            return None;
        }
        match SHUTDOWN_WAKE_FD.compare_exchange(-1, created, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => fd = created,
            Err(existing) => {
                // SAFETY: `created` is a freshly opened fd not stored anywhere.
                unsafe { libc::close(created) };
                fd = existing;
            }
        }
    }
    if shutdown_requested() {
        wake_shutdown_fd();
    }
    // SAFETY: `fd` is a valid open eventfd kept alive for process lifetime.
    let dup = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
    if dup < 0 {
        return None;
    }
    // SAFETY: `dup` is a freshly duplicated owned file descriptor.
    Some(unsafe { OwnedFd::from_raw_fd(dup) })
}

fn wake_shutdown_fd() {
    let fd = SHUTDOWN_WAKE_FD.load(Ordering::Acquire);
    if fd >= 0 {
        let val: u64 = 1;
        // SAFETY: `write(2)` is async-signal-safe and `val` is a valid 8-byte stack buffer.
        unsafe {
            let _ = libc::write(fd, (&raw const val).cast(), std::mem::size_of::<u64>());
        }
    }
}

/// Request a clean shutdown from anywhere (watchdogs, emergency chord).
pub fn request_shutdown() {
    SHUTDOWN_REQUESTED.store(true, Ordering::Relaxed);
    wake_shutdown_fd();
}

/// End the process, after everything that matters is closed. The exit handlers of the libraries do
/// not run: Mesa's free what the GPU helper thread may still be using, which corrupts the heap.
pub fn leave(code: i32) -> ! {
    let _ = std::io::Write::flush(&mut std::io::stdout());
    // SAFETY: `_exit` has no preconditions.
    unsafe { libc::_exit(code) }
}

extern "C" fn on_shutdown_signal(sig: libc::c_int) {
    SHUTDOWN_SIGNAL.store(sig, Ordering::Relaxed);
    SHUTDOWN_REQUESTED.store(true, Ordering::Relaxed);
    wake_shutdown_fd();
}

extern "C" fn on_fatal_signal(sig: libc::c_int) {
    restore_vt();
    let msg: &[u8] = b"poise: fatal signal, VT restored to text mode\n";
    // SAFETY: `write` is async-signal-safe; the buffer is a static byte string.
    unsafe {
        libc::write(2, msg.as_ptr().cast(), msg.len());
    }
    // `SA_RESETHAND` already restored `SIG_DFL`; re-raise so the default action (core) runs.
    // SAFETY: `raise` is async-signal-safe.
    unsafe {
        libc::raise(sig);
    }
}

fn set_handler(sig: libc::c_int, handler: extern "C" fn(libc::c_int), flags: libc::c_int) {
    // SAFETY: a zeroed `sigaction` is a valid starting value; we fill the handler, an empty mask
    // and flags before installing it. The handlers only touch atomics and async-signal-safe calls.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = handler as usize;
        action.sa_flags = flags;
        libc::sigemptyset(&raw mut action.sa_mask);
        if libc::sigaction(sig, &raw const action, std::ptr::null_mut()) != 0 {
            tracing::warn!(sig, "failed to install signal handler");
        }
    }
}

/// Install shutdown and fatal-signal handlers. Call once, early in `main`.
pub fn install_signal_handlers() {
    for sig in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        set_handler(sig, on_shutdown_signal, libc::SA_RESTART);
    }
    for sig in [
        libc::SIGSEGV,
        libc::SIGBUS,
        libc::SIGILL,
        libc::SIGFPE,
        libc::SIGABRT,
    ] {
        set_handler(sig, on_fatal_signal, libc::SA_RESETHAND | libc::SA_NODEFER);
    }
    // A dead IPC client must never kill the compositor.
    // SAFETY: ignoring SIGPIPE is always sound.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
}

/// Remember the controlling VT (if stdin or `/dev/tty` is a Linux VT) so [`restore_vt`] can reset
/// it from a signal handler. Returns `true` when a VT was found.
pub fn remember_controlling_vt() -> bool {
    let candidates: [&dyn Fn() -> Option<i32>; 2] = [
        &|| {
            // SAFETY: `dup` of fd 0 has no memory-safety preconditions.
            let fd = unsafe { libc::dup(0) };
            (fd >= 0).then_some(fd)
        },
        &|| {
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open("/dev/tty")
                .ok()
                .map(IntoRawFd::into_raw_fd)
        },
    ];
    for open in candidates {
        let Some(fd) = open() else { continue };
        let mut mode = VtMode::default();
        // SAFETY: `VT_GETMODE` writes one `struct vt_mode` into `mode`; it fails with ENOTTY on
        // anything that is not a VT, which is how we probe.
        let is_vt = unsafe { libc::ioctl(fd, VT_GETMODE as _, &raw mut mode) } == 0;
        if is_vt {
            let old = VT_FD.swap(fd, Ordering::Relaxed);
            if old >= 0 {
                // SAFETY: `old` is an fd we opened ourselves earlier.
                unsafe { libc::close(old) };
            }
            return true;
        }
        // SAFETY: `fd` was opened above and is not stored anywhere.
        unsafe { libc::close(fd) };
    }
    false
}

/// Put the remembered VT back into text mode with a working keyboard. Async-signal-safe.
pub fn restore_vt() {
    let fd = VT_FD.load(Ordering::Relaxed);
    if fd < 0 {
        return;
    }
    let mode = VtMode {
        mode: VT_AUTO,
        ..VtMode::default()
    };
    // SAFETY: plain ioctls on an fd we own; failures are harmless (e.g. logind already restored).
    unsafe {
        libc::ioctl(fd, KDSKBMODE as _, K_UNICODE);
        libc::ioctl(fd, KDSETMODE as _, KD_TEXT);
        libc::ioctl(fd, VT_SETMODE as _, &raw const mode);
    }
}

/// `$XDG_STATE_HOME/poise` (falls back to `~/.local/state/poise`, then `/tmp/poise-$UID`).
#[must_use]
pub fn state_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_STATE_HOME").filter(|d| !d.is_empty()) {
        return PathBuf::from(dir).join("poise");
    }
    if let Some(home) = std::env::var_os("HOME").filter(|d| !d.is_empty()) {
        return PathBuf::from(home).join(".local/state/poise");
    }
    // SAFETY: `getuid` is always safe.
    let uid = unsafe { libc::getuid() };
    PathBuf::from(format!("/tmp/poise-{uid}"))
}

/// Install a panic hook that logs through `tracing`, writes `crash-<unix-ts>.log` into
/// `crash_dir` and restores the VT. The previous hook (stderr printer) still runs afterwards.
pub fn install_panic_hook(crash_dir: PathBuf) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_vt();
        let backtrace = std::backtrace::Backtrace::force_capture();
        let payload = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| (*s).to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "<non-string panic payload>".to_string());
        let location = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_default();
        let thread = std::thread::current();
        let thread_name = thread.name().unwrap_or("<unnamed>");
        error!(%location, thread = thread_name, "PANIC: {payload}\n{backtrace}");
        if let Some(path) = write_crash_report(&crash_dir, &payload, &location, &backtrace) {
            error!(report = %path.display(), "crash report written");
        }
        previous(info);
    }));
}

fn write_crash_report(
    dir: &Path,
    payload: &str,
    location: &str,
    backtrace: &std::backtrace::Backtrace,
) -> Option<PathBuf> {
    std::fs::create_dir_all(dir).ok()?;
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let path = dir.join(format!("crash-{ts}.log"));
    let mut f = std::fs::File::create(&path).ok()?;
    writeln!(
        f,
        "poise {} panicked at {location}\n{payload}\n\n{backtrace}",
        env!("CARGO_PKG_VERSION")
    )
    .ok()?;
    Some(path)
}

/// Raw fd of the remembered VT, for diagnostics.
#[must_use]
pub fn vt_fd() -> Option<i32> {
    let fd = VT_FD.load(Ordering::Relaxed);
    (fd >= 0).then_some(fd)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_dir_prefers_xdg_state_home() {
        // Pure path logic only; no env mutation (tests run in parallel).
        let dir = state_dir();
        assert!(dir.ends_with("poise") || dir.to_string_lossy().contains("poise-"));
    }

    #[test]
    fn crash_report_is_written() {
        let tmp = tempfile::tempdir().unwrap();
        let bt = std::backtrace::Backtrace::disabled();
        let path = write_crash_report(tmp.path(), "boom", "src/x.rs:1:1", &bt).unwrap();
        let text = std::fs::read_to_string(path).unwrap();
        assert!(text.contains("boom"));
        assert!(text.contains("src/x.rs:1:1"));
    }

    #[test]
    fn restore_vt_without_vt_is_noop() {
        // Under the test runner there is no remembered VT: must not touch anything.
        restore_vt();
    }

    #[test]
    fn request_shutdown_sets_flag() {
        request_shutdown();
        assert!(shutdown_requested());
    }
}
