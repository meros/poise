//! The painter: rectangles, text and little pictures in whole pixels of the screen.
//!
//! Everything the look draws goes through here. A [`Grid`] says which pixels a place of the layout
//! is on; a [`Canvas`] draws on them, in `i32`, and turns to logical units in one place, where it
//! makes a node. So a line is as thick at every scale, and nothing is left to round or to compare.

use poise_math::{LinearRgba, Mat4, Point, Rect};
use poise_scene::{About, SceneNodeKind, TextFont};
use poise_types::WindowId;

use crate::sync::{Key, Owner, Tag, Want};
use crate::theme::{Rgb, Sizes, Theme};

/// Text smaller than this many pixels is left out: nobody can read it.
const SMALLEST_TEXT: i32 = 7;

/// Width of a line of text in a font of a size, both in the same pixels.
pub(crate) type Measured<'a> = &'a dyn Fn(&str, &TextFont, f32) -> f32;

/// What every canvas draws with.
#[derive(Clone, Copy)]
pub(crate) struct Tools<'a> {
    pub theme: &'a Theme,
    pub measure: Measured<'a>,
}

/// A rectangle in whole pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Px {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

pub(crate) const fn px(x: i32, y: i32, w: i32, h: i32) -> Px {
    Px { x, y, w, h }
}

impl Px {
    pub const fn right(self) -> i32 {
        self.x + self.w
    }

    pub const fn bottom(self) -> i32 {
        self.y + self.h
    }

    pub const fn is_empty(self) -> bool {
        self.w <= 0 || self.h <= 0
    }

    /// Smaller by `n` on each side, or larger when that is negative.
    pub const fn inset(self, n: i32) -> Self {
        px(self.x + n, self.y + n, self.w - 2 * n, self.h - 2 * n)
    }

    /// `w` by `h` in the middle.
    pub const fn middle(self, w: i32, h: i32) -> Self {
        px(self.x + (self.w - w) / 2, self.y + (self.h - h) / 2, w, h)
    }

    /// Takes `n` off the left, or off the right.
    pub fn take_left(&mut self, n: i32) -> Self {
        let taken = px(self.x, self.y, n, self.h);
        self.x += n;
        self.w -= n;
        taken
    }

    pub fn take_right(&mut self, n: i32) -> Self {
        self.w -= n;
        px(self.right(), self.y, n, self.h)
    }
}

/// Four sides: top, left, bottom, right.
pub(crate) type Sides<T> = [T; 4];

/// Light from the top left: raised, and pressed in.
pub(crate) const fn raised(t: &Theme) -> Sides<Rgb> {
    [t.highlight, t.highlight, t.shadow, t.shadow]
}

pub(crate) const fn pressed(t: &Theme) -> Sides<Rgb> {
    [t.shadow, t.shadow, t.highlight, t.highlight]
}

/// The four strips of a line around the inside of `r`, `thick` pixels wide. They do not overlap,
/// so that what is see-through stays even.
pub(crate) const fn strips(r: Px, thick: Sides<i32>) -> Sides<Px> {
    let [t, l, b, ri] = thick;
    let high = r.h - t - b;
    [
        px(r.x, r.y, r.w, t),
        px(r.x, r.y + t, l, high),
        px(r.x, r.bottom() - b, r.w, b),
        px(r.right() - ri, r.y + t, ri, high),
    ]
}

/// From a place in the layout to a pixel of the screen, one axis at a time:
/// `pixel = scale * place + shift`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Grid {
    /// Pixels to a logical pixel of whoever is drawn here.
    pub scale: f32,
    /// Pixels to a logical pixel of the frames and the text drawn here.
    sizes: f32,
    shift: Point,
}

impl Grid {
    /// The pixels of a screen at `origin` with `scale`.
    pub fn new(origin: Point, scale: f32) -> Self {
        let scale = scale.max(0.01);
        Self {
            scale,
            sizes: scale,
            shift: Point::new(-origin.x * scale, -origin.y * scale),
        }
    }

    /// The same pixels for what is scaled by `view` and then moved by `by`. `zoom` is the part of
    /// `view` that the layout made: frames and text keep their size through it.
    pub fn under(self, view: f32, zoom: f32, by: Point) -> Self {
        Self {
            scale: (self.scale * view).max(0.01),
            sizes: (self.sizes * view / zoom.max(0.01)).max(0.01),
            shift: Point::new(
                self.shift.x + by.x * self.scale,
                self.shift.y + by.y * self.scale,
            ),
        }
    }

    fn at(self, p: Point) -> (i32, i32) {
        (
            (p.x * self.scale + self.shift.x).round() as i32,
            (p.y * self.scale + self.shift.y).round() as i32,
        )
    }

    fn place(self, x: i32, y: i32) -> Point {
        Point::new(
            (x as f32 - self.shift.x) / self.scale,
            (y as f32 - self.shift.y) / self.scale,
        )
    }

    /// `r` with each edge on a whole pixel.
    pub fn snap(self, r: Rect) -> Rect {
        let (a, b) = (
            self.at(Point::new(r.x, r.y)),
            self.at(Point::new(r.right(), r.bottom())),
        );
        let at = self.place(a.0, a.1);
        Rect::new(
            at.x,
            at.y,
            (b.0 - a.0) as f32 / self.scale,
            (b.1 - a.1) as f32 / self.scale,
        )
    }

    /// `v` logical pixels, moved to the next whole one of the screen.
    pub fn snap_offset(self, v: Point) -> Point {
        Point::new(
            (v.x * self.scale).round() / self.scale,
            (v.y * self.scale).round() / self.scale,
        )
    }
}

/// One thing that is drawn: a node with its place, and the pieces in it. A thing that only moves
/// writes that one node.
pub(crate) struct Canvas<'a> {
    pub t: &'a Theme,
    pub size: Sizes,
    out: &'a mut Vec<Want>,
    measure: Measured<'a>,
    owner: Owner,
    grid: Grid,
    /// The pixel at the top left, which the pieces count from.
    origin: (i32, i32),
    n: u16,
    /// What the pieces from now on tell about, for shared pictures.
    pub about: Option<About>,
}

impl<'a> Canvas<'a> {
    /// A canvas at `place`, and `place` on it.
    pub fn new(
        out: &'a mut Vec<Want>,
        tools: Tools<'a>,
        grid: Grid,
        owner: Owner,
        parent: Option<Key>,
        place: Rect,
    ) -> (Self, Px) {
        let origin = grid.at(Point::new(place.x, place.y));
        let far = grid.at(Point::new(place.right(), place.bottom()));
        let r = px(0, 0, far.0 - origin.0, far.1 - origin.1);
        let at = grid.place(origin.0, origin.1);
        let logical = |n: i32| n as f32 / grid.scale;
        let mut node = Want::new(
            Key::Canvas(owner),
            parent,
            SceneNodeKind::Group {
                offscreen_required: false,
            },
            Rect::new(0.0, 0.0, logical(r.w), logical(r.h)),
        );
        node.transform = Mat4::translation(at.x, at.y, 0.0);
        out.push(node);
        let canvas = Self {
            t: tools.theme,
            size: Sizes::new(tools.theme, grid.sizes),
            out,
            measure: tools.measure,
            owner,
            grid,
            origin,
            n: 0,
            about: None,
        };
        (canvas, r)
    }

    /// Where `r` of the layout is on this canvas.
    pub fn on(&self, r: Rect) -> Px {
        let a = self.grid.at(Point::new(r.x, r.y));
        let b = self.grid.at(Point::new(r.right(), r.bottom()));
        px(
            a.0 - self.origin.0,
            a.1 - self.origin.1,
            b.0 - a.0,
            b.1 - a.1,
        )
    }

    fn push(&mut self, kind: SceneNodeKind, r: Px, tag: Option<Tag>) {
        if r.is_empty() {
            return;
        }
        let logical = |n: i32| n as f32 / self.grid.scale;
        let mut want = Want::new(
            Key::Piece(self.owner, self.n),
            Some(Key::Canvas(self.owner)),
            kind,
            Rect::new(logical(r.x), logical(r.y), logical(r.w), logical(r.h)),
        );
        want.tag = tag;
        want.about = self.about;
        self.out.push(want);
        self.n += 1;
    }

    /// Decoration: a press goes through it, to the piece with a meaning below.
    pub fn fill(&mut self, r: Px, color: Rgb) {
        self.push(solid(color), r, None);
    }

    /// A fill that means something.
    pub fn part(&mut self, r: Px, color: Rgb, tag: Tag) {
        self.push(solid(color), r, Some(tag));
    }

    /// Something to press that is not seen. What is drawn over it lets the press through.
    pub fn zone(&mut self, r: Px, tag: Tag) {
        let unseen = SceneNodeKind::SolidRect {
            color: LinearRgba::new(0.0, 0.0, 0.0, 0.0),
        };
        self.push(unseen, r, Some(tag));
    }

    /// A line around the inside of `r`.
    pub fn ring(&mut self, r: Px, thick: i32, colors: Sides<Rgb>) {
        for (strip, color) in strips(r, [thick; 4]).into_iter().zip(colors) {
            self.fill(strip, color);
        }
    }

    /// A line of the look around `r`, and what is left inside.
    pub fn outline(&mut self, r: Px) -> Px {
        self.ring(r, self.size.line, [self.t.line; 4]);
        r.inset(self.size.line)
    }

    /// The size text gets in a row `high` pixels high, unless nobody could read it.
    fn text_size(&self, high: i32) -> Option<i32> {
        let wanted = (self.t.font_size * self.grid.sizes).round() as i32;
        let size = wanted.min(high - 4 * self.size.line);
        (size >= SMALLEST_TEXT).then_some(size)
    }

    /// The width of `text` in a row `high` pixels high; 0 when it is left out.
    pub fn text_width(&self, text: &str, high: i32) -> i32 {
        match self.text_size(high) {
            Some(size) if !text.is_empty() => {
                (self.measure)(text, &self.t.font, size as f32).ceil() as i32 + 1
            }
            _ => 0,
        }
    }

    /// A line of text from the left of `r`, cut with an ellipsis at its right.
    pub fn text(&mut self, r: Px, text: &str, names: Option<WindowId>, ink: Rgb) {
        let Some(size) = self.text_size(r.h).filter(|_| !text.is_empty()) else {
            return;
        };
        let kind = SceneNodeKind::TextLabel {
            text: text.to_string(),
            color: ink.linear(),
            font_size: size as f32 / self.grid.scale,
            font: self.t.font.clone(),
            names: None,
        };
        self.push(kind.naming(names), r, None);
    }

    /// A little picture in the middle of `r`, `#` for each square of ink. Left out when it does
    /// not fit.
    pub fn stamp(&mut self, r: Px, rows: &[&str], color: Rgb) {
        let cell = self.size.line;
        let wide = rows.iter().map(|row| row.len()).max().unwrap_or(0) as i32;
        let at = r.middle(wide * cell, rows.len() as i32 * cell);
        if at.w > r.w || at.h > r.h {
            return;
        }
        for (y, row) in rows.iter().enumerate() {
            let mut x = 0;
            for run in row.split_inclusive(|c| c != '#') {
                let ink = run.trim_end_matches(|c| c != '#').len() as i32;
                let y = at.y + y as i32 * cell;
                self.fill(px(at.x + x * cell, y, ink * cell, cell), color);
                x += run.len() as i32;
            }
        }
    }
}

pub(crate) fn solid(color: Rgb) -> SceneNodeKind {
    SceneNodeKind::SolidRect {
        color: color.linear(),
    }
}
