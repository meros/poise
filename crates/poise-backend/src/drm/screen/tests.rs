use std::io::PipeWriter;
use std::os::fd::OwnedFd;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

use poise_buffer::dmabuf::{DmabufFlags, Plane as BufferPlane};
use poise_buffer::{Dmabuf, Format, Fourcc, Modifier};
use poise_kms::fake::{Attempt, Calls, FakeCard, Model, Odd, Seen};
use poise_kms::{End, HdrMetadata, Outcome, SignalColors};
use poise_math::{YuvMatrix, YuvRange};
use rustix::io::Errno;

use super::*;

const FRAME: Duration = Duration::from_millis(20);
const SIZE: (u32, u32) = (1024, 768);
const PLAIN: Modifier = Modifier::Linear;
const PACKED: Modifier = Modifier::I915_y_tiled_gen12_rc_ccs;

fn mode(clock: u32) -> Mode {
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

fn buffer(code: Fourcc, size: (u32, u32), modifier: Modifier) -> Dmabuf {
    let plane = BufferPlane {
        fd: tempfile::tempfile().expect("a file").into(),
        offset: 0,
        stride: size.0 * 4,
    };
    let format = Format { code, modifier };
    Dmabuf::new(vec![plane], size, format, DmabufFlags::empty(), None).expect("a buffer")
}

struct Desk {
    fake: FakeCard,
    card: Card,
    screen: Screen,
    /// The next picture is the first.
    buffers: [Dmabuf; 2],
    pointer: Dmabuf,
}

fn planes(card: &Card, taken: &[&Planes]) -> Planes {
    let crtc = card.screens().nth(taken.len()).expect("two screens");
    Planes::claim(card, crtc, taken).expect("a primary plane for each")
}

fn screen(card: &Card, number: usize, planes: Planes) -> Screen {
    let crtc = card.screens().nth(number).expect("two screens");
    let connector = card.connectors().nth(number).expect("two connectors");
    Screen::new(crtc, connector, planes, mode(65_000))
}

/// The first screen, still dark.
fn dark_desk() -> Desk {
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
fn desk() -> Desk {
    let mut desk = dark_desk();
    desk.show(true).expect("a plain picture");
    desk.after(FRAME);
    desk
}

fn picture(card: &mut Card, of: &Dmabuf) -> Picture<'static> {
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

fn fence() -> (Fence, PipeWriter) {
    let (reader, writer) = std::io::pipe().expect("a pipe");
    (Fence::from(OwnedFd::from(reader)), writer)
}

impl Desk {
    fn pointer(&mut self, at: (i32, i32)) -> Pointer {
        let picture = self.card.framebuffer(&self.pointer, false);
        Pointer {
            picture: picture.expect("it can be shown"),
            size: (64, 64),
            at,
        }
    }

    fn next(&mut self) -> Picture<'static> {
        self.buffers.swap(0, 1);
        picture(&mut self.card, &self.buffers[0])
    }

    fn show(&mut self, pointer: bool) -> Result<CommitId, Refusal> {
        let picture = self.next();
        let pointer = pointer.then(|| self.pointer((5, 5)));
        self.screen
            .show(&mut self.card, &picture, &[], pointer.as_ref())
    }

    fn show_after(&mut self, fence: &Fence) -> Result<CommitId, Refusal> {
        let picture = Picture {
            ready: Some(fence),
            ..self.next()
        };
        self.screen.show(&mut self.card, &picture, &[], None)
    }

    fn after(&mut self, time: Duration) -> Vec<Outcome> {
        self.fake.advance(time);
        let mut results = Vec::new();
        self.card.results(&mut results).expect("the card is there");
        results
    }

    fn seen(&self) -> Seen {
        self.fake.seen(self.screen.crtc).expect("the screen is lit")
    }

    /// What `work` asked of the kernel.
    fn calls<T>(&mut self, work: impl FnOnce(&mut Self) -> T) -> (Calls, T) {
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

    fn refuse(&self, errno: Errno, what: impl Fn(&Attempt) -> bool + Send + 'static) {
        self.fake.rule(move |a| what(a).then_some(errno));
    }
}

const ONE_COMMIT: Calls = Calls {
    tests: 0,
    commits: 1,
    framebuffers: 0,
};

/// The gate for the cost of a frame in the kernel.
#[test]
fn a_frame_is_one_commit_and_no_test() {
    for pointer in [false, true] {
        let mut desk = desk();
        // Each buffer is made known once.
        desk.show(pointer).expect("a frame");
        desk.after(FRAME);
        for _ in 0..10 {
            let (calls, answer) = desk.calls(|desk| desk.show(pointer));
            answer.expect("a frame");
            assert_eq!(calls, ONE_COMMIT, "pointer: {pointer}");
            assert_eq!(desk.after(FRAME).len(), 1);
        }
        assert_eq!(desk.screen.modesets(), 1);
        assert_eq!(desk.seen().layers.len(), 1 + usize::from(pointer));
    }
}

#[test]
fn a_pointer_that_moves_is_one_commit_too() {
    let mut desk = desk();
    let pointer = desk.pointer((40, 50));
    let (calls, answer) = desk.calls(|d| d.screen.point(&mut d.card, Some(&pointer)));
    answer.expect("it moves");
    assert_eq!(calls, ONE_COMMIT);
    desk.after(FRAME);
    let layers = desk.seen().layers;
    assert_eq!(layers.len(), 2);
    assert!(layers.iter().any(|l| l.place == [40, 50, 64, 64]));

    desk.screen.point(&mut desk.card, None).expect("it hides");
    desk.after(FRAME);
    assert_eq!(desk.seen().layers.len(), 1);
}

/// Asked again at the next refresh, with the same layers: none is given up for it.
#[test]
fn a_busy_screen_takes_the_same_frame_a_refresh_later() {
    let mut desk = desk();
    desk.show(true).expect("a frame");
    let shown = desk.seen();
    let next = desk.next();
    let pointer = desk.pointer((9, 9));
    let show = |desk: &mut Desk| desk.screen.show(&mut desk.card, &next, &[], Some(&pointer));
    let (calls, answer) = desk.calls(show);
    assert_eq!(answer, Err(Refusal::Busy));
    assert_eq!(calls.commits, 0);
    assert_eq!(desk.seen().layers.len(), shown.layers.len());
    desk.after(FRAME);
    show(&mut desk).expect("the way is free");
    desk.after(FRAME);
    assert_eq!(desk.seen().layers.len(), 2);

    // Another program's work may be on its way too.
    desk.fake.refuse_next(Errno::BUSY);
    assert_eq!(desk.show(true), Err(Refusal::Busy));
    desk.show(true).expect("the same once more");
}

/// As Poise answers it: the pointer is drawn, or the window is, and the screen is never dark.
#[test]
fn a_refused_layer_is_drawn_instead() {
    let mut desk = desk();
    desk.show(false).expect("a frame");
    desk.after(FRAME);
    desk.refuse(Errno::INVAL, |a| {
        a.screens.iter().any(|s| s.layers.len() > 1)
    });
    let before = desk.seen();

    assert_eq!(desk.show(true), Err(Refusal::Kernel(22)));
    assert_eq!(desk.seen(), before);
    let main = desk.next();
    let window = buffer(Fourcc::Xrgb8888, (256, 256), PLAIN);
    let window = picture(&mut desk.card, &window);
    let screen = &mut desk.screen;
    let refused = screen.show(&mut desk.card, &main, &[window], None);
    assert_eq!(refused, Err(Refusal::Kernel(22)));
    assert_eq!(desk.seen(), before);

    desk.show(false).expect("with both in the picture");
    assert_eq!(desk.after(FRAME).len(), 1);
    assert_eq!(desk.screen.modesets(), 1);
}

#[test]
fn a_flip_that_never_comes_is_noticed() {
    let mut desk = desk();
    desk.fake.odd_flip(Odd::Never);
    let lost = desk.show(true).expect("the kernel takes it");
    assert_eq!(desk.after(50 * FRAME), []);
    assert!(desk.card.is_pending(desk.screen.crtc));
    desk.card.give_up(desk.screen.crtc);
    let results = desk.after(Duration::ZERO);
    assert_eq!((results[0].commit, results[0].end), (lost, End::Lost));
    // Such a driver may go on being busy. A mode set waits for the kernel to give up too.
    assert_eq!(desk.show(true), Err(Refusal::Busy));
    desk.screen.set_mode_again();
    desk.show(true).expect("the next frame");
    assert_eq!(desk.after(FRAME).len(), 1);
}

/// The size of a picture alone promises nothing: virtio-gpu wants the mode's own, and other cards
/// have no bandwidth for some layouts.
#[test]
fn a_mode_is_tested_with_a_real_picture() {
    let mut desk = dark_desk();
    desk.refuse(Errno::NOSPC, |a| {
        a.screens
            .iter()
            .flat_map(|s| &s.layers)
            .any(|l| l.format.modifier == PACKED)
    });
    let mut test = |modifier| {
        let picture = buffer(Fourcc::Xrgb8888, SIZE, modifier);
        let picture = desk.card.framebuffer(&picture, false).expect("known");
        let (mode, normal) = (desk.screen.mode, OutputTransform::Normal);
        desk.screen
            .test(&mut desk.card, mode, normal, picture, SIZE)
    };
    let refused = test(PACKED).expect_err("no room");
    assert!(wants_less(refused));
    test(PLAIN).expect("this one fits");
    assert!(desk.fake.seen(desk.screen.crtc).is_none(), "only a test");

    // The first frame is refused though the mode passed. The next one is plainer.
    desk.buffers = [PACKED; 2].map(|m| buffer(Fourcc::Xrgb8888, SIZE, m));
    assert!(desk.screen.sets_mode(&desk.card));
    let refused = desk.show(false).expect_err("no room");
    assert!(wants_less(refused));
    assert!(desk.screen.sets_mode(&desk.card));
    desk.buffers = [PLAIN; 2].map(|m| buffer(Fourcc::Xrgb8888, SIZE, m));
    desk.show(false).expect("lit in the end");
    assert_eq!(desk.screen.modesets(), 1);
}

#[test]
fn a_mode_set_that_is_refused_leaves_the_old_mode() {
    let mut desk = desk();
    let old = desk.screen.mode;
    desk.refuse(Errno::INVAL, |a| {
        a.screens
            .iter()
            .any(|s| s.refresh_period < Duration::from_millis(14))
    });
    desk.screen.mode = mode(78_750);
    assert!(desk.show(false).is_err());
    assert!(desk.screen.sets_mode(&desk.card));
    desk.screen.mode = old;
    let (_, answer) = desk.calls(|desk| desk.show(false));
    answer.expect("as before");
    assert_eq!(desk.screen.modesets(), 1, "with no black moment");
}

/// NVIDIA's driver.
#[test]
fn a_driver_that_takes_no_fence_has_the_frame_wait() {
    let mut desk = desk();
    desk.refuse(Errno::INVAL, |a| a.sets("IN_FENCE_FD"));
    let (done, writer) = fence();
    let drawn = Arc::new(AtomicBool::new(false));
    let gpu = std::thread::spawn({
        let drawn = drawn.clone();
        move || {
            std::thread::sleep(Duration::from_millis(30));
            drawn.store(true, SeqCst);
            drop(writer);
        }
    });
    let (calls, answer) = desk.calls(|desk| desk.show_after(&done));
    answer.expect("without the fence");
    assert!(drawn.load(SeqCst), "shown once it was drawn");
    assert_eq!(calls.commits, 2);
    gpu.join().expect("it ended");
    desk.after(FRAME);

    let (done, writer) = fence();
    drop(writer);
    let (calls, answer) = desk.calls(|desk| desk.show_after(&done));
    answer.expect("a frame");
    assert_eq!(calls.commits, 1, "it is not asked again");
}

/// A refusal with a fence is not always about the fence.
#[test]
fn a_driver_that_takes_fences_keeps_them() {
    let mut desk = desk();
    let (done, _writer) = fence();
    desk.show_after(&done).expect("with the fence");
    desk.after(FRAME);
    desk.fake.refuse_next(Errno::INVAL);
    let (calls, answer) = desk.calls(|desk| desk.show_after(&done));
    assert_eq!(answer, Err(Refusal::Kernel(22)));
    assert_eq!(calls.commits, 1, "and it did not wait");
    desk.show_after(&done).expect("with the fence");
}

/// Under `poise-host`, and after a login manager with the same mode.
#[test]
fn a_takeover_with_the_same_mode_is_a_flip() {
    let mut desk = desk();
    desk.card = Card::new(Box::new(desk.fake.clone())).expect("the next Poise");
    desk.screen = screen(&desk.card, 0, planes(&desk.card, &[]));
    assert!(desk.screen.sets_mode(&desk.card), "nobody knows yet");
    desk.show(true).expect("a flip");
    assert_eq!(desk.screen.modesets(), 0);
    assert_eq!(desk.after(FRAME).len(), 1);

    let mut next = Desk {
        card: Card::new(Box::new(desk.fake.clone())).expect("one more"),
        ..desk
    };
    next.screen = screen(&next.card, 0, planes(&next.card, &[]));
    next.screen.mode = mode(78_750);
    next.show(true).expect("another mode");
    assert_eq!(next.screen.modesets(), 1);
}

#[test]
fn a_bad_link_costs_one_mode_set() {
    let mut desk = desk();
    desk.fake.break_link(desk.screen.connector);
    desk.screen.set_mode_again();
    desk.show(true).expect("the same mode");
    desk.after(FRAME);
    assert!(desk.seen().link_good);
    desk.show(true).expect("a flip");
    assert_eq!(desk.screen.modesets(), 2);
}

/// Only a new picture, and only when nothing else is on or due.
#[test]
fn a_torn_flip_has_the_screen_to_itself() {
    let mut desk = desk();
    let tear = |desk: &mut Desk| {
        let picture = desk.next();
        desk.screen.tear(&mut desk.card, &picture)
    };
    assert_eq!(
        tear(&mut desk),
        Err(Refusal::CannotTear),
        "the pointer is on"
    );
    desk.show(false).expect("the pointer is drawn");
    desk.after(FRAME);
    desk.screen.set_mode_again();
    assert_eq!(tear(&mut desk), Err(Refusal::CannotTear), "a mode is due");
    desk.show(false).expect("the mode");
    desk.after(FRAME);
    let (calls, answer) = desk.calls(tear);
    answer.expect("at once");
    assert_eq!(calls, ONE_COMMIT);
}

#[test]
fn two_screens_never_have_the_same_layer() {
    let desk = dark_desk();
    let first = planes(&desk.card, &[]);
    let second = planes(&desk.card, &[&first]);
    assert!(first.cursor.is_some());
    let of = |planes: &Planes| {
        let mut all = vec![planes.primary];
        all.extend(planes.cursor);
        all.extend(&planes.overlays);
        all
    };
    assert!(of(&first).iter().all(|p| !of(&second).contains(p)));
}

/// In a virtual machine the kernel hides the pointer's layer from Poise.
#[test]
fn without_a_layer_for_it_the_pointer_has_to_be_drawn() {
    let mut desk = dark_desk();
    desk.screen.planes.cursor = None;
    assert!(matches!(desk.show(true), Err(Refusal::NoSuch(_))));
    desk.show(false).expect("with the pointer in the picture");
}

#[test]
fn a_changing_refresh_rate_is_asked_for_once() {
    let mut desk = desk();
    let (calls, answer) = desk.calls(|d| d.screen.set_vrr(&mut d.card, true, false));
    answer.expect("it can");
    assert_eq!((calls.tests, calls.commits), (1, 0));
    desk.show(true).expect("a frame");
    desk.after(FRAME);
    assert!(desk.seen().vrr);
    assert_eq!(desk.screen.modesets(), 1);
}

/// Then it is worth a black moment only for a screen that always has it.
#[test]
fn a_changing_refresh_rate_may_need_a_mode_set() {
    let mut desk = desk();
    // The driver takes it with a mode set alone, which writes the mode.
    desk.refuse(Errno::INVAL, |a| {
        a.screens.iter().any(|s| s.vrr) && a.sets("VRR_ENABLED") && !a.sets("MODE_ID")
    });
    let refused = desk.screen.set_vrr(&mut desk.card, true, false);
    assert!(refused.is_err() && !desk.screen.vrr());
    desk.screen
        .set_vrr(&mut desk.card, true, true)
        .expect("with a mode set");
    desk.show(true).expect("a frame");
    desk.after(FRAME);
    assert!(desk.seen().vrr);
    assert_eq!(desk.screen.modesets(), 2);
}

/// Several screens at once are for later. Until then the first ones stay lit.
#[test]
fn a_screen_that_the_card_has_no_room_for_leaves_the_others_lit() {
    let mut desk = desk();
    let second = planes(&desk.card, &[&desk.screen.planes]);
    let mut second = screen(&desk.card, 1, second);
    desk.refuse(Errno::NOSPC, |a| a.screens.len() > 1);
    let main = desk.next();
    let refused = second.show(&mut desk.card, &main, &[], None);
    assert!(wants_less(refused.expect_err("no room")));
    assert!(desk.fake.seen(second.crtc).is_none());
    desk.show(true).expect("the first one goes on");
    assert_eq!(desk.after(FRAME).len(), 1);
}

#[test]
fn a_dark_screen_is_lit_by_the_next_frame() {
    let mut desk = desk();
    desk.screen.turn_off(&mut desk.card).expect("off");
    assert!(desk.fake.seen(desk.screen.crtc).is_none());
    let (calls, answer) = desk.calls(|desk| desk.screen.turn_off(&mut desk.card));
    answer.expect("it is");
    assert_eq!(calls, Calls::default());
    let pointer = desk.pointer((0, 0));
    assert!(desk.screen.point(&mut desk.card, Some(&pointer)).is_err());
    desk.after(FRAME);
    desk.show(true).expect("lit");
    assert_eq!(desk.screen.modesets(), 2);
}

/// Another console had the card.
#[test]
fn a_screen_that_is_away_keeps_its_plan() {
    let mut desk = desk();
    desk.fake.pause();
    assert_eq!(desk.show(true), Err(Refusal::Away));
    desk.fake.resume();
    desk.card.forget().expect("it is back");
    desk.show(true).expect("back");
    assert_eq!(desk.seen().layers.len(), 2);
}

const METADATA: HdrMetadata = HdrMetadata {
    eotf: 2,
    primaries: [[34_000, 16_000], [13_250, 34_500], [7_500, 3_000]],
    white: [15_635, 16_450],
    max_luminance: 1000,
    min_luminance: 50,
    max_cll: 1000,
    max_fall: 400,
};

impl Desk {
    fn set_hdr(&mut self, on: bool) {
        let signal = Signal {
            hdr: on.then_some(METADATA),
            colors: if on {
                SignalColors::Bt2020Rgb
            } else {
                SignalColors::Default
            },
            max_bpc: None,
        };
        self.screen.set_signal(&self.card, signal);
    }
}

/// Test with the real frame, off, and then all at once: the mode, the signal, its bits and the picture.
#[test]
fn hdr_comes_with_its_first_picture() {
    let mut desk = desk();
    assert!(!desk.screen.changes_signal(&desk.card));
    for on in [true, false, true] {
        desk.set_hdr(on);
        assert!(desk.screen.changes_signal(&desk.card) && desk.screen.sets_mode(&desk.card));
        let (calls, answer) = desk.calls(|desk| desk.show(true));
        answer.expect("a frame");
        assert_eq!((calls.tests, calls.commits), (1, 2));
        assert_eq!(desk.after(FRAME).len(), 1);
        assert_eq!((desk.seen().hdr, desk.seen().max_bpc), (on, Some(10)));
        assert_eq!(desk.seen().layers.len(), 2);

        desk.show(true).expect("its buffer is known now");
        desk.after(FRAME);
        let (calls, answer) = desk.calls(|desk| desk.show(true));
        answer.expect("a frame");
        assert_eq!(calls, ONE_COMMIT, "and nothing more from then on");
        desk.after(FRAME);
    }
}

/// `poise_hdr_switch direct`: in one commit, and where the driver can do that without a mode set.
#[test]
fn hdr_can_come_without_a_dark_moment() {
    for needs_mode in [false, true] {
        let mut desk = desk();
        if needs_mode {
            desk.refuse(Errno::INVAL, |a| {
                a.sets("HDR_OUTPUT_METADATA") && !a.sets("MODE_ID")
            });
        }
        let cable = desk.screen.connector;
        desk.fake.meddle(cable, "max bpc", 10);
        desk.card.forget().expect("it is there");
        desk.show(true).expect("SDR");
        desk.after(FRAME);
        desk.screen.direct = true;
        let before = desk.screen.modesets();
        desk.set_hdr(true);
        // A screen that was off for a moment would show here.
        desk.fake
            .rule(|a| a.screens.is_empty().then_some(Errno::INVAL));
        let (calls, answer) = desk.calls(|desk| desk.show(true));
        answer.expect("HDR");
        assert_eq!(calls.commits, 1);
        assert_eq!(desk.screen.modesets() - before, u32::from(needs_mode));
        desk.after(FRAME);
        assert!(desk.seen().hdr);
    }
}

#[test]
fn hdr_that_is_refused_leaves_the_screen_as_it_was() {
    let mut desk = desk();
    desk.refuse(Errno::INVAL, |a| a.sets("HDR_OUTPUT_METADATA"));
    let before = desk.seen();
    desk.set_hdr(true);
    let (calls, answer) = desk.calls(|desk| desk.show(true));
    assert!(wants_less(answer.expect_err("no HDR")));
    assert_eq!(calls.commits, 0);
    assert_eq!(desk.seen(), before);
    desk.set_hdr(false);
    let (calls, answer) = desk.calls(|desk| desk.show(true));
    answer.expect("SDR goes on");
    assert_eq!((calls.tests, calls.commits), (0, 1), "without a blink");
}

/// The test passes, and the commit does not. That costs a dark moment, and not the screen.
#[test]
fn hdr_that_is_refused_after_its_test_ends_in_sdr() {
    let mut desk = desk();
    desk.set_hdr(true);
    // The first answer is for turning the screen off.
    let hdr = Arc::new(AtomicBool::new(false));
    desk.refuse(Errno::INVAL, {
        let hdr = hdr.clone();
        move |a| a.sets("HDR_OUTPUT_METADATA") && hdr.swap(true, SeqCst)
    });
    assert!(desk.show(true).is_err());
    assert!(!desk.card.is_lit(desk.screen.crtc));
    desk.set_hdr(false);
    desk.show(true).expect("SDR");
    desk.after(FRAME);
    assert!(!desk.seen().hdr);
    assert!(!desk.screen.changes_signal(&desk.card));
}

/// Docks: the link has no room for more bits.
#[test]
fn bits_that_are_refused_are_left_out_of_hdr() {
    let mut desk = desk();
    desk.refuse(Errno::INVAL, |a| {
        a.screens.iter().any(|s| s.max_bpc > Some(8))
    });
    for _ in 0..2 {
        desk.set_hdr(true);
        desk.show(true).expect("HDR");
        desk.after(FRAME);
        assert_eq!((desk.seen().hdr, desk.seen().max_bpc), (true, Some(8)));
    }
    assert_eq!(desk.screen.modesets(), 2, "they are not asked for again");
}

/// The next Poise goes on in HDR, and so does a screen that was off.
#[test]
fn hdr_that_is_there_is_not_set_again() {
    let mut desk = desk();
    desk.set_hdr(true);
    desk.show(true).expect("HDR");
    desk.after(FRAME);
    desk.card = Card::new(Box::new(desk.fake.clone())).expect("the next Poise");
    desk.screen = screen(&desk.card, 0, planes(&desk.card, &[]));
    desk.set_hdr(true);
    assert!(!desk.screen.changes_signal(&desk.card));
    desk.show(true).expect("a flip");
    assert_eq!(desk.screen.modesets(), 0);
    desk.after(FRAME);
    desk.screen.turn_off(&mut desk.card).expect("off");
    assert!(!desk.screen.changes_signal(&desk.card));
    let (calls, answer) = desk.calls(|desk| desk.show(true));
    answer.expect("lit");
    assert_eq!((calls.tests, calls.commits), (0, 1));
    desk.after(FRAME);
    assert!(desk.seen().hdr);
}

/// Issue #363: whatever happened meanwhile, the first picture comes with everything.
#[test]
fn after_a_sleep_everything_is_sent() {
    let names = ["HDR_OUTPUT_METADATA", "Colorspace", "GAMMA_LUT", "CTM"];
    for lit in [true, false] {
        let mut desk = desk();
        desk.set_hdr(true);
        desk.show(true).expect("HDR");
        desk.after(FRAME);
        if !lit {
            desk.screen.turn_off(&mut desk.card).expect("off");
        }
        let (screen, cable) = (desk.screen.crtc, desk.screen.connector);
        desk.fake.meddle(cable, "Colorspace", 0);
        desk.fake.meddle(screen, "CTM", 5);
        desk.card.forget().expect("it is there");
        assert!(desk.screen.changes_signal(&desk.card));
        desk.show(true).expect("the first picture");
        desk.after(FRAME);
        let value = |name: &str| match name {
            "GAMMA_LUT" | "CTM" => desk.fake.value(screen, name),
            _ => desk.fake.value(cable, name),
        };
        let [metadata, colors, gamma, matrix] = names.map(value);
        assert!(metadata != 0 && colors != 0 && gamma == 0 && matrix == 0);
    }
}

/// The signal is a cause to send all, and no cause to go dark.
#[test]
fn an_sdr_screen_does_not_blink_after_a_sleep() {
    let mut desk = desk();
    desk.card.forget().expect("it is there");
    let (calls, answer) = desk.calls(|desk| desk.show(true));
    answer.expect("a flip");
    assert_eq!((calls.tests, calls.commits), (0, 1));
    assert_eq!(desk.screen.modesets(), 1, "only the one from the start");
}

/// Recovery from a first frame that the screen never showed.
#[test]
fn hdr_that_never_shows_goes_back_to_sdr() {
    let mut desk = desk();
    desk.set_hdr(true);
    // The first answer is for turning the screen off.
    desk.fake.odd_flip(Odd::NoTime);
    desk.fake.odd_flip(Odd::Never);
    desk.show(true).expect("the kernel takes it");
    assert_eq!(desk.after(50 * FRAME), []);
    desk.card.give_up(desk.screen.crtc);
    desk.after(Duration::ZERO);
    desk.set_hdr(false);
    desk.show(true).expect("SDR");
    assert_eq!(desk.after(FRAME).len(), 1);
    assert!(!desk.seen().hdr);
}

/// A night light of an app that was told 256 steps.
fn warm(desk: &Desk) -> Gamma {
    let steps = desk.card.gamma_steps(desk.screen.crtc);
    let table: Vec<u16> = (0..3 * 256).map(|i| (i % 256) * 200).collect();
    Gamma::of_table(&table, steps)
}

/// The same commit brings the picture and the ramp, and while a flip is on its way both wait.
#[test]
fn a_ramp_goes_with_the_next_frame() {
    let mut desk = desk();
    desk.show(true).expect("a frame");
    desk.after(FRAME);
    desk.show(true).expect("a frame on its way");
    let ramp = warm(&desk);
    desk.screen.set_gamma(ramp.clone());
    assert!(desk.screen.gamma_due());
    assert_eq!(desk.screen.recolor(&mut desk.card), Err(Refusal::Busy));
    assert!(desk.screen.gamma_due(), "it waits, and nothing is given up");
    desk.after(FRAME);
    let (calls, answer) = desk.calls(|desk| desk.show(true));
    answer.expect("a frame");
    assert_eq!(calls, ONE_COMMIT);
    assert!(!desk.screen.gamma_due());
    desk.after(FRAME);
    assert_eq!(desk.seen().gamma, Some(256));
    assert_eq!(desk.screen.modesets(), 1);

    desk.screen.set_gamma(ramp);
    assert!(!desk.screen.gamma_due(), "the same again is no work");
    desk.fake
        .rule(|a| a.sets("GAMMA_LUT").then_some(Errno::INVAL));
    desk.show(true).expect("and is not sent again");
}

#[test]
fn a_ramp_alone_is_one_commit_and_leaves_the_picture() {
    let mut desk = desk();
    let before = desk.seen();
    desk.screen.set_gamma(warm(&desk));
    let (calls, answer) = desk.calls(|d| d.screen.recolor(&mut d.card));
    answer.expect("the ramp");
    assert_eq!(calls, ONE_COMMIT);
    assert_eq!(desk.after(FRAME).len(), 1);
    let with_ramp = Seen {
        gamma: Some(256),
        ..before.clone()
    };
    assert_eq!(desk.seen(), with_ramp);

    // The pointer brings it too.
    desk.screen.set_gamma(Gamma::Off);
    let pointer = desk.pointer((5, 5));
    let point = desk.screen.point(&mut desk.card, Some(&pointer));
    point.expect("it moves");
    desk.after(FRAME);
    assert_eq!(desk.seen(), before);
    assert!(!desk.screen.gamma_due());
}

#[test]
fn a_ramp_is_as_long_as_the_cards_own() {
    let mut desk = dark_desk();
    desk.fake.meddle(desk.screen.crtc, "GAMMA_LUT_SIZE", 1024);
    desk.card.rescan().expect("it is there");
    desk.screen.set_gamma(warm(&desk));
    desk.show(true).expect("lit, with the ramp");
    assert_eq!(desk.seen().gamma, Some(1024));
}

/// The screen goes on without the ramp, and whoever set it is told.
#[test]
fn a_ramp_that_is_refused_costs_no_frame() {
    let mut desk = desk();
    desk.fake
        .rule(|a| a.sets("GAMMA_LUT").then_some(Errno::INVAL));
    desk.screen.set_gamma(warm(&desk));
    desk.show(true).expect("the frame");
    assert_eq!(desk.after(FRAME).len(), 1);
    assert!(desk.screen.take_gamma_refusal());
    assert!(!desk.screen.take_gamma_refusal(), "once");
    assert!(!desk.screen.gamma_due());
    assert_eq!(desk.seen().gamma, None);
    let (calls, answer) = desk.calls(|desk| desk.show(true));
    answer.expect("the next one");
    assert_eq!(calls.commits, 1, "it is not asked again");

    desk.after(FRAME);
    desk.screen.set_gamma(warm(&desk));
    desk.screen.recolor(&mut desk.card).expect("as it was");
    assert!(desk.screen.take_gamma_refusal());
}

/// What the card refuses for another reason says nothing of the ramp.
#[test]
fn a_frame_that_is_refused_keeps_the_ramp() {
    let mut desk = desk();
    desk.refuse(Errno::INVAL, |a| {
        a.screens.iter().any(|s| s.layers.len() > 1)
    });
    desk.screen.set_gamma(warm(&desk));
    assert_eq!(desk.show(true), Err(Refusal::Kernel(22)));
    assert!(desk.screen.gamma_due() && !desk.screen.take_gamma_refusal());
    desk.show(false).expect("with the pointer in the picture");
    desk.after(FRAME);
    assert_eq!(desk.seen().gamma, Some(256));
}

/// A card without ramps loses no commit for it.
#[test]
fn a_card_without_ramps_shows_frames() {
    let mut desk = desk();
    desk.screen.set_gamma(Gamma::Ramp([].into()));
    desk.fake
        .rule(|a| a.sets("GAMMA_LUT").then_some(Errno::INVAL));
    desk.show(true).expect("a frame");
    assert!(desk.screen.take_gamma_refusal());
}

#[test]
fn a_new_ramp_is_not_for_a_torn_flip() {
    let mut desk = desk();
    desk.show(false).expect("the pointer is drawn");
    desk.after(FRAME);
    desk.screen.set_gamma(warm(&desk));
    let picture = desk.next();
    let torn = desk.screen.tear(&mut desk.card, &picture);
    assert_eq!(torn, Err(Refusal::CannotTear));
    desk.show(false).expect("an ordinary one");
    desk.after(FRAME);
    let picture = desk.next();
    let torn = desk.screen.tear(&mut desk.card, &picture);
    torn.expect("the ramp is there");
}

/// Issue #305: another desktop may leave its tables in the card.
#[test]
fn what_another_program_left_in_the_colours_goes() {
    let tables = ["GAMMA_LUT", "DEGAMMA_LUT", "CTM"];
    let of = |desk: &Desk| tables.map(|name| desk.fake.value(desk.screen.crtc, name));
    let mut desk = desk();
    for name in tables {
        desk.fake.meddle(desk.screen.crtc, name, 5);
    }
    desk.card = Card::new(Box::new(desk.fake.clone())).expect("the next one");
    desk.screen = screen(&desk.card, 0, planes(&desk.card, &[]));
    desk.show(true).expect("the first frame");
    assert_eq!(of(&desk), [0; 3]);

    // The same after a time on another console, and the ramp of the night light is back.
    desk.after(FRAME);
    desk.screen.set_gamma(warm(&desk));
    desk.show(true).expect("with the ramp");
    desk.after(FRAME);
    desk.fake.pause();
    for name in tables {
        desk.fake.meddle(desk.screen.crtc, name, 5);
    }
    desk.fake.resume();
    desk.card.forget().expect("it is back");
    desk.show(true).expect("the first frame");
    let [gamma, others @ ..] = of(&desk);
    assert!(gamma != 5 && others == [0; 2]);
    assert_eq!(desk.seen().gamma, Some(256));
}

/// The app with the night light comes back later than the picture: no moment in other colours.
#[test]
fn a_ramp_of_the_last_poise_stays_until_its_app_is_back() {
    let mut desk = desk();
    desk.screen.set_gamma(warm(&desk));
    desk.show(true).expect("with the ramp");
    desk.after(FRAME);
    desk.card = Card::new(Box::new(desk.fake.clone())).expect("the next Poise");
    desk.screen = screen(&desk.card, 0, planes(&desk.card, &[]));
    desk.screen.set_gamma(Gamma::Left);
    desk.show(true).expect("a flip");
    desk.after(FRAME);
    assert_eq!(desk.seen().gamma, Some(256));
    desk.screen.set_gamma(Gamma::Off);
    desk.screen
        .recolor(&mut desk.card)
        .expect("the app is gone");
    desk.after(FRAME);
    assert_eq!(desk.seen().gamma, None);
}

/// Issue #306: a desktop that showed a video before may leave its range on the layer.
#[test]
fn a_picture_in_rgb_has_the_full_range() {
    let mut desk = desk();
    let plane = desk.screen.planes.primary;
    desk.fake.meddle(plane, "COLOR_RANGE", 0);
    desk.card.forget().expect("it is there");
    desk.show(true).expect("the first frame");
    assert_eq!(desk.fake.value(plane, "COLOR_RANGE"), 1);
}

#[test]
fn how_a_video_is_read_goes_with_its_frame() {
    let mut desk = desk();
    let plane = desk.screen.planes.overlays[0];
    let film = buffer(Fourcc::Nv12, (512, 256), PLAIN);
    let film = picture(&mut desk.card, &film);
    let codings = [
        (YuvMatrix::Bt709, YuvRange::Narrow, [1, 0]),
        (YuvMatrix::Bt2020, YuvRange::Full, [2, 1]),
        (YuvMatrix::Bt601, YuvRange::Narrow, [0, 0]),
    ];
    desk.show(false).expect("both buffers are known");
    desk.after(FRAME);
    for (matrix, range, read_as) in codings {
        let (main, film) = (desk.next(), film.clone());
        let coding = YuvCoding { matrix, range };
        let film = [Picture { coding, ..film }];
        let show = |desk: &mut Desk| desk.screen.show(&mut desk.card, &main, &film, None);
        let (calls, answer) = desk.calls(show);
        answer.expect("a frame");
        assert_eq!(calls, ONE_COMMIT);
        let set = ["COLOR_ENCODING", "COLOR_RANGE"].map(|name| desk.fake.value(plane, name));
        assert_eq!(set, read_as);
        desk.after(FRAME);
    }
}
