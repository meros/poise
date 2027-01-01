//! The tree against a model that is simple and slow, and by hand what the model cannot show.

mod cost;
mod model;

use std::rc::Rc;

use super::*;

/// In the tests what a commit carries is numbers: one that stays, and some that count once.
#[derive(Debug, Default)]
struct Said {
    stays: Option<u32>,
    once: Vec<u32>,
}

impl Carried for Said {
    type Stays = Option<u32>;

    fn put(&mut self, later: &mut Self) {
        self.stays = later.stays.or(self.stays);
        self.once.append(&mut later.once);
    }

    fn stay(&self, stays: &mut Self::Stays) {
        *stays = self.stays.or(*stays);
    }

    fn clear(&mut self) {
        self.stays = None;
        self.once.clear();
    }
}

const WINDOW: SurfaceId = SurfaceId(1);
const PART: SurfaceId = SurfaceId(2);
const INNER: SurfaceId = SurfaceId(3);

/// A surface, what stays, what counts once.
type Seen = (SurfaceId, Option<u32>, Vec<u32>);

/// A window, a part of it, and a part of that.
#[derive(Default)]
struct App {
    tree: Tree<Said>,
    applied: Applied<Said>,
}

impl App {
    fn new() -> Self {
        let mut app = Self::default();
        for surface in [WINDOW, PART, INNER] {
            app.tree.add(surface);
        }
        app.tree.attach(PART, WINDOW).unwrap();
        app.tree.attach(INNER, PART).unwrap();
        app
    }

    fn say(&mut self, surface: SurfaceId, number: u32, waits: &[Wait]) -> Vec<Seen> {
        let pending = self.tree.pending(surface).unwrap();
        pending.stays = Some(number);
        pending.once.push(number);
        self.tree.commit(surface, waits, &mut self.applied);
        self.seen()
    }

    fn met(&mut self, fence: u64) -> Vec<Seen> {
        self.tree
            .met(|w| w == Wait::Fence(fence), &mut self.applied);
        self.seen()
    }

    fn seen(&mut self) -> Vec<Seen> {
        let mut seen = Vec::new();
        self.applied
            .take(|s, said, _| seen.push((s, said.stays, said.once.clone())));
        seen
    }

    fn stays(&self, surface: SurfaceId) -> Option<u32> {
        *self.tree.stays(surface).unwrap()
    }
}

fn once(surface: SurfaceId, number: u32) -> Seen {
    (surface, Some(number), vec![number])
}

#[test]
fn a_part_changes_with_its_window() {
    let mut app = App::new();
    assert_eq!(app.say(INNER, 1, &[]), []);
    assert_eq!(app.say(PART, 2, &[]), []);
    assert_eq!(app.say(PART, 3, &[]), []);
    assert_eq!(app.stays(PART), None);
    assert_eq!(
        app.say(WINDOW, 4, &[]),
        [once(WINDOW, 4), (PART, Some(3), vec![2, 3]), once(INNER, 1)]
    );
    assert_eq!(app.say(WINDOW, 5, &[]), [once(WINDOW, 5)]);
}

/// The window would show without its part, or the part without its window.
#[test]
fn a_window_waits_for_the_fence_of_its_part() {
    let mut app = App::new();
    app.say(PART, 1, &[Wait::Fence(7)]);
    assert_eq!(app.say(WINDOW, 2, &[]), []);
    assert_eq!(app.say(WINDOW, 3, &[]), [], "a later one does not go ahead");
    assert_eq!(
        app.met(7),
        [once(WINDOW, 2), once(PART, 1), once(WINDOW, 3)]
    );
}

/// `KWin` had parts of a commit that were made after those that waited, so that they came too early:
/// its 192cbfdc2.
#[test]
fn what_is_said_later_does_not_come_with_an_earlier_commit() {
    let mut app = App::new();
    app.tree.commit(WINDOW, &[Wait::Fence(1)], &mut app.applied);
    app.say(WINDOW, 5, &[Wait::Fence(2)]);
    app.tree.pending(WINDOW).unwrap().stays = Some(6);
    assert_eq!(app.met(1), [(WINDOW, None, vec![])]);
    assert_eq!(app.stays(WINDOW), None);
    assert_eq!(app.tree.newest(WINDOW, |said| said.stays), Some(6));
    assert_eq!(app.met(2), [once(WINDOW, 5)]);
}

#[test]
fn what_a_part_holds_counts_once_it_goes_alone() {
    let mut app = App::new();
    app.say(PART, 1, &[]);
    app.say(INNER, 2, &[]);
    app.tree.set_sync(INNER, false, &mut app.applied);
    assert_eq!(app.seen(), [], "its parent goes with the window");
    app.tree.set_sync(PART, false, &mut app.applied);
    assert_eq!(app.seen(), [once(PART, 1), once(INNER, 2)]);
}

/// Also if the app is quicker than its own drawing.
#[test]
fn the_end_of_a_surface_lets_others_go() {
    let mut app = App::new();
    app.say(WINDOW, 1, &[Wait::Fence(1)]);
    app.say(PART, 2, &[]);
    app.say(WINDOW, 3, &[]);
    app.say(INNER, 4, &[]);
    app.tree.remove(WINDOW, &mut app.applied);
    assert_eq!(app.seen(), [once(PART, 2)]);
    app.tree.remove(PART, &mut app.applied);
    assert_eq!(app.seen(), [once(INNER, 4)]);
    assert_eq!(app.tree.waits().count(), 0);
}

/// Each place in the list against each other surface. One of them ended Poise (#268).
#[test]
fn a_surface_goes_only_beside_its_neighbours() {
    for side in [Side::Above, Side::Below] {
        for surface in 1..=5 {
            for other in 1..=6 {
                let mut tree = Tree::<Said>::default();
                let mut applied = Applied::default();
                for s in 1..=6 {
                    tree.add(SurfaceId(s));
                }
                for s in 2..=4 {
                    tree.attach(SurfaceId(s), WINDOW).unwrap();
                }
                tree.attach(SurfaceId(5), SurfaceId(4)).unwrap();
                let (s, o) = (SurfaceId(surface), SurfaceId(other));
                let fits = match surface {
                    1 => false,
                    5 => other == 4,
                    _ => other <= 4 && other != surface,
                };
                assert_eq!(tree.place(s, side, o).is_ok(), fits, "{surface} {other}");
                tree.commit(WINDOW, &[], &mut applied);
                let order: Vec<u64> = tree.order(WINDOW).iter().map(|p| p.surface.0).collect();
                if fits && surface != 5 {
                    let at = |s| order.iter().position(|o| *o == s).unwrap();
                    let step = if side == Side::Above { 1 } else { -1 };
                    assert_eq!(at(surface).cast_signed(), at(other).cast_signed() + step);
                } else {
                    assert_eq!(order, [1, 2, 3, 4]);
                }
            }
        }
    }
}

#[test]
fn a_surface_has_one_parent_and_is_never_below_itself() {
    let mut app = App::new();
    let stranger = SurfaceId(9);
    assert_eq!(app.tree.attach(WINDOW, WINDOW), Err(NoParent));
    assert_eq!(app.tree.attach(WINDOW, INNER), Err(NoParent));
    assert_eq!(app.tree.attach(INNER, WINDOW), Err(NoParent));
    assert_eq!(app.tree.attach(stranger, WINDOW), Err(NoParent));
    assert_eq!(app.tree.attach(WINDOW, stranger), Err(NoParent));
}

/// A part that left its window and came back is new to it, whatever the window said before.
#[test]
fn a_part_that_comes_back_waits_for_the_next_commit() {
    let mut app = App::new();
    app.say(WINDOW, 1, &[Wait::Fence(1)]);
    app.tree.detach(PART, &mut app.applied);
    app.tree.attach(PART, WINDOW).unwrap();
    app.met(1);
    assert!(app.tree.order(WINDOW).iter().all(|p| p.surface != PART));
    app.say(WINDOW, 2, &[]);
    assert!(app.tree.order(WINDOW).iter().any(|p| p.surface == PART));
}

#[test]
fn surfaces_are_told_from_the_bottom_up_with_their_place() {
    let mut app = App::new();
    app.tree.move_to(PART, (10, 20));
    app.tree.move_to(INNER, (1, 2));
    app.tree.place(PART, Side::Below, WINDOW).unwrap();
    let told = |app: &App| {
        let mut all = Vec::new();
        let add = |has: &(i32, i32), _, place: Place| (has.0 + place.at.0, has.1 + place.at.1);
        app.tree
            .stacked(WINDOW, (0, 0), add, |s, at| all.push((s, *at)));
        all
    };
    assert_eq!(told(&app), [(WINDOW, (0, 0))]);
    app.say(PART, 1, &[]);
    app.say(WINDOW, 1, &[]);
    assert_eq!(
        told(&app),
        [(PART, (10, 20)), (INNER, (11, 22)), (WINDOW, (0, 0))]
    );
}

/// What gives something back when it is dropped, such as a buffer, does so as soon as it is read.
#[test]
fn nothing_read_or_gone_is_kept() {
    #[derive(Debug, Default)]
    struct Picture(Option<Rc<()>>);
    impl Carried for Picture {
        type Stays = ();
        fn put(&mut self, later: &mut Self) {
            self.0 = later.0.take().or(self.0.take());
        }
        fn stay(&self, (): &mut ()) {}
    }
    let (mut tree, mut applied) = (Tree::<Picture>::default(), Applied::default());
    let buffer = Rc::new(());
    for surface in [WINDOW, PART] {
        tree.add(surface);
    }
    tree.attach(PART, WINDOW).unwrap();
    let mut show = |tree: &mut Tree<Picture>, surface, waits: &[Wait]| {
        tree.pending(surface).unwrap().0 = Some(buffer.clone());
        tree.commit(surface, waits, &mut applied);
        applied.take(|_, _, _| ());
    };
    show(&mut tree, PART, &[]);
    show(&mut tree, PART, &[]);
    assert_eq!(Rc::strong_count(&buffer), 2, "one was replaced");
    show(&mut tree, WINDOW, &[]);
    assert_eq!(Rc::strong_count(&buffer), 1, "all were read");
    show(&mut tree, PART, &[]);
    show(&mut tree, WINDOW, &[Wait::Fence(1)]);
    show(&mut tree, WINDOW, &[]);
    assert_eq!(Rc::strong_count(&buffer), 4);
    tree.remove(WINDOW, &mut applied);
    tree.remove(PART, &mut applied);
    assert_eq!(Rc::strong_count(&buffer), 1, "both are gone");
}

/// Nothing calls itself for each surface, so an app cannot use up the stack.
#[test]
fn a_very_deep_tree_is_no_danger() {
    const DEEP: u64 = 50_000;
    let (mut tree, mut applied) = (Tree::<Said>::default(), Applied::default());
    for surface in 0..DEEP {
        tree.add(SurfaceId(surface));
        if surface > 0 {
            tree.attach(SurfaceId(surface - 1), SurfaceId(surface))
                .unwrap();
        }
    }
    for surface in 0..DEEP {
        tree.commit(SurfaceId(surface), &[], &mut applied);
    }
    let (mut count, mut told) = (0, 0);
    applied.take(|_, _, _| count += 1);
    assert_eq!(count, DEEP);
    let root = SurfaceId(DEEP - 1);
    tree.stacked(root, (), |(), _, _| (), |_, ()| told += 1);
    assert_eq!(told, DEEP);
    tree.remove(root, &mut applied);
}
