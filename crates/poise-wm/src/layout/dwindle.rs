//! Dwindle: a new window takes half of the focused one, along its longer side (Hyprland, bspwm).
//! No window has to be told where to go, and no other window than the split one changes size.
//!
//! The windows are the leaves of a binary tree of the engine's own; the workspace's tree stays as
//! it is. Three rules make it calm:
//!
//! - A split lies along the longer side of its place when it is made. It turns only when its place
//!   grows because a neighbour closed, or when the screen turns. Resizing never turns one.
//! - A split that the user chose (`preselect`, `toggle_split`, a dropped tile) never turns.
//! - The new window goes to the right or below, wherever the pointer is.

use std::collections::BTreeMap;

use poise_math::Rect;
use serde::{Deserialize, Serialize};

use super::{
    EngineCommand, EngineOutcome, EngineView, FocusStep, LayoutEngine, MoveStep, ResizeStep,
    Spacing, collect_leaves,
};
use crate::command::{Direction, ResizeEdge, SplitOrientation};
use crate::id::{NodeId, WindowId};
use crate::seams::Seam;
use crate::tree::{Container, Workspace};

/// `resize` makes no window smaller than this, as in the manual tree.
const MIN_SIZE: (f32, f32) = (100.0, 60.0);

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
    /// The half that had the focus last, 0 or 1. Focus goes back to it.
    #[serde(default)]
    recent: u8,
}

impl Split {
    fn halves(&self, area: Rect, gap: f32) -> [Rect; 2] {
        let across = self.orientation == SplitOrientation::Horizontal;
        let length = if across { area.w } else { area.h };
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

    fn is_along(&self, dir: Direction) -> bool {
        self.orientation == along(dir)
    }
}

/// What two halves share of `length`.
fn usable(length: f32, gap: f32) -> f32 {
    (length - gap).max(0.0)
}

const fn along(dir: Direction) -> SplitOrientation {
    if dir.is_horizontal() {
        SplitOrientation::Horizontal
    } else {
        SplitOrientation::Vertical
    }
}

fn along_longer_side(area: Rect) -> SplitOrientation {
    if area.w >= area.h {
        SplitOrientation::Horizontal
    } else {
        SplitOrientation::Vertical
    }
}

/// A window, or a place divided between two of these.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "Vec<Flat>", into = "Vec<Flat>")]
enum Tile {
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
                        recent: split.recent.min(1),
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
    fn path_to(&self, window: WindowId) -> Option<Vec<usize>> {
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
    fn at(&self, path: &[usize]) -> &Self {
        match (self, path) {
            (Self::Split(_, halves), [half, rest @ ..]) => halves[*half].at(rest),
            _ => self,
        }
    }

    fn at_mut(&mut self, path: &[usize]) -> &mut Self {
        match (self, path) {
            (Self::Split(_, halves), [half, rest @ ..]) => halves[*half].at_mut(rest),
            (tile, _) => tile,
        }
    }

    /// Where the tile at the end of `path` is, when this one fills `area`.
    fn rect_at(&self, path: &[usize], area: Rect, gap: f32) -> Rect {
        match (self, path) {
            (Self::Split(split, halves), [half, rest @ ..]) => {
                halves[*half].rect_at(rest, split.halves(area, gap)[*half], gap)
            }
            _ => area,
        }
    }

    /// Every window below here with its place.
    fn places(&self, area: Rect, gap: f32, out: &mut Vec<(WindowId, Rect)>) {
        match self {
            Self::Window(window) => out.push((*window, area)),
            Self::Split(split, halves) => {
                for (half, area) in halves.iter().zip(split.halves(area, gap)) {
                    half.places(area, gap, out);
                }
            }
        }
    }

    /// The gaps of the splits below here: each with the window whose right or lower edge moves it,
    /// whether it is upright, and the ratio.
    fn seams(&self, area: Rect, gap: f32, out: &mut Vec<(WindowId, bool, Rect, f32)>) {
        let Self::Split(split, halves) = self else {
            return;
        };
        let [first, second] = split.halves(area, gap);
        let upright = split.orientation == SplitOrientation::Horizontal;
        let rect = if upright {
            Rect::new(first.right(), area.y, second.x - first.right(), area.h)
        } else {
            Rect::new(area.x, first.bottom(), area.w, second.y - first.bottom())
        };
        out.push((
            halves[0].last_along(split.orientation),
            upright,
            rect,
            split.ratio,
        ));
        halves[0].seams(first, gap, out);
        halves[1].seams(second, gap, out);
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

    /// Call `f` for every window below here.
    fn for_each_window(&mut self, f: &mut impl FnMut(&mut WindowId)) {
        match self {
            Self::Window(window) => f(window),
            Self::Split(_, halves) => halves.iter_mut().for_each(|half| half.for_each_window(f)),
        }
    }

    /// Lay the splits that the user did not choose along the longer side of their places.
    fn turn(&mut self, area: Rect, gap: f32) {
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
    fn balance(&mut self) -> usize {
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
    fn min_length(&self, orientation: SplitOrientation, gap: f32) -> f32 {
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

/// The state of the dwindle layout of one workspace.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DwindleLayout {
    root: Option<Tile>,
    /// The window that had the focus last; the next window takes half of it.
    focus: Option<WindowId>,
    /// The side of a window that the next one opens at, when the user chose it.
    preselect: Option<(WindowId, Direction)>,
    /// The area and the inner gap of the last arrange.
    area: Rect,
    gap: f32,
}

impl DwindleLayout {
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    fn path_to(&self, window: WindowId) -> Option<Vec<usize>> {
        self.root.as_ref()?.path_to(window)
    }

    fn rect_at(&self, path: &[usize]) -> Rect {
        self.root
            .as_ref()
            .map_or(Rect::ZERO, |root| root.rect_at(path, self.area, self.gap))
    }

    /// Give `window` half of the place at the end of `path`, at `side` if the user chose one.
    fn split(&mut self, path: &[usize], window: WindowId, side: Option<Direction>) {
        let place = self.rect_at(path);
        let new = Tile::Window(window);
        let Some(root) = &mut self.root else {
            self.root = Some(new);
            return;
        };
        let half = side.map_or(1, |side| usize::from(side.is_forward()));
        let tile = root.at_mut(path);
        let old = std::mem::replace(tile, Tile::Window(window));
        let halves = if half == 0 { [new, old] } else { [old, new] };
        let split = Split {
            orientation: side.map_or_else(|| along_longer_side(place), along),
            ratio: 0.5,
            by_hand: side.is_some(),
            // The new one is marked when it gets the focus.
            recent: 1 - half as u8,
        };
        *tile = Tile::Split(split, Box::new(halves));
    }

    /// A window opened: it takes half of `beside`, or of the last window when that is not here.
    fn insert(&mut self, window: WindowId, beside: Option<WindowId>) {
        let side = self
            .preselect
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
        self.split(&path, window, side);
    }

    /// A window went: the other half of its split takes the whole place.
    fn remove(&mut self, window: WindowId) {
        let Some(mut path) = self.path_to(window) else {
            return;
        };
        let Some(half) = path.pop() else {
            self.root = None;
            return;
        };
        let place = self.rect_at(&path);
        let Some(root) = &mut self.root else {
            return;
        };
        let tile = root.at_mut(&path);
        if let Tile::Split(_, halves) = std::mem::replace(tile, Tile::Window(window)) {
            let [first, second] = *halves;
            *tile = if half == 0 { second } else { first };
            tile.turn(place, self.gap);
        }
    }

    /// Take in the windows that are there now: forget those that went, add those that came.
    fn reconcile(&mut self, present: &[WindowId]) {
        let mut gone = Vec::new();
        if let Some(root) = &mut self.root {
            root.for_each_window(&mut |w| {
                if !present.contains(w) {
                    gone.push(*w);
                }
            });
        }
        for window in gone {
            self.remove(window);
        }
        self.preselect = self.preselect.filter(|(of, _)| present.contains(of));
        self.focus = self.focus.filter(|w| self.path_to(*w).is_some());
        // Of several that came at once, each takes half of the one before it.
        let mut beside = self.focus;
        for &window in present {
            if self.path_to(window).is_none() {
                self.insert(window, beside);
                beside = Some(window);
            }
        }
    }

    /// The window that `dir` leads to from `window`: right across the nearest split with something
    /// on that side. Of two that both lie beside `window`, it is the one that had the focus last.
    fn neighbour(&self, window: WindowId, dir: Direction) -> Option<WindowId> {
        let root = self.root.as_ref()?;
        let mut path = root.path_to(window)?;
        let from = self.rect_at(&path);
        // Forward goes from a first half into the start of a second one.
        let near = usize::from(!dir.is_forward());
        let depth = (0..path.len()).rev().find(|&depth| {
            path[depth] == near
                && matches!(root.at(&path[..depth]), Tile::Split(s, _) if s.is_along(dir))
        })?;
        path.truncate(depth);
        path.push(1 - near);
        loop {
            let half = match root.at(&path) {
                Tile::Window(window) => return Some(*window),
                Tile::Split(split, _) if split.is_along(dir) => near,
                Tile::Split(split, _) => {
                    let beside = split
                        .halves(self.rect_at(&path), self.gap)
                        .map(|half| lies_beside(from, half, dir));
                    match beside {
                        [true, false] => 0,
                        [false, true] => 1,
                        _ => usize::from(split.recent),
                    }
                }
            };
            path.push(half);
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

    /// Exchange `a` and `b`; one of them may be a window of elsewhere. Returns whether either was
    /// here.
    fn swap(&mut self, a: WindowId, b: WindowId) -> bool {
        let mut swapped = false;
        if let Some(root) = &mut self.root {
            root.for_each_window(&mut |w| {
                if *w == a || *w == b {
                    *w = if *w == a { b } else { a };
                    swapped = true;
                }
            });
        }
        swapped
    }
}

/// Whether some of `to` is straight in direction `dir` from `from`.
fn lies_beside(from: Rect, to: Rect, dir: Direction) -> bool {
    let shared = if dir.is_horizontal() {
        from.bottom().min(to.bottom()) - from.y.max(to.y)
    } else {
        from.right().min(to.right()) - from.x.max(to.x)
    };
    shared > 1.0
}

impl LayoutEngine for DwindleLayout {
    fn name(&self) -> &'static str {
        "dwindle"
    }

    fn arrange(
        &mut self,
        workspace: &Workspace,
        area: Rect,
        spacing: Spacing,
        containers: &mut BTreeMap<NodeId, Container>,
    ) {
        if let Some(root) = containers.get_mut(&workspace.root) {
            root.rect = area;
        }
        let mut leaves = Vec::new();
        collect_leaves(workspace.root, containers, &mut leaves);
        let nodes: Vec<(WindowId, NodeId)> = leaves
            .iter()
            .filter_map(|n| Some((containers.get(n)?.as_leaf()?.window, *n)))
            .collect();
        let turned = along_longer_side(self.area) != along_longer_side(area);
        self.area = area;
        self.gap = spacing.inner_gap;
        if turned && let Some(root) = &mut self.root {
            root.turn(area, self.gap);
        }
        self.reconcile(&nodes.iter().map(|(w, _)| *w).collect::<Vec<_>>());

        let mut places = Vec::new();
        if let Some(root) = &self.root {
            root.places(area, self.gap, &mut places);
        }
        let places: BTreeMap<WindowId, Rect> = places.into_iter().collect();
        for (window, node) in nodes {
            if let (Some(rect), Some(c)) = (places.get(&window), containers.get_mut(&node)) {
                c.rect = *rect;
            }
        }
    }

    fn focus(&self, view: &EngineView<'_>, from: NodeId, dir: Direction) -> FocusStep {
        view.window_of(from)
            .and_then(|w| self.neighbour(w, dir))
            .and_then(|w| view.node_of(w))
            .map_or(FocusStep::Edge, FocusStep::To)
    }

    /// The window trades places with the one that `focus` would go to.
    fn move_window(&mut self, view: &EngineView<'_>, id: NodeId, dir: Direction) -> MoveStep {
        let window = view.window_of(id);
        match window.and_then(|w| Some((w, self.neighbour(w, dir)?))) {
            Some((window, other)) => {
                self.swap(window, other);
                MoveStep::Moved
            }
            None => MoveStep::Edge,
        }
    }

    fn place_window(
        &mut self,
        view: &EngineView<'_>,
        id: NodeId,
        next_to: NodeId,
        side: Direction,
    ) -> bool {
        let (Some(window), Some(fixed)) = (view.window_of(id), view.window_of(next_to)) else {
            return false;
        };
        if window == fixed || self.path_to(fixed).is_none() {
            return false;
        }
        self.remove(window);
        if let Some(path) = self.path_to(fixed) {
            self.split(&path, window, Some(side));
        }
        true
    }

    /// It takes half of the whole place, on the side that it came in at.
    fn enter(&mut self, view: &EngineView<'_>, id: NodeId, dir: Direction) {
        let new = view.window_of(id).filter(|w| self.path_to(*w).is_none());
        if let Some(window) = new {
            self.split(&[], window, Some(dir.opposite()));
        }
    }

    fn swap_windows(&mut self, view: &EngineView<'_>, a: NodeId, b: NodeId) -> bool {
        match (view.window_of(a), view.window_of(b)) {
            (Some(a), Some(b)) => self.swap(a, b),
            _ => false,
        }
    }

    /// Whether the two are the halves of one split, with `id` at that side.
    fn is_beside(
        &self,
        view: &EngineView<'_>,
        id: NodeId,
        next_to: NodeId,
        side: Direction,
    ) -> bool {
        let (Some(window), Some(fixed)) = (view.window_of(id), view.window_of(next_to)) else {
            return false;
        };
        let (Some(root), Some(path)) = (&self.root, self.path_to(window)) else {
            return false;
        };
        let Some((&half, parent)) = path.split_last() else {
            return false;
        };
        matches!(root.at(parent), Tile::Split(split, halves)
            if split.is_along(side)
                && half == usize::from(side.is_forward())
                && halves[1 - half] == Tile::Window(fixed))
    }

    /// Moves the edge of the nearest split along that axis.
    fn resize(
        &mut self,
        view: &EngineView<'_>,
        id: NodeId,
        edge: ResizeEdge,
        ppt: f32,
    ) -> ResizeStep {
        const NO_ROOM: ResizeStep = ResizeStep::Refused("Cannot resize any further");
        let (orientation, half) = match edge {
            ResizeEdge::Width => (SplitOrientation::Horizontal, None),
            ResizeEdge::Left => (SplitOrientation::Horizontal, Some(1)),
            ResizeEdge::Right => (SplitOrientation::Horizontal, Some(0)),
            ResizeEdge::Height => (SplitOrientation::Vertical, None),
            ResizeEdge::Up => (SplitOrientation::Vertical, Some(1)),
            ResizeEdge::Down => (SplitOrientation::Vertical, Some(0)),
        };
        let Some(path) = view.window_of(id).and_then(|w| self.path_to(w)) else {
            return ResizeStep::Refused("The window is not tiled here");
        };
        let (area, gap) = (self.area, self.gap);
        let Some(root) = &mut self.root else {
            return NO_ROOM;
        };
        let Some(depth) = (0..path.len()).rev().find(|&depth| {
            half.is_none_or(|half| path[depth] == half)
                && matches!(root.at(&path[..depth]), Tile::Split(s, _) if s.orientation == orientation)
        }) else {
            return NO_ROOM;
        };
        let place = root.rect_at(&path[..depth], area, gap);
        let (whole, length) = match orientation {
            SplitOrientation::Horizontal => (area.w, place.w),
            SplitOrientation::Vertical => (area.h, place.h),
        };
        let usable = usable(length, gap);
        let Tile::Split(split, halves) = root.at_mut(&path[..depth]) else {
            return NO_ROOM;
        };
        let [first, second] = halves
            .each_ref()
            .map(|half| half.min_length(orientation, gap) / usable);
        // Not so either when there is no length to share: these are infinite then.
        let has_room = first + second <= 1.0;
        if !has_room {
            return NO_ROOM;
        }
        let sign = if path[depth] == 0 { 1.0 } else { -1.0 };
        let wanted = split.ratio + sign * ppt / 100.0 * whole / usable;
        // With no room to spare, rounding can put the upper limit just below the lower one.
        let ratio = wanted.clamp(first, (1.0 - second).max(first));
        // The limit may lie the other way, when a window is smaller than the least already.
        if (ratio - split.ratio) * sign * ppt.signum() < 1e-5 {
            return NO_ROOM;
        }
        split.ratio = ratio;
        ResizeStep::Done
    }

    fn seams(&self, view: &EngineView<'_>) -> Vec<Seam> {
        let mut found = Vec::new();
        if let Some(root) = &self.root {
            root.seams(self.area, self.gap, &mut found);
        }
        let seam = |(window, upright, rect, ratio): (WindowId, bool, Rect, f32)| {
            Some(Seam {
                before: view.node_of(window)?,
                upright,
                rect,
                shares: [ratio, 1.0 - ratio],
            })
        };
        found.into_iter().filter_map(seam).collect()
    }

    fn even_seam(&mut self, view: &EngineView<'_>, before: NodeId, upright: bool) {
        let seam = self
            .seams(view)
            .into_iter()
            .find(|s| s.before == before && s.upright == upright);
        let Some(seam) = seam else { return };
        let (edge, length, whole) = if upright {
            (ResizeEdge::Right, self.area.w, seam.rect.w)
        } else {
            (ResizeEdge::Down, self.area.h, seam.rect.h)
        };
        // `resize` keeps every window at its least size.
        let path = view.window_of(before).and_then(|w| self.path_to(w));
        let Some(path) = path else { return };
        let half = |d: &usize| {
            path[*d] == 0
                && self.root.as_ref().is_some_and(|root| {
                    matches!(root.at(&path[..*d]), Tile::Split(s, _)
                        if (s.orientation == SplitOrientation::Horizontal) == upright)
                })
        };
        let Some(depth) = (0..path.len()).rev().find(half) else {
            return;
        };
        let place = self.rect_at(&path[..depth]);
        let shared = usable(if upright { place.w } else { place.h }, whole);
        let ppt = (0.5 - seam.shares[0]) * shared / length.max(1.0) * 100.0;
        self.resize(view, before, edge, ppt);
    }

    fn focus_changed(&mut self, view: &EngineView<'_>, focused: NodeId) {
        let Some(window) = view.window_of(focused) else {
            return;
        };
        // Before the first arrange there are no sides to compare; that takes it in.
        if self.path_to(window).is_none() && !self.area.is_empty() {
            self.insert(window, self.focus);
        }
        self.focus = Some(window);
        let path = self.path_to(window).unwrap_or_default();
        let mut tile = self.root.as_mut();
        for half in path {
            let Some(Tile::Split(split, halves)) = tile else {
                return;
            };
            split.recent = half as u8;
            tile = Some(&mut halves[half]);
        }
    }

    fn command(
        &mut self,
        view: &EngineView<'_>,
        cmd: &EngineCommand,
    ) -> Result<EngineOutcome, String> {
        let focused = || {
            view.focused
                .and_then(|n| view.window_of(n))
                .ok_or("The focused window is not tiled here")
        };
        const ALONE: &str = "The window is not beside another one";
        match *cmd {
            EngineCommand::ToggleSplit => {
                let (split, _) = self.split_of(focused()?).ok_or(ALONE)?;
                split.orientation = match split.orientation {
                    SplitOrientation::Horizontal => SplitOrientation::Vertical,
                    SplitOrientation::Vertical => SplitOrientation::Horizontal,
                };
                split.by_hand = true;
            }
            EngineCommand::SwapSplit => {
                let (split, halves) = self.split_of(focused()?).ok_or(ALONE)?;
                halves.swap(0, 1);
                split.recent = 1 - split.recent;
            }
            EngineCommand::Balance => {
                if let Some(root) = &mut self.root {
                    root.balance();
                }
            }
            EngineCommand::Preselect(side) => {
                let window = focused()?;
                self.preselect = side.map(|side| (window, side));
                return Ok(EngineOutcome {
                    side_chosen: true,
                    ..EngineOutcome::default()
                });
            }
            _ => return Err(format!("The {} layout has no such command", self.name())),
        }
        Ok(EngineOutcome::relayout())
    }

    fn opens_at(&self, window: WindowId) -> Option<Direction> {
        self.preselect
            .filter(|(of, _)| *of == window)
            .map(|(_, side)| side)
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
        let mut d = DwindleLayout {
            area: AREA,
            ..DwindleLayout::default()
        };
        d.reconcile(&(1..=windows).map(WindowId).collect::<Vec<_>>());
        d
    }

    fn places(d: &DwindleLayout) -> Vec<(u64, Rect)> {
        let mut out = Vec::new();
        if let Some(root) = &d.root {
            root.places(d.area, d.gap, &mut out);
        }
        out.into_iter().map(|(w, r)| (w.0, r)).collect()
    }

    #[test]
    fn halves_fill_their_place_around_the_gap() {
        let mut d = desk(3);
        d.gap = 10.0;
        assert_eq!(
            places(&d),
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
