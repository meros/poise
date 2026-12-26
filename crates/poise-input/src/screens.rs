//! Where the pointer may be: always on a screen.
//!
//! wlroots takes the point of any screen that is nearest to where the mouse wants to go, and so
//! does KWin. Between screens of different sizes a fast flick then jumps to a screen that does not
//! touch the edge it left. Here the pointer follows its way instead: it crosses where screens
//! touch, and slides along the edge where nothing is behind it.

use poise_math::{Point, Rect};

/// How far inside the right and bottom edges the pointer stops: the smallest step that
/// `wl_fixed` has, as in wlroots. A whole pixel would hold a slow mouse back at an edge.
const INSIDE: f32 = 1.0 / 256.0;

/// Screens this near to each other touch. A scale like 1.5 leaves less than a pixel between them.
const TOUCH: f32 = 1.0;

/// More than any screens are wide, and little enough to calculate with.
const FAR: f32 = 1.0e6;

fn is_empty(r: Rect) -> bool {
    !(r.w > 0.0 && r.h > 0.0)
}

fn nearest_in(r: Rect, p: Point) -> Point {
    Point::new(
        p.x.clamp(r.x, (r.right() - INSIDE).max(r.x)),
        p.y.clamp(r.y, (r.bottom() - INSIDE).max(r.y)),
    )
}

fn distance(a: Point, b: Point) -> f32 {
    (a.x - b.x).hypot(a.y - b.y)
}

/// The point on a screen that is nearest to `to`, for a pointer that is put somewhere. `None`
/// without a screen, or when `to` is not a place.
#[must_use]
pub fn nearest_on_screens(screens: &[Rect], to: Point) -> Option<Point> {
    if to.x.is_nan() || to.y.is_nan() {
        return None;
    }
    let to = Point::new(to.x.clamp(-FAR, FAR), to.y.clamp(-FAR, FAR));
    screens
        .iter()
        .filter(|r| !is_empty(**r))
        .map(|r| nearest_in(*r, to))
        .min_by(|a, b| distance(*a, to).total_cmp(&distance(*b, to)))
}

/// Where a pointer at `from` comes to when the mouse moves it towards `to`.
///
/// Screens that touch nothing (the one between them was unplugged) would be out of reach. The
/// pointer gets to those over the gap, from the place of its own screen that is nearest to them.
#[must_use]
pub fn move_on_screens(screens: &[Rect], from: Point, to: Point) -> Point {
    let Some(mut at) = nearest_on_screens(screens, from) else {
        return from;
    };
    if to.x.is_nan() || to.y.is_nan() {
        return at;
    }
    let Some(mut on) = screens.iter().position(|r| r.contains(at)) else {
        return at;
    };
    let mut left = Point::new(
        (to.x - from.x).clamp(-FAR, FAR),
        (to.y - from.y).clamp(-FAR, FAR),
    );
    // Each turn either ends on a screen, enters another one or loses a direction.
    for _ in 0..2 * screens.len() + 2 {
        let screen = screens[on];
        let target = Point::new(at.x + left.x, at.y + left.y);
        if screen.contains(target) {
            return target;
        }
        // How much of the way there is to the edge, in each direction.
        let part = |at: f32, left: f32, low: f32, high: f32| {
            if left > 0.0 && at + left >= high {
                ((high - at) / left).clamp(0.0, 1.0)
            } else if left < 0.0 && at + left < low {
                ((low - at) / left).clamp(0.0, 1.0)
            } else {
                f32::INFINITY
            }
        };
        let (px, py) = (
            part(at.x, left.x, screen.x, screen.right()),
            part(at.y, left.y, screen.y, screen.bottom()),
        );
        let part = px.min(py).min(1.0);
        let sideways = px <= py;
        let edge = nearest_in(
            screen,
            Point::new(at.x + left.x * part, at.y + left.y * part),
        );
        left = Point::new(left.x * (1.0 - part), left.y * (1.0 - part));
        let way = if sideways { left.x } else { left.y };
        if let Some((next, entry)) = beyond(screens, on, edge, sideways, way) {
            (on, at) = (next, entry);
            continue;
        }
        at = edge;
        if sideways {
            left.x = 0.0;
        } else {
            left.y = 0.0;
        }
    }
    at
}

/// The screen that a pointer at `edge` of the screen `on` gets to when it goes on, and where.
fn beyond(
    screens: &[Rect],
    on: usize,
    edge: Point,
    sideways: bool,
    way: f32,
) -> Option<(usize, Point)> {
    let screen = screens[on];
    let near = joined(screens, on);
    let mut best: Option<(f32, usize, Point)> = None;
    for (i, r) in screens.iter().enumerate() {
        if i == on || is_empty(*r) {
            continue;
        }
        // Just over the edge.
        let over = match (sideways, way >= 0.0) {
            (true, true) => Point::new(screen.right(), edge.y),
            (true, false) => Point::new(screen.x - INSIDE, edge.y),
            (false, true) => Point::new(edge.x, screen.bottom()),
            (false, false) => Point::new(edge.x, screen.y - INSIDE),
        };
        let entry = nearest_in(*r, over);
        let ahead = match (sideways, way >= 0.0) {
            (true, true) => entry.x >= screen.right(),
            (true, false) => entry.x < screen.x,
            (false, true) => entry.y >= screen.bottom(),
            (false, false) => entry.y < screen.y,
        };
        let gap = distance(entry, over);
        let reached =
            gap <= TOUCH || (!near[i] && distance(nearest_in(screen, entry), edge) <= TOUCH);
        if ahead && reached && best.is_none_or(|(least, ..)| gap < least) {
            best = Some((gap, i, entry));
        }
    }
    best.map(|(_, i, entry)| (i, entry))
}

/// Which screens the pointer gets to from `on` over edges that touch.
fn joined(screens: &[Rect], on: usize) -> Vec<bool> {
    // Along one axis: how much two screens share. More than nothing along one and no gap along
    // the other is an edge; a corner is none.
    let shares = |a: Rect, b: Rect| {
        let x = a.right().min(b.right()) - a.x.max(b.x);
        let y = a.bottom().min(b.bottom()) - a.y.max(b.y);
        (x >= TOUCH && y >= -TOUCH) || (y >= TOUCH && x >= -TOUCH)
    };
    let mut near = vec![false; screens.len()];
    near[on] = true;
    let mut look = vec![on];
    while let Some(a) = look.pop() {
        for b in 0..screens.len() {
            if !near[b] && !is_empty(screens[b]) && shares(screens[a], screens[b]) {
                near[b] = true;
                look.push(b);
            }
        }
    }
    near
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A big screen, and a laptop's to the right of it, in the middle of its height.
    const BIG: Rect = Rect::new(0.0, 0.0, 2560.0, 1440.0);
    const LAPTOP: Rect = Rect::new(2560.0, 300.0, 1440.0, 900.0);
    const DESK: [Rect; 2] = [BIG, LAPTOP];

    fn at(x: f32, y: f32) -> Point {
        Point::new(x, y)
    }

    #[track_caller]
    fn moved(screens: &[Rect], from: (f32, f32), by: (f32, f32), to: (f32, f32)) {
        let end = move_on_screens(
            screens,
            at(from.0, from.1),
            at(from.0 + by.0, from.1 + by.1),
        );
        assert!(
            screens.iter().any(|r| r.contains(end)),
            "{end:?} is nowhere"
        );
        assert!(distance(end, at(to.0, to.1)) < 0.01, "{end:?}, not {to:?}");
    }

    #[test]
    fn it_moves_freely_on_a_screen_and_over_an_edge_that_touches() {
        moved(&DESK, (100.0, 100.0), (50.0, -20.0), (150.0, 80.0));
        moved(&DESK, (2550.0, 600.0), (30.0, 5.0), (2580.0, 605.0));
        moved(&DESK, (2570.0, 600.0), (-30.0, 5.0), (2540.0, 605.0));
    }

    #[test]
    fn it_slides_along_an_edge_with_nothing_behind_it() {
        // The big screen's right edge above and below the laptop, also with a fast flick, whose
        // end is nearer to the laptop than to the big screen.
        moved(&DESK, (2550.0, 100.0), (40.0, 30.0), (2560.0, 130.0));
        moved(&DESK, (2550.0, 1400.0), (900.0, 10.0), (2560.0, 1410.0));
        // The laptop's top and bottom.
        moved(&DESK, (3000.0, 310.0), (25.0, -200.0), (3025.0, 300.0));
        moved(&DESK, (3000.0, 1190.0), (-25.0, 200.0), (2975.0, 1200.0));
        // A corner holds it.
        moved(&DESK, (3990.0, 310.0), (500.0, -500.0), (4000.0, 300.0));
    }

    #[test]
    fn it_takes_the_edge_where_it_meets_it() {
        // Up and to the left out of the laptop: over the shared edge first, then up.
        moved(&DESK, (2600.0, 500.0), (-100.0, -100.0), (2500.0, 400.0));
        // Up first: along the laptop's top, and over the edge from there.
        moved(&DESK, (2700.0, 320.0), (-400.0, -400.0), (2300.0, 300.0));
    }

    #[test]
    fn a_mouse_that_moves_less_than_a_pixel_crosses() {
        let mut p = at(2559.0, 600.0);
        for _ in 0..40 {
            p = move_on_screens(&DESK, p, at(p.x + 0.05, p.y));
        }
        assert!(p.x > 2560.5, "{p:?}");
        // Against an edge it only ever goes on.
        let mut p = at(2559.0, 100.0);
        for step in [0.7, 5.0, 0.2, 90.0, 0.7] {
            let next = move_on_screens(&DESK, p, at(p.x + step, p.y));
            assert!(next.x >= p.x && BIG.contains(next), "{p:?} to {next:?}");
            p = next;
        }
    }

    #[test]
    fn one_flick_crosses_several_screens() {
        let row = [
            Rect::new(0.0, 0.0, 1000.0, 1000.0),
            Rect::new(1000.0, 200.0, 1000.0, 500.0),
            Rect::new(2000.0, 0.0, 1000.0, 1000.0),
        ];
        moved(&row, (900.0, 300.0), (1700.0, 0.0), (2600.0, 300.0));
        moved(&row, (2600.0, 300.0), (-2500.0, 0.0), (100.0, 300.0));
    }

    #[test]
    fn a_scale_that_leaves_part_of_a_pixel_between_screens_is_no_wall() {
        let gap = [
            Rect::new(0.0, 0.0, 1706.667, 1000.0),
            Rect::new(1707.0, 0.0, 1000.0, 1000.0),
        ];
        moved(&gap, (1700.0, 500.0), (20.0, 0.0), (1720.333, 500.0));
        moved(&gap, (1710.0, 500.0), (-20.0, 0.0), (1689.663, 500.0));
        let lap = [gap[0], Rect::new(1706.0, 0.0, 1000.0, 1000.0)];
        moved(&lap, (1700.0, 500.0), (20.0, 0.0), (1720.0, 500.0));
        moved(&lap, (1720.0, 500.0), (-20.0, 0.0), (1700.0, 500.0));
    }

    #[test]
    fn screens_that_touch_nothing_stay_in_reach() {
        // The one between them was unplugged.
        let apart = [
            Rect::new(0.0, 0.0, 1000.0, 1000.0),
            Rect::new(3000.0, 500.0, 1000.0, 1000.0),
        ];
        moved(&apart, (990.0, 700.0), (15.0, 0.0), (3005.0, 700.0));
        moved(&apart, (3005.0, 700.0), (-10.0, 0.0), (995.0, 700.0));
        // Not from where nothing is straight over.
        moved(&apart, (990.0, 200.0), (15.0, 0.0), (1000.0, 200.0));
        // Corner to corner.
        let corner = [apart[0], Rect::new(1000.0, 1000.0, 1000.0, 1000.0)];
        moved(&corner, (995.0, 995.0), (10.0, 10.0), (1005.0, 1005.0));
        moved(&corner, (990.0, 500.0), (100.0, 0.0), (1000.0, 500.0));
    }

    #[test]
    fn mirrored_and_overlapping_screens_hold_it_too() {
        moved(&[BIG, BIG], (2550.0, 100.0), (50.0, 0.0), (2560.0, 100.0));
        let inside = [BIG, Rect::new(0.0, 0.0, 1000.0, 1000.0)];
        moved(&inside, (990.0, 100.0), (50.0, 0.0), (1040.0, 100.0));
    }

    #[test]
    fn a_pointer_that_is_put_somewhere_lands_on_the_nearest_screen() {
        assert_eq!(
            nearest_on_screens(&DESK, at(3000.0, 100.0)),
            Some(at(3000.0, 300.0))
        );
        assert_eq!(
            nearest_on_screens(&DESK, at(3000.0, 500.0)),
            Some(at(3000.0, 500.0))
        );
        assert_eq!(nearest_on_screens(&[], at(1.0, 1.0)), None);
        assert_eq!(nearest_on_screens(&DESK, at(f32::NAN, 1.0)), None);
        let far = nearest_on_screens(&DESK, at(f32::INFINITY, f32::NEG_INFINITY)).unwrap();
        assert!(LAPTOP.contains(far));
    }

    #[test]
    fn odd_numbers_and_no_screens_do_no_harm() {
        assert_eq!(
            move_on_screens(&[], at(5.0, 5.0), at(9.0, 9.0)),
            at(5.0, 5.0)
        );
        for to in [
            at(f32::NAN, 0.0),
            at(f32::INFINITY, 0.0),
            at(f32::NEG_INFINITY, f32::INFINITY),
        ] {
            let end = move_on_screens(&DESK, at(100.0, 100.0), to);
            assert!(DESK.iter().any(|r| r.contains(end)), "{to:?}: {end:?}");
        }
    }

    /// Any motion on any of these desks ends on a screen, and no step is lost where it is free.
    #[test]
    fn it_is_always_on_a_screen() {
        let desks: [&[Rect]; 5] = [
            &DESK,
            &[LAPTOP, Rect::new(2000.0, 1200.0, 3840.0, 2160.0)],
            &[BIG, Rect::new(-1440.0, -500.0, 1440.0, 2560.0), LAPTOP],
            &[
                Rect::new(0.0, 0.0, 1706.667, 960.0),
                Rect::new(1707.0, 100.0, 1280.0, 800.0),
            ],
            &[
                BIG,
                Rect::new(5000.0, 0.0, 100.0, 100.0),
                Rect::new(0.0, 0.0, 0.0, 0.0),
            ],
        ];
        let mut seed = 1_u32;
        let mut random = |size: f32| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            ((seed >> 8) as f32 / (1 << 24) as f32 - 0.5) * size
        };
        for desk in desks {
            let mut p = desk[0].center();
            for i in 0..20_000 {
                let size = [1.0, 60.0, 6_000.0][i % 3];
                let to = at(p.x + random(size), p.y + random(size));
                let end = move_on_screens(desk, p, to);
                assert!(
                    desk.iter().any(|r| r.contains(end)),
                    "{p:?} to {to:?}: {end:?}"
                );
                p = end;
            }
        }
    }
}
