//! The program `xwayland-satellite` with its X display: starting it, and when it may be started again.

use crate::clock;
use std::io;
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::process::ExitStatus;
use std::time::{Duration, Instant};

use poise_host::x11::{QUICK_EXIT, XDisplay, restart_backoff, satellite_command};
use tracing::warn;

/// Ends with Poise.
pub(super) struct Satellite {
    bin: PathBuf,
    display: XDisplay,
    pid: Option<u32>,
    starts: Starts,
}

impl Satellite {
    pub(super) fn new(bin: PathBuf, display: XDisplay) -> Self {
        Self {
            bin,
            display,
            pid: None,
            starts: Starts::default(),
        }
    }

    /// `DISPLAY` for X11 apps.
    pub(super) fn display_name(&self) -> String {
        self.display.name()
    }

    /// The sockets on which the first X11 app knocks.
    pub(super) fn listeners(&self) -> Vec<UnixListener> {
        self.display.listeners()
    }

    /// Its process while it runs. What this client opens are X11 windows.
    pub(super) fn pid(&self) -> Option<u32> {
        self.pid
    }

    /// How often it was started.
    pub(super) fn starts(&self) -> u32 {
        self.starts.count
    }

    /// Starts it as a client of `wayland_display`. `ended` is called once it is gone, on a thread of
    /// its own. Gives its process, or `None` when it runs already.
    ///
    /// # Errors
    ///
    /// There is no such program.
    pub(super) fn start(
        &mut self,
        wayland_display: &str,
        ended: impl FnOnce(ExitStatus) + Send + 'static,
    ) -> io::Result<Option<u32>> {
        if self.pid.is_some() {
            return Ok(None);
        }
        let mut child = satellite_command(&self.bin, &self.display, wayland_display)
            .spawn()
            .map_err(|err| io::Error::new(err.kind(), format!("{}: {err}", self.bin.display())))?;
        self.pid = Some(child.id());
        self.starts.began(clock::now());
        let waits = std::thread::Builder::new().name("poise-xwayland-wait".into());
        let waits = waits.spawn(move || {
            if let Ok(status) = child.wait() {
                ended(status);
            }
        });
        if let Err(err) = waits {
            warn!("xwayland: cannot watch satellite: {err}");
        }
        Ok(self.pid)
    }

    /// It is gone. Gives how long to wait before the next X11 app may start it, `None`: not at all.
    pub(super) fn ended(&mut self) -> Option<Duration> {
        self.pid = None;
        self.starts.ended(clock::now())
    }

    /// How often in a row it ended right after its start.
    pub(super) fn failures(&self) -> u32 {
        self.starts.failures
    }
}

impl Drop for Satellite {
    fn drop(&mut self) {
        if let Some(pid) = self.pid.take() {
            // SAFETY: plain kill(2) on the child we spawned.
            unsafe {
                libc::kill(pid as i32, libc::SIGTERM);
            }
        }
    }
}

/// Keeps a program that fails at once from being started over and over.
#[derive(Debug, Default)]
struct Starts {
    count: u32,
    began: Option<Instant>,
    failures: u32,
}

impl Starts {
    fn began(&mut self, now: Instant) {
        self.count += 1;
        self.began = Some(now);
    }

    fn ended(&mut self, now: Instant) -> Option<Duration> {
        let began = self.began.take();
        let quick = began.is_some_and(|began| now.saturating_duration_since(began) < QUICK_EXIT);
        self.failures = if quick { self.failures + 1 } else { 0 };
        quick.then(|| restart_backoff(self.failures))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_that_ends_at_once_waits_longer_each_time() {
        let mut starts = Starts::default();
        let now = Instant::now();
        let mut run = |lasts: Duration| {
            starts.began(now);
            let wait = starts.ended(now + lasts);
            (wait.map(|wait| wait.as_secs()), starts.failures)
        };
        let quick = Duration::from_secs(1);
        assert_eq!(run(quick), (Some(1), 1));
        assert_eq!(run(quick), (Some(2), 2));
        assert_eq!(run(quick), (Some(4), 3));
        // It worked for a while, so it starts from the beginning.
        assert_eq!(run(QUICK_EXIT), (None, 0));
        assert_eq!(run(quick), (Some(1), 1));
        assert_eq!(starts.count, 5);
    }

    #[test]
    fn a_program_that_is_not_there_is_no_start() {
        let Ok(display) = XDisplay::reserve(40) else {
            return; // A sandbox without /tmp/.X11-unix.
        };
        let mut satellite = Satellite::new("/nowhere/satellite".into(), display);
        let err = satellite.start("wayland-none", |_| {}).expect_err("none");
        assert!(err.to_string().starts_with("/nowhere/satellite: "), "{err}");
        assert_eq!((satellite.pid(), satellite.starts()), (None, 0));
    }
}
