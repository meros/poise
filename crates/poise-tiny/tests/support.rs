//! [`Desk`]: the small compositor in a thread of its own, as an app waits for it.

use std::io::Write as _;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use fussy::client::RawClient;
use poise_tiny::{Server, Tiny};
use rustix::event::{PollFd, PollFlags, Timespec, poll};

pub use crate::rounds::screen;

/// Of [`screen`].
pub const SIZE: (i32, i32) = (1280, 720);

type Job = Box<dyn FnOnce(&mut Tiny) + Send>;

pub struct Desk {
    dir: tempfile::TempDir,
    jobs: Option<Sender<Job>>,
    wake: UnixStream,
    thread: Option<JoinHandle<()>>,
}

impl Desk {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().expect("a folder");
        let listener = UnixListener::bind(dir.path().join("wayland")).expect("a socket");
        listener.set_nonblocking(true).expect("a socket");
        let (wake, woken) = UnixStream::pair().expect("sockets");
        woken.set_nonblocking(true).expect("a socket");
        let (jobs, todo) = channel();
        let thread = std::thread::spawn(move || run(&listener, &woken, &todo));
        let desk = Self {
            dir,
            jobs: Some(jobs),
            wake,
            thread: Some(thread),
        };
        desk.with(|tiny| tiny.set_screens(vec![screen(1)]));
        desk
    }

    pub fn socket(&self) -> PathBuf {
        self.dir.path().join("wayland")
    }

    pub fn app(&self) -> RawClient {
        RawClient::connect(&self.socket())
    }

    /// Do this in the compositor, between two requests.
    pub fn with<T: Send + 'static>(&self, job: impl FnOnce(&mut Tiny) -> T + Send + 'static) -> T {
        let (send, answer) = channel();
        let job: Job = Box::new(move |tiny| send.send(job(tiny)).expect("a test that waits"));
        self.jobs.as_ref().unwrap().send(job).expect("it runs");
        (&self.wake).write_all(&[0]).expect("it runs");
        answer.recv().expect("it runs")
    }

    /// The pixel of the first screen.
    pub fn pixel(&self, x: i32, y: i32) -> u32 {
        self.with(move |tiny| {
            tiny.draw();
            tiny.screens[0].pixels[(y * SIZE.0 + x) as usize]
        })
    }

    pub fn point(&self, x: i32, y: i32) {
        self.with(move |tiny| tiny.move_pointer(x.into(), y.into()));
    }
}

impl Drop for Desk {
    fn drop(&mut self) {
        self.jobs = None;
        let _ = (&self.wake).write_all(&[0]);
        let ended = self.thread.take().unwrap().join();
        assert!(ended.is_ok() || std::thread::panicking(), "it panicked");
    }
}

/// The loop that a compositor has: wait for an app or a job, and draw when there is something new.
fn run(listener: &UnixListener, woken: &UnixStream, todo: &Receiver<Job>) {
    let start = Instant::now();
    let mut server = Server::new();
    loop {
        let wait = Timespec::try_from(Duration::from_millis(5)).unwrap();
        let flags = PollFlags::IN;
        let _ = poll(
            &mut [
                PollFd::new(&server, flags),
                PollFd::new(listener, flags),
                PollFd::new(woken, flags),
            ],
            Some(&wait),
        );
        while let Ok((socket, _)) = listener.accept() {
            server.connect(socket).expect("an app");
        }
        let now = start.elapsed().as_millis() as u64;
        server.serve(now).expect("serve");
        let _ = std::io::Read::read(&mut &*woken, &mut [0; 64]);
        loop {
            match todo.try_recv() {
                Ok(job) => job(&mut server.tiny),
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => return,
            }
        }
        server.tiny.draw();
        server.serve(now).expect("serve");
    }
}
