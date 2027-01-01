use std::collections::BTreeSet;
use std::os::fd::OwnedFd;
use std::rc::Rc;
use std::time::Duration;

use crate::fake::Odd;
use crate::{Crop, End, Refusal};
use poise_buffer::Fourcc;
use proptest::prelude::*;
use rustix::io::Errno;

use super::*;
use crate::desk::{Desk, FRAME, dark_desk, picture};

fn frame<B>(buffers: B) -> Frame<B> {
    Frame {
        buffers,
        rendered: Instant::now(),
        look: Look::default(),
        ready: None,
    }
}

/// What a screen is asked for, and what the kernel does with it.
#[derive(Debug, Clone, Copy)]
enum Step {
    /// A new picture, with a window on a layer of its own or not.
    Show {
        window: bool,
    },
    Tear,
    Point,
    /// The kernel says no to the next frame.
    Refuse(Errno),
    /// The next flip is never heard of, until [`Step::LetGo`].
    Never,
    LetGo,
    Refresh,
    /// The watchdog: the flip is taken for lost.
    GiveUp,
    TurnOff,
    /// Another program had the screen for a while.
    Away,
}

fn steps() -> impl Strategy<Value = Vec<Step>> {
    let step = prop_oneof![
        6 => any::<bool>().prop_map(|window| Step::Show { window }),
        8 => Just(Step::Refresh),
        2 => Just(Step::Tear),
        3 => Just(Step::Point),
        1 => prop_oneof![Just(Errno::BUSY), Just(Errno::INVAL)].prop_map(Step::Refuse),
        1 => Just(Step::Never),
        1 => Just(Step::LetGo),
        1 => Just(Step::GiveUp),
        1 => Just(Step::TurnOff),
        1 => Just(Step::Away),
    ];
    proptest::collection::vec(step, 1..60)
}

/// Apps and the swapchain, who want their buffers back. A buffer is a number.
#[derive(Default)]
struct Owners {
    lent: Vec<(u32, std::rc::Weak<()>)>,
}

impl Owners {
    fn lend(&mut self, buffer: u32) -> Rc<()> {
        let lent = Rc::new(());
        self.lent.push((buffer, Rc::downgrade(&lent)));
        lent
    }

    fn not_back(&self) -> BTreeSet<u32> {
        let out = self.lent.iter().filter(|(_, lent)| lent.strong_count() > 0);
        out.map(|(buffer, _)| *buffer).collect()
    }
}

struct Table {
    desk: Desk,
    frames: InFlight<Vec<Rc<()>>>,
    owners: Owners,
    last: u32,
    /// What the screen may read now, and what it reads once its flip is done.
    reads: BTreeSet<u32>,
    will_read: Option<BTreeSet<u32>>,
    /// The flip was given up, and the kernel still has it.
    unheard: Option<BTreeSet<u32>>,
}

impl Table {
    fn new() -> Self {
        Self {
            desk: dark_desk(),
            frames: InFlight::default(),
            owners: Owners::default(),
            last: 0,
            reads: BTreeSet::new(),
            will_read: None,
            unheard: None,
        }
    }

    fn took(&mut self, commit: CommitId, buffers: &[u32], lent: Vec<Rc<()>>) {
        // The kernel takes no commit before the one ahead of it is done.
        if let Some(done) = self.unheard.take() {
            self.reads = done;
        }
        self.will_read = Some(buffers.iter().copied().collect());
        self.frames.sent(commit, frame(lent));
    }

    fn show(&mut self, window: bool, tear: bool) {
        let count = 1 + u32::from(window);
        let buffers: Vec<u32> = (self.last + 1..=self.last + count).collect();
        self.last += count;
        let lent: Vec<_> = buffers.iter().map(|b| self.owners.lend(*b)).collect();
        let main = self.desk.next();
        let desk = &mut self.desk;
        let small = window.then(|| {
            let buffer =
                crate::desk::buffer(Fourcc::Xrgb8888, (256, 256), poise_buffer::Modifier::Linear);
            let mut picture = picture(&mut desk.card, &buffer);
            picture.crop = Crop::whole((256, 256));
            picture
        });
        let answer = if tear {
            desk.screen.tear(&mut desk.card, &main)
        } else {
            let overlays = small.as_slice();
            desk.screen.show(&mut desk.card, &main, overlays, None)
        };
        // What was refused is not on the screen, so its buffers go back at once.
        if let Ok(commit) = answer {
            self.took(commit, &buffers, lent);
        }
    }

    fn step(&mut self, step: Step) {
        match step {
            Step::Show { window } => self.show(window, false),
            Step::Tear => self.show(false, true),
            Step::Point => {
                let pointer = self.desk.pointer((3, 4));
                let desk = &mut self.desk;
                if let Ok(commit) = desk.screen.point(&mut desk.card, Some(&pointer)) {
                    if let Some(done) = self.unheard.take() {
                        self.reads = done;
                    }
                    self.will_read = Some(self.reads.clone());
                    self.frames.sent_without_picture(commit, true);
                }
            }
            Step::Refuse(errno) => self.desk.fake.refuse_next(errno),
            Step::Never => self.desk.fake.odd_flip(Odd::Never),
            Step::LetGo => {
                self.desk.fake.let_go();
                self.refresh(Duration::ZERO);
            }
            Step::Refresh => self.refresh(FRAME),
            Step::GiveUp => {
                let crtc = self.desk.screen.crtc;
                self.desk.card.give_up(crtc);
                self.frames.lose();
                if let Some(maybe) = self.will_read.take() {
                    self.unheard = Some(maybe);
                }
            }
            Step::TurnOff => {
                let desk = &mut self.desk;
                if desk.screen.turn_off(&mut desk.card).is_ok() {
                    desk.card.give_up(desk.screen.crtc);
                    self.dark();
                }
            }
            Step::Away => {
                let desk = &mut self.desk;
                desk.card.give_up(desk.screen.crtc);
                desk.fake.let_go();
                desk.after(FRAME);
                desk.card.forget().expect("the card is there");
                self.dark();
            }
        }
    }

    fn dark(&mut self) {
        self.frames.gone();
        self.reads.clear();
        self.will_read = None;
        self.unheard = None;
        assert_eq!(self.owners.not_back(), BTreeSet::new(), "all come back");
    }

    fn refresh(&mut self, time: Duration) {
        for outcome in self.desk.after(time) {
            let End::Shown { .. } = outcome.end else {
                continue;
            };
            assert!(self.frames.shown(outcome.commit).is_some());
            assert!(self.frames.shown(outcome.commit).is_none(), "only once");
            self.reads = self.will_read.take().expect("a commit was on its way");
            assert_eq!(self.owners.not_back(), self.reads, "the others come back");
        }
    }

    fn check(&self) {
        let out = self.owners.not_back();
        let sets = [
            Some(&self.reads),
            self.will_read.as_ref(),
            self.unheard.as_ref(),
        ];
        for buffer in sets.into_iter().flatten().flatten() {
            assert!(
                out.contains(buffer),
                "{buffer} is on the screen, and was given back"
            );
        }
        assert!(out.len() <= 6, "no more than three frames wait: {out:?}");
    }
}

proptest! {
    #[test]
    fn a_buffer_comes_back_once_the_screen_has_left_it(steps in steps()) {
        let mut table = Table::new();
        for step in steps {
            table.step(step);
            table.check();
        }
        table.step(Step::TurnOff);
    }
}

/// The app would draw into what is on the screen.
#[test]
fn a_lost_flip_keeps_both_pictures() {
    let mut table = Table::new();
    table.step(Step::Show { window: false });
    table.step(Step::Refresh);
    table.step(Step::Never);
    table.step(Step::Show { window: false });
    table.step(Step::GiveUp);
    assert_eq!(table.owners.not_back(), [1, 2].into());
    table.step(Step::LetGo);
    assert_eq!(table.owners.not_back(), [1, 2].into(), "nobody heard of it");
    table.step(Step::Show { window: false });
    table.step(Step::Refresh);
    assert_eq!(table.owners.not_back(), [3].into());
}

/// A session lock waits for it, so it must not seem newer than it is.
#[test]
fn a_lost_flip_counts_as_the_older_picture() {
    let mut table = Table::new();
    table.step(Step::Show { window: false });
    table.step(Step::Refresh);
    let old = table.frames.rendered().expect("a picture");
    table.step(Step::Never);
    table.step(Step::Show { window: false });
    table.step(Step::GiveUp);
    assert_eq!(table.frames.rendered(), Some(old));
}

#[test]
fn a_pointer_that_moves_keeps_the_picture_and_how_it_got_there() {
    let mut desk = dark_desk();
    let mut frames = InFlight::default();
    let look = Look {
        direct: true,
        ..Look::default()
    };
    let (ready, _writer) = std::io::pipe().expect("a pipe");
    let ready = Some(Fence::from(OwnedFd::from(ready)));
    let held = Rc::new(());
    let first = Frame {
        look,
        ready,
        ..frame(held.clone())
    };
    frames.sent(desk.show(true).expect("a frame"), first);
    assert!(frames.ready().is_some());
    let commit = desk.after(FRAME)[0].commit;
    let shown = frames.shown(commit).expect("it was on its way");
    assert!(shown.direct && shown.ready.is_some());

    let pointer = desk.pointer((7, 7));
    let commit = desk.screen.point(&mut desk.card, Some(&pointer));
    frames.sent_without_picture(commit.expect("it moves"), true);
    assert!(frames.ready().is_none(), "nothing is drawn");
    let commit = desk.after(FRAME)[0].commit;
    assert!(frames.shown(commit).is_some_and(|shown| shown.direct));
    assert_eq!(
        frames.look(),
        Look {
            hardware_cursor: true,
            ..look
        }
    );
    assert_eq!(Rc::strong_count(&held), 2);
    assert_eq!(desk.show(false).map(|_| ()), Ok::<(), Refusal>(()));
}

/// A screen looks at these to see whether it keeps a buffer that its app wants back.
#[test]
fn the_newest_picture_is_the_one_on_its_way() {
    let mut desk = dark_desk();
    let mut frames = InFlight::default();
    assert_eq!(frames.newest(), None);
    frames.sent(desk.show(true).expect("a frame"), frame(1));
    assert_eq!(frames.newest(), Some(&1));
    let commit = desk.after(FRAME)[0].commit;
    assert!(frames.shown(commit).is_some());
    assert_eq!(frames.newest(), Some(&1));

    // The pointer brings no picture.
    let pointer = desk.pointer((7, 7));
    let commit = desk.screen.point(&mut desk.card, Some(&pointer));
    frames.sent_without_picture(commit.expect("it moves"), true);
    assert_eq!(frames.newest(), Some(&1));
    let commit = desk.after(FRAME)[0].commit;
    assert!(frames.shown(commit).is_some());

    frames.sent(desk.show(false).expect("a frame"), frame(2));
    assert_eq!(frames.newest(), Some(&2));
    frames.lose();
    assert_eq!(frames.newest(), Some(&2), "the screen may show it");
    frames.gone();
    assert_eq!(frames.newest(), None);
}
