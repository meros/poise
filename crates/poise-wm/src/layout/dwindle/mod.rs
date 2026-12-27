//! Dwindle: a new window takes half of the focused one, along its longer side (Hyprland, bspwm).
//! No window has to be told where to go, and no other window than the split one changes size.
//!
//! The windows are the leaves of a binary tree of the layout's own. Three rules make it calm:
//!
//! - A split lies along the longer side of its place when it is made. It turns only when its place
//!   grows because a neighbour closed, or when the screen turns. Resizing never turns one.
//! - A split that the user chose (`preselect`, `toggle_split`, a dropped tile) never turns.
//! - The new window goes to the right or below, wherever the pointer is.

use poise_math::Rect;
use serde::{Deserialize, Serialize};

use super::questions::neighbour;
use super::{
    APART, EngineCommand, Layout, LayoutEngineKind, NO_ROOM, NOT_HERE, Outcome, Placed, Put, Spot,
    TilePlace, View, unknown_word,
};
use crate::command::{Direction, ResizeEdge, SplitOrientation};
use crate::id::WindowId;

mod tile;

use tile::{Split, Tile, along, along_longer_side, usable};

/// The state of the dwindle layout of one workspace.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DwindleLayout {
    root: Option<Tile>,
    /// The side of a window that the next one opens at, when the user chose it.
    preselect: Option<(WindowId, Direction)>,
    /// The area it was settled in: when the screen turns, the splits turn too.
    area: Rect,
}

impl DwindleLayout {
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    fn path_to(&self, window: WindowId) -> Option<Vec<usize>> {
        self.root.as_ref()?.path_to(window)
    }

    /// Give `window` half of the place at the end of `path`, at `side` if the user chose one.
    fn split(&mut self, v: &View, path: &[usize], window: WindowId, side: Option<Direction>) {
        let new = Tile::Window(window);
        let Some(root) = &mut self.root else {
            self.root = Some(new);
            return;
        };
        let place = root.rect_at(path, v.area, v.gap);
        let tile = root.at_mut(path);
        let old = std::mem::replace(tile, Tile::Window(window));
        let halves = match side {
            Some(side) if !side.is_forward() => [new, old],
            _ => [old, new],
        };
        let split = Split {
            orientation: side.map_or_else(|| along_longer_side(place), along),
            ratio: 0.5,
            by_hand: side.is_some(),
        };
        *tile = Tile::Split(split, Box::new(halves));
    }

    /// `what` opened: the first takes half of `beside`, or of the last window when that is not here,
    /// and each other one half of the one before it.
    fn open(&mut self, v: &View, what: &[WindowId], mut beside: Option<WindowId>) {
        for &window in what {
            let side = (self.preselect)
                .take_if(|(of, _)| Some(*of) == beside)
                .map(|(_, side)| side);
            let path = beside.and_then(|w| self.path_to(w)).unwrap_or_else(|| {
                let mut path = Vec::new();
                let mut tile = self.root.as_ref();
                while let Some(Tile::Split(_, halves)) = tile {
                    path.push(1);
                    tile = Some(&halves[1]);
                }
                path
            });
            self.split(v, &path, window, side);
            beside = Some(window);
        }
    }

    /// A window went: the other half of its split takes the whole place.
    fn close(&mut self, v: &View, window: WindowId) {
        let Some(mut path) = self.path_to(window) else {
            return;
        };
        let Some(half) = path.pop() else {
            self.root = None;
            return;
        };
        let Some(root) = &mut self.root else {
            return;
        };
        let place = root.rect_at(&path, v.area, v.gap);
        let tile = root.at_mut(&path);
        if let Tile::Split(_, halves) = std::mem::replace(tile, Tile::Window(window)) {
            let [first, second] = *halves;
            *tile = if half == 0 { second } else { first };
            tile.turn(place, v.gap);
        }
    }

    /// The split that `window` is a half of.
    fn split_of(&mut self, window: WindowId) -> Option<(&mut Split, &mut [Tile; 2])> {
        let mut path = self.path_to(window)?;
        path.pop()?;
        match self.root.as_mut()?.at_mut(&path) {
            Tile::Split(split, halves) => Some((split, halves)),
            Tile::Window(_) => None,
        }
    }

    /// Whether the two are the halves of one split, with `window` at that side.
    fn is_beside(&mut self, window: WindowId, next_to: WindowId, side: Direction) -> bool {
        let half = usize::from(side.is_forward());
        self.split_of(window).is_some_and(|(split, halves)| {
            split.is_along(side)
                && halves[half] == Tile::Window(window)
                && halves[1 - half] == Tile::Window(next_to)
        })
    }

    /// The block `what` and `other` change places. Windows that are not here take the place of
    /// `other`, which leaves.
    fn trade(&mut self, v: &View, what: &[WindowId], other: WindowId) -> Put {
        let (Some(to), Some(&first)) = (self.path_to(other), what.first()) else {
            return NOT_HERE;
        };
        let is_here = self.path_to(first).is_some();
        let Some(root) = &mut self.root else {
            return NOT_HERE;
        };
        if is_here {
            let Some(from) = root.path_to_block(what) else {
                return APART;
            };
            root.swap(&from, &to);
        } else {
            *root.at_mut(&to) = Tile::Window(first);
            self.preselect = self.preselect.filter(|(of, _)| *of != other);
            self.open(v, &what[1..], Some(first));
        }
        Put::Done
    }

    /// The nearest split above `window` whose edge `edge` moves, as the way to it, and the half that
    /// the window is in.
    fn split_at(&self, window: WindowId, edge: ResizeEdge) -> Option<(Vec<usize>, usize)> {
        let (orientation, half) = match edge {
            ResizeEdge::Width => (SplitOrientation::Horizontal, None),
            ResizeEdge::Left => (SplitOrientation::Horizontal, Some(1)),
            ResizeEdge::Right => (SplitOrientation::Horizontal, Some(0)),
            ResizeEdge::Height => (SplitOrientation::Vertical, None),
            ResizeEdge::Up => (SplitOrientation::Vertical, Some(1)),
            ResizeEdge::Down => (SplitOrientation::Vertical, Some(0)),
        };
        let root = self.root.as_ref()?;
        let mut path = root.path_to(window)?;
        while let Some(at) = path.pop() {
            let fits = half.is_none_or(|half| at == half)
                && matches!(root.at(&path), Tile::Split(s, _) if s.orientation == orientation);
            if fits {
                return Some((path, at));
            }
        }
        None
    }

    /// Move the ratio of the split at the end of `path` to what `wanted` makes of it and of the length
    /// that the halves share, as far as every window keeps its least size.
    fn set_ratio(&mut self, v: &View, path: &[usize], wanted: impl FnOnce(f32, f32) -> f32) -> Put {
        let Some(root) = &mut self.root else {
            return NO_ROOM;
        };
        let place = root.rect_at(path, v.area, v.gap);
        let Tile::Split(split, halves) = root.at_mut(path) else {
            return NO_ROOM;
        };
        let length = match split.orientation {
            SplitOrientation::Horizontal => place.w,
            SplitOrientation::Vertical => place.h,
        };
        let shared = usable(length, v.gap);
        let [first, second] =
            (halves.each_ref()).map(|half| half.min_length(split.orientation, v.gap) / shared);
        // Not so either when there is no length to share: these are infinite then.
        let has_room = first + second <= 1.0;
        if !has_room {
            return NO_ROOM;
        }
        let wanted = wanted(split.ratio, shared);
        if (wanted - split.ratio).abs() < 1e-5 {
            return Put::Same;
        }
        // With no room to spare, rounding can put the upper limit just below the lower one.
        let ratio = wanted.clamp(first, (1.0 - second).max(first));
        // The limit may lie the other way, when a window is smaller than the least already.
        if (ratio - split.ratio) * (wanted - split.ratio).signum() < 1e-5 {
            return NO_ROOM;
        }
        split.ratio = ratio;
        Put::Done
    }
}

impl Layout for DwindleLayout {
    fn place(&self, v: &View) -> Placed {
        let (mut places, mut edges) = (Vec::new(), Vec::new());
        if let Some(root) = &self.root {
            root.places(v.area, v.gap, &mut places);
            root.edges(v.area, v.gap, &mut edges);
        }
        let place = |(window, rect)| TilePlace {
            window,
            rect,
            zoom: 1.0,
        };
        Placed {
            tiles: places.into_iter().map(place).collect(),
            scroll: None,
            edges,
            sides: &super::SIDES,
            opens: self.preselect,
        }
    }

    fn order(&self) -> Vec<WindowId> {
        let mut out = Vec::new();
        if let Some(root) = &self.root {
            root.windows(&mut out);
        }
        out
    }

    fn put(&mut self, v: &View, what: &[WindowId], to: Spot) -> Put {
        let (Some(&first), rest) = (what.first(), what.get(1..).unwrap_or_default()) else {
            return NOT_HERE;
        };
        match to {
            Spot::New => {
                what.iter().for_each(|w| self.close(v, *w));
                let beside = v.last_used(self.order());
                self.open(v, what, beside);
            }
            Spot::Beside(next_to, side) => {
                if what.contains(&next_to) || self.path_to(next_to).is_none() {
                    return NOT_HERE;
                }
                if rest.is_empty() && self.is_beside(first, next_to, side) {
                    return Put::Same;
                }
                what.iter().for_each(|w| self.close(v, *w));
                let path = self.path_to(next_to).unwrap_or_default();
                self.split(v, &path, first, Some(side));
                self.open(v, rest, Some(first));
            }
            // It takes half of the whole place, on the side that it comes in at.
            Spot::Entering(dir) => {
                what.iter().for_each(|w| self.close(v, *w));
                self.split(v, &[], first, Some(dir.opposite()));
                self.open(v, rest, Some(first));
            }
            Spot::Instead(other) => return self.trade(v, what, other),
            Spot::Toward(dir) => {
                return match neighbour(&self.place(v), v, what, dir) {
                    Some(other) => self.trade(v, what, other),
                    None => Put::Edge,
                };
            }
        }
        Put::Done
    }

    fn remove(&mut self, v: &View, gone: &[WindowId]) {
        gone.iter().for_each(|w| self.close(v, *w));
        self.preselect = self.preselect.filter(|(of, _)| !gone.contains(of));
    }

    /// Moves the edge of the nearest split along that axis.
    fn resize(&mut self, v: &View, id: WindowId, edge: ResizeEdge, px: f32) -> Put {
        if self.path_to(id).is_none() {
            return NOT_HERE;
        }
        match self.split_at(id, edge) {
            Some((path, half)) => {
                let grow = if half == 0 { px } else { -px };
                self.set_ratio(v, &path, |now, shared| now + grow / shared)
            }
            None => NO_ROOM,
        }
    }

    fn even(&mut self, v: &View, id: WindowId, edge: ResizeEdge) -> Put {
        match self.split_at(id, edge) {
            Some((path, _)) => self.set_ratio(v, &path, |_, _| 0.5),
            None => NOT_HERE,
        }
    }

    fn settle(&mut self, v: &View) {
        if along_longer_side(self.area) != along_longer_side(v.area)
            && let Some(root) = &mut self.root
        {
            root.turn(v.area, v.gap);
        }
        self.area = v.area;
    }

    fn say(&mut self, v: &View, word: &EngineCommand) -> Result<Outcome, String> {
        const ALONE: &str = "The window is not beside another one";
        match *word {
            EngineCommand::ToggleSplit => {
                let (split, _) = self.split_of(v.focused()?).ok_or(ALONE)?;
                split.orientation = match split.orientation {
                    SplitOrientation::Horizontal => SplitOrientation::Vertical,
                    SplitOrientation::Vertical => SplitOrientation::Horizontal,
                };
                split.by_hand = true;
            }
            EngineCommand::SwapSplit => {
                let (_, halves) = self.split_of(v.focused()?).ok_or(ALONE)?;
                halves.swap(0, 1);
            }
            EngineCommand::Balance => {
                if let Some(root) = &mut self.root {
                    root.balance();
                }
            }
            EngineCommand::Preselect(side) => {
                let window = v.focused()?;
                self.preselect = side.map(|side| (window, side));
                return Ok(Outcome {
                    side_chosen: true,
                    ..Outcome::default()
                });
            }
            _ => return Err(unknown_word(LayoutEngineKind::Dwindle)),
        }
        Ok(Outcome::RELAYOUT)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Rect = Rect {
        x: 0.0,
        y: 0.0,
        w: 1600.0,
        h: 900.0,
    };

    fn desk(windows: u64) -> DwindleLayout {
        let mut d = DwindleLayout::default();
        let windows: Vec<_> = (1..=windows).map(WindowId).collect();
        d.put(&view(0.0), &windows, Spot::New);
        d
    }

    fn view(gap: f32) -> View {
        View {
            area: AREA,
            gap,
            ..View::default()
        }
    }

    #[test]
    fn halves_fill_their_place_around_the_gap() {
        let placed = desk(3).place(&view(10.0));
        let places: Vec<_> = placed.tiles.iter().map(|t| (t.window.0, t.rect)).collect();
        assert_eq!(
            places,
            [
                (1, Rect::new(0.0, 0.0, 795.0, 900.0)),
                (2, Rect::new(805.0, 0.0, 795.0, 445.0)),
                (3, Rect::new(805.0, 455.0, 795.0, 445.0)),
            ]
        );
    }

    #[test]
    fn many_windows_survive_being_written() {
        let d = desk(300);
        let text = serde_json::to_string(&d).expect("serializes");
        let back: DwindleLayout = serde_json::from_str(&text).expect("deserializes");
        assert_eq!(back, d);
    }

    #[test]
    fn a_broken_tree_is_refused() {
        let split = r#"{"split":{"orientation":"horizontal","ratio":0.5}}"#;
        let window = r#"{"window":1}"#;
        for (text, ok) in [
            (format!("[{split},{window},{window}]"), true),
            (format!("[{split},{window}]"), false),
            (format!("[{window},{window}]"), false),
            ("[]".to_string(), false),
        ] {
            assert_eq!(serde_json::from_str::<Tile>(&text).is_ok(), ok, "{text}");
        }
    }

    #[test]
    fn a_resized_split_leaves_room_for_every_window_in_it() {
        // The right half holds 2 above 3 and 4 side by side: 200 wide at the least.
        let d = desk(4);
        let Some(Tile::Split(_, halves)) = &d.root else {
            panic!("four windows are split");
        };
        assert_eq!(
            halves[1].min_length(SplitOrientation::Horizontal, 0.0),
            200.0
        );
        assert_eq!(halves[1].min_length(SplitOrientation::Vertical, 0.0), 120.0);
    }
}
