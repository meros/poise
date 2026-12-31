//! Where the windows that are put away stand in the overview: in rows below the pictures of the
//! workspaces, each in its own shape and live, with what they are called to the left.
//!
//! They are about as large as in the pictures, and never larger than [`LARGEST`], so that a small
//! window looks small. Many get more rows, and smaller, and never take more than [`MOST`] of the
//! screen from the workspaces.

use poise_math::{Point, Rect, Size};

use super::grid::largest_that;

/// No window is shown larger than this part of its size, nor higher than this part of the screen.
const LARGEST: f32 = 0.23;
const HIGHEST: f32 = 1.0 / 6.0;
/// What all of it takes of the height that the panels leave, at most.
const MOST: f32 = 0.36;
const MOST_ROWS: usize = 4;
/// Free at the sides and below.
const MARGIN: f32 = 24.0;
const GAP: f32 = 22.0;
/// How far a name may stand out of its picture at each side, clear of the next one.
pub const NAME_OUT: f32 = GAP / 2.0 - 1.0;
/// Below each row, for the plate of the marked window.
const PLATE: f32 = 32.0;
const PLATE_GAP: f32 = 10.0;
/// To the left of the first row, for what they are called.
const HEAD: f32 = 200.0;
const HEAD_GAP: f32 = 24.0;

/// The rows on one output.
#[derive(Debug, Clone, PartialEq)]
pub struct Shelf {
    /// Where each window is, in the order they came.
    pub places: Vec<Rect>,
    /// Where "Put away" stands: it ends at the right edge of this.
    pub head: Rect,
    /// All of it, where a window can be dropped.
    pub band: Rect,
}

impl Shelf {
    /// Places for windows of these `sizes` at the bottom of `usable`, what the panels leave of the
    /// output. `None` for none: they take no room.
    pub fn new(usable: Rect, sizes: &[Size]) -> Option<Self> {
        if sizes.is_empty() {
            return None;
        }
        let wide = (usable.w - 2.0 * MARGIN - HEAD - HEAD_GAP).max(1.0);
        // The number of rows that shows them largest.
        let tries = (1..=MOST_ROWS).map(|rows| {
            let room = (usable.h * MOST - MARGIN) / rows as f32 - PLATE - PLATE_GAP;
            let high = room.min(usable.h * HIGHEST).max(1.0);
            let fits = |part: f32| rows_of(sizes, high, part, wide).len() <= rows;
            let part = largest_that(0.01, 1.0, fits);
            (part, high)
        });
        let (part, high) = tries.reduce(|best, next| {
            // A row more has to be worth it.
            let shown = |(part, high): (f32, f32)| part * high;
            if shown(next) > shown(best) * 1.05 {
                next
            } else {
                best
            }
        })?;
        // The shortest rows that still do, so that they are about equally long.
        let all = rows_of(sizes, high, part, wide);
        let count = all.len();
        let widest = all.iter().flatten().map(|s| s.w).fold(0.0, f32::max);
        let less = largest_that(0.0, (wide - widest).max(0.0), |less| {
            rows_of(sizes, high, part, wide - less).len() <= count
        });
        let rows = rows_of(sizes, high, part, wide - less);

        let left_most = usable.x + MARGIN + HEAD + HEAD_GAP;
        let row_high = |row: &[Size]| row.iter().map(|s| s.h).fold(0.0, f32::max);
        let whole: f32 = (rows.iter())
            .map(|row| row_high(row) + PLATE_GAP + PLATE)
            .sum();
        let top = usable.bottom() - MARGIN - whole;
        let mut places = Vec::with_capacity(sizes.len());
        let mut head = Rect::ZERO;
        let mut y = top;
        for row in &rows {
            let width = row.iter().map(|s| s.w + GAP).sum::<f32>() - GAP;
            // In the middle of the screen, when that leaves room for what they are called.
            let middle = usable.x + (usable.w - width) / 2.0;
            let last = usable.right() - MARGIN - width;
            let mut x = middle.max(left_most).min(last.max(left_most)).round();
            // They stand on one line.
            let foot = y + row_high(row);
            if places.is_empty() {
                head = Rect::new(x - HEAD_GAP - HEAD, foot - PLATE, HEAD, PLATE);
            }
            for size in row {
                places.push(Rect::new(x, foot - size.h, size.w, size.h));
                x += size.w + GAP;
            }
            y = foot + PLATE_GAP + PLATE;
        }
        Some(Self {
            places,
            head,
            band: Rect::new(usable.x, top - GAP, usable.w, usable.bottom() - top + GAP),
        })
    }

    /// Where the plate of the window at place `i` is when it is `width` wide: below it, on the
    /// screen.
    pub fn plate(&self, i: usize, width: f32) -> Rect {
        let (at, band) = (self.places[i], self.band);
        let x = at.center().x - width / 2.0;
        let x = x.min(band.right() - MARGIN - width).max(band.x + MARGIN);
        // All of a row share a line.
        Rect::new(x.round(), at.bottom() + PLATE_GAP, width, PLATE)
    }
}

/// The point of `place` at `at`, as parts of its width and height.
pub fn grip(place: Rect, at: Point) -> (f32, f32) {
    let part = |at: f32, from: f32, len: f32| ((at - from) / len.max(1.0)).clamp(0.0, 1.0);
    (part(at.x, place.x, place.w), part(at.y, place.y, place.h))
}

/// The windows at `part` of the size they get in rows `high`, in rows no longer than `wide`.
fn rows_of(sizes: &[Size], high: f32, part: f32, wide: f32) -> Vec<Vec<Size>> {
    let mut rows: Vec<Vec<Size>> = Vec::new();
    let mut end = 0.0;
    for size in sizes {
        let (w, h) = (size.w.max(1.0), size.h.max(1.0));
        let scale = LARGEST.min(high / h) * part;
        let scale = scale.min(wide.max(1.0) / w);
        let shown = Size::new(w * scale, h * scale);
        match rows.last_mut() {
            Some(row) if end + GAP + shown.w <= wide => {
                end += GAP + shown.w;
                row.push(shown);
            }
            _ => {
                end = shown.w;
                rows.push(vec![shown]);
            }
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZES: [(f32, f32); 12] = [
        (720.0, 460.0),
        (360.0, 520.0),
        (900.0, 560.0),
        (480.0, 640.0),
        (620.0, 760.0),
        (1100.0, 700.0),
        (800.0, 500.0),
        (900.0, 620.0),
        (640.0, 400.0),
        (600.0, 700.0),
        (1000.0, 640.0),
        (300.0, 200.0),
    ];

    fn sizes(count: usize) -> Vec<Size> {
        let all = SIZES.iter().cycle().take(count);
        all.map(|(w, h)| Size::new(*w, *h)).collect()
    }

    #[test]
    fn nothing_put_away_takes_no_room() {
        assert_eq!(Shelf::new(Rect::new(0.0, 0.0, 1280.0, 720.0), &[]), None);
    }

    #[test]
    fn they_keep_their_shape_and_do_not_overlap_on_any_screen() {
        for (w, h) in [
            (1280.0, 720.0),
            (1920.0, 1080.0),
            (3440.0, 1440.0),
            (800.0, 1280.0),
        ] {
            let usable = Rect::new(100.0, 32.0, w, h - 32.0);
            for count in 1..=24 {
                let sizes = sizes(count);
                let shelf = Shelf::new(usable, &sizes).expect("a shelf");
                assert_eq!(shelf.places.len(), count);
                assert!(
                    shelf.band.h <= usable.h * 0.42,
                    "{w}x{h} {count}: {shelf:?}"
                );
                assert!(shelf.head.x >= usable.x, "{shelf:?}");
                for (i, (place, size)) in shelf.places.iter().zip(&sizes).enumerate() {
                    let what = format!("{w}x{h} {i} of {count}: {place:?}");
                    assert!((place.w / place.h - size.w / size.h).abs() < 0.01, "{what}");
                    assert!(place.w <= size.w * LARGEST + 0.1, "{what}");
                    // Alone it is as large as it may be.
                    let high = LARGEST.min(usable.h * HIGHEST / size.h) * size.h;
                    assert!(count > 1 || place.h > high * 0.9, "{what}");
                    assert!(place.x >= shelf.head.right() || i > 0, "{what}");
                    assert!(
                        place.x >= usable.x && place.right() <= usable.right(),
                        "{what}"
                    );
                    let plate = shelf.plate(i, 300.0).expand(-0.1);
                    assert!(plate.bottom() <= usable.bottom(), "{what}");
                    assert!(
                        plate.x >= usable.x && plate.right() <= usable.right(),
                        "{what}"
                    );
                    for other in &shelf.places[i + 1..] {
                        assert!(place.intersection(*other).is_none(), "{what} {other:?}");
                        assert!(plate.intersection(*other).is_none(), "{what} {other:?}");
                    }
                }
            }
        }
    }

    /// Large enough to tell what they are, also twelve of them on a small screen.
    #[test]
    fn twelve_can_still_be_told_apart() {
        let shelf = Shelf::new(Rect::new(0.0, 32.0, 1280.0, 688.0), &sizes(12)).expect("a shelf");
        let high = shelf
            .places
            .iter()
            .take(11)
            .map(|p| p.h)
            .fold(f32::MAX, f32::min);
        assert!(high >= 40.0, "{shelf:?}");
    }
}
