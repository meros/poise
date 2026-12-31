//! Where the names of the windows that were found stand: each on its own picture.
//!
//! A name is at the bottom of its window, in the middle, or higher when something in front covers
//! that. This goes by the windows alone and not by what was typed, so a name does not move while
//! one types. It is never wider than its picture, or little wider in the row of those that are put away,
//! where the gaps have room. Where less than [`LEAST`] would show of it there
//! is none, but for the marked window: its name may be wider than its picture, and those it would
//! cover wait.

use poise_math::Rect;
use poise_types::WindowId;

/// Between a name and the edges of its picture.
const MARGIN: f32 = 4.0;
/// A name that is cut to less than this says nothing.
const LEAST: f32 = 40.0;
/// How wide the name of a marked window gets that has no room for it.
const MARKED: f32 = 260.0;

/// A window that was found, as it is seen.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Spot {
    pub window: WindowId,
    /// Where it is on the screen.
    pub at: Rect,
    /// What covers parts of that.
    pub above: Vec<Rect>,
    /// `at` is its title among tabs. A name there is higher than that.
    pub is_title: bool,
    /// How far its name may stand out at each side.
    pub out: f32,
    /// How wide its name is when all of it shows. 0 for one without a name.
    pub wide: f32,
    pub marked: bool,
    /// Its name is not in a share, and so makes no other wait.
    pub private: bool,
}

impl Spot {
    pub fn new(window: WindowId, at: Rect) -> Self {
        Self {
            window,
            at,
            above: Vec::new(),
            is_title: false,
            out: 0.0,
            wide: 0.0,
            marked: false,
            private: false,
        }
    }

    /// Its place for a name `high` high, whatever else is there.
    fn place(&self, high: f32) -> Option<Rect> {
        let at = self.at;
        let wide = self.wide.min(at.w + 2.0 * (self.out - MARGIN)).floor();
        if self.wide <= 0.0 || wide < self.wide.min(LEAST) {
            return None;
        }
        let x = (at.x + (at.w - wide) / 2.0).round();
        let put = |y: f32| Rect::new(x, y.round(), wide, high);
        if self.is_title {
            return Some(put(at.y));
        }
        let (top, bottom) = (at.y + MARGIN, at.bottom() - MARGIN - high);
        let seen = |r: &Rect| !self.above.iter().any(|a| overlap(*a, *r));
        (bottom >= top)
            .then(|| [bottom, top, f32::midpoint(top, bottom)].map(put))?
            .into_iter()
            .find(seen)
    }

    /// The place of the marked one that has no room: around its middle, on the screen.
    fn place_marked(&self, high: f32, screen: Rect) -> Option<Rect> {
        let wide = self.wide.min(MARKED).min(screen.w - 2.0 * MARGIN).floor();
        if self.wide <= 0.0 || wide <= 0.0 {
            return None;
        }
        let c = self.at.center();
        let within = |at: f32, from: f32, to: f32| at.min(to).max(from).round();
        let x = within(
            c.x - wide / 2.0,
            screen.x + MARGIN,
            screen.right() - MARGIN - wide,
        );
        let y = within(
            c.y - high / 2.0,
            screen.y + MARGIN,
            screen.bottom() - MARGIN - high,
        );
        Some(Rect::new(x, y, wide, high))
    }
}

fn overlap(a: Rect, b: Rect) -> bool {
    a.x < b.right() && b.x < a.right() && a.y < b.bottom() && b.y < a.bottom()
}

/// Where the names of those `spots` stand that are `here`, on `screen`, `high` high. The marked one
/// comes first, then the others in their order, and private ones last. One that would lie on another
/// has no place.
pub(super) fn place(
    spots: &[Spot],
    here: impl Fn(&Spot) -> bool,
    high: f32,
    screen: Rect,
) -> Vec<Option<Rect>> {
    let mut places: Vec<Option<Rect>> = vec![None; spots.len()];
    let mut order: Vec<usize> = (0..spots.len()).filter(|i| here(&spots[*i])).collect();
    order.sort_by_key(|i| (spots[*i].private, !spots[*i].marked));
    for i in order {
        let spot = &spots[i];
        let own = spot.place(high);
        let place = own.or_else(|| {
            spot.marked
                .then(|| spot.place_marked(high, screen))
                .flatten()
        });
        places[i] =
            place.filter(|place| !places.iter().flatten().any(|other| overlap(*other, *place)));
    }
    places
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: Rect = Rect::new(0.0, 0.0, 1000.0, 600.0);
    const HIGH: f32 = 20.0;

    fn spot(id: u64, at: Rect, wide: f32) -> Spot {
        Spot {
            wide,
            ..Spot::new(WindowId(id), at)
        }
    }

    fn all(spots: &[Spot]) -> Vec<Option<Rect>> {
        place(spots, |_| true, HIGH, SCREEN)
    }

    #[test]
    fn a_name_is_as_wide_as_it_needs_and_never_wider_than_its_picture() {
        let at = Rect::new(100.0, 100.0, 200.0, 100.0);
        let short = all(&[spot(1, at, 80.0)])[0].expect("a place");
        assert_eq!(short, Rect::new(160.0, 176.0, 80.0, HIGH));
        let long = all(&[spot(1, at, 900.0)])[0].expect("a place");
        assert_eq!(long, Rect::new(104.0, 176.0, 192.0, HIGH));
        assert_eq!(all(&[spot(1, at, 0.0)]), [None], "it has no name");
    }

    #[test]
    fn it_goes_where_nothing_covers_it() {
        let at = Rect::new(100.0, 100.0, 200.0, 100.0);
        let below = Rect::new(100.0, 150.0, 200.0, 50.0);
        let over = |above: Vec<Rect>| Spot {
            above,
            ..spot(1, at, 80.0)
        };
        let place = all(&[over(vec![below])])[0].expect("a place");
        assert_eq!(place.y, 104.0, "at the top");
        assert_eq!(all(&[over(vec![at])]), [None]);
    }

    #[test]
    fn one_without_room_has_a_name_only_while_it_is_marked() {
        let small = |id: u64, x: f32| spot(id, Rect::new(x, 100.0, 30.0, 40.0), 120.0);
        let mut spots = [small(1, 100.0), small(2, 130.0), small(3, 160.0)];
        assert_eq!(all(&spots), [None; 3]);
        spots[1].marked = true;
        let [None, Some(name), None] = all(&spots)[..] else {
            panic!("only the marked one: {:?}", all(&spots));
        };
        assert_eq!(name.w, 120.0);
        // Another name that it covers waits, and at the edge it stays on the screen.
        let wide = spot(4, Rect::new(160.0, 100.0, 100.0, 30.0), 90.0);
        spots[2] = wide;
        assert_eq!(all(&spots)[2], None);
        spots[1].at.x = 990.0;
        let places = all(&spots);
        assert!(places[1].expect("a place").right() <= SCREEN.right());
        assert!(places[2].is_some());
    }

    #[test]
    fn in_the_row_it_may_be_a_little_wider_than_the_picture() {
        let mut one = spot(1, Rect::new(100.0, 100.0, 40.0, 60.0), 200.0);
        assert_eq!(all(std::slice::from_ref(&one)), [None]);
        one.out = 10.0;
        let place = all(&[one])[0].expect("a place");
        assert_eq!((place.x, place.w), (94.0, 52.0));
    }

    /// Titles below each other are closer than names are high.
    #[test]
    fn names_on_titles_do_not_lie_on_each_other() {
        let title = |id: u64, y: f32| Spot {
            is_title: true,
            ..spot(id, Rect::new(100.0, y, 200.0, 10.0), 80.0)
        };
        let spots = [title(1, 100.0), title(2, 110.0), title(3, 120.0)];
        let shown: Vec<bool> = all(&spots).iter().map(Option::is_some).collect();
        assert_eq!(shown, [true, false, true]);
    }

    /// The places of the others are the same with and without it.
    #[test]
    fn a_private_one_makes_no_other_wait() {
        let at = |x: f32| Rect::new(x, 100.0, 30.0, 25.0);
        let other = spot(1, Rect::new(100.0, 100.0, 100.0, 28.0), 90.0);
        let secret = Spot {
            private: true,
            marked: true,
            ..spot(2, at(190.0), 120.0)
        };
        let alone = all(std::slice::from_ref(&other));
        let both = all(&[secret, other]);
        assert_eq!(both, [None, alone[0]]);
        assert!(alone[0].is_some());
    }
}
