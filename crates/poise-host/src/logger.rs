//! What the host writes, on a thread of its own: the journal may not read for seconds, and a write
//! to its full pipe would stop every app.

use std::io::{self, Write as _};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::time::{Duration, Instant};

use crate::sys;

/// So many lines wait for a reader. More are counted and left out.
const MAX_WAITING: usize = 4096;

static LOGGER: OnceLock<Logger> = OnceLock::new();

struct Logger {
    lines: SyncSender<String>,
    waiting: AtomicU64,
    lost: AtomicU64,
}

fn write_line(text: &str) {
    // Unlike `eprintln!` this does not panic when stderr is gone.
    let _ = writeln!(io::stderr(), "poise-host: {text}");
}

impl Logger {
    fn new() -> (Self, Receiver<String>) {
        let (lines, reader) = sync_channel(MAX_WAITING);
        let logger = Self {
            lines,
            waiting: AtomicU64::new(0),
            lost: AtomicU64::new(0),
        };
        (logger, reader)
    }

    fn log(&self, text: &str) {
        self.waiting.fetch_add(1, Ordering::AcqRel);
        if self.lines.try_send(text.to_owned()).is_err() {
            self.waiting.fetch_sub(1, Ordering::AcqRel);
            self.lost.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn write_all(&self, lines: &Receiver<String>, write: impl Fn(&str)) {
        for line in lines {
            write(&line);
            let lost = self.lost.swap(0, Ordering::Relaxed);
            if lost > 0 {
                write(&format!("{lost} lines are left out: nobody read the log"));
            }
            self.waiting.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

/// From now on lines are written by a thread. Without one, [`log`] writes them itself.
pub fn start() {
    let (logger, lines) = Logger::new();
    if LOGGER.set(logger).is_ok() {
        // When the thread cannot start, the reader is gone and every line counts as lost; the
        // host has worse problems then.
        let write = move || {
            if let Some(logger) = LOGGER.get() {
                logger.write_all(&lines, write_line);
            }
        };
        if let Err(e) = sys::thread("host-log", write) {
            write_line(&format!("no thread for the log: {e}"));
        }
    }
}

/// Write a line to stderr, without waiting for it once [`start`] was called.
pub fn log(text: &str) {
    match LOGGER.get() {
        Some(logger) => logger.log(text),
        None => write_line(text),
    }
}

/// Before the process ends: give the lines `limit` to get out.
pub fn finish(limit: Duration) {
    let until = Instant::now() + limit;
    while LOGGER
        .get()
        .is_some_and(|l| l.waiting.load(Ordering::Acquire) > 0)
        && Instant::now() < until
    {
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex, mpsc};

    #[test]
    fn a_reader_that_stands_still_holds_nobody_up() {
        let (logger, lines) = Logger::new();
        let logger = Arc::new(logger);
        let (go, gate) = mpsc::channel::<()>();
        let written = Arc::new(Mutex::new(Vec::new()));
        let (writer, out) = (Arc::clone(&logger), Arc::clone(&written));
        std::thread::spawn(move || {
            writer.write_all(&lines, |line| {
                let _ = gate.recv();
                out.lock().unwrap().push(line.to_owned());
            });
        });
        let began = Instant::now();
        for i in 0..MAX_WAITING + 100 {
            logger.log(&format!("line {i}"));
        }
        assert!(began.elapsed() < Duration::from_secs(2));
        drop(go);
        let until = Instant::now() + Duration::from_secs(10);
        while logger.waiting.load(Ordering::Acquire) > 0 {
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(1));
        }
        let written = written.lock().unwrap();
        assert_eq!(written[0], "line 0");
        assert!(
            written.iter().any(|l| l.contains("lines are left out")),
            "it says that some are missing"
        );
    }
}
