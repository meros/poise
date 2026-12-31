//! Contract 2, between a window manager and a look. See `docs/internals/ENGINE_AND_SHELL.md`.
//!
//! A [`Desktop`] says which windows exist where, how they are grouped and what their frames say.
//! It is state only, never "what just happened": a look compares it with what it drew last. It is
//! not neutral: it describes desktops with framed windows in movable spaces. The engine never
//! sees it, only the [`Plan`](poise_shell::Plan) that [`Desktop::plan`] derives from it.

mod camera;
mod frame;
mod hit;
mod look;
mod over_panels;

use poise_math::{Point, Rect};
use poise_shell::{Edges, Focus, Plan, WindowPlan};
use poise_types::{OutputId, WindowId, define_id};

pub use camera::Camera;
pub use frame::{
    Badge, Frame, FrameKind, FrameMetrics, GroupInsets, Insets, LookMetrics, StyleOverrides,
};
pub use hit::{
    Part, PartKind, PartSet, ResizeEdge, frame_tag, slot_of_tag, slot_tag, window_of_frame,
};
pub use look::{Look, Panels, PartAt, PickMark, PutAwayMarks, Surroundings};
pub use over_panels::OverPanels;

define_id!(SpaceId, "space");
define_id!(GroupId, "group");

/// Opacity up to which a space counts as not on screen.
const INVISIBLE: f32 = 0.001;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Desktop {
    /// Also the ones that are not on screen.
    pub spaces: Vec<Space>,
    /// Every open window and every group, also hidden ones, bottom to top.
    pub items: Vec<Item>,
    /// Who should get the keys.
    pub focus: Focus,
    /// Shapes that show what will happen while something is held, such as where a dragged
    /// window snaps to when it is let go. They are not windows: nothing in them takes focus or
    /// clicks. Bottom to top, above the items of their space.
    pub previews: Vec<Preview>,
    /// A whole container the user has selected (`focus parent`), when it holds more than one
    /// window. Its windows are [`Placement::in_focus`] too.
    pub selection: Option<Selection>,
    /// The resize that runs, or the last one a key made.
    pub resize: Option<Resize>,
    /// The edges between tiles that the pointer is on or holds.
    pub seams: Option<Seams>,
    /// The outputs that show all their workspaces as pictures.
    pub overviews: Vec<Overview>,
    /// Which arrangement shows the spaces: `0` for that of the WM, else one opening of an
    /// overview, a switcher or a swipe. Within one, a space beside the screen has its place there.
    /// In the next one it has none, and comes in from [`Space::enter_from`].
    pub arrangement: u64,
}

/// An output seen from further away: each of its workspaces is a picture ([`Space::picture`]) in
/// a grid. The wallpaper, what lies on it and the panels stay as they are.
#[derive(Debug, Clone, PartialEq)]
pub struct Overview {
    pub output: OutputId,
    /// Where the output is.
    pub rect: Rect,
    /// How [`Self::labels`] and [`Self::mark`] are shown: at rest when the overview is open, and
    /// moving with the pictures until then. It scales around the middle of `rect`, and its
    /// opacity is how far the overview is open.
    pub view: View,
    /// The view to start from when the overview was not drawn last time.
    pub enter_from: View,
    pub labels: Vec<PictureLabel>,
    /// The last place, the only one for an empty workspace, whether that is there already or not:
    /// nothing but its edge and a plus.
    pub new_place: Option<Rect>,
    /// Pictures that need a line around them to be seen: those without a window, and the one that
    /// something is carried over.
    pub outlines: Vec<(SpaceId, Rect)>,
    /// The picked one of the windows, the title of one that is behind another tab, or a whole
    /// empty picture.
    pub mark: Option<Rect>,
    /// It is on the same as before: when its place is another one, that moved, and the user did not
    /// pick something else.
    pub mark_stays: bool,
    /// Below the marked one of the windows that are put away: what it is called, and what can be
    /// done with it.
    pub plate: Option<WindowPlate>,
    /// Those of them that ask for attention.
    pub asking: Vec<Rect>,
    /// What the user typed to find a window. `None` until they do. A shared picture has neither the
    /// field nor the mark while there is one.
    pub search: Option<SearchField>,
    /// What the found windows are called, on their pictures.
    pub names: Vec<MatchName>,
}

/// The title of a window that was found, on a plate on its picture. No two of them overlap.
#[derive(Debug, Clone, PartialEq)]
pub struct MatchName {
    pub window: WindowId,
    pub rect: Rect,
    /// Where the title stands. It is cut there.
    pub title_at: Rect,
    pub title: String,
}

/// The name of a window, and words that can be clicked.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowPlate {
    pub rect: Rect,
    /// Where the title stands. It is cut there.
    pub title_at: Rect,
    pub title: String,
    pub window: WindowId,
    pub words: Vec<PlateWord>,
}

/// A button with a word on it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlateWord {
    pub rect: Rect,
    pub text: &'static str,
    /// The pointer is on it.
    pub hover: bool,
}

/// Where the words of a label stand in its rectangle.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Align {
    #[default]
    Start,
    Middle,
    End,
}

/// What was typed in the overview.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchField {
    pub rect: Rect,
    pub text: String,
    /// How many windows that finds.
    pub note: String,
}

/// What stands below a picture.
#[derive(Debug, Clone, PartialEq)]
pub struct PictureLabel {
    /// `None`: below [`Overview::new_place`].
    pub space: Option<SpaceId>,
    pub rect: Rect,
    /// The key that goes there.
    pub key: Option<String>,
    pub name: String,
    /// The title of the picked window, or how many windows there are.
    pub note: String,
    /// The window that `note` is the title of.
    pub note_names: Option<WindowId>,
    /// The user is there without the overview.
    pub current: bool,
    pub align: Align,
    /// It names the workspaces of the switcher, which has a style of its own.
    pub in_row: bool,
    /// The sign of a pin stands after the words.
    pub pinned: bool,
}

/// A selected container.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Selection {
    /// The space it is in, as for a window.
    pub space: Option<SpaceId>,
    pub rect: Rect,
}

/// What is being resized, and by which edges.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Resize {
    /// The space it is in, as for a window.
    pub space: Option<SpaceId>,
    /// The window or the container whose edges move.
    pub rect: Rect,
    pub edges: Edges,
    /// The room between those edges and what is on the other side of them.
    pub gap: f32,
    /// The part of its container it takes along the moved axis, from 0 to 1. `None` for what
    /// floats.
    pub share: Option<f32>,
    /// The pointer holds the edges now.
    pub held: bool,
    /// Another number after each step a key makes, so that a look can tell a new one.
    pub serial: u64,
}

/// The edges between tiles that the pointer is on, or holds and moves.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Seams {
    pub space: SpaceId,
    /// One that runs from top to bottom.
    pub upright: Option<SeamMark>,
    /// One that runs from side to side.
    pub level: Option<SeamMark>,
    /// Where the pointer is.
    pub at: Point,
    pub held: bool,
}

/// The gap between two tiles that share a length.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SeamMark {
    pub rect: Rect,
    /// How much each side has of what they are parts of, from 0 to 1: left and right of it, or
    /// above and below.
    pub shares: [f32; 2],
}

/// One side of a rectangle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
    Top,
    Bottom,
}

/// The side of a window that the next one opens at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpensAt {
    pub side: Side,
    /// Another number each time the user chooses the side, so that a look can tell when to show it.
    pub serial: u64,
}

/// A shape the look draws to show what will happen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Preview {
    /// The space it is in, as for a window.
    pub space: Option<SpaceId>,
    pub rect: Rect,
    pub kind: PreviewKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewKind {
    /// Where a dragged floating window goes when it is let go at an edge or a corner.
    Snap,
    /// The place that a carried tile left, and has again when the drag is given up. Below the
    /// windows of its space.
    Well,
    /// Where a carried tile goes when it is let go now.
    Drop,
    /// Its title there, among those of the tabs or the stacked windows it goes to.
    DropTitle,
}

/// A plane that windows live on and move with, such as a workspace.
#[derive(Debug, Clone, PartialEq)]
pub struct Space {
    pub id: SpaceId,
    /// `None`: it is on no output and never drawn.
    pub output: Option<OutputId>,
    /// What is in the space is not drawn outside of this, after `view` is applied. All outputs
    /// while the space is at rest, so that a window can lie across two of them.
    pub clip: Rect,
    /// The point that `view.scale` scales around.
    pub pivot: Point,
    pub view: View,
    /// Where a space that was out of sight comes in from. Start here when it is drawn now, and
    /// nothing of it was seen last time or another [`Desktop::arrangement`] showed it.
    pub enter_from: Option<View>,
    /// The space is shown as a picture of its output, moved and scaled as a whole by
    /// [`Self::view`]: the windows alone. Nothing outside of this rectangle, in the space's own
    /// coordinates, is drawn.
    pub picture: Option<Rect>,
}

/// How something is shown compared with where it is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct View {
    pub offset: Point,
    pub scale: f32,
    /// `0`: not on screen.
    pub opacity: f32,
    /// How a change of this view should feel.
    pub motion: Motion,
}

impl View {
    pub const REST: Self = Self {
        offset: Point::ZERO,
        scale: 1.0,
        opacity: 1.0,
        motion: Motion::Jump,
    };
    pub const HIDDEN: Self = Self {
        opacity: 0.0,
        ..Self::REST
    };

    #[must_use]
    pub fn is_visible(&self) -> bool {
        self.opacity > INVISIBLE
    }

    /// The same place, whatever the motion.
    #[must_use]
    pub fn same_place(&self, other: &Self) -> bool {
        self.offset == other.offset && self.scale == other.scale && self.opacity == other.opacity
    }
}

/// Why something moves. The look picks the curve. Nobody here handles a velocity: the scene
/// measures it while something follows, and what settles next starts with it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Motion {
    /// Held by a finger or the pointer.
    Follow,
    /// Finds its place.
    Settle,
    /// The same, after a resize key: there in about a frame.
    SettleFast,
    /// No motion.
    #[default]
    Jump,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    Window(Placement),
    Group(Group),
}

impl Item {
    #[must_use]
    pub const fn key(&self) -> ItemKey {
        match self {
            Self::Window(p) => ItemKey::Window(p.window),
            Self::Group(g) => ItemKey::Group(g.id),
        }
    }

    #[must_use]
    pub const fn space(&self) -> Option<SpaceId> {
        match self {
            Self::Window(p) => p.space,
            Self::Group(g) => g.space,
        }
    }

    #[must_use]
    pub const fn shown(&self) -> Shown {
        match self {
            Self::Window(p) => p.shown,
            Self::Group(g) => g.shown,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ItemKey {
    Window(WindowId),
    /// A group, or in a [`Slot`] any container of the WM, such as a split inside of a tab.
    Group(GroupId),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Placement {
    pub window: WindowId,
    /// `None`: on no space, as in the scratchpad.
    pub space: Option<SpaceId>,
    /// The group that has this window as a slot, also when the slots are not shown.
    pub group: Option<GroupId>,
    pub outer: Rect,
    /// Where the client draws: `outer` without the frame. Not rounded; `plan.size` is.
    pub content: Rect,
    pub shown: Shown,
    /// It, or a container around it, is fullscreen.
    pub in_fullscreen: bool,
    /// An overview moves single windows with this.
    pub view: Option<View>,
    /// How large the layout shows it: below 1 it is zoomed out. `outer` is larger than its place
    /// then, around the same center, and `view.scale` has this in it. See [`Self::place`].
    pub zoom: f32,
    /// The pointer carries this tile as a small copy, and has it by this point of `outer`: `view`
    /// scales around it instead of around the center, and moves it to the pointer. Its offset
    /// follows; the scale it gets, it gets with `Settle`.
    pub carried: Option<Point>,
    /// How a change of `outer` should feel.
    pub motion: Motion,
    /// The window, or a container around it, is what the user has selected. With a whole
    /// container selected this holds for all of its windows and `plan.states.activated` for none.
    pub in_focus: bool,
    /// Not in focus, but what its container focuses next: the last one used there (sway's
    /// `focused_inactive_child`).
    pub focused_inactive: bool,
    /// What gets the focus when the user goes back to its output, while the focus is on another
    /// output. At most one window of each output.
    pub resting_focus: bool,
    /// Where the next window opens, while this one has the focus and is alone in its split.
    pub opens_at: Option<OpensAt>,
    /// It follows the user from workspace to workspace.
    pub sticky: bool,
    /// It is shown from the scratchpad, or parked there.
    pub scratchpad: bool,
    /// Asks for attention.
    pub urgent: bool,
    /// The window, or a container around it, is what the user moved last. It is drawn above the
    /// other tiles, so that it never slides under a window it passes on its way.
    pub lifted: bool,
    /// It is `lifted`, and the user's move is the last change of the layout: what moves it now is
    /// that, and not a window that came or went beside it.
    pub passing: bool,
    pub plan: WindowPlan,
    pub frame: Frame,
}

impl Placement {
    /// The place in the layout that it fills.
    #[must_use]
    pub fn place(&self) -> Rect {
        self.outer.scaled(self.zoom)
    }
}

/// Whether something would be drawn if its space were on screen.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Shown {
    #[default]
    Normal,
    Minimised,
    /// Behind another tab or in the scratchpad.
    Hidden,
    /// Only something fullscreen is in front of it. It takes no input and is not drawn at rest,
    /// but a look draws it as long as what covers it is on its way there.
    Covered,
}

/// Windows, or containers of them, that share a place and one set of titles.
#[derive(Debug, Clone, PartialEq)]
pub struct Group {
    pub id: GroupId,
    pub space: Option<SpaceId>,
    pub outer: Rect,
    /// `outer` without the slots.
    pub body: Rect,
    pub shown: Shown,
    /// It, or a container around it, is fullscreen.
    pub in_fullscreen: bool,
    /// How a change of `outer` should feel.
    pub motion: Motion,
    pub frame: Frame,
    pub kind: GroupKind,
    /// Empty when the group shows no titles.
    pub slots: Vec<Slot>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum GroupKind {
    /// Titles side by side.
    Tabs,
    /// Titles below each other.
    Stack,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Slot {
    pub item: ItemKey,
    /// The window that the slot stands for: itself, or what was last used inside of it.
    pub window: Option<WindowId>,
    pub rect: Rect,
    pub label: String,
    /// Whose title the label has: of the several of a split, the most private one.
    pub names: Option<WindowId>,
    /// The one that shows its content.
    pub active: bool,
    pub focused: bool,
    pub urgent: bool,
    /// Those of `window`.
    pub style: StyleOverrides,
}

impl Desktop {
    /// What to tell the clients and the keyboard. The only way from a `Desktop` to a `Plan`.
    #[must_use]
    pub fn plan(&self) -> Plan {
        Plan {
            windows: self.placements().map(|p| (p.window, p.plan)).collect(),
            focus: self.focus,
            ..Plan::default()
        }
    }

    /// The windows, bottom to top.
    pub fn placements(&self) -> impl Iterator<Item = &Placement> {
        self.items.iter().filter_map(|item| match item {
            Item::Window(p) => Some(p),
            Item::Group(_) => None,
        })
    }

    /// The groups, bottom to top.
    pub fn groups(&self) -> impl Iterator<Item = &Group> {
        self.items.iter().filter_map(|item| match item {
            Item::Group(g) => Some(g),
            Item::Window(_) => None,
        })
    }

    #[must_use]
    pub fn space(&self, id: SpaceId) -> Option<&Space> {
        self.spaces.iter().find(|s| s.id == id)
    }

    #[must_use]
    pub fn placement(&self, window: WindowId) -> Option<&Placement> {
        self.placements().find(|p| p.window == window)
    }

    /// Whether `item` is on screen: shown, in a space that is.
    #[must_use]
    pub fn is_visible(&self, item: &Item) -> bool {
        let own_view = match item {
            Item::Window(p) => p.view,
            Item::Group(_) => None,
        };
        item.shown() == Shown::Normal
            && own_view.is_none_or(|v| v.is_visible())
            && item
                .space()
                .is_none_or(|id| self.space(id).is_some_and(|s| s.view.is_visible()))
    }
}
