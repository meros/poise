//! The binary tree of the dwindle layout: places divided in two, and windows.

use poise_math::Rect;
use serde::{Deserialize, Serialize};

use super::super::Edge;
use crate::command::{Direction, SplitOrientation};
use crate::id::WindowId;

/// `resize` makes no window smaller than this, as in the manual tree.
pub const MIN_SIZE: (f32, f32) = (100.0, 60.0);

/// How a place is divided in two.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Split {
    /// `Horizontal`: side by side. `Vertical`: one above the other.
    pub orientation: SplitOrientation,
    /// The part of the first half, left or above.
    pub ratio: f32,
    /// The user chose the orientation, so it stays.
    #[serde(default)]
    pub by_hand: bool,
}

impl Split {
    pub fn halves(&self, area: Rect, gap: f32) -> [Rect; 2] {
        let across = self.orientation == SplitOrientation::Horizontal;
        let length = if across { area.w } else { area.h };
        // A place smaller than the gap is all gap: the second half does not go past its end.
        let gap = gap.min(length);
        let first = usable(length, gap) * self.ratio;
        let second = (length - first - gap).max(0.0);
        if across {
            [
                Rect::new(area.x, area.y, first, area.h),
                Rect::new(area.x + first + gap, area.y, second, area.h),
            ]
        } else {
            [
                Rect::new(area.x, area.y, area.w, first),
                Rect::new(area.x, area.y + first + gap, area.w, second),
            ]
        }
    }

    pub fn is_along(&self, dir: Direction) -> bool {
        self.orientation == along(dir)
    }
}

/// What two halves share of `length`.
pub fn usable(length: f32, gap: f32) -> f32 {
    (length - gap).max(0.0)
}

pub const fn along(dir: Direction) -> SplitOrientation {
    if dir.is_horizontal() {
        SplitOrientation::Horizontal
    } else {
        SplitOrientation::Vertical
    }
}

pub fn along_longer_side(area: Rect) -> SplitOrientation {
    if area.w >= area.h {
        SplitOrientation::Horizontal
    } else {
        SplitOrientation::Vertical
    }
}

/// A window, or a place divided between two of these.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "Vec<Flat>", into = "Vec<Flat>")]
pub enum Tile {
    Window(WindowId),
    Split(Split, Box<[Tile; 2]>),
}

/// A [`Tile`] as it is written, parents before their halves. Each window is one level deeper than
/// the one before it, and nested JSON may be only 128 levels deep.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Flat {
    Window(WindowId),
    Split(Split),
}

impl From<Tile> for Vec<Flat> {
    fn from(tile: Tile) -> Self {
        fn write(tile: &Tile, out: &mut Vec<Flat>) {
            match tile {
                Tile::Window(window) => out.push(Flat::Window(*window)),
                Tile::Split(split, halves) => {
                    out.push(Flat::Split(*split));
                    halves.iter().for_each(|half| write(half, out));
                }
            }
        }
        let mut out = Self::new();
        write(&tile, &mut out);
        out
    }
}

impl TryFrom<Vec<Flat>> for Tile {
    type Error = &'static str;

    fn try_from(flat: Vec<Flat>) -> Result<Self, Self::Error> {
        fn read(flat: &mut impl Iterator<Item = Flat>) -> Option<Tile> {
            Some(match flat.next()? {
                Flat::Window(window) => Tile::Window(window),
                Flat::Split(split) => {
                    let split = Split {
                        ratio: split.ratio.clamp(0.0, 1.0),
                        ..split
                    };
                    Tile::Split(split, Box::new([read(flat)?, read(flat)?]))
                }
            })
        }
        let mut flat = flat.into_iter();
        let tile = read(&mut flat).ok_or("a split without its halves")?;
        match flat.next() {
            None => Ok(tile),
            Some(_) => Err("more than one tile"),
        }
    }
}

impl Tile {
    /// Which halves lead to `window`, from here.
    pub fn path_to(&self, window: WindowId) -> Option<Vec<usize>> {
        match self {
            Self::Window(w) => (*w == window).then(Vec::new),
            Self::Split(_, halves) => halves.iter().enumerate().find_map(|(half, tile)| {
                let mut path = tile.path_to(window)?;
                path.insert(0, half);
                Some(path)
            }),
        }
    }

    /// The tile at the end of `path`.
    pub fn at(&self, path: &[usize]) -> &Self {
        match (self, path) {
            (Self::Split(_, halves), [half, rest @ ..]) => halves[*half].at(rest),
            _ => self,
        }
    }

    pub fn at_mut(&mut self, path: &[usize]) -> &mut Self {
        match (self, path) {
            (Self::Split(_, halves), [half, rest @ ..]) => halves[*half].at_mut(rest),
            (tile, _) => tile,
        }
    }

    /// Where the tile at the end of `path` is, when this one fills `area`.
    pub fn rect_at(&self, path: &[usize], area: Rect, gap: f32) -> Rect {
        match (self, path) {
            (Self::Split(split, halves), [half, rest @ ..]) => {
                halves[*half].rect_at(rest, split.halves(area, gap)[*half], gap)
            }
            _ => area,
        }
    }

    /// Every window below here with its place.
    pub fn places(&self, area: Rect, gap: f32, out: &mut Vec<(WindowId, Rect)>) {
        match self {
            Self::Window(window) => out.push((*window, area)),
            Self::Split(split, halves) => {
                for (half, area) in halves.iter().zip(split.halves(area, gap)) {
                    half.places(area, gap, out);
                }
            }
        }
    }

    /// The gaps of the splits below here.
    pub fn edges(&self, area: Rect, gap: f32, out: &mut Vec<Edge>) {
        let Self::Split(split, halves) = self else {
            return;
        };
        let [first, second] = split.halves(area, gap);
        let upright = split.orientation == SplitOrientation::Horizontal;
        out.push(Edge {
            before: halves[0].last_along(split.orientation),
            upright,
            rect: if upright {
                Rect::new(first.right(), area.y, second.x - first.right(), area.h)
            } else {
                Rect::new(area.x, first.bottom(), area.w, second.y - first.bottom())
            },
            shares: [split.ratio, 1.0 - split.ratio],
        });
        halves[0].edges(first, gap, out);
        halves[1].edges(second, gap, out);
    }

    /// A window below here that is in no first half of a split along `orientation`.
    fn last_along(&self, orientation: SplitOrientation) -> WindowId {
        match self {
            Self::Window(window) => *window,
            Self::Split(split, halves) => {
                halves[usize::from(split.orientation == orientation)].last_along(orientation)
            }
        }
    }

    /// Every window below here, left to right and top to bottom.
    pub fn windows(&self, out: &mut Vec<WindowId>) {
        match self {
            Self::Window(window) => out.push(*window),
            Self::Split(_, halves) => halves.iter().for_each(|half| half.windows(out)),
        }
    }

    /// Which halves lead to the tile that holds exactly the windows `block`, in any order.
    pub fn path_to_block(&self, block: &[WindowId]) -> Option<Vec<usize>> {
        let mut path = self.path_to(*block.first()?)?;
        loop {
            let mut there = Vec::new();
            self.at(&path).windows(&mut there);
            if there.len() >= block.len() {
                let same = there.len() == block.len() && there.iter().all(|w| block.contains(w));
                return same.then_some(path);
            }
            path.pop()?;
        }
    }

    /// The tiles at the ends of two paths trade places. Neither may hold the other.
    pub fn swap(&mut self, a: &[usize], b: &[usize]) {
        let at_a = std::mem::replace(self.at_mut(a), Self::Window(WindowId(0)));
        let at_b = std::mem::replace(self.at_mut(b), at_a);
        *self.at_mut(a) = at_b;
    }

    /// Lay the splits that the user did not choose along the longer side of their places.
    pub fn turn(&mut self, area: Rect, gap: f32) {
        if let Self::Split(split, halves) = self {
            if !split.by_hand {
                split.orientation = along_longer_side(area);
            }
            for (half, area) in halves.iter_mut().zip(split.halves(area, gap)) {
                half.turn(area, gap);
            }
        }
    }

    /// Give every window the same area, and return how many there are.
    pub fn balance(&mut self) -> usize {
        match self {
            Self::Window(_) => 1,
            Self::Split(split, halves) => {
                let [first, second] = halves.each_mut().map(Self::balance);
                split.ratio = first as f32 / (first + second) as f32;
                first + second
            }
        }
    }

    /// The least length that leaves every window here at [`MIN_SIZE`], with the ratios as they are.
    pub fn min_length(&self, orientation: SplitOrientation, gap: f32) -> f32 {
        match self {
            Self::Window(_) => match orientation {
                SplitOrientation::Horizontal => MIN_SIZE.0,
                SplitOrientation::Vertical => MIN_SIZE.1,
            },
            Self::Split(split, halves) => {
                let [first, second] = halves.each_ref().map(|h| h.min_length(orientation, gap));
                if split.orientation == orientation {
                    (first / split.ratio).max(second / (1.0 - split.ratio)) + gap
                } else {
                    first.max(second)
                }
            }
        }
    }
}
