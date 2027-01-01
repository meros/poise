//! A screen on the fake card, for tests.

use std::io::PipeWriter;
use std::os::fd::OwnedFd;
use std::time::Duration;

use poise_buffer::dmabuf::{DmabufFlags, Plane as BufferPlane};
use poise_buffer::{Dmabuf, Fence, Format, Fourcc, Modifier};
use poise_kms::fake::{Attempt, Calls, FakeCard, Model, Seen};
use poise_kms::{Card, CommitId, Crop, Outcome, Place, Refusal};
use poise_math::YuvCoding;
use poise_types::OutputTransform;
use rustix::io::Errno;
use smithay::reexports::drm::control::Mode;

use super::screen::{Picture, Planes, Pointer, Screen};

pub const FRAME: Duration = Duration::from_millis(20);
pub const SIZE: (u32, u32) = (1024, 768);
pub const PLAIN: Modifier = Modifier::Linear;
pub const PACKED: Modifier = Modifier::I915_y_tiled_gen12_rc_ccs;

pub fn mode(clock: u32) -> Mode {
    smithay::reexports::drm::control::Mode::from(drm_ffi::drm_mode_modeinfo {
        clock,
        hdisplay: 1024,
        hsync_start: 1048,
        hsync_end: 1184,
        htotal: 1344,
        vdisplay: 768,
        vsync_start: 771,
        vsync_end: 777,
        vtotal: 806,
        ..Default::default()
    })
}

pub fn buffer(code: Fourcc, size: (u32, u32), modifier: Modifier) -> Dmabuf {
    let plane = BufferPlane {
        fd: tempfile::tempfile().expect("a file").into(),
        offset: 0,
        stride: size.0 * 4,
    };
    let format = Format { code, modifier };
    Dmabuf::new(vec![plane], size, format, DmabufFlags::empty(), None).expect("a buffer")
}

pub struct Desk {
    pub fake: FakeCard,
    pub card: Card,
    pub screen: Screen,
    /// The next picture is the first.
    pub buffers: [Dmabuf; 2],
    pub pointer: Dmabuf,
}

pub fn planes(card: &Card, taken: &[&Planes]) -> Planes {
    let crtc = card.screens().nth(taken.len()).expect("two screens");
    Planes::claim(card, crtc, taken).expect("a primary plane for each")
}

pub fn screen(card: &Card, number: usize, planes: Planes) -> Screen {
    let crtc = card.screens().nth(number).expect("two screens");
    let connector = card.connectors().nth(number).expect("two connectors");
    Screen::new(crtc, connector, planes, mode(65_000))
}

/// The first screen, still dark.
pub fn dark_desk() -> Desk {
    let fake = FakeCard::new(Model::Full);
    let card = Card::new(Box::new(fake.clone())).expect("it has all that is needed");
    Desk {
        screen: screen(&card, 0, planes(&card, &[])),
        buffers: [PLAIN; 2].map(|m| buffer(Fourcc::Xrgb8888, SIZE, m)),
        pointer: buffer(Fourcc::Argb8888, (64, 64), PLAIN),
        fake,
        card,
    }
}

/// Lit, and the pointer is on its layer.
pub fn desk() -> Desk {
    let mut desk = dark_desk();
    desk.show(true).expect("a plain picture");
    desk.after(FRAME);
    desk
}

pub fn picture(card: &mut Card, of: &Dmabuf) -> Picture<'static> {
    let picture = card.framebuffer(of, false).expect("it can be shown");
    let (width, height) = of.size();
    Picture {
        picture,
        crop: Crop::whole(of.size()),
        place: Place {
            x: 0,
            y: 0,
            width,
            height,
        },
        transform: OutputTransform::Normal,
        alpha: u16::MAX,
        coding: YuvCoding::default(),
        ready: None,
        damage: &[],
    }
}

pub fn fence() -> (Fence, PipeWriter) {
    let (reader, writer) = std::io::pipe().expect("a pipe");
    (Fence::from(OwnedFd::from(reader)), writer)
}

impl Desk {
    pub fn pointer(&mut self, at: (i32, i32)) -> Pointer {
        let picture = self.card.framebuffer(&self.pointer, false);
        Pointer {
            picture: picture.expect("it can be shown"),
            size: (64, 64),
            at,
        }
    }

    pub fn next(&mut self) -> Picture<'static> {
        self.buffers.swap(0, 1);
        picture(&mut self.card, &self.buffers[0])
    }

    pub fn show(&mut self, pointer: bool) -> Result<CommitId, Refusal> {
        let picture = self.next();
        let pointer = pointer.then(|| self.pointer((5, 5)));
        self.screen
            .show(&mut self.card, &picture, &[], pointer.as_ref())
    }

    pub fn show_after(&mut self, fence: &Fence) -> Result<CommitId, Refusal> {
        let picture = Picture {
            ready: Some(fence),
            ..self.next()
        };
        self.screen.show(&mut self.card, &picture, &[], None)
    }

    pub fn after(&mut self, time: Duration) -> Vec<Outcome> {
        self.fake.advance(time);
        let mut results = Vec::new();
        self.card.results(&mut results).expect("the card is there");
        results
    }

    pub fn seen(&self) -> Seen {
        self.fake.seen(self.screen.crtc).expect("the screen is lit")
    }

    /// What `work` asked of the kernel.
    pub fn calls<T>(&mut self, work: impl FnOnce(&mut Self) -> T) -> (Calls, T) {
        let before = self.fake.calls();
        let result = work(self);
        let after = self.fake.calls();
        let calls = Calls {
            tests: after.tests - before.tests,
            commits: after.commits - before.commits,
            framebuffers: after.framebuffers - before.framebuffers,
        };
        (calls, result)
    }

    pub fn refuse(&self, errno: Errno, what: impl Fn(&Attempt) -> bool + Send + 'static) {
        self.fake.rule(move |a| what(a).then_some(errno));
    }
}
