//! A mouse says a thousand things a second. Hearing them asks for no memory.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::{Cell, RefCell};
use std::io;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use poise_devices::{Devices, Lights, News, Opener, Reader, Session, Signal};
use poise_types::input::{DeviceId, DeviceSettings, Input, InputEvent};

struct Counting;

#[global_allocator]
static COUNTING: Counting = Counting;

thread_local! {
    static COUNT: Cell<u64> = const { Cell::new(0) };
}

// SAFETY: forwards everything to `System`; counting does not allocate.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, memory: Layout) -> *mut u8 {
        let _ = COUNT.try_with(|count| count.set(count.get() + 1));
        // SAFETY: same contract as the caller's.
        unsafe { System.alloc(memory) }
    }

    unsafe fn dealloc(&self, at: *mut u8, memory: Layout) {
        // SAFETY: same contract as the caller's.
        unsafe { System.dealloc(at, memory) }
    }
}

/// A seat that says nothing.
struct Quiet;

impl Session for Quiet {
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
        None
    }
    fn let_go(&mut self) {}
}

/// Moves once each time it is read.
struct Mouse(DeviceId, Option<InputEvent>);

impl Reader for Mouse {
    fn dispatch(&mut self) {
        self.1 = Some(InputEvent {
            device: self.0,
            time: Duration::ZERO,
            input: Input::Motion {
                by: (1.0, 0.0),
                unaccelerated: (1.0, 0.0),
            },
        });
    }
    fn next(&mut self) -> Option<InputEvent> {
        self.1.take()
    }
    fn close_all(&mut self) {}
    fn open_all(&mut self) -> bool {
        true
    }
    fn set(&mut self, _: DeviceId, _: &DeviceSettings) -> Option<DeviceSettings> {
        None
    }
    fn set_lights(&mut self, _: Lights) {}
}

#[test]
fn a_moving_mouse_asks_for_no_memory() {
    let session = Rc::new(RefCell::new(Quiet));
    let opener = Opener::new(session.clone(), Box::new(|_| None));
    let mut devices = Devices::new(
        session,
        Rc::new(RefCell::new(opener)),
        Box::new(Mouse(DeviceId::unique(), None)),
    );
    let now = Instant::now();
    let before = COUNT.get();
    let mut moves = 0;
    for _ in 0..1000 {
        devices.readable();
        while let Some(news) = devices.next(now, std::iter::empty()) {
            assert!(matches!(news, News::Input(_)));
            moves += 1;
        }
    }
    assert_eq!((moves, COUNT.get() - before), (1000, 0));
}
