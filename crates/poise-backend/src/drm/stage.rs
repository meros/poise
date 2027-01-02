//! Where a test runs the whole of Poise: on a fake card, with a seat and a time of the test's own.
//!
//! The test holds a [`Stage`], and Poise runs on a thread of its own ([`super::run_on_stage`]). Time
//! stands still until [`Stage::advance`], which goes from one thing to the next: the next refresh
//! of a screen, or the next moment that Poise wants to wake up at. So nothing is measured, nothing
//! is waited for, and what happens in an hour is the same on every computer.
//!
//! Real here: everything from the apps' sockets down to the calls to the kernel. Not real: the
//! kernel, the graphics card, the renderer that the test brings, and timers of the event loop
//! itself (the try of an HDR setting, pings of apps), which still run on real time.

use std::collections::VecDeque;
use std::io;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use poise_buffer::{CardAllocator, CardFile, fake::Memory};
use poise_devices::cards::CardNews;
use poise_devices::devices::NoReader;
use poise_devices::{Devices, Opener, Session, Signal};
use poise_kms::Card;
use poise_kms::fake::{FakeCard, Monitor};
use poise_render::Renderer;
use rustix::event::{EventfdFlags, eventfd};
use smithay::reexports::drm::control::connector;

use super::Place;
use super::gpus::{Opened, Spare};
use crate::clock;
use crate::renderer::{AnyScene, Scene};

/// The number of the one card.
const ID: libc::dev_t = 1;
/// So often Poise may ask for another turn at once before the test gives up on it.
const TURNS_WITHOUT_TIME: u32 = 10_000;
/// Of real time: Poise hangs, or the computer is very busy.
const PATIENCE: Duration = Duration::from_secs(60);

/// Clones are the same stage.
#[derive(Clone)]
pub struct Stage(Arc<Inner>);

struct Inner {
    card: FakeCard,
    memory: Memory,
    renderer: Box<dyn Fn() -> Box<AnyScene> + Send + Sync>,
    asked: Mutex<Asked>,
    changed: Condvar,
    /// Wakes the loop for what is in `asked`.
    bell: OwnedFd,
}

#[derive(Default)]
struct Asked {
    /// The card's time that Poise may go on to.
    until: Duration,
    /// It was there, and had nothing left to do.
    arrived: Duration,
    signals: VecDeque<Signal>,
    look_at_screens: bool,
    stop: bool,
    /// Poise does not run any more.
    ended: bool,
    turns: u32,
}

impl Stage {
    /// `renderer` makes what draws, on Poise's own thread.
    ///
    /// # Panics
    ///
    /// The process has too many open files.
    pub fn new<R: Renderer + 'static>(
        card: FakeCard,
        memory: Memory,
        renderer: impl Fn() -> R + Send + Sync + 'static,
    ) -> Self {
        let now = card.now();
        Self(Arc::new(Inner {
            card,
            memory,
            renderer: Box::new(move || Box::new(Scene::new(renderer()))),
            asked: Mutex::new(Asked {
                until: now,
                ..Asked::default()
            }),
            changed: Condvar::new(),
            bell: bell(),
        }))
    }

    #[must_use]
    pub fn card(&self) -> &FakeCard {
        &self.0.card
    }

    /// Where the screens' buffers come from.
    #[must_use]
    pub fn memory(&self) -> &Memory {
        &self.0.memory
    }

    fn asked(&self) -> MutexGuard<'_, Asked> {
        self.0.asked.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn ring(&self) {
        // It fails only when nobody has listened 2^64 times.
        let _ = rustix::io::write(&self.0.bell, &1_u64.to_ne_bytes());
    }

    /// Lets `by` go by, and returns when Poise has done all that there was to do until then.
    ///
    /// # Panics
    ///
    /// Poise ended, or is not done after a minute of real time.
    pub fn advance(&self, by: Duration) {
        let mut asked = self.asked();
        // The card may have waited, which takes time too.
        asked.until = asked.until.max(self.0.card.now()) + by;
        // Also when no time goes by, Poise has to have been there once more.
        asked.arrived = Duration::ZERO;
        let until = asked.until;
        self.ring();
        let (asked, late) = (self.0.changed)
            .wait_timeout_while(asked, PATIENCE, |a| a.arrived < until && !a.ended)
            .unwrap_or_else(PoisonError::into_inner);
        let ended = asked.ended;
        drop(asked);
        assert!(!ended, "Poise ended");
        assert!(!late.timed_out(), "Poise does not come to rest");
    }

    /// Another session gets the screens: a switch to another console.
    pub fn switch_away(&self) {
        self.asked().signals.push_back(Signal::Pause);
        self.advance(Duration::ZERO);
    }

    pub fn switch_back(&self) {
        self.asked().signals.push_back(Signal::Activate);
        self.advance(Duration::ZERO);
    }

    /// Plugs `monitor` into `connector`, or pulls out what is there, and tells Poise as udev does.
    pub fn plug(&self, connector: connector::Handle, monitor: Option<Monitor>) {
        self.0.card.plug(connector, monitor);
        self.asked().look_at_screens = true;
        self.advance(Duration::ZERO);
    }

    /// The cable of `connector` stops carrying the picture, and the kernel says so.
    pub fn break_link(&self, connector: connector::Handle) {
        self.0.card.break_link(connector);
        self.asked().look_at_screens = true;
        self.advance(Duration::ZERO);
    }

    /// Poise ends as at a logout.
    pub fn stop(&self) {
        self.asked().stop = true;
        self.ring();
    }

    pub(super) fn stops(&self) -> bool {
        self.asked().stop
    }

    /// Time stands still from now on for the thread that calls it, which is Poise's.
    pub(super) fn begin(&self) -> Ended {
        clock::stop_at(self.0.card.now());
        Ended(self.clone())
    }

    /// The loop is about to wait, for `wanted` at most. Instead time goes on by that much, or to the
    /// next refresh, if the test lets it. Returns how long to really wait.
    pub(super) fn instead_of_waiting(&self, wanted: Option<Duration>) -> Option<Duration> {
        let card = &self.0.card;
        // A commit that waited for the screen took time.
        clock::advance(card.now().saturating_sub(clock::monotonic_now()));
        let now = card.now();
        let mut asked = self.asked();
        if wanted == Some(Duration::ZERO) {
            asked.turns += 1;
            assert!(
                asked.turns < TURNS_WITHOUT_TIME,
                "Poise wants one turn after another and time stands still"
            );
            return wanted;
        }
        asked.turns = 0;
        if now >= asked.until {
            asked.arrived = asked.until;
            self.0.changed.notify_all();
            return None;
        }
        let next = wanted.map(|wanted| now + wanted);
        let next = next.into_iter().chain(card.next_flip()).min();
        let next = next.map_or(asked.until, |next| next.min(asked.until));
        drop(asked);
        let by = next.saturating_sub(now);
        card.advance(by);
        clock::advance(by);
        Some(Duration::ZERO)
    }

    /// The seat, the card and no input devices.
    pub(super) fn place(&self) -> io::Result<Place> {
        let session: poise_devices::SharedSession =
            Rc::new(std::cell::RefCell::new(Seat(self.clone())));
        let opener = Opener::new(Rc::clone(&session), Box::new(|_| None));
        let opener = Rc::new(std::cell::RefCell::new(opener));
        let devices = Devices::new(Rc::clone(&session), opener, Box::new(NoReader));
        let card = (ID, PathBuf::from("/fake/card0"));
        let stage = self.clone();
        Ok(Place {
            session,
            host: None,
            takeover: None,
            seat_name: "seat0".to_owned(),
            seat_news: None,
            devices,
            input_socket: None,
            first_card: Some(card.1.clone()),
            cards: vec![card],
            card_socket: self.0.bell.try_clone()?,
            card_news: Box::new(move || stage.news()),
            stage: Some(self.clone()),
        })
    }

    fn news(&self) -> Vec<CardNews> {
        let _ = rustix::io::read(&self.0.bell, &mut [0_u8; 8]);
        let look = std::mem::take(&mut self.asked().look_at_screens);
        look.then_some(CardNews::Changed { id: ID })
            .into_iter()
            .collect()
    }

    /// The card, as [`super::gpus`] opens a real one.
    pub(super) fn open(&self) -> io::Result<Opened> {
        let scene = (self.0.renderer)();
        Ok(Opened {
            node: None,
            render_node: None,
            card: Card::new(Box::new(self.0.card.clone()))?,
            file: CardFile::new(bell()),
            own_file: None,
            allocator: CardAllocator::Memory(self.0.memory.clone()),
            reads: scene.renderer.dmabuf_formats(),
            draws: scene.renderer.dmabuf_render_formats(),
            gles: Spare::Test(scene),
        })
    }
}

/// Tells the test when Poise's thread ends, however it does.
pub(super) struct Ended(Stage);

impl Drop for Ended {
    fn drop(&mut self) {
        self.0.asked().ended = true;
        self.0.0.changed.notify_all();
    }
}

fn bell() -> OwnedFd {
    let flags = EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK;
    eventfd(0, flags).expect("a file descriptor")
}

struct Seat(Stage);

impl Session for Seat {
    fn seat(&self) -> String {
        "seat0".to_owned()
    }

    fn open(&mut self, _: &Path) -> io::Result<OwnedFd> {
        Err(io::ErrorKind::NotFound.into())
    }

    fn close(&mut self, _: OwnedFd) {}

    fn switch_vt(&mut self, _: i32) -> io::Result<()> {
        Ok(())
    }

    fn take_signal(&mut self) -> Option<Signal> {
        self.0.asked().signals.pop_front()
    }

    fn let_go(&mut self) {}

    fn take_card(&mut self, _: BorrowedFd<'_>) -> io::Result<()> {
        self.0.card().resume();
        Ok(())
    }

    fn give_card(&mut self, _: BorrowedFd<'_>) -> io::Result<()> {
        self.0.card().pause();
        Ok(())
    }

    fn has_card(&self, _: BorrowedFd<'_>) -> bool {
        true
    }
}
