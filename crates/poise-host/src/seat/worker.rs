//! The thread that talks to libseat.
//!
//! libseat waits for logind in most calls, up to 25 s for each, and logind is an ordinary program
//! that a busy computer lets wait. In the host's loop that stopped every app, and hid that the
//! session had gone away. So the loop only puts jobs in a queue. The thread does them in order and
//! looks for news of the session between any two of them.

use std::io;
use std::os::fd::{AsFd as _, OwnedFd, RawFd};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use super::{Backend, Event};
use crate::sys::{self, Bell, log};
use crate::{kms, steady};

/// How long the end of the host waits for the devices to be given back.
const FINISH_LIMIT: Duration = Duration::from_secs(1);
/// How long a killed Poise may take to be gone before the screens are made dark.
const DEATH_LIMIT: Duration = Duration::from_millis(500);

#[derive(Debug)]
pub(super) enum Job {
    Open {
        token: u64,
        path: PathBuf,
    },
    /// libseat finds the device by the number of its descriptor, so that stays open until then.
    Close {
        key: u64,
        fd: OwnedFd,
    },
    /// Acknowledge that the session went away.
    Disable,
    SwitchVt {
        admin: Option<u64>,
        vt: i32,
    },
    /// Take every plane of these cards off, once the process `pid` is gone: a flip it had already
    /// in the kernel must not land after this.
    Blank {
        pid: i32,
        cards: Vec<(PathBuf, OwnedFd)>,
    },
    #[cfg(test)]
    Mark,
}

impl Job {
    const fn name(&self) -> &'static str {
        match self {
            Self::Open { .. } => "opening a device",
            Self::Close { .. } => "closing a device",
            Self::Disable => "letting the session go",
            Self::SwitchVt { .. } => "switching the console",
            Self::Blank { .. } => "making the screens dark",
            #[cfg(test)]
            Self::Mark => "mark",
        }
    }
}

#[derive(Debug)]
pub(super) enum Done {
    Event(Event),
    Opened {
        token: u64,
        result: io::Result<(u64, OwnedFd)>,
    },
    SwitchedVt {
        admin: Option<u64>,
        result: Result<(), String>,
    },
    Blanked,
    #[cfg(test)]
    Mark,
}

/// What the backend says once, at the start.
pub(super) struct Facts {
    pub name: String,
    pub test: bool,
}

type Doing = Arc<Mutex<Option<(&'static str, Instant)>>>;

pub(super) struct Worker {
    /// `None` once the thread was told to end.
    jobs: Option<Sender<Job>>,
    done: Receiver<Done>,
    wake: Arc<Bell>,
    news: Arc<Bell>,
    doing: Doing,
}

impl Worker {
    /// `open` runs in the thread: a libseat session stays in the thread that made it.
    pub(super) fn start<B: Backend + 'static>(
        open: impl FnOnce() -> io::Result<B> + Send + 'static,
    ) -> io::Result<(Self, Facts)> {
        let (jobs, todo) = channel();
        let (told, done) = channel();
        let (opened, facts) = channel();
        let (wake, news) = (Arc::new(Bell::new()?), Arc::new(Bell::new()?));
        let doing = Doing::default();
        let run = Run {
            todo,
            told,
            wake: Arc::clone(&wake),
            news: Arc::clone(&news),
            doing: Arc::clone(&doing),
        };
        sys::thread("host-seat", move || match open() {
            Ok(mut backend) => {
                let _ = steady::go_first();
                let first = Facts {
                    name: backend.name(),
                    test: backend.is_test(),
                };
                // What it says first (the session is active) is there before the facts are.
                run.events(&mut backend);
                if opened.send(Ok(first)).is_ok() {
                    run.run(&mut backend);
                }
            }
            Err(e) => {
                let _ = opened.send(Err(e));
            }
        })?;
        let facts = facts
            .recv()
            .map_err(|_| io::Error::other("the seat's thread ended"))??;
        let worker = Self {
            jobs: Some(jobs),
            done,
            wake,
            news,
            doing,
        };
        Ok((worker, facts))
    }

    pub(super) fn submit(&self, job: Job) {
        if let Some(jobs) = &self.jobs {
            if jobs.send(job).is_err() {
                log("seat: its thread is gone");
            }
            self.wake.ring();
        }
    }

    /// Rings when [`Self::done`] has something.
    pub(super) fn raw_fd(&self) -> RawFd {
        self.news.raw_fd()
    }

    pub(super) fn done(&self) -> Vec<Done> {
        self.news.clear();
        self.done.try_iter().collect()
    }

    /// The job that runs now, and for how long.
    pub(super) fn doing(&self) -> Option<(&'static str, Duration)> {
        let doing = self.doing.lock().unwrap_or_else(PoisonError::into_inner);
        doing.map(|(what, since)| (what, since.elapsed()))
    }

    /// Finish what was asked for, for [`FINISH_LIMIT`] at most.
    pub(super) fn finish(&mut self) {
        self.jobs = None;
        self.wake.ring();
        let until = Instant::now() + FINISH_LIMIT;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            match self.done.recv_timeout(left) {
                Ok(_) => {}
                Err(RecvTimeoutError::Disconnected) => return,
                Err(RecvTimeoutError::Timeout) => {
                    log("seat: the devices are not given back in time");
                    return;
                }
            }
        }
    }

    #[cfg(test)]
    pub(super) fn wait_done(&self) -> Done {
        self.done
            .recv_timeout(Duration::from_secs(20))
            .expect("the worker answers")
    }
}

/// The thread's side.
struct Run {
    todo: Receiver<Job>,
    told: Sender<Done>,
    wake: Arc<Bell>,
    news: Arc<Bell>,
    doing: Doing,
}

impl Run {
    fn tell(&self, done: Done) {
        if self.told.send(done).is_ok() {
            self.news.ring();
        }
    }

    fn events(&self, backend: &mut impl Backend) {
        for event in backend.dispatch() {
            self.tell(Done::Event(event));
        }
    }

    fn run(&self, backend: &mut impl Backend) {
        let mut listen = true;
        loop {
            self.events(backend);
            match self.todo.try_recv() {
                Ok(job) => self.job(backend, job),
                Err(TryRecvError::Disconnected) => return,
                Err(TryRecvError::Empty) => {
                    let news = backend.poll_fd().filter(|_| listen);
                    // A session that is gone stays readable for ever.
                    listen &= !self.wait(news);
                }
            }
        }
    }

    /// Sleep until there is a job or news. Whether libseat's descriptor is broken.
    fn wait(&self, news: Option<RawFd>) -> bool {
        let entry = |fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // A negative descriptor is left out by the kernel.
        let mut fds = [entry(self.wake.raw_fd()), entry(news.unwrap_or(-1))];
        sys::poll(&mut fds, None);
        self.wake.clear();
        let broken = fds[1].revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0;
        if broken {
            log("seat: the connection to it is lost");
        }
        broken
    }

    fn job(&self, backend: &mut impl Backend, job: Job) {
        let set = |doing| *self.doing.lock().unwrap_or_else(PoisonError::into_inner) = doing;
        let name = job.name();
        let began = Instant::now();
        set(Some((name, began)));
        match job {
            Job::Open { token, path } => {
                let result = backend.open(&path);
                self.tell(Done::Opened { token, result });
            }
            Job::Close { key, fd } => {
                if let Err(e) = backend.close(key) {
                    log(&format!("seat: cannot close a device: {e}"));
                }
                drop(fd);
            }
            Job::Disable => {
                if let Err(e) = backend.disable() {
                    log(&format!("seat: cannot let the session go: {e}"));
                }
            }
            Job::SwitchVt { admin, vt } => {
                let result = backend.switch_session(vt).map_err(|e| e.to_string());
                self.tell(Done::SwitchedVt { admin, result });
            }
            Job::Blank { pid, cards } => {
                blank(pid, &cards);
                self.tell(Done::Blanked);
            }
            #[cfg(test)]
            Job::Mark => self.tell(Done::Mark),
        }
        set(None);
        let took = began.elapsed();
        if took >= Duration::from_secs(1) {
            log(&format!("seat: {name} took {} ms", took.as_millis()));
        }
    }
}

fn blank(pid: i32, cards: &[(PathBuf, OwnedFd)]) {
    sys::wait_dead(pid, DEATH_LIMIT);
    for (path, fd) in cards {
        let path = path.display();
        match kms::planes_off(fd.as_fd()) {
            Ok(dark) if dark.crtcs_off > 0 => log(&format!(
                "lock pending at the end of Poise: {} planes and {} screens of {path} off (the driver refused the planes alone)",
                dark.planes, dark.crtcs_off,
            )),
            Ok(dark) => log(&format!(
                "lock pending at the end of Poise: {} planes of {path} off",
                dark.planes,
            )),
            Err(e) => log(&format!(
                "lock pending at the end of Poise: cannot take the planes of {path} off: {e}"
            )),
        }
    }
}
