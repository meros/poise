use std::fs::File;

use drm::control::{PlaneType, plane};
use poise_buffer::{Format, Fourcc, Modifier};
use poise_types::OutputTransform;
use proptest::prelude::*;

use super::*;
use crate::fake::{FakeCard, Model, Odd, Seen};
use crate::pretend::{Hdr, PretendHdr, PretendRefusals, Refusals, RefuseModes, When};
use crate::state::{Crop, Gamma, Layer, Lit, Place, Signal, SignalColors};
use crate::testing::{BUFFER, Draft, HDR, allocations, draft, mode};

const FRAME: Duration = Duration::from_millis(20);
const LINEAR: Modifier = Modifier::Linear;
const PACKED: Modifier = Modifier::I915_y_tiled_gen12_rc_ccs;

fn buffer(code: Fourcc, modifier: Modifier) -> Dmabuf {
    poise_buffer::fake::buffer(BUFFER, Format { code, modifier }).expect("a buffer")
}

fn card(fake: &FakeCard) -> Card {
    Card::new(Box::new(fake.clone())).expect("it has all that is needed")
}

struct Desk {
    fake: FakeCard,
    card: Card,
    screens: Vec<crtc::Handle>,
    connectors: Vec<connector::Handle>,
    /// The picture that the next frame has.
    buffers: [Dmabuf; 2],
}

/// Two screens, and nothing on them yet.
fn desk() -> Desk {
    let fake = FakeCard::new(Model::Full);
    let card = card(&fake);
    Desk {
        screens: card.screens().collect(),
        connectors: card.connectors().collect(),
        buffers: [LINEAR, LINEAR].map(|m| buffer(Fourcc::Xrgb8888, m)),
        fake,
        card,
    }
}

impl Desk {
    fn plane(&self, screen: usize, kind: PlaneType) -> plane::Handle {
        let screen = self.screens[screen];
        let mut planes = self.card.planes();
        let plane = planes.find(|p| p.kind == kind && p.crtcs.contains(&screen));
        plane.expect("each screen has one").id
    }

    fn layer(&mut self, screen: usize, kind: PlaneType, of: &Dmabuf) -> Layer {
        let (width, height) = of.size();
        Layer {
            plane: self.plane(screen, kind),
            picture: self
                .card
                .framebuffer(of, false)
                .expect("a buffer that can be shown"),
            crop: Crop::whole(of.size()),
            place: Place {
                x: 0,
                y: 0,
                width,
                height,
            },
            transform: OutputTransform::Normal,
            alpha: u16::MAX,
            coding: Default::default(),
        }
    }

    /// `screen` full of the next picture.
    fn next(&mut self, screen: usize) -> Lit {
        self.buffers.swap(0, 1);
        let picture = self.buffers[0].clone();
        self.filled_with(screen, &picture)
    }

    fn filled_with(&mut self, screen: usize, picture: &Dmabuf) -> Lit {
        Lit {
            mode: mode(0),
            connector: self.connectors[screen],
            vrr: false,
            gamma: Gamma::Off,
            signal: Signal::default(),
            layers: vec![self.layer(screen, PlaneType::Primary, picture)],
        }
    }

    fn commit(&mut self, screen: usize, new: Lit, way: Way) -> Result<CommitId, Refusal> {
        self.card
            .commit(&[(self.screens[screen], &OutputState::On(new))], &[], way)
    }

    fn flip(&mut self, screen: usize) -> Result<CommitId, Refusal> {
        let new = self.next(screen);
        self.commit(screen, new, Way::Flip)
    }

    fn light(&mut self, screen: usize) {
        let new = self.next(screen);
        self.commit(screen, new, Way::Modeset)
            .expect("a plain picture");
        self.after(FRAME);
    }

    fn after(&mut self, time: Duration) -> Vec<Outcome> {
        self.fake.advance(time);
        let mut results = Vec::new();
        self.card.results(&mut results).expect("the card is there");
        results
    }

    fn seen(&self, screen: usize) -> Seen {
        self.fake
            .seen(self.screens[screen])
            .expect("the screen is lit")
    }
}

#[test]
fn a_commit_while_one_is_on_its_way_is_refused_for_now() {
    let mut desk = desk();
    desk.light(0);
    let first = desk.flip(0).expect("a flip");
    let state = desk.card.state(desk.screens[0]).cloned();
    let asked = desk.fake.calls();
    assert_eq!(desk.flip(0), Err(Refusal::Busy));
    assert_eq!(
        desk.fake.calls().commits,
        asked.commits,
        "the kernel need not say it"
    );
    assert_eq!(desk.card.state(desk.screens[0]), state.as_ref());

    let results = desk.after(FRAME);
    assert_eq!(results.len(), 1);
    assert_eq!(
        (results[0].commit, results[0].screen),
        (first, desk.screens[0])
    );
    let End::Shown {
        at: Some(at),
        sequence: Some(_),
    } = results[0].end
    else {
        panic!("{results:?}");
    };
    assert!(at <= desk.fake.now() && at + FRAME > desk.fake.now());
    desk.flip(0).expect("the way is free");
}

#[test]
fn two_screens_in_one_commit_end_on_their_own() {
    let mut desk = desk();
    desk.light(0);
    desk.light(1);
    let states = [0, 1].map(|i| OutputState::On(desk.next(i)));
    let both = [(desk.screens[0], &states[0]), (desk.screens[1], &states[1])];
    desk.fake.odd_flip(Odd::Never);
    let id = desk.card.commit(&both, &[], Way::Flip).expect("two flips");
    let results = desk.after(FRAME);
    assert_eq!(results.len(), 1);
    assert_eq!(
        (results[0].commit, results[0].screen),
        (id, desk.screens[1])
    );
    assert!(desk.card.is_pending(desk.screens[0]));
    desk.fake.let_go();
    let results = desk.after(Duration::ZERO);
    assert_eq!(
        (results[0].commit, results[0].screen),
        (id, desk.screens[0])
    );
}

/// A plane that either screen can have says nothing of the other one.
#[test]
fn a_screen_that_stays_the_same_has_its_result_too() {
    let mut desk = desk();
    desk.light(0);
    desk.light(1);
    let same = desk
        .card
        .state(desk.screens[1])
        .cloned()
        .expect("it is lit");
    let mut new = desk.next(0);
    let above = buffer(Fourcc::Argb8888, LINEAR);
    new.layers.push(desk.layer(0, PlaneType::Overlay, &above));
    let new = OutputState::On(new);
    let both = [(desk.screens[0], &new), (desk.screens[1], &same)];
    desk.card.commit(&both, &[], Way::Flip).expect("two flips");
    assert_eq!(desk.after(FRAME).len(), 2);
}

#[test]
fn a_refusal_leaves_all_as_it_was() {
    let mut desk = desk();
    desk.light(0);
    let (state, seen) = (desk.card.state(desk.screens[0]).cloned(), desk.seen(0));
    desk.fake.refuse_next(Errno::NOMEM);
    assert_eq!(
        desk.flip(0),
        Err(Refusal::Kernel(Errno::NOMEM.raw_os_error()))
    );
    assert_eq!(desk.card.state(desk.screens[0]), state.as_ref());
    assert_eq!(desk.seen(0), seen);
    assert_eq!(desk.after(FRAME), []);
    // The same is sent once more, and not taken for shown.
    desk.flip(0).expect("the kernel has memory again");
    assert_eq!(desk.after(FRAME).len(), 1);
}

#[test]
fn a_flip_that_never_comes_is_given_up_once() {
    let mut desk = desk();
    desk.light(0);
    desk.fake.odd_flip(Odd::Never);
    let lost = desk.flip(0).expect("the driver takes it");
    assert_eq!(desk.after(Duration::from_secs(1)), []);
    desk.card.give_up(desk.screens[0]);
    let screen = desk.screens[0];
    let end = Outcome {
        commit: lost,
        screen,
        end: End::Lost,
    };
    assert_eq!(desk.after(Duration::ZERO), [end]);

    // The kernel still waits, and a mode set waits with it.
    assert_eq!(desk.flip(0), Err(Refusal::Busy));
    let new = desk.next(0);
    let id = desk.commit(0, new, Way::Modeset).expect("it waits");
    desk.fake.let_go();
    let results = desk.after(FRAME);
    assert_eq!(
        results.len(),
        1,
        "the late one is not taken for a new one: {results:?}"
    );
    assert_eq!(results[0].commit, id);
}

#[test]
fn a_driver_that_tells_no_time_or_number_or_tells_twice() {
    let mut desk = desk();
    desk.light(0);
    let ends = [Odd::NoTime, Odd::NoSequence, Odd::Twice].map(|odd| {
        desk.fake.odd_flip(odd);
        desk.flip(0).expect("a flip");
        let results = desk.after(FRAME);
        assert_eq!(results.len(), 1, "{odd:?}");
        match results[0].end {
            End::Shown { at, sequence } => (at.is_some(), sequence.is_some()),
            End::Lost => panic!("it came"),
        }
    });
    assert_eq!(ends, [(false, true), (true, false), (true, true)]);
    desk.flip(0).expect("the second event is over");
    assert_eq!(desk.after(FRAME).len(), 1);
}

#[test]
fn a_screen_can_go_dark_before_its_flip_comes() {
    let mut desk = desk();
    desk.light(0);
    desk.fake.odd_flip(Odd::Never);
    let id = desk.flip(0).expect("a flip");
    let dark = [(desk.screens[0], &OutputState::Off)];
    desk.card.commit(&dark, &[], Way::Modeset).expect("dark");
    assert_eq!(desk.fake.seen(desk.screens[0]), None);
    desk.fake.let_go();
    let results = desk.after(FRAME);
    assert_eq!(
        results.len(),
        1,
        "one for the flip, and none for the dark: {results:?}"
    );
    assert_eq!(results[0].commit, id);
}

#[test]
fn all_that_waits_is_lost_with_the_card() {
    let mut desk = desk();
    desk.light(0);
    desk.flip(0).expect("a flip");
    desk.fake.unplug();
    assert_eq!(desk.after(Duration::ZERO), []);
    let new = desk
        .card
        .state(desk.screens[0])
        .cloned()
        .expect("it was lit");
    let screens = [(desk.screens[0], &new)];
    for _ in 0..2 {
        assert_eq!(desk.card.test(&screens, &[], Way::Flip), Err(Refusal::Gone));
    }
    let results = desk.after(Duration::ZERO);
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].end, End::Lost);
}

#[test]
fn what_another_session_left_is_cleared() {
    let mut desk = desk();
    desk.light(0);
    desk.fake.pause();
    assert_eq!(desk.flip(0), Err(Refusal::Away));
    let above = desk.plane(0, PlaneType::Overlay);
    let shown = desk.seen(0).layers[0].plane;
    for (name, to) in [("CTM", 5), ("DEGAMMA_LUT", 5)] {
        desk.fake.meddle(desk.screens[0], name, to);
    }
    desk.fake.meddle(shown, "alpha", 7);
    desk.fake.meddle(shown, "rotation", 1 << 2);
    let id = desk.fake.value(shown, "FB_ID");
    desk.fake
        .meddle(above, "CRTC_ID", u32::from(desk.screens[0]).into());
    desk.fake.meddle(above, "FB_ID", id);
    assert_eq!(desk.seen(0).layers.len(), 2);
    desk.fake.resume();

    desk.card.forget().expect("the card is there");
    assert_eq!(desk.card.state(desk.screens[0]), None);
    // The mode is still that one, so nothing goes black.
    desk.flip(0).expect("no mode set");
    let layers = desk.seen(0).layers;
    assert_eq!(layers.len(), 1);
    assert_eq!((layers[0].alpha, layers[0].rotation), (Some(0xffff), 1));
    for name in ["CTM", "DEGAMMA_LUT"] {
        assert_eq!(desk.fake.value(desk.screens[0], name), 0, "{name}");
    }
}

#[test]
fn a_new_poise_takes_the_screens_over_without_a_black_moment() {
    let mut desk = desk();
    desk.light(0);
    desk.after(FRAME);
    let mut next = Desk {
        card: card(&desk.fake),
        ..desk
    };
    next.flip(0).expect("no mode set");
    assert_eq!(next.after(FRAME).len(), 1);
}

#[test]
fn what_the_poise_before_showed_stays_until_the_first_flip() {
    let mut desk = desk();
    desk.light(0);
    desk.flip(0).expect("its last frame");
    desk.fake.advance(FRAME);
    let shown = desk.seen(0);
    assert_eq!(desk.fake.not_freed().0, 2);

    let taken = Card::taking_over(Box::new(desk.fake.clone()));
    let (card, left) = taken.expect("the card is there");
    let all = Left {
        closed: 2,
        removed: 0,
        flips: 1,
    };
    assert_eq!(left, all);
    assert_eq!(desk.fake.not_freed().0, 0);
    let mut next = Desk { card, ..desk };
    assert_eq!(next.seen(0), shown);
    assert!(next.after(FRAME).is_empty(), "that flip was not ours");

    next.flip(0).expect("no mode set");
    assert_eq!(next.after(FRAME).len(), 1);
    assert_eq!(next.seen(0).layers.len(), 1);
}

#[test]
fn an_old_kernel_takes_the_picture_with_the_framebuffer() {
    let mut desk = desk();
    desk.light(0);
    desk.fake.cannot_close();
    let taken = Card::taking_over(Box::new(desk.fake.clone()));
    let (card, left) = taken.expect("the card is there");
    assert_eq!((left.closed, left.removed), (0, 1));
    assert_eq!(desk.fake.not_freed().0, 0);
    let mut next = Desk { card, ..desk };
    assert!(next.seen(0).layers.is_empty());
    next.light(0);
    assert_eq!(next.seen(0).layers.len(), 1);
}

#[test]
fn a_file_that_nobody_had_has_nothing_to_take_over() {
    let fake = FakeCard::new(Model::Full);
    let taken = Card::taking_over(Box::new(fake.clone()));
    assert_eq!(taken.expect("the card is there").1, Left::default());
    fake.unplug();
    assert!(Card::taking_over(Box::new(fake)).is_err());
}

/// The first commits of both have the same place in the count.
#[test]
fn a_flip_of_the_poise_before_is_not_taken_for_an_own_one() {
    let mut desk = desk();
    let new = desk.next(0);
    let old = desk.commit(0, new, Way::Modeset).expect("a plain picture");
    let mut next = Desk {
        card: card(&desk.fake),
        ..desk
    };
    let new = next.next(0);
    let id = next.commit(0, new, Way::Modeset).expect("it waits");
    assert_ne!(old, id);
    let results = next.after(FRAME);
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].commit, id);
}

#[test]
fn a_bad_link_is_trained_with_a_mode() {
    let mut desk = desk();
    desk.light(0);
    desk.fake.break_link(desk.connectors[0]);
    desk.flip(0).expect("the driver takes it");
    assert!(!desk.seen(0).link_good, "a flip does not help");
    desk.after(FRAME);
    let state = desk
        .card
        .state(desk.screens[0])
        .cloned()
        .expect("it is lit");
    let again = [(desk.screens[0], &state)];
    desk.card
        .commit(&again, &[], Way::Modeset)
        .expect("the same once more");
    assert!(desk.seen(0).link_good);
}

#[test]
fn the_order_of_the_planes_is_told_if_the_card_has_one() {
    let desk = desk();
    let plane = |kind| desk.plane(0, kind);
    let [primary, overlay, cursor] =
        [PlaneType::Primary, PlaneType::Overlay, PlaneType::Cursor].map(plane);
    assert_eq!(desk.card.is_above(overlay, primary), Some(true));
    assert_eq!(desk.card.is_above(overlay, cursor), Some(false));

    let fake = FakeCard::new(Model::Vkms);
    let silent = card(&fake);
    let planes: Vec<_> = silent.planes().map(|p| p.id).collect();
    assert_eq!(silent.is_above(planes[1], planes[0]), None);
}

#[test]
fn a_dock_brings_a_connector_and_takes_it_away() {
    let mut desk = desk();
    let new = desk.fake.add_connector();
    let mut lit = desk.next(0);
    lit.connector = new;
    let unknown = desk.commit(0, lit.clone(), Way::Modeset);
    assert_eq!(unknown, Err(Refusal::NoSuch("connector")));
    desk.card.rescan().expect("the card is there");
    desk.commit(0, lit.clone(), Way::Modeset)
        .expect("it is there");
    desk.after(FRAME);

    desk.fake.remove_connector(new);
    desk.card.rescan().expect("the card is there");
    assert_eq!(
        desk.commit(0, lit, Way::Flip),
        Err(Refusal::NoSuch("connector"))
    );
    desk.light(0);
    assert_eq!(desk.seen(0).connectors, [desk.connectors[0]]);
}

#[test]
fn a_connector_may_no_longer_reach_its_screen() {
    let mut desk = desk();
    let invalid = Refusal::Kernel(Errno::INVAL.raw_os_error());
    desk.fake
        .reaches(desk.connectors[0], desk.screens[0], false);
    let new = desk.next(0);
    assert_eq!(desk.commit(0, new.clone(), Way::Modeset), Err(invalid));
    // It goes on the other one instead.
    let mut other = desk.next(1);
    other.connector = desk.connectors[0];
    desk.commit(1, other, Way::Modeset)
        .expect("it reaches this one");
    desk.fake.reaches(desk.connectors[0], desk.screens[0], true);
    assert_eq!(
        desk.commit(0, new, Way::Modeset),
        Err(Refusal::Taken(desk.screens[1]))
    );
}

/// Two screens change places in one commit, connectors and all.
#[test]
fn screens_swap_their_connectors() {
    let mut desk = desk();
    desk.light(0);
    desk.light(1);
    let mut states = [0, 1].map(|i| desk.next(i));
    states[0].connector = desk.connectors[1];
    states[1].connector = desk.connectors[0];
    let states = states.map(OutputState::On);
    let both = [(desk.screens[0], &states[0]), (desk.screens[1], &states[1])];
    assert_eq!(
        desk.card.commit(&both, &[], Way::Flip),
        Err(Refusal::NeedsModeset)
    );
    desk.card.commit(&both, &[], Way::Modeset).expect("a swap");
    assert_eq!(desk.seen(0).connectors, [desk.connectors[1]]);
}

/// A driver refuses by what is in a commit, and a test answers as the commit would.
#[test]
fn drivers_refuse_what_they_cannot() {
    let refusal = |rule: fn(&crate::fake::Attempt) -> bool, change: fn(&mut Desk, &mut Lit)| {
        let mut desk = desk();
        desk.light(0);
        desk.light(1);
        desk.fake
            .rule(move |attempt| rule(attempt).then_some(Errno::NOSPC));
        desk.flip(1).expect("a plain picture");
        desk.after(FRAME);
        let seen = desk.seen(0);
        let mut new = desk.next(0);
        change(&mut desk, &mut new);
        let state = OutputState::On(new.clone());
        let test = desk
            .card
            .test(&[(desk.screens[0], &state)], &[], Way::Modeset);
        let commit = desk.commit(0, new, Way::Modeset).map(|_| ());
        assert_eq!(test, commit);
        assert_eq!(desk.seen(0), seen);
        test.expect_err("the driver refuses")
    };
    let no_room = Refusal::Kernel(Errno::NOSPC.raw_os_error());

    // So many pixels for all screens together.
    let budget = |attempt: &crate::fake::Attempt| {
        let layers = attempt.screens.iter().flat_map(|s| &s.layers);
        let pixels = |l: &crate::fake::SeenLayer| l.buffer.0 * l.buffer.1;
        layers.map(pixels).sum::<u32>() > 2 * BUFFER.0 * BUFFER.1
    };
    let one_more = |desk: &mut Desk, new: &mut Lit| {
        let above = buffer(Fourcc::Argb8888, LINEAR);
        new.layers.push(desk.layer(0, PlaneType::Overlay, &above));
    };
    assert_eq!(refusal(budget, one_more), no_room);

    let deep = |_: &mut Desk, new: &mut Lit| new.signal.max_bpc = Some(12);
    assert_eq!(refusal(|a| a.sets("max bpc"), deep), no_room);

    // virtio: the only plane must cover the screen.
    let covers = |attempt: &crate::fake::Attempt| {
        let mut screens = attempt.screens.iter();
        !screens.all(|s| {
            s.layers
                .iter()
                .any(|l| l.place == [0, 0, s.size.0 as i32, s.size.1 as i32])
        })
    };
    let small = |_: &mut Desk, new: &mut Lit| new.layers[0].place.width = 100;
    assert_eq!(refusal(covers, small), no_room);

    let packed = |attempt: &crate::fake::Attempt| {
        let mut layers = attempt
            .screens
            .iter()
            .flat_map(|s| s.layers.iter().map(move |l| (s, l)));
        layers.any(|(s, l)| l.format.modifier == PACKED && (l.rotation != 1 || s.hdr || s.vrr))
    };
    let changes: [fn(&mut Lit); 3] = [
        |new| new.layers[0].transform = OutputTransform::Rotate90,
        |new| new.signal.hdr = Some(HDR),
        |new| new.vrr = true,
    ];
    for (i, change) in changes.into_iter().enumerate() {
        let mut desk = desk();
        desk.fake
            .rule(move |attempt| packed(attempt).then_some(Errno::INVAL));
        let packed = desk.filled_with(0, &buffer(Fourcc::Xrgb8888, PACKED));
        desk.commit(0, packed.clone(), Way::Modeset)
            .expect("the layout alone is fine");
        desk.after(FRAME);
        let mut new = packed;
        change(&mut new);
        let refused = desk.commit(0, new.clone(), Way::Modeset);
        assert_eq!(
            refused,
            Err(Refusal::Kernel(Errno::INVAL.raw_os_error())),
            "{i}"
        );
        new.layers = desk
            .next(0)
            .layers
            .into_iter()
            .map(|layer| Layer {
                transform: new.layers[0].transform,
                ..layer
            })
            .collect();
        desk.commit(0, new, Way::Modeset)
            .expect("the simple layout can do it");
    }
}

/// A test with a plain buffer says nothing of the real one.
#[test]
fn a_test_with_another_buffer_is_no_promise() {
    let mut desk = desk();
    let refused = |a: &crate::fake::Attempt| {
        let mut layers = a.screens.iter().flat_map(|s| &s.layers);
        layers.any(|l| l.format.modifier == PACKED)
    };
    desk.fake
        .rule(move |attempt| refused(attempt).then_some(Errno::INVAL));
    let plain = OutputState::On(desk.next(0));
    let screen = desk.screens[0];
    desk.card
        .test(&[(screen, &plain)], &[], Way::Modeset)
        .expect("a plain one");
    let real = desk.filled_with(0, &buffer(Fourcc::Xrgb8888, PACKED));
    let invalid = Refusal::Kernel(Errno::INVAL.raw_os_error());
    assert_eq!(desk.commit(0, real, Way::Modeset), Err(invalid));
    assert_eq!(desk.card.state(screen), None);
    assert_eq!(desk.after(FRAME), []);
}

#[test]
fn a_driver_may_not_take_a_fence() {
    let mut desk = desk();
    desk.light(0);
    desk.fake
        .rule(|attempt| attempt.sets("IN_FENCE_FD").then_some(Errno::INVAL));
    let ready = File::open("/dev/null").expect("a file");
    let new = OutputState::On(desk.next(0));
    let mut update = Update {
        plane: desk.plane(0, PlaneType::Primary),
        ready: Some(std::os::fd::AsFd::as_fd(&ready)),
        damage: &[[0, 0, 8, 8]],
    };
    let wanted = [(desk.screens[0], &new)];
    let refused = desk.card.commit(&wanted, &[update], Way::Flip);
    assert_eq!(refused, Err(Refusal::Kernel(Errno::INVAL.raw_os_error())));
    update.ready = None;
    desk.card
        .commit(&wanted, &[update], Way::Flip)
        .expect("without the fence");
}

/// The same buffer with new pixels in it is a frame like any other.
#[test]
fn a_picture_drawn_over_is_shown_again() {
    let mut desk = desk();
    desk.light(0);
    let same = desk
        .card
        .state(desk.screens[0])
        .cloned()
        .expect("it is lit");
    let update = Update {
        plane: desk.plane(0, PlaneType::Primary),
        ready: None,
        damage: &[],
    };
    desk.card
        .commit(&[(desk.screens[0], &same)], &[update], Way::Flip)
        .expect("a frame");
    assert_eq!(desk.after(FRAME).len(), 1);
}

#[test]
fn a_buffer_has_one_framebuffer_until_it_is_off_the_screen() {
    let mut desk = desk();
    desk.light(0);
    desk.light(0);
    for _ in 0..10 {
        desk.flip(0).expect("a flip");
        desk.after(FRAME);
    }
    assert_eq!(desk.fake.calls().framebuffers, 2);
    assert_eq!(desk.fake.not_freed(), (2, 0));

    // The buffers go, and the one on the screen stays there.
    desk.buffers = [LINEAR, LINEAR].map(|m| buffer(Fourcc::Xrgb8888, m));
    desk.after(FRAME);
    assert_eq!(desk.fake.not_freed(), (1, 0));
    assert_eq!(desk.seen(0).layers.len(), 1);
    desk.flip(0).expect("a flip");
    desk.after(FRAME);
    assert_eq!(desk.fake.not_freed(), (1, 0));
}

/// The kernel tells of no screen that stays dark, and refuses to be asked.
#[test]
fn a_screen_is_lit_while_one_that_was_left_dark_goes_off() {
    let mut desk = desk();
    desk.light(1);
    desk.fake.meddle(desk.screens[1], "ACTIVE", 0);
    desk.card.forget().expect("the card is there");
    let new = OutputState::On(desk.next(0));
    let both = [
        (desk.screens[0], &new),
        (desk.screens[1], &OutputState::Off),
    ];
    desk.card
        .commit(&both, &[], Way::Modeset)
        .expect("one on, one off");
    assert_eq!(desk.after(FRAME).len(), 1);
    assert_eq!(desk.fake.value(desk.screens[1], "MODE_ID"), 0);
}

#[test]
fn a_buffer_that_no_plane_can_show_is_refused_at_once() {
    let mut desk = desk();
    let odd = buffer(Fourcc::P010, LINEAR);
    assert!(desk.card.framebuffer(&odd, false).is_err());
    // Its alpha counts for nothing, so a plane without one can have it.
    let clear = buffer(Fourcc::Argb8888, LINEAR);
    let opaque = desk
        .card
        .framebuffer(&clear, true)
        .expect("it can be shown");
    assert_eq!(opaque.format().code, Fourcc::Xrgb8888);
    assert_ne!(
        desk.card
            .framebuffer(&clear, false)
            .expect("it can be shown"),
        opaque
    );
}

#[test]
fn a_test_changes_nothing() {
    let mut desk = desk();
    desk.light(0);
    let seen = desk.seen(0);
    let mut new = desk.next(0);
    new.gamma = Gamma::Ramp(
        vec![
            crate::GammaStep {
                red: 1,
                green: 2,
                blue: 3
            };
            256
        ]
        .into(),
    );
    let state = OutputState::On(new.clone());
    desk.card
        .test(&[(desk.screens[0], &state)], &[], Way::Flip)
        .expect("it can be");
    assert_eq!(desk.seen(0), seen);
    assert!(!desk.card.is_pending(desk.screens[0]));
    desk.commit(0, new, Way::Flip).expect("as tested");
    assert_eq!(desk.seen(0).gamma, Some(256));
    assert_eq!(desk.fake.not_freed().1, 0);
}

/// Something else sets the ramp, and it stays also over a time in the dark.
#[test]
fn a_ramp_that_is_left_alone_stays() {
    let mut desk = desk();
    desk.fake.meddle(desk.screens[0], "GAMMA_LUT", 5);
    desk.card.forget().expect("the card is there");
    for _ in 0..2 {
        let mut new = desk.next(0);
        new.gamma = Gamma::Left;
        desk.commit(0, new, Way::Modeset).expect("a picture");
        desk.after(FRAME);
        assert_eq!(desk.fake.value(desk.screens[0], "GAMMA_LUT"), 5);
        let dark = [(desk.screens[0], &OutputState::Off)];
        desk.card.commit(&dark, &[], Way::Modeset).expect("dark");
    }
    desk.light(0);
    assert_eq!(desk.fake.value(desk.screens[0], "GAMMA_LUT"), 0);
}

#[test]
fn what_nobody_drives_goes_dark() {
    let mut desk = desk();
    desk.light(0);
    desk.light(1);
    let mut next = Desk {
        card: card(&desk.fake),
        ..desk
    };
    assert!(next.card.is_lit(next.screens[0]) && next.card.is_lit(next.screens[1]));
    next.card.clear_unknown(&[next.screens[0]]).expect("dark");
    assert!(next.fake.seen(next.screens[1]).is_none());
    assert!(!next.card.is_lit(next.screens[1]));
    next.flip(0).expect("the other goes on without a mode set");
    let commits = next.fake.calls().commits;
    next.card.clear_unknown(&[]).expect("nothing to do");
    assert_eq!(next.fake.calls().commits, commits);
}

#[test]
fn a_kept_state_is_changed_without_new_memory() {
    let mut desk = desk();
    let mut old = desk.next(0);
    let new = desk.next(0);
    assert_eq!(allocations(|| old.clone_from(&new)), 0);
    assert_eq!(old, new);
}

#[derive(Debug, Clone)]
enum Step {
    Commit([Option<Option<Draft>>; 2], Way),
    Refuse,
    Odd(Odd),
    LetGo,
    Wait(u64),
    GiveUp(usize),
    /// Buffers that apps free, with new ones in their place.
    NewBuffers,
    Rescan,
    /// Another session has the card for a while.
    Away,
}

fn steps() -> impl Strategy<Value = Vec<Step>> {
    let screens = || {
        [
            prop::option::weighted(0.8, draft()),
            prop::option::weighted(0.8, draft()),
        ]
    };
    let odd = [Odd::Never, Odd::NoTime, Odd::NoSequence, Odd::Twice];
    let step = prop_oneof![
        6 => screens().prop_map(|s| Step::Commit(s, Way::Modeset)),
        6 => screens().prop_map(|s| Step::Commit(s, Way::Flip)),
        10 => (0..40u64).prop_map(Step::Wait),
        1 => Just(Step::Refuse),
        2 => prop::sample::select(odd.to_vec()).prop_map(Step::Odd),
        1 => Just(Step::LetGo),
        1 => (0..2usize).prop_map(Step::GiveUp),
        2 => Just(Step::NewBuffers),
        1 => Just(Step::Rescan),
        1 => Just(Step::Away),
    ];
    prop::collection::vec(step, 1..40)
}

/// What is seen is what was wanted.
fn shows(seen: Option<&Seen>, state: &OutputState) -> bool {
    let (seen, lit) = match (seen, state.lit()) {
        (Some(seen), Some(lit)) => (seen, lit),
        (seen, lit) => return seen.is_none() && lit.is_none(),
    };
    let layers = lit.layers.iter().all(|layer| {
        let Some(on) = seen.layers.iter().find(|l| l.plane == layer.plane) else {
            return false;
        };
        let (crop, place) = (layer.crop, layer.place);
        on.format == layer.picture.format()
            && on.crop == [crop.x, crop.y, crop.width, crop.height]
            && on.place == [place.x, place.y, place.width as i32, place.height as i32]
            && on.alpha == Some(layer.alpha.into())
    });
    let (width, height) = lit.mode.size();
    layers
        && seen.layers.len() == lit.layers.len()
        && seen.connectors == [lit.connector]
        && seen.size == (width.into(), height.into())
        && seen.vrr == lit.vrr
        && match &lit.gamma {
            Gamma::Left => true,
            Gamma::Off => seen.gamma.is_none(),
            Gamma::Ramp(steps) => seen.gamma == Some(steps.len()),
        }
        && seen.hdr == lit.signal.hdr.is_some()
        && lit
            .signal
            .max_bpc
            .is_none_or(|bits| seen.max_bpc == Some(bits.into()))
        && seen.link_good
}

proptest! {
    /// Whatever happens: one result for each lit screen of each commit, what is shown is what is
    /// said to be, a refusal changes nothing, and nothing is left behind.
    #[test]
    fn every_commit_ends_once_and_leaves_nothing(steps in steps()) {
        let fake = FakeCard::new(Model::Full);
        let objects = fake.objects().expect("the card is there");
        let mut card = card(&fake);
        let screens: Vec<_> = card.screens().collect();
        let codes = [Fourcc::Argb8888, Fourcc::Xrgb8888, Fourcc::Argb8888, Fourcc::Nv12];
        let new_buffers = || codes.map(|code| buffer(code, LINEAR));
        let mut buffers = new_buffers();
        let mut waiting = Vec::new();
        let mut results = Vec::new();
        for step in steps {
            match step {
                Step::Commit(drafts, way) => {
                    let mut shown = |buffer: &Dmabuf| {
                        card.framebuffer(buffer, false).expect("a buffer that can be shown")
                    };
                    let cursors = vec![shown(&buffers[0])];
                    let others = buffers[1..].iter().map(&mut shown).collect::<Vec<_>>();
                    // A primary plane takes no YUV.
                    let mut states = Vec::new();
                    for (screen, draft) in screens.iter().zip(&drafts) {
                        let Some(draft) = draft else { continue };
                        let mut state = draft.as_ref().map_or(OutputState::Off, |draft| {
                            draft.on(&objects, *screen, &[cursors.clone(), others.clone()])
                        });
                        if let OutputState::On(lit) = &mut state {
                            for layer in &mut lit.layers {
                                let mut planes = card.planes();
                                let plane = planes.find(|p| p.id == layer.plane);
                                let formats = &plane.expect("a plane").formats;
                                if !formats.contains(&layer.picture.format()) {
                                    layer.picture = others[1].clone();
                                }
                            }
                        }
                        states.push((*screen, state));
                    }
                    let wanted: Vec<Wanted> = states.iter().map(|(s, state)| (*s, state)).collect();
                    let before: Vec<_> = screens.iter().map(|s| (card.state(*s).cloned(), fake.seen(*s))).collect();
                    let commits = fake.calls().commits;
                    match card.commit(&wanted, &[], way) {
                        Ok(id) => {
                            for (screen, state) in &states {
                                prop_assert_eq!(card.state(*screen), Some(state));
                                let seen = fake.seen(*screen);
                                prop_assert!(shows(seen.as_ref(), state), "{seen:?} for {state:?}");
                                if state.lit().is_some() {
                                    waiting.push((id, *screen));
                                }
                            }
                        }
                        Err(refusal) => {
                            for (screen, (state, seen)) in screens.iter().zip(before) {
                                // One that was dark may be known to be by now.
                                let is = card.state(*screen);
                                let known = state.is_none() && is == Some(&OutputState::Off);
                                prop_assert!(is == state.as_ref() || known);
                                prop_assert_eq!(fake.seen(*screen), seen);
                            }
                            // What the kernel says no to by its own rules is a mistake of `plan`,
                            // but for a mode that only the kernel knows.
                            let asked = fake.calls().commits > commits;
                            let known = wanted.iter().all(|w| card.state(w.0).is_some());
                            match refusal {
                                Refusal::Kernel(errno) if errno == Errno::NOMEM.raw_os_error() => {}
                                Refusal::Kernel(_) => prop_assert!(!known && way == Way::Flip, "{}", refusal),
                                Refusal::Busy => {}
                                Refusal::NeedsModeset => prop_assert!(!asked && way == Way::Flip),
                                Refusal::Taken(_) => prop_assert!(!asked),
                                _ => prop_assert!(false, "{}", refusal),
                            }
                        }
                    }
                }
                Step::Refuse => fake.refuse_next(Errno::NOMEM),
                Step::Odd(odd) => fake.odd_flip(odd),
                Step::LetGo => fake.let_go(),
                Step::Wait(ms) => fake.advance(Duration::from_millis(ms)),
                Step::GiveUp(screen) => card.give_up(screens[screen]),
                Step::NewBuffers => buffers = new_buffers(),
                Step::Rescan => card.rescan().expect("the card is there"),
                Step::Away => {
                    fake.pause();
                    fake.meddle(screens[0], "CTM", 0);
                    fake.resume();
                    card.forget().expect("the card is there");
                }
            }
            card.results(&mut results).expect("the card is there");
            let ended = results.iter().map(|r: &Outcome| (r.commit, r.screen)).collect::<Vec<_>>();
            for (i, end) in ended.iter().enumerate() {
                prop_assert!(waiting.contains(end) && !ended[..i].contains(end), "{:?}", results);
            }
            for screen in &screens {
                let open = waiting.iter().filter(|w| w.1 == *screen && !ended.contains(w)).count();
                prop_assert_eq!(open, usize::from(card.is_pending(*screen)));
            }
            prop_assert_eq!(fake.not_freed().1, 0, "blobs");
        }

        fake.let_go();
        fake.advance(Duration::from_secs(1));
        card.results(&mut results).expect("the card is there");
        prop_assert_eq!(results.len(), waiting.len());
        drop(buffers);
        for screen in screens {
            // Those that the kernel is still to refuse come first.
            for _ in 0..=40 {
                if card.commit(&[(screen, &OutputState::Off)], &[], Way::Modeset).is_ok() {
                    break;
                }
            }
            prop_assert!(fake.seen(screen).is_none());
        }
        card.results(&mut results).expect("the card is there");
        prop_assert_eq!(fake.not_freed(), (0, 0));
    }
}

const HDR10: Signal = Signal {
    hdr: Some(HDR),
    colors: SignalColors::Bt2020Rgb,
    max_bpc: Some(10),
};

impl Desk {
    fn light_as(&mut self, screen: usize, signal: Signal) {
        let new = Lit {
            signal,
            ..self.next(screen)
        };
        self.commit(screen, new, Way::Modeset).expect("HDR");
        self.after(FRAME);
    }

    fn colors(&self, screen: usize) -> (bool, u64) {
        let value = |name| self.fake.value(self.connectors[screen], name);
        (value("HDR_OUTPUT_METADATA") != 0, value("Colorspace"))
    }
}

/// The next Poise can go on in HDR without a black moment, if it knows that it is the same.
#[test]
fn what_a_cable_carries_is_known_to_the_next_one() {
    let mut desk = desk();
    let cable = desk.connectors[0];
    assert!(desk.card.sends_hdr10(cable));
    let sdr = Signal {
        max_bpc: Some(8),
        ..Signal::default()
    };
    assert_eq!(desk.card.carries(cable), Some(sdr));
    assert_eq!(desk.card.bits_for_hdr10(cable), Some(10));
    desk.light_as(0, HDR10);
    for _ in 0..2 {
        assert_eq!(desk.card.carries(cable), Some(HDR10));
        assert_eq!(desk.card.bits_for_hdr10(cable), None, "it is enough");
        desk.card = card(&desk.fake);
    }
    // A time in the dark changes nothing, and a dock that is plugged in neither.
    desk.flip(1).expect_err("that one is dark");
    let dark = [(desk.screens[0], &OutputState::Off)];
    desk.card.commit(&dark, &[], Way::Modeset).expect("dark");
    desk.card.rescan().expect("it is there");
    assert_eq!(desk.card.carries(cable), Some(HDR10));

    desk.fake.meddle(cable, "Colorspace", 77);
    desk.card.forget().expect("it is there");
    assert_eq!(desk.card.carries(cable), None, "what is that?");
}

/// The console, a greeter and another desktop draw for SDR.
#[test]
fn whoever_comes_next_gets_an_sdr_screen() {
    for lit in [true, false] {
        let mut desk = desk();
        desk.light(1);
        desk.light_as(0, HDR10);
        let (screen, cable) = (desk.screens[0], desk.connectors[0]);
        if lit {
            let new = Lit {
                signal: HDR10,
                ..desk.next(0)
            };
            desk.commit(0, new, Way::Flip).expect("one on its way");
        } else {
            let dark = [(screen, &OutputState::Off)];
            desk.card.commit(&dark, &[], Way::Modeset).expect("dark");
            assert!(desk.colors(0).0, "HDR comes back with the picture");
        }
        desk.card.hand_over(screen, cable).expect("off");
        assert!(desk.fake.seen(screen).is_none() && !desk.card.is_lit(screen));
        assert_eq!(desk.colors(0), (false, 0));
        let carried = desk.card.carries(cable).expect("known");
        assert!(!carried.becomes(&Signal::default()));
        desk.flip(1).expect("the other one goes on");
        desk.card.give_up(screen);
        desk.light_as(0, HDR10);
        assert!(desk.seen(0).hdr);
    }
}

#[test]
fn a_card_that_pretends_hdr_keeps_it_from_the_kernel() {
    let lights = |answer: Hdr, signal: Signal| {
        let mut desk = desk();
        for cable in desk.connectors.clone() {
            desk.fake.meddle(cable, "Colorspace", 5);
        }
        let pretend = PretendHdr::new(desk.fake.clone(), answer);
        desk.card = Card::new(Box::new(pretend)).expect("a card");
        let signal = Signal {
            max_bpc: None,
            ..signal
        };
        let cable = desk.connectors[0];
        assert!(desk.card.sends_hdr10(cable));
        let new = Lit {
            signal,
            ..desk.next(0)
        };
        let state = OutputState::On(new.clone());
        let screen = desk.screens[0];
        let test = desk.card.test(&[(screen, &state)], &[], Way::Modeset);
        let shown = desk.commit(0, new, Way::Modeset);
        assert_eq!(desk.colors(0), (false, 5), "the kernel heard nothing");
        if shown.is_ok() {
            desk.after(FRAME);
            desk.card.forget().expect("it is there");
            let carried = desk.card.carries(cable).expect("known");
            assert!(!carried.becomes(&signal));
            desk.card.hand_over(screen, cable).expect("off");
        }
        (test.is_ok(), shown.is_ok())
    };
    assert_eq!(lights(Hdr::Accept, HDR10), (true, true));
    assert_eq!(lights(Hdr::RefuseTest, HDR10), (false, true));
    assert_eq!(lights(Hdr::RefuseFrame, HDR10), (true, false));
    let sdr = Signal::default();
    assert_eq!(lights(Hdr::RefuseTest, sdr), (true, true));
    assert_eq!(lights(Hdr::RefuseFrame, sdr), (true, true));
}

/// A desk whose card takes no more than 800x600 on the first screen.
fn small_desk(when: When) -> (Desk, Refusals) {
    let mut desk = desk();
    let refusals = Refusals::default();
    let pretend = PretendRefusals::new(desk.fake.clone(), refusals.clone());
    desk.card = Card::new(Box::new(pretend)).expect("it has all that is needed");
    let largest = (800, 600);
    refusals.set(desk.screens[0], Some(RefuseModes { largest, when }));
    (desk, refusals)
}

#[test]
fn a_card_that_pretends_takes_no_large_mode() {
    let answers = |when| {
        let (mut desk, refusals) = small_desk(when);
        let new = desk.next(0);
        let state = OutputState::On(new.clone());
        let test = desk
            .card
            .test(&[(desk.screens[0], &state)], &[], Way::Modeset);
        let frame = desk.commit(0, new, Way::Modeset).map(|_| ());
        let seen = desk.fake.seen(desk.screens[0]).is_some();
        assert_eq!(
            seen,
            frame.is_ok(),
            "the kernel heard nothing of a refused one"
        );
        // The other screen is another matter, and so is this one when the test is over.
        let other = desk.next(1);
        desk.commit(1, other, Way::Modeset)
            .expect("it is not asked about");
        desk.after(FRAME);
        refusals.set(desk.screens[0], None);
        let again = desk.next(0);
        desk.commit(0, again, Way::Modeset)
            .expect("nothing is pretended");
        (test, frame)
    };
    let (inval, nospc) = (Err(Refusal::Kernel(22)), Err(Refusal::Kernel(28)));
    assert_eq!(answers(When::Test), (inval, Ok(())));
    assert_eq!(answers(When::Frame), (Ok(()), nospc));
}

#[test]
fn a_small_mode_and_a_frame_without_one_pass() {
    let (mut desk, refusals) = small_desk(When::Frame);
    let small = Lit {
        mode: mode(2),
        ..desk.next(0)
    };
    desk.commit(0, small, Way::Modeset).expect("800x600");
    desk.after(FRAME);

    refusals.set(desk.screens[0], None);
    let large = desk.next(0);
    desk.commit(0, large, Way::Modeset).expect("1024x768");
    desk.after(FRAME);
    let largest = (800, 600);
    let when = When::Frame;
    refusals.set(desk.screens[0], Some(RefuseModes { largest, when }));
    let next = desk.next(0);
    desk.commit(0, next, Way::Flip).expect("the mode stays");
}

/// As Poise answers it: the same mode once more, in a buffer that it makes anew.
#[test]
fn another_buffer_may_pass_where_the_first_did_not() {
    for gone in [false, true] {
        let (mut desk, refusals) = small_desk(When::FirstBuffer);
        let first = desk.next(0);
        let again = first.clone();
        let refused = Err(Refusal::Kernel(28));
        assert_eq!(desk.commit(0, first, Way::Modeset).map(|_| ()), refused);
        refusals.set(
            desk.screens[0],
            Some(RefuseModes {
                largest: (800, 600),
                when: When::FirstBuffer,
            }),
        );
        assert_eq!(desk.commit(0, again, Way::Modeset).map(|_| ()), refused);
        if gone {
            // The kernel gives its number to the next one.
            desk.buffers = [LINEAR, LINEAR].map(|m| buffer(Fourcc::Xrgb8888, m));
            desk.card.sweep();
        }
        let other = desk.next(0);
        desk.commit(0, other, Way::Modeset).expect("another buffer");
    }
}

#[test]
fn a_card_that_pretends_hdr_keeps_what_is_set() {
    let desk = desk();
    let pretend = PretendHdr::new(desk.fake.clone(), Hdr::Accept);
    let cable = desk.connectors[0];
    let metadata = |pretend: &PretendHdr<_>| {
        let objects = pretend.objects().expect("the card's parts");
        let all = objects.connectors.iter().find(|c| c.0 == cable);
        let mut all = all.expect("the cable").1.iter();
        let hdr = all.find(|p| p.name == "HDR_OUTPUT_METADATA");
        hdr.map(|p| (p.id, p.value)).expect("HDR")
    };
    let blob = pretend.create_blob(&[7; 32]).expect("a blob");
    let mut request = Request::default();
    request.set(cable, metadata(&pretend).0, blob);
    let sent = pretend.commit(&request, Flags::empty(), 0);
    sent.expect("HDR");
    // The kernel has never heard of it, so its number is free for the next blob.
    pretend.destroy_blob(blob).expect("no longer needed");
    let (_, set) = metadata(&pretend);
    assert_ne!(set, blob);
    assert_eq!(pretend.blob(set).expect("still set"), [7; 32]);
}

#[test]
fn a_port_says_which_monitor_is_there() {
    use crate::fake::Monitor;
    let fake = FakeCard::new(Model::Full);
    let card = Card::new(Box::new(fake.clone())).expect("a card");
    let id = fake.connector("DP-2");
    let other = Monitor {
        serial: "77".to_owned(),
        modes: vec![(2560, 1440, 165), (1920, 1080, 60)],
        ..Monitor::default()
    };
    fake.plug(id, Some(other));
    let port = card.port(id, true).expect("a port");
    assert!(port.connected && port.link_good == Some(true) && port.screen.is_none());
    assert_eq!((port.name.as_str(), port.screens.len()), ("DP-2", 2));
    assert_eq!(port.modes[0].size(), (2560, 1440));
    assert_eq!(
        port.modes.iter().map(|m| m.vrefresh()).collect::<Vec<_>>(),
        [165, 60]
    );
    let edid = port.edid.expect("it says who it is");
    for block in edid.chunks(128) {
        assert_eq!(block.iter().fold(0_u8, |sum, b| sum.wrapping_add(*b)), 0);
    }
    fake.break_link(id);
    fake.plug(id, None);
    let port = card.port(id, false).expect("a port");
    assert!(!port.connected && port.modes.is_empty() && port.edid.is_none());
    assert_eq!(port.link_good, Some(false));
    fake.remove_connector(id);
    assert!(card.port(id, true).is_err());
}

#[test]
fn news_can_be_read_while_there_are_flips() {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    let mut desk = crate::desk::desk();
    let news = desk.card.news().expect("a file");
    let waits = || {
        let mut files = [PollFd::new(&news, PollFlags::IN)];
        poll(&mut files, Some(&Timespec::default())).expect("it can be asked") == 1
    };
    desk.show(false).expect("a frame");
    assert!(!waits());
    desk.fake.advance(crate::desk::FRAME);
    assert!(waits());
    desk.card.results(&mut Vec::new()).expect("its flip");
    assert!(!waits());
}
