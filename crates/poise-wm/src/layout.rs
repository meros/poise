//! What a layout is: a pure function from its state and a [`View`] to a place for each tile, and
//! one way to change that state.
//!
//! These layouts keep the tiles in one order of their own (`flat`). sway's manual tree is none of
//! them: `crate::arrangement` asks the one or the other. What every flat layout answers the same way
//! (what lies beside a window, where the focus enters, which side of a tile the pointer means) is in
//! `questions`, worked out from [`Placed`].
//!
//! Nothing here knows a screen, the overview, containers or an animation;
//! `dev/check-crate-deps.py` checks what these files use.

use poise_math::Rect;
use serde::{Deserialize, Serialize};

use crate::command::{Direction, ResizeEdge};
use crate::id::WindowId;

mod dwindle;
mod master_stack;
pub(crate) mod questions;
mod scrolling;
mod words;

pub use dwindle::DwindleLayout;
pub use master_stack::MasterStackLayout;
pub use scrolling::{Column, ColumnWidth, ScrollingLayout};
pub use words::{Adjust, EngineCommand, ScrollCommand, WidthChange, ZoomChange};

/// The layouts a workspace can have.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LayoutEngineKind {
    /// sway's tree of splits, tabs and stacks.
    #[default]
    ManualTree,
    /// The first windows in one column, the rest stacked in another (dwm, xmonad).
    MasterStack,
    /// Columns on a strip wider than the output, and a viewport onto it (niri, PaperWM).
    Scrolling,
    /// Each new window takes half of the focused one (Hyprland, bspwm).
    Dwindle,
}

/// Every layout, for the tests that hold for all of them.
pub const ALL_LAYOUTS: [LayoutEngineKind; 4] = [
    LayoutEngineKind::ManualTree,
    LayoutEngineKind::MasterStack,
    LayoutEngineKind::Scrolling,
    LayoutEngineKind::Dwindle,
];

impl LayoutEngineKind {
    /// The words for it after `poise_engine`, its name first.
    #[must_use]
    pub const fn words(self) -> &'static [&'static str] {
        match self {
            Self::ManualTree => &["manual", "manual-tree"],
            Self::MasterStack => &["master-stack", "master"],
            Self::Scrolling => &["scrolling", "scroll", "strip"],
            Self::Dwindle => &["dwindle", "bsp"],
        }
    }

    #[must_use]
    pub const fn name(self) -> &'static str {
        self.words()[0]
    }
}

/// Every side of a tile, in the order that a point in its corner chooses.
pub(crate) const SIDES: [Direction; 4] = [
    Direction::Up,
    Direction::Left,
    Direction::Right,
    Direction::Down,
];

/// A tiled window, as a layout sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tile {
    pub window: WindowId,
    /// The larger, the later it had the focus.
    pub used: u64,
}

/// All that a layout sees of its workspace.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct View {
    /// The tiled windows, in the order of the workspace's tree.
    pub tiles: Vec<Tile>,
    /// The tile that has the focus now, if one does. Only for words about "the focused window".
    pub focused: Option<WindowId>,
    pub area: Rect,
    pub gap: f32,
    /// The pointer holds an edge: nothing scrolls.
    pub pinned: bool,
}

impl View {
    /// The one of `among` that had the focus last; of those that never had it, the oldest.
    #[must_use]
    pub fn last_used(&self, among: impl IntoIterator<Item = WindowId>) -> Option<WindowId> {
        let used = |w: WindowId| self.tiles.iter().find(|t| t.window == w).map(|t| t.used);
        among
            .into_iter()
            .filter_map(|w| Some((used(w)?, std::cmp::Reverse(w))))
            .max()
            .map(|(_, w)| w.0)
    }

    /// The focused tile, for a word that acts on it.
    fn focused(&self) -> Result<WindowId, String> {
        self.focused
            .ok_or_else(|| "The focused window is not tiled here".into())
    }
}

/// Where a tile is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TilePlace {
    pub window: WindowId,
    /// In layout coordinates: on a strip, those of the strip.
    pub rect: Rect,
    /// How large it is shown in there. Its app is told a size that is larger by `1 / zoom`.
    pub zoom: f32,
}

/// The gap between two neighbours that share a length, which [`Layout::resize`] moves by the right
/// or the lower edge of `before`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Edge {
    pub before: WindowId,
    /// It runs from top to bottom, and moves sideways.
    pub upright: bool,
    pub rect: Rect,
    /// How much each side has of what they are parts of.
    pub shares: [f32; 2],
}

/// Where the screen is on a strip.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Viewport {
    /// How far the content is scrolled to the left, in logical pixels.
    pub x: f32,
    /// How far it can be scrolled: 0 when the strip fits.
    pub max: f32,
    /// A key or a finger holds it: follow it 1:1, and settle when it is let go.
    pub held: bool,
}

/// What [`Layout::place`] says. It holds for the state and the [`View`] it was asked with.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Placed {
    /// In the order of [`Layout::order`].
    pub tiles: Vec<TilePlace>,
    /// `None`: it never scrolls.
    pub scroll: Option<Viewport>,
    pub edges: Vec<Edge>,
    /// The sides of a tile that a window can be dropped at.
    pub sides: &'static [Direction],
    /// The side of a window that the next one opens at, when the user chose one.
    pub opens: Option<(WindowId, Direction)>,
}

impl Placed {
    #[must_use]
    pub fn of(&self, window: WindowId) -> Option<&TilePlace> {
        self.tiles.iter().find(|t| t.window == window)
    }

    /// How far it is scrolled.
    #[must_use]
    pub fn scrolled(&self) -> f32 {
        self.scroll.map_or(0.0, |s| s.x)
    }
}

/// Where windows go.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Spot {
    /// Where a window opens: beside the tile that had the focus last.
    New,
    /// To this side of a tile.
    Beside(WindowId, Direction),
    /// In the place of this one, which gets theirs. Either may be on another workspace.
    Instead(WindowId),
    /// To the side that something comes in at that goes this way.
    Entering(Direction),
    /// One step this way: trade places with what is there.
    Toward(Direction),
}

/// What became of a change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Put {
    Done,
    /// It is so already; nothing changed.
    Same,
    /// There is nothing further that way in this workspace.
    Edge,
    /// Not possible, with the message for the user. Nothing changed.
    Refused(&'static str),
}

pub(crate) const NO_ROOM: Put = Put::Refused("Cannot resize any further");
const NOT_HERE: Put = Put::Refused("The window is not tiled here");
/// Windows of a group go as one only when nothing lies between them.
const APART: Put = Put::Refused("The windows of this group do not lie together in this layout");

/// What the WM does after a layout took a word.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Outcome {
    /// Sizes or order changed: lay the workspace out again.
    pub relayout: bool,
    /// Focus this window.
    pub focus: Option<WindowId>,
    /// The focused window traded places with this one.
    pub traded: Option<WindowId>,
    /// The user chose where the next window opens ([`Placed::opens`]).
    pub side_chosen: bool,
}

impl Outcome {
    const RELAYOUT: Self = Self {
        relayout: true,
        focus: None,
        traded: None,
        side_chosen: false,
    };
}

/// A layout with an order of its own. Its state is plain data in [`EngineState`], so undo and a live
/// switch carry it.
///
/// No method has a default: a new layout has to say each thing.
pub trait Layout {
    /// Where everything is.
    fn place(&self, v: &View) -> Placed;

    /// The windows it has, first to last: `focus next|prev`, and what another layout starts from.
    fn order(&self) -> Vec<WindowId>;

    /// Put `what` at a spot. They are here already, or come new; several go as one block.
    fn put(&mut self, v: &View, what: &[WindowId], to: Spot) -> Put;

    /// These went.
    fn remove(&mut self, v: &View, gone: &[WindowId]);

    /// Make `id` larger by `px` at that edge, or smaller.
    fn resize(&mut self, v: &View, id: WindowId, edge: ResizeEdge, px: f32) -> Put;

    /// Give both sides of that edge of `id` the same length.
    fn even(&mut self, v: &View, id: WindowId, edge: ResizeEdge) -> Put;

    /// The focus, the area, the gaps or the pin may have changed. Asked twice, the second one does
    /// nothing.
    fn settle(&mut self, v: &View);

    /// A word of its own.
    ///
    /// # Errors
    /// It has no such word, or that is not possible now.
    fn say(&mut self, v: &View, word: &EngineCommand) -> Result<Outcome, Unsaid>;
}

/// Why a layout did not do what it was told.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unsaid {
    /// The word is for another layout.
    NoSuchWord,
    /// Not possible now, with the message for the user.
    Because(String),
}

impl From<String> for Unsaid {
    fn from(why: String) -> Self {
        Self::Because(why)
    }
}

impl From<&str> for Unsaid {
    fn from(why: &str) -> Self {
        Self::Because(why.into())
    }
}

/// The state of every layout of one workspace. Each keeps its own, so switching to another one and
/// back finds things as they were.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EngineState {
    #[serde(skip_serializing_if = "MasterStackLayout::is_default")]
    pub master_stack: MasterStackLayout,
    #[serde(skip_serializing_if = "ScrollingLayout::is_default")]
    pub scrolling: ScrollingLayout,
    #[serde(skip_serializing_if = "DwindleLayout::is_default")]
    pub dwindle: DwindleLayout,
}

impl EngineState {
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// This is an earlier state: the finger or key that held a strip then does not hold it now.
    pub(crate) fn let_go(&mut self) {
        self.scrolling.held = false;
        self.scrolling.drag = None;
    }

    /// `None`: the manual tree, which has no state here.
    #[must_use]
    pub fn flat(&self, kind: LayoutEngineKind) -> Option<&dyn Layout> {
        match kind {
            LayoutEngineKind::ManualTree => None,
            LayoutEngineKind::MasterStack => Some(&self.master_stack),
            LayoutEngineKind::Scrolling => Some(&self.scrolling),
            LayoutEngineKind::Dwindle => Some(&self.dwindle),
        }
    }

    pub fn flat_mut(&mut self, kind: LayoutEngineKind) -> Option<&mut dyn Layout> {
        match kind {
            LayoutEngineKind::ManualTree => None,
            LayoutEngineKind::MasterStack => Some(&mut self.master_stack),
            LayoutEngineKind::Scrolling => Some(&mut self.scrolling),
            LayoutEngineKind::Dwindle => Some(&mut self.dwindle),
        }
    }
}
