//! Where a popup goes: the rules that its app gives (`xdg_positioner`), and the place that follows.
//!
//! Left and right work like top and bottom, and neither knows of the other. So all of it is worked
//! out for one [`Line`] at a time.
//!
//! Pure: names no Wayland type.

/// A rectangle in whole points of the layout.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Place {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// A part of a line: its left or upper end, its middle, or its right or lower end.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Side {
    Start,
    #[default]
    Middle,
    End,
}

/// What may be done with a popup that does not fit, tried in this order.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Adjust {
    /// Put it at the other side of its anchor, if it fits there.
    pub flip: bool,
    /// Move it along.
    pub slide: bool,
    /// Cut off what is outside.
    pub resize: bool,
}

/// The rules for a popup. Pairs are of x and y.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Positioner {
    pub size: (i32, i32),
    /// What it belongs to, such as a button, in its parent's window geometry.
    pub anchor_rect: Place,
    /// The point of `anchor_rect` that it hangs on.
    pub anchor: (Side, Side),
    /// The way it goes from there.
    pub gravity: (Side, Side),
    pub offset: (i32, i32),
    pub adjust: (Adjust, Adjust),
    /// It wants another place when what it has to fit in changes.
    pub reactive: bool,
}

impl Positioner {
    /// The place without regard to what it has to fit in.
    #[must_use]
    pub fn place(&self) -> Place {
        let (x, y) = self.lines();
        joined(x.span(), y.span())
    }

    /// The place inside `bounds`, as far as the app allows to change it for that. Both are in the
    /// parent's window geometry.
    #[must_use]
    pub fn place_in(&self, bounds: Place) -> Place {
        let (x, y) = self.lines();
        let fit = |line: Line, adjust, at, len| line.fit(adjust, Span { at, len });
        joined(
            fit(x, self.adjust.0, bounds.x, bounds.w),
            fit(y, self.adjust.1, bounds.y, bounds.h),
        )
    }

    fn lines(&self) -> (Line, Line) {
        let rect = self.anchor_rect;
        let line = |at, len, size, anchor, gravity, offset| Line {
            rect: Span { at, len },
            size,
            anchor,
            gravity,
            offset,
        };
        let (anchor, gravity, offset) = (self.anchor, self.gravity, self.offset);
        (
            line(rect.x, rect.w, self.size.0, anchor.0, gravity.0, offset.0),
            line(rect.y, rect.h, self.size.1, anchor.1, gravity.1, offset.1),
        )
    }
}

const fn joined(x: Span, y: Span) -> Place {
    Place {
        x: x.at,
        y: y.at,
        w: x.len,
        h: y.len,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Span {
    at: i32,
    len: i32,
}

impl Span {
    /// How far it is out of `bounds` at its start and at its end. Below 0 there is room.
    const fn outside(self, bounds: Self) -> (i32, i32) {
        let end = self.at + self.len;
        (bounds.at - self.at, end - (bounds.at + bounds.len))
    }

    const fn fits(self, bounds: Self) -> bool {
        let (start, end) = self.outside(bounds);
        start <= 0 && end <= 0
    }
}

/// The rules in one direction.
#[derive(Debug, Clone, Copy)]
struct Line {
    rect: Span,
    size: i32,
    anchor: Side,
    gravity: Side,
    offset: i32,
}

impl Line {
    const fn span(self) -> Span {
        let anchor = match self.anchor {
            Side::Start => 0,
            Side::Middle => self.rect.len / 2,
            Side::End => self.rect.len,
        };
        let back = match self.gravity {
            Side::Start => self.size,
            Side::Middle => self.size / 2,
            Side::End => 0,
        };
        Span {
            at: self.rect.at + anchor + self.offset - back,
            len: self.size,
        }
    }

    const fn flipped(self) -> Self {
        Self {
            anchor: self.anchor.opposite(),
            gravity: self.gravity.opposite(),
            ..self
        }
    }

    fn fit(self, adjust: Adjust, bounds: Span) -> Span {
        let mut span = self.span();
        if span.fits(bounds) {
            return span;
        }
        if adjust.flip {
            let other = self.flipped().span();
            if other.fits(bounds) {
                return other;
            }
        }
        if adjust.slide {
            let (start, end) = span.outside(bounds);
            // One that is too long keeps its start in sight.
            span.at += if start > 0 { start } else { -end.min(-start) };
        }
        if adjust.resize {
            // One that is all outside is left alone: nothing of it would remain.
            let (start, end) = span.outside(bounds);
            if start > 0 && start < span.len {
                span.at += start;
                span.len -= start;
            }
            if end > 0 && end < span.len {
                span.len -= end;
            }
        }
        span
    }
}

impl Side {
    const fn opposite(self) -> Self {
        match self {
            Self::Start => Self::End,
            Self::Middle => Self::Middle,
            Self::End => Self::Start,
        }
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    const SIDES: [Side; 3] = [Side::Start, Side::Middle, Side::End];
    const SCREEN: Place = place(0, 0, 1000, 800);

    const fn place(x: i32, y: i32, w: i32, h: i32) -> Place {
        Place { x, y, w, h }
    }

    /// A menu of 200 x 100 under the left end of a button of 40 x 20 at `x`, `y`.
    fn menu(x: i32, y: i32, adjust: Adjust) -> Positioner {
        Positioner {
            size: (200, 100),
            anchor_rect: place(x, y, 40, 20),
            anchor: (Side::Start, Side::End),
            gravity: (Side::End, Side::End),
            adjust: (adjust, adjust),
            ..Positioner::default()
        }
    }

    const FLIP: Adjust = adjust(true, false, false);
    const SLIDE: Adjust = adjust(false, true, false);
    const RESIZE: Adjust = adjust(false, false, true);

    const fn adjust(flip: bool, slide: bool, resize: bool) -> Adjust {
        Adjust {
            flip,
            slide,
            resize,
        }
    }

    #[test]
    fn each_anchor_and_gravity_has_its_place() {
        let at = |anchor, gravity| {
            let rules = Positioner {
                size: (10, 6),
                anchor_rect: place(100, 200, 40, 20),
                anchor: (anchor, anchor),
                gravity: (gravity, gravity),
                offset: (1, 2),
                ..Positioner::default()
            };
            let p = rules.place();
            assert_eq!((p.w, p.h), (10, 6));
            (p.x, p.y)
        };
        let table = [
            (91, 196),
            (96, 199),
            (101, 202),
            (111, 206),
            (116, 209),
            (121, 212),
            (131, 216),
            (136, 219),
            (141, 222),
        ];
        let all = SIDES.into_iter().flat_map(|a| SIDES.map(|g| at(a, g)));
        assert_eq!(all.collect::<Vec<_>>(), table);
    }

    #[test]
    fn a_menu_that_fits_is_not_moved() {
        let rules = menu(100, 100, adjust(true, true, true));
        assert_eq!(rules.place_in(SCREEN), place(100, 120, 200, 100));
        // Exactly to the edges.
        let rules = menu(800, 680, adjust(true, true, true));
        assert_eq!(rules.place_in(SCREEN), place(800, 700, 200, 100));
    }

    #[test]
    fn a_menu_at_the_corner() {
        let at = |adjust| menu(900, 750, adjust).place_in(SCREEN);
        assert_eq!(at(Adjust::default()), place(900, 770, 200, 100));
        assert_eq!(at(FLIP), place(740, 650, 200, 100));
        assert_eq!(at(SLIDE), place(800, 700, 200, 100));
        assert_eq!(at(RESIZE), place(900, 770, 100, 30));
        assert_eq!(at(adjust(true, true, true)), at(FLIP), "flip comes first");
        assert_eq!(at(adjust(false, true, true)), at(SLIDE), "then slide");
    }

    #[test]
    fn a_flip_that_does_not_fit_either_is_not_done() {
        let small = place(0, 0, 300, 130);
        let rules = menu(150, 60, FLIP);
        assert_eq!(rules.place_in(small), rules.place());
    }

    #[test]
    fn one_that_is_longer_than_the_screen_keeps_its_start() {
        let small = place(10, 10, 100, 50);
        let rules = menu(30, 15, SLIDE);
        assert_eq!(rules.place_in(small), place(10, 10, 200, 100));
        let rules = menu(30, 15, adjust(true, true, true));
        assert_eq!(rules.place_in(small), small);
    }

    #[test]
    fn a_menu_that_is_all_outside_is_not_cut() {
        let rules = menu(2000, 100, RESIZE);
        assert_eq!(rules.place_in(SCREEN), rules.place());
    }

    fn side() -> impl Strategy<Value = Side> {
        prop_oneof![Just(Side::Start), Just(Side::Middle), Just(Side::End)]
    }

    prop_compose! {
        /// With numbers up to those that the protocol half lets through.
        fn rules()(
            size in (1..1 << 20, 1..1 << 20),
            at in (-1 << 20..1 << 20, -1 << 20..1 << 20),
            rect in (0..1 << 20, 0..1 << 20),
            anchor in (side(), side()),
            gravity in (side(), side()),
            offset in (-1 << 20..1 << 20, -1 << 20..1 << 20),
            x in any::<(bool, bool, bool)>(),
            y in any::<(bool, bool, bool)>(),
            near in any::<bool>(),
        ) -> Positioner {
            // Half of them near a screen, where something has to be done.
            let n = |v: i32| if near { v % 1200 } else { v };
            Positioner {
                size: (n(size.0).max(1), n(size.1).max(1)),
                anchor_rect: place(n(at.0), n(at.1), n(rect.0), n(rect.1)),
                anchor,
                gravity,
                offset: (n(offset.0), n(offset.1)),
                adjust: (adjust(x.0, x.1, x.2), adjust(y.0, y.1, y.2)),
                reactive: false,
            }
        }
    }

    fn inside(p: Place, b: Place) -> bool {
        p.x >= b.x && p.y >= b.y && p.x + p.w <= b.x + b.w && p.y + p.h <= b.y + b.h
    }

    proptest! {
        #[test]
        fn nothing_is_done_without_a_need_or_without_leave(mut rules in rules()) {
            if inside(rules.place(), SCREEN) {
                prop_assert_eq!(rules.place_in(SCREEN), rules.place());
            }
            rules.adjust = Default::default();
            prop_assert_eq!(rules.place_in(SCREEN), rules.place());
        }

        #[test]
        fn one_that_may_slide_and_is_not_too_long_ends_inside(mut rules in rules()) {
            rules.adjust.0.slide = true;
            rules.adjust.1.slide = true;
            rules.size = (rules.size.0.min(1000), rules.size.1.min(800));
            prop_assert!(inside(rules.place_in(SCREEN), SCREEN));
        }

        #[test]
        fn a_size_changes_only_by_leave_and_never_to_nothing(rules in rules()) {
            let p = rules.place_in(SCREEN);
            prop_assert!((1..=rules.size.0).contains(&p.w));
            prop_assert!((1..=rules.size.1).contains(&p.h));
            prop_assert!(rules.adjust.0.resize || p.w == rules.size.0);
            prop_assert!(rules.adjust.1.resize || p.h == rules.size.1);
        }

        #[test]
        fn left_and_right_are_as_up_and_down(rules in rules()) {
            let turned = Positioner {
                size: (rules.size.1, rules.size.0),
                anchor_rect: place(
                    rules.anchor_rect.y,
                    rules.anchor_rect.x,
                    rules.anchor_rect.h,
                    rules.anchor_rect.w,
                ),
                anchor: (rules.anchor.1, rules.anchor.0),
                gravity: (rules.gravity.1, rules.gravity.0),
                offset: (rules.offset.1, rules.offset.0),
                adjust: (rules.adjust.1, rules.adjust.0),
                reactive: false,
            };
            let (a, b) = (rules.place_in(SCREEN), turned.place_in(place(0, 0, 800, 1000)));
            prop_assert_eq!((a.x, a.y, a.w, a.h), (b.y, b.x, b.h, b.w));
        }
    }
}
