//! Structured logging: stderr + systemd journal + a rotating file in `$XDG_STATE_HOME/poise/`.
//!
//! Filter: `POISE_LOG` (falls back to `RUST_LOG`, then `info,smithay=warn`), using the usual
//! `tracing` env-filter syntax, e.g. `POISE_LOG=debug,smithay=info,poise_backend::drm=trace`.
//! `POISE_LOG_JOURNAL=0` / `POISE_LOG_FILE=0` turn the journal / file sinks off.
//!
//! The file and stderr are written by threads of their own, never by the thread that draws: a
//! write to a file can wait seconds for the disk when memory is short, and stderr is a socket
//! to journald, which can be just as slow. One such write held a frame for 1.3 s
//! (docs/EFFICIENCY.md, the freezes). No line is dropped; they are written in order, and what is
//! still queued is written when the guards in [`LogSinks`] are dropped.

use std::path::{Path, PathBuf};

use tracing_appender::non_blocking::{NonBlocking, NonBlockingBuilder, WorkerGuard};
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Layer, fmt};

/// Rotated log files kept on disk (one per day, plus the current one).
const MAX_LOG_FILES: usize = 7;

/// Where the logging ended up, reported once at startup.
#[derive(Debug, Default)]
pub struct LogSinks {
    pub file_dir: Option<PathBuf>,
    pub journald: bool,
    pub filter: String,
    /// The writer threads of stderr and the file. Dropping them writes what is queued: keep
    /// them until the end of `main`, and drop them before `std::process::exit`.
    pub guards: Vec<WorkerGuard>,
}

/// A writer on a thread of its own that never drops a line (a full queue waits instead).
fn off_thread<W: std::io::Write + Send + 'static>(
    name: &str,
    writer: W,
) -> (NonBlocking, WorkerGuard) {
    NonBlockingBuilder::default()
        .lossy(false)
        .thread_name(name)
        .finish(writer)
}

fn env_enabled(var: &str) -> bool {
    !matches!(
        std::env::var(var).as_deref(),
        Ok("0" | "false" | "off" | "no")
    )
}

/// The effective filter directive string.
#[must_use]
pub fn filter_directives() -> String {
    std::env::var("POISE_LOG")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| {
            std::env::var("RUST_LOG")
                .ok()
                .filter(|v| !v.trim().is_empty())
        })
        .unwrap_or_else(|| "info,smithay=warn".to_string())
}

fn make_filter(directives: &str) -> EnvFilter {
    EnvFilter::try_new(directives).unwrap_or_else(|err| {
        eprintln!("poise: invalid POISE_LOG filter {directives:?} ({err}); using info");
        EnvFilter::new("info,smithay=warn")
    })
}

fn file_appender(dir: &Path) -> Option<RollingFileAppender> {
    std::fs::create_dir_all(dir).ok()?;
    RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix("poise")
        .filename_suffix("log")
        .max_log_files(MAX_LOG_FILES)
        .build(dir)
        .ok()
}

/// Install the global subscriber.
pub fn init(state_dir: &Path) -> LogSinks {
    let directives = filter_directives();
    let mut sinks = LogSinks {
        filter: directives.clone(),
        ..LogSinks::default()
    };

    let (stderr, guard) = off_thread("poise-log-stderr", std::io::stderr());
    sinks.guards.push(guard);
    let stderr_layer = fmt::layer()
        .with_writer(stderr)
        .with_filter(make_filter(&directives));

    let file_layer = if env_enabled("POISE_LOG_FILE") {
        file_appender(state_dir).map(|appender| {
            sinks.file_dir = Some(state_dir.to_path_buf());
            let (file, guard) = off_thread("poise-log-file", appender);
            sinks.guards.push(guard);
            fmt::layer()
                .with_ansi(false)
                .with_thread_names(true)
                .with_writer(file)
                .with_filter(make_filter(&directives))
        })
    } else {
        None
    };

    let journald_layer = if env_enabled("POISE_LOG_JOURNAL") {
        tracing_journald::layer().ok().map(|layer| {
            sinks.journald = true;
            layer
                .with_syslog_identifier("poise".to_string())
                .with_filter(make_filter(&directives))
        })
    } else {
        None
    };

    tracing_subscriber::registry()
        .with(stderr_layer)
        .with(file_layer)
        .with(journald_layer)
        .init();
    sinks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_filter_falls_back() {
        // Must not panic on garbage.
        let _ = make_filter("this is [not valid");
    }

    #[test]
    fn lines_written_off_thread_all_arrive_in_order_when_the_guard_drops() {
        use std::io::Write;
        use std::sync::{Arc, Mutex};

        #[derive(Clone)]
        struct Shared(Arc<Mutex<Vec<u8>>>);
        impl Write for Shared {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let out = Shared(Arc::new(Mutex::new(Vec::new())));
        let (mut writer, guard) = off_thread("poise-log-test", out.clone());
        for i in 0..10_000 {
            writeln!(writer, "line {i}").unwrap();
        }
        drop(guard);
        let text = String::from_utf8(out.0.lock().unwrap().clone()).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 10_000, "no line dropped");
        assert!(
            lines
                .iter()
                .enumerate()
                .all(|(i, l)| *l == format!("line {i}"))
        );
    }

    #[test]
    fn appender_creates_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("nested/poise");
        assert!(file_appender(&dir).is_some());
        assert!(dir.is_dir());
    }
}
