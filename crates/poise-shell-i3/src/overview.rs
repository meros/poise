//! The overview ("Step back", docs/OVERVIEW.md): every workspace of an output, live, as a
//! picture in a grid on that output. No window is told.
//!
//! [`OverviewMode`] holds how far it is open (`progress`, 0 closed to 1 open), how that changes
//! ([`Motion::Follow`] while fingers hold it, [`Motion::Settle`] after), and what is marked.
//! [`OverviewMode::arrange`] makes the desktop that the look draws of that, the WM's desktop and the
//! world: one view for each space, from where the space was to its place in the grid ([`grid`]), and
//! what is written below the pictures. It changes nothing in the mode. What it returns,
//! [`Arranged`], is what is on the screen, and what the pointer and the keys find there. `content`,
//! `plan` and the desktop that the engine reads stay the WM's. The stage ([`crate::stage`]) calls
//! it, and is all that the rest of the shell knows.
//!
//! A swipe sets `progress` from the fingers' travel. On release it opens when it would land past
//! one half ([`Fingers::landing`]), so a short flick opens it and a slow, short drag does not.
//! The settle that follows starts at the speed of the fingers.
//!
//! Each output has one empty place, the last: the empty workspace that it shows ([`empty_on`]), or
//! else one that is not there yet. So the grid is the same from both. A window that the
//! pointer carries ([`crate::carry`]) hangs above all pictures, and [`Arranged::over`] says what it
//! is over; the WM knows what a drop there does.
//!
//! Typing finds windows by title and app. The others fade, and only the found ones can be marked,
//! also one behind another tab: by its title there.

//!
//! The windows that are put away, in the scratchpad, stand in rows of their own below the pictures of
//! the output with the focus ([`shelf`]). On the WM's desktop they are in no space. Here each
//! container of them gets one ([`put_away_space`]), and is seen in it as a workspace is in its
//! picture: so they are live, private where they are, and fly to and from the pictures. One that
//! shows from the scratchpad is in the picture of its workspace, and not here.

pub mod grid;
mod names;
mod shelf;

use std::collections::{BTreeMap, BTreeSet};

use poise_config::{InputAction, Keymap};
use poise_desktop::{
    Align, Camera, Desktop, Item, ItemKey, MatchName, Motion, Overview, PictureLabel, PlateWord,
    SearchField, Shown, Space, SpaceId, View, WindowPlate,
};
use poise_input::Modifiers;
use poise_math::{Point, Rect, Size};
use poise_scene::SceneGraph;
use poise_shell::World;
use poise_types::{OutputId, PartStyle, TextMeasure, WindowId};
use poise_wm::{
    Beyond, BoundWorkspace, Direction, NodeId, Over, TiledDrag, WmCommand, WmState, WorkspaceId,
};

use crate::fingers::{Ends, Fingers};
use crate::pointer::window_drawn_at;
use crate::stage::Place;
use grid::{Extent, Grid, between};
use names::Spot;
use shelf::Shelf;
pub(crate) use shelf::grip;

/// Finger travel, in logical pixels, from closed to open.
pub const SWIPE_DISTANCE: f32 = 300.0;

/// How much is left of a window that what was typed does not find, and of a whole picture with
/// nothing that it finds.
const FADED: f32 = 0.2;
/// The field with what was typed, at the top between the panels and the pictures.
const FIELD: (f32, f32) = (360.0, 28.0);
const FIELD_GAP: f32 = 6.0;
/// How far around a picture its windows' shadows are drawn: half of the gap to the next.
const PICTURE_EDGE: f32 = grid::GAP / 2.0;
/// The spaces of the containers that are put away. No workspace comes near this.
const PUT_AWAY: u64 = 1 << 62;
/// The line around all of them, while a drop there puts a window away.
const SHELF: SpaceId = SpaceId(PUT_AWAY);
/// On the plate of one of them: how wide its title gets, the height of a word, and the room at the
/// sides of one.
const TITLE_MOST: f32 = 260.0;
const WORD_HIGH: f32 = 24.0;
const WORD_PAD: f32 = 10.0;
const WORD_GAP: f32 = 8.0;

/// The space that shows the container `top`, which is put away.
const fn put_away_space(top: NodeId) -> SpaceId {
    SpaceId(PUT_AWAY | top.raw())
}

/// Whether `space` is one of those.
pub(crate) const fn is_put_away_space(space: SpaceId) -> bool {
    space.raw() >> 62 == 1
}

/// What the plate of a window that is put away can do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
    /// It becomes a tile where the user is, and leaves the scratchpad.
    Tile,
    Close,
}

impl Act {
    const ALL: [Self; 2] = [Self::Tile, Self::Close];

    pub(crate) const fn word(self) -> &'static str {
        match self {
            Self::Tile => "Tile",
            Self::Close => "Close",
        }
    }

    /// What does it to the container `top`.
    pub(crate) fn commands(self, top: NodeId) -> Vec<WmCommand> {
        match self {
            Self::Tile => vec![
                WmCommand::ToggleScratchpad.on_container(top),
                WmCommand::SetFloating(false).on_container(top),
            ],
            Self::Close => vec![WmCommand::KillFocused.on_container(top)],
        }
    }
}

/// How wide the words of a label are drawn.
#[derive(Clone, Copy)]
pub struct Texts<'a> {
    pub measure: &'a dyn TextMeasure,
    pub label: &'a PartStyle,
}

impl Texts<'_> {
    fn width(&self, text: &str, strong: bool) -> f32 {
        let font = if strong {
            self.label.strong_font()
        } else {
            self.label.plain_font()
        };
        (self.measure.text_width(text, &font, self.label.font_size) + 1.0).ceil()
    }
}

/// More is no search.
const TYPED_MAX: usize = 60;

/// What can be marked and gone to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Window(WindowId),
    /// A workspace with nothing on it.
    Workspace(WorkspaceId),
    /// The empty last place of an output that shows no empty workspace.
    NewWorkspace(OutputId),
}

impl Target {
    #[must_use]
    pub const fn window(self) -> Option<WindowId> {
        match self {
            Self::Window(w) => Some(w),
            Self::Workspace(_) | Self::NewWorkspace(_) => None,
        }
    }
}

/// A target in the open grid.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tile {
    pub target: Target,
    pub output: OutputId,
    /// Where it is on screen when the overview is open.
    pub rect: Rect,
}

/// The picture of a workspace.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Picture {
    pub workspace: WorkspaceId,
    /// Where it is when the overview is open.
    pub rect: Rect,
    /// Where it is now: how the workspace is seen, in the coordinates that it has on its screen.
    camera: Camera,
    /// All that it shows, in those. A strip is wider than the screen.
    whole: Rect,
    screen: Rect,
}

/// The empty last place of an output.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct NewPlace {
    pub output: OutputId,
    pub rect: Rect,
    /// How much smaller than a workspace it is.
    scale: f32,
    camera: Camera,
    screen: Rect,
}

/// A container that is put away, as it stands in its row.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct PutAway {
    pub top: NodeId,
    /// The window that was last used in it, which it is marked by.
    pub window: WindowId,
    pub rect: Rect,
}

/// Its plate as it is on the screen.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Plate {
    pub window: WindowId,
    rect: Rect,
    pub words: Vec<(Act, Rect)>,
}

/// The grid as it is on the screen: what the pointer and the keys find.
#[derive(Debug, Clone, Default)]
pub struct Arranged {
    /// Each grid as it was laid out, and the place that it opens from.
    grids: BTreeMap<OutputId, (Grid, usize)>,
    /// What can be marked, in reading order.
    pub tiles: Vec<Tile>,
    pub(crate) pictures: Vec<Picture>,
    pub(crate) new_places: Vec<NewPlace>,
    /// The containers that are put away, and where a drop puts a window away.
    pub(crate) put_away: Vec<PutAway>,
    pub(crate) band: Option<Rect>,
    /// The places of those that ask for attention.
    pub(crate) asking: Vec<Rect>,
    pub(crate) plate: Option<Plate>,
    /// What those that were found are called, on their pictures.
    pub(crate) names: Vec<MatchName>,
    /// Which place of the grid each workspace has.
    places: BTreeMap<OutputId, Places>,
    /// What is marked: another one when what was is gone.
    pub(crate) marked: Option<Target>,
    /// What the mark is drawn on. Not on a window while one is carried.
    mark_drawn: Option<Target>,
}

impl Arranged {
    fn tile(&self, target: Option<Target>) -> Option<&Tile> {
        self.tiles.iter().find(|t| Some(t.target) == target)
    }

    /// What the pointer is over at `at`, for something that it carries.
    #[must_use]
    pub fn over(&self, at: Point) -> Over {
        let in_picture = |p: &Picture| {
            let point = p.camera.to_canvas(at);
            (p.screen.contains(at) && p.whole.contains(point))
                .then_some(Over::Workspace(p.workspace, point))
        };
        let in_new_place = |p: &NewPlace| {
            (p.screen.contains(at) && p.rect.contains(p.camera.to_canvas(at)))
                .then_some(Over::NewWorkspace(p.output))
        };
        (self.pictures.iter().find_map(in_picture))
            .or_else(|| self.new_places.iter().find_map(in_new_place))
            .or_else(|| (self.band?.contains(at)).then_some(Over::PutAway))
            .unwrap_or(Over::Nothing)
    }

    /// The one of those that are put away at `at`.
    pub(crate) fn put_away_at(&self, at: Point) -> Option<PutAway> {
        self.put_away.iter().copied().find(|p| p.rect.contains(at))
    }

    /// The plate at `at`: whose it is, and which word that is on.
    pub(crate) fn plate_at(&self, at: Point) -> Option<(WindowId, Option<Act>)> {
        let plate = self.plate.as_ref().filter(|p| p.rect.contains(at))?;
        let word = plate.words.iter().find(|(_, rect)| rect.contains(at));
        Some((plate.window, word.map(|(act, _)| *act)))
    }

    /// How large a window that the pointer carries is there: as in the picture below it, or else as
    /// in most of them on that output.
    #[must_use]
    pub fn scale_under(&self, drag: &TiledDrag) -> Option<f32> {
        if let Some(Over::Workspace(ws, _)) = drag.over()
            && let Some(p) = self.pictures.iter().find(|p| p.workspace == ws)
        {
            return Some(p.camera.scale);
        }
        let there = |p: &&NewPlace| Some(p.output) == drag.output();
        let place = (self.new_places.iter().find(there)).or(self.new_places.first())?;
        Some(place.scale * place.camera.scale)
    }
}

/// What a key or a click did with the overview.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Answer {
    /// It stays, and nobody else gets the key.
    Taken,
    /// It stays, and the user's binding does this.
    Bound(InputAction),
    /// It closes, and the user goes there. `None`: where they are.
    Leave(Option<Target>),
}

/// The overview as a mode: how far it is open, what is marked, and the grid as last drawn.
#[derive(Debug, Clone)]
pub struct OverviewMode {
    /// 0 closed, 1 open. While held, where the fingers have it; after, where it settles to.
    pub progress: f32,
    /// `Follow` while the fingers hold it, `Settle` when it finds its place.
    pub motion: Motion,
    held: Option<Fingers>,
    /// Under the pointer, chosen with the arrows, or what had the focus when it opened.
    pub marked: Option<Target>,
    /// As it is on the screen.
    pub arranged: Arranged,
    /// It closed, and everything is on its way back.
    closing: bool,
    /// The key and the name of the workspace that is or would be there.
    pub(crate) new_names: Vec<(OutputId, Option<String>, String)>,
    /// The keys that go to a workspace, read when it opens.
    keys: Option<Keys>,
    /// The window that had the focus when it was last arranged: the mark goes along with it.
    focused: Option<Option<WindowId>>,
    /// A key moves this one: it keeps the mark, also when the focus stays behind.
    moving: Option<WindowId>,
    /// What stands below the pictures, and how many times that has changed.
    pub(crate) labels: Vec<Words>,
    label_changes: u64,
    /// The key that shows what is put away, and how many windows that is.
    pub(crate) put_away: (Option<String>, String),
    /// The word on the plate that the pointer is on.
    pointed: Option<Act>,
    /// What the user typed, and the windows that finds. `None` when nothing was typed.
    pub(crate) typed: String,
    found: Option<BTreeSet<WindowId>>,
}

/// The keys of the user that a label names.
#[derive(Debug, Clone)]
struct Keys {
    workspaces: Vec<(BoundWorkspace, String)>,
    scratchpad: Option<String>,
}

/// The places of the grid of one output.
#[derive(Debug, Clone)]
struct Places {
    /// The workspaces by place: those with windows as in the bar, and in the last place the empty
    /// one, if there is one. While the overview closes, one that is gone keeps its place, and one
    /// that is new gets the last.
    order: Vec<WorkspaceId>,
    /// How many places there are, with the empty last one.
    count: usize,
}

impl Places {
    /// The places for the workspaces `here`, of which `empty` is the empty one.
    fn new(here: &[WorkspaceId], empty: Option<WorkspaceId>) -> Self {
        let mut order = here.to_vec();
        order.retain(|ws| Some(*ws) != empty);
        let count = order.len() + 1;
        order.extend(empty);
        Self { order, count }
    }

    /// The same places for `now`, the workspaces there are now: a new one takes the empty last
    /// place, also from an empty one that is gone. `None` when there is no room for all.
    fn kept(mut self, now: &[WorkspaceId]) -> Option<Self> {
        for ws in now {
            if !self.order.contains(ws) {
                let full = self.order.len() == self.count;
                if full && self.order.last().is_some_and(|last| !now.contains(last)) {
                    self.order.pop();
                }
                self.order.push(*ws);
            }
        }
        (self.order.len() <= self.count).then_some(self)
    }
}

/// What stands below the picture of a workspace.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Words {
    workspace: WorkspaceId,
    pub key: Option<String>,
    pub name: String,
    pub note: String,
    /// The window that `note` is the title of.
    pub note_names: Option<WindowId>,
}

impl Default for OverviewMode {
    /// Opened by a key: settles open.
    fn default() -> Self {
        Self {
            progress: 1.0,
            motion: Motion::Settle,
            held: None,
            marked: None,
            arranged: Arranged::default(),
            closing: false,
            new_names: Vec::new(),
            keys: None,
            focused: None,
            moving: None,
            labels: Vec::new(),
            label_changes: 0,
            put_away: (None, String::new()),
            pointed: None,
            typed: String::new(),
            found: None,
        }
    }
}

/// What the drawn overview depends on besides the WM's desktop.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OverviewKey {
    progress: u32,
    motion: Motion,
    marked: Option<Target>,
    labels: u64,
    pointed: Option<Act>,
}

/// What a release did with the overview.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Released {
    Open,
    Closed,
}

impl OverviewMode {
    /// Opened by fingers that hold it, from closed.
    #[must_use]
    pub fn held(time_ms: u32) -> Self {
        let mut mode = Self {
            progress: 0.0,
            ..Self::default()
        };
        mode.hold(time_ms);
        mode
    }

    /// Fingers take hold of it where it is.
    pub fn hold(&mut self, time_ms: u32) {
        let ends = Ends::Stop { min: 0.0, max: 1.0 };
        self.held = Some(Fingers::hold(self.progress, ends, time_ms));
        self.motion = Motion::Follow;
    }

    #[must_use]
    pub fn is_held(&self) -> bool {
        self.held.is_some()
    }

    /// The fingers moved by `dy` (down is positive): up opens, down closes.
    pub fn follow(&mut self, dy: f32, time_ms: u32) {
        if let Some(held) = self.held.as_mut() {
            self.progress = held.follow(-dy / SWIPE_DISTANCE, time_ms);
        }
    }

    /// The fingers let go. A cancelled swipe goes back to where it started; otherwise the
    /// position and the speed decide.
    pub fn release(&mut self, cancelled: bool, time_ms: u32) -> Released {
        let ahead = self
            .held
            .take()
            .map_or(self.progress, |held| held.landing(cancelled, time_ms));
        if ahead >= 0.5 {
            self.progress = 1.0;
            self.motion = Motion::Settle;
            Released::Open
        } else {
            self.close();
            Released::Closed
        }
    }

    /// Everything goes back to where it is.
    pub fn close(&mut self) {
        self.held = None;
        self.closing = true;
        self.progress = 0.0;
        self.motion = Motion::Settle;
        self.typed.clear();
        self.found = None;
    }

    /// What the drawn desktop depends on besides the WM's desktop: when it changes, the look
    /// draws again.
    #[must_use]
    pub fn key(&self) -> OverviewKey {
        OverviewKey {
            progress: self.progress.to_bits(),
            motion: self.motion,
            marked: self.marked,
            labels: self.label_changes,
            pointed: self.pointed,
        }
    }

    /// The marked window, if a window is marked.
    #[must_use]
    pub fn marked_window(&self) -> Option<WindowId> {
        self.marked?.window()
    }

    /// Read what the pictures are called and what has the focus, before the overview is drawn.
    /// The mark goes along when the focus goes to another window.
    pub fn read(&mut self, wm: &WmState, keymap: &Keymap) {
        let focused = wm.focused_window();
        if let Some(window) = self.moving.take() {
            self.focused = Some(focused);
            self.marked = Some(Target::Window(window));
        } else if self.focused != Some(focused) {
            self.focused = Some(focused);
            self.marked = match (focused, wm.active_workspace_id()) {
                (Some(window), _) => Some(Target::Window(window)),
                (None, Some(workspace)) => Some(Target::Workspace(workspace)),
                (None, None) => None,
            };
        }
        self.find(wm);
        let keys = self.keys.get_or_insert_with(|| Keys {
            workspaces: workspace_keys(keymap),
            scratchpad: scratchpad_key(keymap),
        });
        let put_away = wm.put_away().map(|top| wm.windows_under(top).len()).sum();
        let put_away = (keys.scratchpad.clone(), count(put_away));
        let keys = &keys.workspaces;
        // One that is put away has its title on a plate of its own.
        let marked = self.marked.and_then(Target::window).and_then(|w| {
            let node = (wm.window_to_node.get(&w)).filter(|n| !wm.is_scratchpad_hidden(**n))?;
            Some((wm.workspace_of(*node)?, wm.window_title(w)?, w))
        });
        // Its title is left out of a share, where that would tell that it was found.
        let marked =
            marked.filter(|(.., w)| self.found.is_none() || !wm.privacy_of(*w).is_private());
        let words = wm.outputs.keys().flat_map(|&o| wm.workspaces_on_output(o));
        let labels: Vec<Words> = words
            .filter_map(|id| {
                let ws = wm.workspaces.get(&id)?;
                let key = key_of(keys, &ws.name, ws.num);
                let note = match marked {
                    Some((at, title, _)) if at == id => title.to_string(),
                    _ => match wm.window_count_on(id) {
                        0 => String::new(),
                        n => count(n),
                    },
                };
                let note_names = marked.filter(|(at, ..)| *at == id).map(|(.., w)| w);
                Some(Words {
                    workspace: id,
                    name: name_of(ws.title.as_deref(), &ws.name, ws.num, key.as_deref()),
                    key,
                    note,
                    note_names,
                })
            })
            .collect();
        let new_names: Vec<_> = (wm.outputs.keys())
            .map(|&output| {
                let there = empty_on(wm, output);
                if let Some(words) = labels.iter().find(|w| Some(w.workspace) == there) {
                    return (output, words.key.clone(), words.name.clone());
                }
                let name = wm.free_workspace_name(output);
                let num = poise_wm::parse_workspace_num(&name);
                let key = key_of(keys, &name, num);
                let name = name_of(None, &name, num, key.as_deref());
                (output, key, name)
            })
            .collect();
        if labels != self.labels || new_names != self.new_names || put_away != self.put_away {
            self.put_away = put_away;
            self.labels = labels;
            self.new_names = new_names;
            self.label_changes += 1;
        }
    }

    /// Find the windows for what was typed. When the marked one is not among them, the first that
    /// is gets the mark: on the workspace the user came from, or else in the order of the pictures.
    /// While one types it goes to a private one only when nothing else is found: a share shows
    /// where it is by what it is not on (docs/PRIVATE_WINDOWS.md).
    fn find(&mut self, wm: &WmState) {
        let found = (!self.typed.trim().is_empty()).then(|| {
            let typed = self.typed.to_lowercase();
            let words: Vec<&str> = typed.split_whitespace().collect();
            let is_found = |w: &&WindowId| finds(&words, wm, **w);
            wm.window_to_node.keys().filter(is_found).copied().collect()
        });
        let news = found != self.found;
        if news {
            self.found = found;
            self.label_changes += 1;
        }
        let Some(found) = &self.found else {
            return;
        };
        let private = |w: WindowId| wm.privacy_of(w).is_private();
        let gives_way =
            |w: WindowId| news && private(w) && found.iter().any(|other| !private(*other));
        if (self.marked_window()).is_some_and(|w| found.contains(&w) && !gives_way(w)) {
            return;
        }
        let spaces = wm.outputs.keys().flat_map(|&o| wm.workspaces_on_output(o));
        let spaces: Vec<_> = spaces.collect();
        let place = |w: &WindowId| {
            let node = *wm.window_to_node.get(w)?;
            let ws = wm.workspace_of(node)?;
            let rect = wm.containers.get(&node)?.rect;
            if wm.is_scratchpad_hidden(node) {
                let at = wm.put_away().position(|top| top == wm.toplevel(node))?;
                return Some((private(*w), true, spaces.len() + at, 0, 0, *w));
            }
            let at = spaces.iter().position(|s| *s == ws)?;
            let away = wm.active_workspace_id() != Some(ws);
            Some((private(*w), away, at, rect.y as i32, rect.x as i32, *w))
        };
        self.marked = (found.iter().filter_map(place).min()).map(|p| Target::Window(p.5));
    }

    /// Show the workspaces of every output as pictures: `desktop` has each space where it is
    /// without the overview, and gets it where the overview has it now. An output with something
    /// fullscreen and without the focus is left alone ([`is_shown_on`]).
    ///
    /// While it closes the places stay as the user last saw them, so that it goes nearer to what
    /// was picked also when that made a workspace or removed the empty one that was left.
    #[must_use]
    pub fn arrange(
        &self,
        desktop: &mut Desktop,
        wm: &WmState,
        world: &World,
        texts: Texts<'_>,
    ) -> Arranged {
        let mut now = Arranged::default();
        let before = &self.arranged;
        // What the pointer carries is over that.
        let under = wm.tiled_drag().and_then(TiledDrag::over);
        let t = self.progress.clamp(0.0, 1.0);
        let mut shelves: Vec<(OutputId, Shelf)> = Vec::new();
        let mut spots: Vec<Spot> = Vec::new();
        for (&output, info) in &wm.outputs {
            let front = info.active_workspace;
            if !is_shown_on(output, wm) {
                continue;
            }
            let rect = info.rect;
            let usable = world.output(output).map_or(rect, |o| o.usable);
            let here = wm.workspaces_on_output(output);
            let places = (before.places.get(&output).cloned())
                .filter(|_| self.closing)
                .and_then(|places| places.kept(&here))
                .unwrap_or_else(|| Places::new(&here, empty_on(wm, output)));
            let Some(front) = places.order.iter().position(|w| *w == front) else {
                continue;
            };
            let extent = |i| {
                let ws = places.order.get(i).filter(|ws| here.contains(ws));
                ws.map_or_else(Extent::default, |ws| Extent {
                    more: wm.strip_overflow(*ws),
                    scroll: wm.strip_scroll(*ws).unwrap_or(0.0),
                })
            };
            let put_away = if wm.focused_output == Some(output) {
                self.put_away_on(wm, usable)
            } else {
                None
            };
            let below = put_away.as_ref().map_or(0.0, |(_, shelf)| shelf.band.h);
            let left = Rect::new(usable.x, usable.y, usable.w, (usable.h - below).max(1.0));
            let grid = Grid::new(rect, left, (0..places.count).map(extent).collect());
            // Another grid under the fingers is no step of theirs: the pictures glide there.
            let grid_stays =
                (before.grids.get(&output)).is_none_or(|g| *g == (grid.clone(), front));
            let motion = match self.motion {
                Motion::Follow if !grid_stays => Motion::Settle,
                motion => motion,
            };
            now.grids.insert(output, (grid.clone(), front));
            let last = places.count - 1;
            let mut labels = Vec::with_capacity(places.count);
            let mut outlines = Vec::new();
            for (i, &ws) in places.order.iter().enumerate() {
                if !here.contains(&ws) {
                    continue;
                }
                // One that comes while the others are here already comes in its place.
                let joins = !before.pictures.is_empty()
                    && before.pictures.iter().all(|p| p.workspace != ws);
                let picture =
                    self.show_picture(desktop, wm, &grid, (ws, i, front), (rect, motion), joins);
                now.pictures.extend(picture);
                let tiles = (&mut now.tiles, &mut spots);
                self.add_tiles(tiles, desktop, wm, &grid, (ws, i), output);
                let empty = !(desktop.placements()).any(|p| {
                    p.shown == Shown::Normal && p.space.is_some_and(|s| WorkspaceId::from(s) == ws)
                });
                let over = matches!(under, Some(Over::Workspace(over, _)) if over == ws);
                // The last place has its own line and label.
                if i == last {
                    continue;
                }
                if empty || over {
                    outlines.push((ws.into(), grid.pictures[i]));
                }
                if let Some(words) = self.labels.iter().find(|w| w.workspace == ws) {
                    labels.push(PictureLabel {
                        space: Some(ws.into()),
                        rect: grid.label(i),
                        key: words.key.clone(),
                        name: words.name.clone(),
                        note: words.note.clone(),
                        note_names: words.note_names,
                        current: i == front,
                        align: Align::Start,
                        in_row: false,
                        pinned: false,
                    });
                }
            }
            let taken = places.order.get(last).is_some_and(|ws| here.contains(ws));
            now.places.insert(output, places);
            let new_place = grid.pictures[last];
            let near = grid.step_in(front).view(0.0, Motion::Settle);
            let view = between(near, View::REST, t, motion);
            now.new_places.push(NewPlace {
                output,
                rect: new_place,
                scale: grid.far(last).scale,
                camera: view.camera(rect.center()),
                screen: rect,
            });
            if self.found.is_none() && !taken {
                now.tiles.push(Tile {
                    target: Target::NewWorkspace(output),
                    output,
                    rect: new_place,
                });
            }
            let search = (self.found.as_ref())
                .filter(|_| wm.focused_output == Some(output))
                .map(|found| SearchField {
                    rect: field(usable),
                    text: self.typed.clone(),
                    note: match found.len() {
                        0 => "no window".to_string(),
                        n => count(n),
                    },
                });
            if let Some((_, key, name)) = self.new_names.iter().find(|(o, ..)| *o == output) {
                labels.push(PictureLabel {
                    space: None,
                    rect: grid.label(last),
                    key: key.clone(),
                    name: name.clone(),
                    note: String::new(),
                    note_names: None,
                    current: front == last,
                    align: Align::Start,
                    in_row: false,
                    pinned: false,
                });
            }
            let mut asking = Vec::new();
            if let Some((tops, shelf)) = put_away {
                let step_in = grid.step_in(front);
                for (top, &at) in tops.iter().zip(&shelf.places) {
                    self.show_put_away(desktop, wm, (*top, at), step_in, (output, rect), motion);
                    // Its place waits for it while the pointer has it.
                    if wm.tiled_drag().is_some_and(|d| d.window() == top.window) {
                        outlines.push((put_away_space(top.top), at));
                    } else if wm.windows_under(top.top).iter().any(|w| is_urgent(wm, *w)) {
                        asking.push(at);
                    }
                    now.put_away.push(PutAway { rect: at, ..*top });
                    let found = self.found.as_ref();
                    // Marked by the one that was found.
                    let window = match found {
                        None => Some(top.window),
                        Some(found) if found.contains(&top.window) => Some(top.window),
                        Some(found) => {
                            let inside = wm.windows_under(top.top);
                            inside.into_iter().find(|w| found.contains(w))
                        }
                    };
                    if let Some(window) = window {
                        if found.is_some() {
                            spots.push(Spot {
                                out: shelf::NAME_OUT,
                                ..Spot::new(window, at)
                            });
                        }
                        now.tiles.push(Tile {
                            target: Target::Window(window),
                            output,
                            rect: at,
                        });
                    }
                }
                if under == Some(Over::PutAway) {
                    outlines.push((SHELF, shelf.band.expand(-6.0)));
                }
                let (key, note) = self.put_away.clone();
                labels.push(PictureLabel {
                    space: Some(SHELF),
                    rect: shelf.head,
                    key,
                    name: "Put away".to_string(),
                    note,
                    note_names: None,
                    current: false,
                    align: Align::End,
                    in_row: false,
                    pinned: false,
                });
                now.band = Some(shelf.band);
                now.asking.clone_from(&asking);
                shelves.push((output, shelf));
            }
            desktop.overviews.push(Overview {
                output,
                rect,
                view,
                enter_from: near,
                labels,
                new_place: Some(new_place),
                outlines,
                mark: None,
                mark_stays: false,
                plate: None,
                asking,
                search,
                names: Vec::new(),
            });
        }
        now.marked = self.marked;
        if now.tile(self.marked).is_none() {
            // What was marked is gone, or behind a tab: the first of the workspace in front.
            let front = |t: &&Tile| match t.target {
                Target::NewWorkspace(_) => false,
                Target::Workspace(ws) => Some(ws) == wm.active_workspace_id(),
                Target::Window(w) => {
                    let node = wm.window_to_node.get(&w).copied();
                    let node = node.filter(|n| !wm.is_scratchpad_hidden(*n));
                    node.and_then(|n| wm.workspace_of(n)) == wm.active_workspace_id()
                }
            };
            let instead = now.tiles.iter().find(front).or(now.tiles.first());
            now.marked = instead.map(|t| t.target);
        }
        // While something is carried only the place where it would open a workspace is marked: the
        // look shows the others itself.
        let marked = match under {
            Some(Over::NewWorkspace(o)) => now.tile(Some(Target::NewWorkspace(o))),
            Some(Over::Workspace(..) | Over::PutAway | Over::Nothing) => None,
            None => now.tile(now.marked),
        }
        .copied();
        if let Some(tile) = marked
            && let Some(overview) = (desktop.overviews.iter_mut()).find(|o| o.output == tile.output)
        {
            overview.mark = Some(tile.rect);
            overview.mark_stays = before.mark_drawn == Some(tile.target);
        }
        now.mark_drawn = marked.map(|t| t.target);
        if under.is_none()
            && let Some(window) = marked.and_then(|t| t.target.window())
        {
            now.plate = self.show_plate(desktop, wm, &shelves, &now.tiles, window, texts);
        }
        self.name_found(&mut now, desktop, wm, spots, texts);
        if let Some(found) = &self.found {
            // A private one does not fade: a share would show whether its title has what was typed.
            let private = |w: &WindowId| wm.privacy_of(*w).is_private();
            let stays: BTreeSet<WindowId> = (wm.window_to_node.keys())
                .filter(|w| found.contains(w) || private(w))
                .copied()
                .collect();
            let nodes = stays.iter().filter_map(|w| wm.window_to_node.get(w));
            let space = |n: &NodeId| {
                let top = wm.toplevel(*n);
                if wm.is_scratchpad_hidden(top) {
                    Some(put_away_space(top))
                } else {
                    wm.workspace_of(*n).map(SpaceId::from)
                }
            };
            let lit: BTreeSet<SpaceId> = nodes.filter_map(space).collect();
            let is_lit =
                |s: SpaceId| lit.contains(&s) || lit.contains(&SpaceId::from(WorkspaceId::from(s)));
            for space in &mut desktop.spaces {
                if space.picture.is_some() && !is_lit(space.id) {
                    space.view.opacity *= FADED;
                }
            }
            for item in &mut desktop.items {
                if let Item::Window(p) = item
                    && !stays.contains(&p.window)
                    && p.space.is_some_and(is_lit)
                {
                    p.view = Some(View {
                        opacity: FADED,
                        ..p.view.unwrap_or(View::REST)
                    });
                }
            }
        }
        now
    }

    /// Mark `window`, which was let go in it, also when the focus goes elsewhere for it.
    pub fn mark_dropped(&mut self, window: WindowId, wm: &WmState) {
        self.focused = Some(wm.focused_window());
        self.marked = Some(Target::Window(window));
    }

    /// The containers that are put away and where they stand on an output with `usable` left by its
    /// panels. `None` when there are none.
    fn put_away_on(&self, wm: &WmState, usable: Rect) -> Option<(Vec<PutAway>, Shelf)> {
        let tops = wm.put_away().filter_map(|top| {
            let last = wm.focus_inactive_window(top)?;
            Some(PutAway {
                top,
                window: wm.containers.get(&last)?.as_leaf()?.window,
                rect: wm.containers.get(&top)?.rect,
            })
        });
        let tops: Vec<PutAway> = tops
            .filter(|p| p.rect.w >= 1.0 && p.rect.h >= 1.0)
            .collect();
        let sizes: Vec<Size> = tops.iter().map(|p| p.rect.size()).collect();
        let shelf = Shelf::new(usable, &sizes)?;
        Some((tops, shelf))
    }

    /// Give the container `put.top` a space, and show that at `at`. It comes from where the grid
    /// has it while one workspace fills the output, below the edge, and from nothing.
    fn show_put_away(
        &self,
        desktop: &mut Desktop,
        wm: &WmState,
        (put, at): (PutAway, Rect),
        step_in: Camera,
        (output, rect): (OutputId, Rect),
        motion: Motion,
    ) {
        let id = put_away_space(put.top);
        let within = |node: NodeId| wm.toplevel(node) == put.top;
        for item in &mut desktop.items {
            let node = match item {
                Item::Window(p) => wm.window_to_node.get(&p.window).copied(),
                Item::Group(g) => Some(NodeId(g.id.raw())),
            };
            let Some(node) = node.filter(|n| within(*n)) else {
                continue;
            };
            let shown = if wm.is_front_put_away(node) {
                Shown::Normal
            } else {
                Shown::Hidden
            };
            match item {
                Item::Window(p) => (p.space, p.shown) = (Some(id), shown),
                Item::Group(g) => (g.space, g.shown) = (Some(id), shown),
            }
        }
        let far = Camera::showing(put.rect, at, rect.center());
        let near = far.then(&step_in).view(0.0, Motion::Settle);
        let far = far.view(1.0, Motion::Settle);
        let view = between(near, far, self.progress.clamp(0.0, 1.0), motion);
        // One that is put away while the others are here is there already.
        let joins = !self.arranged.pictures.is_empty()
            && !self.arranged.put_away.iter().any(|p| p.top == put.top);
        desktop.spaces.push(Space {
            id,
            output: Some(output),
            clip: rect,
            pivot: rect.center(),
            view,
            enter_from: Some(if joins && !self.closing { view } else { near }),
            picture: Some(put.rect.expand(PICTURE_EDGE / far.scale)),
        });
    }

    /// Write on each picture of what was found what it is called. The marked one of those that are
    /// put away has that on its plate.
    fn name_found(
        &self,
        now: &mut Arranged,
        desktop: &mut Desktop,
        wm: &WmState,
        mut spots: Vec<Spot>,
        texts: Texts<'_>,
    ) {
        if spots.is_empty() {
            return;
        }
        let plate = now.plate.as_ref().map(|p| p.window);
        let carried = wm.tiled_drag().map(TiledDrag::window);
        spots.retain(|s| Some(s.window) != plate && Some(s.window) != carried);
        let pad = texts.label.padding.clamp(4.0, 10.0) + 2.0;
        let high = (texts.label.font_size * 1.25).ceil() + 4.0;
        let mut titles = Vec::with_capacity(spots.len());
        for spot in &mut spots {
            let node = wm.window_to_node.get(&spot.window);
            let app = || Some(wm.containers.get(node?)?.as_leaf()?.app_id.as_str());
            let title = wm
                .window_title(spot.window)
                .filter(|t| !t.trim().is_empty());
            let title = title.or_else(app).unwrap_or_default();
            spot.wide = match title {
                "" => 0.0,
                title => texts.width(title, false) + 2.0 * pad,
            };
            spot.marked = now.marked.and_then(Target::window) == Some(spot.window);
            spot.private = wm.privacy_of(spot.window).is_private();
            titles.push(title);
        }
        let output_of = |w: WindowId| now.tile(Some(Target::Window(w))).map(|t| t.output);
        for overview in &mut desktop.overviews {
            let here = |s: &Spot| output_of(s.window) == Some(overview.output);
            let places = names::place(&spots, here, high, overview.rect);
            overview.names = (spots.iter().zip(&titles).zip(places))
                .filter_map(|((spot, title), rect)| {
                    let rect = rect?;
                    Some(MatchName {
                        window: spot.window,
                        rect,
                        title_at: Rect::new(rect.x + pad, rect.y, rect.w - 2.0 * pad, rect.h),
                        title: (*title).to_string(),
                    })
                })
                .collect();
        }
        let all = desktop.overviews.iter().flat_map(|o| &o.names);
        now.names = all.cloned().collect();
    }

    /// The plate of `window` when it is marked and put away.
    fn show_plate(
        &self,
        desktop: &mut Desktop,
        wm: &WmState,
        shelves: &[(OutputId, Shelf)],
        tiles: &[Tile],
        window: WindowId,
        texts: Texts<'_>,
    ) -> Option<Plate> {
        let node = *wm.window_to_node.get(&window)?;
        if !wm.is_scratchpad_hidden(node) {
            return None;
        }
        let at = tiles.iter().find(|t| t.target == Target::Window(window))?;
        let (_, shelf) = shelves.iter().find(|(o, _)| *o == at.output)?;
        let place = shelf.places.iter().position(|p| *p == at.rect)?;
        let title = wm.window_title(window)?.to_string();
        let pad = texts.label.padding.max(4.0);
        let title_wide = texts.width(&title, true).min(TITLE_MOST);
        let words = Act::ALL.map(|act| (act, texts.width(act.word(), false) + 2.0 * WORD_PAD));
        let title_room = if title.is_empty() {
            0.0
        } else {
            title_wide + WORD_GAP
        };
        let whole = 3.0 * pad + title_room + words.iter().map(|w| w.1 + WORD_GAP).sum::<f32>()
            - WORD_GAP
            + pad;
        let rect = shelf.plate(place, whole);
        let y = rect.y + (rect.h - WORD_HIGH) / 2.0;
        let title_at = Rect::new(rect.x + 3.0 * pad, y, title_wide.max(1.0), WORD_HIGH);
        let mut x = title_at.x + title_room;
        let words = words.map(|(act, wide)| {
            let at = Rect::new(x, y, wide, WORD_HIGH);
            x += wide + WORD_GAP;
            (act, at)
        });
        let overview = (desktop.overviews.iter_mut()).find(|o| o.output == at.output)?;
        overview.plate = Some(WindowPlate {
            rect,
            title_at,
            title,
            window,
            words: (words.iter())
                .map(|&(act, rect)| PlateWord {
                    rect,
                    text: act.word(),
                    hover: self.pointed == Some(act),
                })
                .collect(),
        });
        Some(Plate {
            window,
            rect,
            words: words.to_vec(),
        })
    }

    /// Put the spaces of workspace `ws`, at place `i` of `grid`, where they are now.
    fn show_picture(
        &self,
        desktop: &mut Desktop,
        wm: &WmState,
        grid: &Grid,
        (ws, i, front): (WorkspaceId, usize, usize),
        (rect, motion): (Rect, Motion),
        joins: bool,
    ) -> Option<Picture> {
        let t = self.progress.clamp(0.0, 1.0);
        let scroll = wm.strip_scroll(ws).unwrap_or(0.0);
        let whole = Rect::new(rect.x, rect.y, rect.w + wm.strip_overflow(ws), rect.h);
        let mut picture = None;
        for space in &mut desktop.spaces {
            if WorkspaceId::from(space.id) != ws {
                continue;
            }
            let at = scroll_in_picture(space.id, ws, wm);
            let seen = |camera: Camera| camera.scrolled(-at).view(1.0, Motion::Settle);
            let far = seen(grid.far(i));
            let start = if space.view.is_visible() {
                space.view
            } else {
                seen(grid.near(i, front))
            };
            let view = between(start, far, t, motion);
            Place {
                view,
                clip: rect,
                enter_from: Some(match (joins, self.closing) {
                    (true, true) => far,
                    (true, false) => view,
                    (false, _) => start,
                }),
            }
            .put(space);
            // The shadows of its windows go into the gap.
            let edge = PICTURE_EDGE / far.scale;
            space.picture = Some(whole.translate(-at, 0.0).expand(edge));
            picture = Some(Picture {
                workspace: ws,
                rect: grid.pictures[i],
                camera: space.camera().scrolled(at - scroll),
                whole: whole.translate(-scroll, 0.0),
                screen: rect,
            });
        }
        picture
    }

    /// What of workspace `ws` can be marked, by rows from the top and then from the left.
    fn add_tiles(
        &self,
        (tiles, spots): (&mut Vec<Tile>, &mut Vec<Spot>),
        desktop: &Desktop,
        wm: &WmState,
        grid: &Grid,
        (ws, i): (WorkspaceId, usize),
        output: OutputId,
    ) {
        let (picture, camera) = (grid.pictures[i], grid.far(i));
        let first = tiles.len();
        let in_picture = |space: SpaceId, place: Rect| {
            let seen = camera.scrolled(-scroll_in_picture(space, ws, wm));
            seen.rect_to_screen(place).intersection(picture)
        };
        for (n, p) in desktop.placements().enumerate() {
            let Some(space) = p.space.filter(|s| WorkspaceId::from(*s) == ws) else {
                continue;
            };
            if self.found.as_ref().is_some_and(|f| !f.contains(&p.window)) {
                continue;
            }
            let place = match p.shown {
                Shown::Normal => Some(p.place()),
                // Behind another tab, what was typed finds it by its title.
                Shown::Hidden if self.found.is_some() => title_of(desktop, wm, p.window),
                _ => None,
            };
            let Some(place) = place else {
                continue;
            };
            if let Some(rect) = in_picture(space, place)
                && rect.w >= 1.0
                && rect.h >= 1.0
            {
                if self.found.is_some() {
                    let above = desktop.placements().skip(n + 1).filter_map(|over| {
                        let space = over.space.filter(|s| WorkspaceId::from(*s) == ws)?;
                        let over = (over.shown == Shown::Normal).then(|| over.place())?;
                        in_picture(space, over)?.intersection(rect)
                    });
                    spots.push(Spot {
                        above: above.collect(),
                        is_title: p.shown != Shown::Normal,
                        ..Spot::new(p.window, rect)
                    });
                }
                tiles.push(Tile {
                    target: Target::Window(p.window),
                    output,
                    rect,
                });
            }
        }
        tiles[first..]
            .sort_by(|a, b| (a.rect.y.total_cmp(&b.rect.y)).then(a.rect.x.total_cmp(&b.rect.x)));
        if tiles.len() == first && self.found.is_none() {
            tiles.push(Tile {
                target: Target::Workspace(ws),
                output,
                rect: picture,
            });
        }
    }

    /// Mark the next one in reading order, going round.
    fn step(&mut self, forward: bool) {
        let tiles = &self.arranged.tiles;
        let n = tiles.len();
        let at = tiles.iter().position(|t| Some(t.target) == self.marked);
        let next = match (at, forward) {
            _ if n == 0 => return,
            (Some(i), true) => (i + 1) % n,
            (Some(i), false) => (i + n - 1) % n,
            (None, true) => 0,
            (None, false) => n - 1,
        };
        self.marked = Some(tiles[next].target);
    }

    /// Mark the nearest one in the direction (`dx`, `dy`), also on another output. What is
    /// straight ahead comes before what is nearer but to the side.
    fn go(&mut self, dx: f32, dy: f32) {
        let Some(from) = self.arranged.tile(self.marked).map(|t| t.rect) else {
            return self.step(true);
        };
        let far = |to: Rect| {
            let (a, b) = (from.center(), to.center());
            // How far ahead, and the free room between the two to the side.
            let (ahead, aside) = if dx == 0.0 {
                let gap = (to.x - from.right()).max(from.x - to.right());
                ((b.y - a.y) * dy, gap)
            } else {
                let gap = (to.y - from.bottom()).max(from.y - to.bottom());
                ((b.x - a.x) * dx, gap)
            };
            let across = if dx == 0.0 { b.x - a.x } else { b.y - a.y };
            (ahead > 1.0).then(|| ahead + 3.0 * aside.max(0.0) + 0.1 * across.abs())
        };
        let near = (self.arranged.tiles.iter())
            .filter_map(|t| Some((far(t.rect)?, t.target)))
            .min_by(|a, b| a.0.total_cmp(&b.0));
        if let Some((_, target)) = near {
            self.marked = Some(target);
        }
    }

    /// What is under `pos` in the scene as last drawn: a window, also by its title among tabs,
    /// or else the workspace whose picture it is.
    #[must_use]
    pub fn at(&self, scene: &SceneGraph, pos: Point) -> Option<Target> {
        // One that is put away has one tile, also a container of several.
        if self.arranged.put_away_at(pos).is_some() {
            let tile = self.arranged.tiles.iter().find(|t| t.rect.contains(pos));
            return tile.map(|t| t.target);
        }
        let window = window_drawn_at(scene, pos).or_else(|| {
            match poise_input::hit_test_scene(scene, pos)? {
                poise_input::SceneHit::Shell { tag, .. } => {
                    match poise_desktop::slot_of_tag(tag)? {
                        (_, ItemKey::Window(w)) => Some(w),
                        (_, ItemKey::Group(_)) => None,
                    }
                }
                _ => None,
            }
        });
        window.map(Target::Window).or_else(|| {
            // Its frame, which not every look has a window's name on.
            let frame = (self.arranged.tiles.iter()).rfind(|t| t.rect.contains(pos));
            if let Some(tile) = frame {
                return Some(tile.target);
            }
            let picture = (self.arranged.pictures.iter()).find(|p| p.rect.contains(pos))?;
            Some(Target::Workspace(picture.workspace))
        })
    }

    /// The pointer moved to `pos`, off the panels: what is there gets the mark.
    pub(crate) fn hover(&mut self, scene: &SceneGraph, pos: Point) {
        let plate = self.arranged.plate_at(pos);
        self.pointed = plate.and_then(|(_, act)| act);
        if plate.is_some() {
            return;
        }
        let at = self.at(scene, pos);
        if at.is_some() && self.arranged.tile(at).is_some() {
            self.marked = at;
        }
    }

    /// The pointer is on nothing of the overview. Returns whether it was on a word.
    pub(crate) fn pointer_left(&mut self) -> bool {
        self.pointed.take().is_some()
    }

    /// It takes every key while it is up.
    pub(crate) fn key_pressed(
        &mut self,
        modifiers: Modifiers,
        key: &str,
        keymap: &Keymap,
        wm: &WmState,
    ) -> Answer {
        let bound = keymap.lookup(modifiers, key);
        if let Some(action @ InputAction::ToggleOverview) = bound {
            return Answer::Bound(action.clone());
        }
        let shift = modifiers.shift;
        let others = Modifiers {
            shift: false,
            ..modifiers
        };
        // The third level of a layout types too, unless the user bound something there.
        let types = others == Modifiers::NONE || (others.mod5 && bound.is_none());
        let plain = Modifiers {
            mod5: false,
            ..others
        } == Modifiers::NONE;
        if types && plain {
            match key.to_ascii_lowercase().as_str() {
                "escape" if !self.typed.is_empty() => self.type_over(String::new()),
                "escape" => return Answer::Leave(None),
                "backspace" => {
                    let mut typed = self.typed.clone();
                    typed.pop();
                    self.type_over(typed);
                }
                // Nothing was found: there is nowhere to go, and the user goes on typing.
                "return" | "kp_enter" if self.found.is_some() && self.marked.is_none() => {}
                "return" | "kp_enter" => return Answer::Leave(self.marked),
                "left" => self.go(-1.0, 0.0),
                "right" => self.go(1.0, 0.0),
                "up" => self.go(0.0, -1.0),
                "down" => self.go(0.0, 1.0),
                "tab" => self.step(!shift),
                "iso_left_tab" => self.step(false),
                // The keys of the machine, such as those for the volume, work as always.
                name if name.starts_with("xf86") => {
                    if let Some(action) = bound {
                        return Answer::Bound(action.clone());
                    }
                }
                name => {
                    let typed = crate::bindings::typed_char(name);
                    // What is in the hand stays where it is seen.
                    if let Some(c) = typed.filter(|_| wm.tiled_drag().is_none())
                        && !(c == ' ' && self.typed.is_empty())
                        && self.typed.chars().count() < TYPED_MAX
                    {
                        self.type_over(format!("{}{c}", self.typed));
                    }
                }
            }
            return Answer::Taken;
        }
        bound.map_or(Answer::Taken, |a| Answer::Bound(a.clone()))
    }

    /// The field now says `typed`. What that finds is looked up before it is drawn.
    fn type_over(&mut self, typed: String) {
        if typed != self.typed {
            self.typed = typed;
            self.label_changes += 1;
        }
    }

    /// What the user's `commands` mean here, however they were given. `focus <direction>` goes on
    /// from what is marked, as the plain arrows do, and the focus stays. What moves or closes a
    /// window is for the marked one, and does nothing when something else than a window is marked.
    /// The others work on what has the focus, as always.
    pub(crate) fn aim(&mut self, commands: Vec<WmCommand>, wm: &WmState) -> Vec<WmCommand> {
        let mut aimed = Vec::with_capacity(commands.len());
        for command in commands {
            if let Some(top) = self.marked_put_away(wm)
                && let Some(to) = for_put_away(&command, top)
            {
                aimed.extend(to);
                continue;
            }
            match command {
                WmCommand::FocusDirection(Direction::Left) => self.go(-1.0, 0.0),
                WmCommand::FocusDirection(Direction::Right) => self.go(1.0, 0.0),
                WmCommand::FocusDirection(Direction::Up) => self.go(0.0, -1.0),
                WmCommand::FocusDirection(Direction::Down) => self.go(0.0, 1.0),
                command if means_the_mark(&command) && !shows_or_tiles(&command) => {
                    let to = self.at_the_mark(&command, wm);
                    if moves(&command) && !matches!(to, WmCommand::Nop(_)) {
                        self.moving = self.marked_window().or(wm.focused_window());
                    }
                    aimed.push(to);
                }
                other => aimed.push(other),
            }
        }
        aimed
    }

    /// The container of the marked window, when that is put away.
    fn marked_put_away(&self, wm: &WmState) -> Option<NodeId> {
        let node = *wm.window_to_node.get(&self.marked_window()?)?;
        (wm.is_scratchpad_hidden(node)).then(|| wm.toplevel(node))
    }

    /// `command` for the marked window. What moves it goes from where that window is, as the
    /// workspaces are shown. `move workspace to output` takes the marked window's workspace, or the
    /// empty one in front when that is marked.
    fn at_the_mark(&self, command: &WmCommand, wm: &WmState) -> WmCommand {
        // Until it is first drawn nothing is marked, and the focus says what is meant.
        let drawn = self.marked.is_some() || self.found.is_some();
        let window = if drawn {
            self.marked_window()
        } else {
            wm.focused_window()
        };
        let Some(window) = window else {
            let in_front = matches!(self.marked, Some(Target::Workspace(ws)) if wm.active_workspace_id() == Some(ws));
            let its_own = in_front && matches!(command, WmCommand::MoveWorkspaceToOutput(_));
            return if its_own || !drawn {
                command.clone()
            } else {
                WmCommand::Nop(None)
            };
        };
        let node = wm.window_to_node.get(&window);
        let command = self.as_shown(command, node.and_then(|n| wm.workspace_of(*n)), wm);
        match node.filter(|_| wm.focused_window() != Some(window)) {
            Some(node) => command.on_container(*node),
            None => command,
        }
    }

    /// `command` for a window on `from`, when it says where to go from what a screen shows: here
    /// every workspace is in sight, so it goes by the pictures.
    fn as_shown(&self, command: &WmCommand, from: Option<WorkspaceId>, wm: &WmState) -> WmCommand {
        let step = |direction, px| WmCommand::MoveDirectionBy {
            direction,
            px,
            beyond: (from.and_then(|ws| self.beyond(ws, direction, wm)))
                .map_or(Beyond::Nothing, Beyond::Workspace),
        };
        match command {
            WmCommand::MoveDirection(direction) => step(*direction, 10.0),
            WmCommand::MoveDirectionBy { direction, px, .. } => step(*direction, *px),
            WmCommand::MoveToWorkspace(name) => {
                let (by, across) = match name.as_str() {
                    "next" => (1, true),
                    "prev" => (-1, true),
                    "next_on_output" => (1, false),
                    "prev_on_output" => (-1, false),
                    _ => return command.clone(),
                };
                let to = from.and_then(|ws| wm.neighbour_workspace(ws, by, across));
                let to = to.and_then(|ws| wm.workspaces.get(&ws));
                to.map_or_else(
                    || command.clone(),
                    |ws| WmCommand::MoveToWorkspace(ws.name.clone()),
                )
            }
            _ => command.clone(),
        }
    }

    /// The workspace after `ws` in direction `dir`: left and right go through those of its screen
    /// in the order they are shown, from row to row, and up and down through the rows. Only past
    /// the last one it is the nearest of the next screen that shows its own. The empty place counts
    /// only on a screen that has nothing else: with a window it goes to its place in the order.
    fn beyond(&self, ws: WorkspaceId, dir: Direction, wm: &WmState) -> Option<WorkspaceId> {
        let output = wm.workspaces.get(&ws)?.output?;
        let next_screen = || {
            wm.output_in_direction(output, dir)
                .filter(|o| is_shown_on(*o, wm))
        };
        let with_windows = |on: OutputId| {
            let mut there = wm.workspaces_on_output(on);
            let empty = empty_on(wm, on);
            there.retain(|w| Some(*w) != empty);
            there
        };
        if dir.is_horizontal() {
            let here = with_windows(output);
            let at = here.iter().position(|w| *w == ws)?;
            let beside = if dir.is_forward() {
                here.get(at + 1)
            } else {
                at.checked_sub(1).and_then(|i| here.get(i))
            };
            return beside.copied().or_else(|| {
                let next = next_screen()?;
                let there = with_windows(next);
                let nearest = if dir.is_forward() {
                    there.first()
                } else {
                    there.last()
                };
                nearest.copied().or_else(|| empty_on(wm, next))
            });
        }
        let pictures = &self.arranged.pictures;
        let from = pictures.iter().find(|p| p.workspace == ws)?.rect;
        let ahead = |r: &Rect| {
            if dir.is_forward() {
                r.y - from.y
            } else {
                from.y - r.y
            }
        };
        let nearest = |on: OutputId| {
            let those = with_windows(on);
            let there =
                (pictures.iter()).filter(|p| ahead(&p.rect) > 1.0 && those.contains(&p.workspace));
            let aside = |r: &Rect| (r.center().x - from.center().x).abs();
            let by_row = |a: &Rect, b: &Rect| {
                (ahead(a).total_cmp(&ahead(b))).then(aside(a).total_cmp(&aside(b)))
            };
            there
                .min_by(|a, b| by_row(&a.rect, &b.rect))
                .map(|p| p.workspace)
        };
        nearest(output).or_else(|| {
            let next = next_screen()?;
            nearest(next).or_else(|| empty_on(wm, next))
        })
    }
}

/// How far `space` of workspace `ws` is moved right in its picture: all of a strip is there. The
/// still space above it is where the output is on the strip, so what floats stays above the same
/// windows.
fn scroll_in_picture(space: SpaceId, ws: WorkspaceId, wm: &WmState) -> f32 {
    if space == SpaceId::from(ws) {
        0.0
    } else {
        wm.strip_scroll(ws).unwrap_or(0.0)
    }
}

/// Whether the overview is on `output`: one with something fullscreen and without the focus is
/// left alone.
fn is_shown_on(output: OutputId, wm: &WmState) -> bool {
    wm.focused_output == Some(output) || !wm.is_output_covered(output)
}

/// The empty workspace that `output` shows. One that is not shown goes away with its last window.
fn empty_on(wm: &WmState, output: OutputId) -> Option<WorkspaceId> {
    let shown = wm.outputs.get(&output)?.active_workspace;
    (wm.window_count_on(shown) == 0).then_some(shown)
}

/// Whether each of `words`, in lower case, is in the title or the app of `window`.
fn finds(words: &[&str], wm: &WmState, window: WindowId) -> bool {
    let node = wm.window_to_node.get(&window);
    let Some(meta) = node.and_then(|n| wm.containers.get(n)?.as_leaf()) else {
        return false;
    };
    let (title, app) = (meta.title.to_lowercase(), meta.app_id.to_lowercase());
    words.iter().all(|w| title.contains(w) || app.contains(w))
}

/// Where the title of `window`, or of the split it is in, stands among those of a group that is
/// in sight.
fn title_of(desktop: &Desktop, wm: &WmState, window: WindowId) -> Option<Rect> {
    let mut node = *wm.window_to_node.get(&window)?;
    let mut key = ItemKey::Window(window);
    loop {
        let slot = desktop.items.iter().find_map(|item| match item {
            Item::Group(g) if g.shown == Shown::Normal => g.slots.iter().find(|s| s.item == key),
            _ => None,
        });
        if let Some(slot) = slot {
            return Some(slot.rect);
        }
        node = wm.containers.get(&node)?.parent?;
        key = ItemKey::Group(node.into());
    }
}

/// Where the field with what was typed is, on an output with `usable` left by its panels.
fn field(usable: Rect) -> Rect {
    let w = FIELD.0.min(usable.w);
    let x = usable.x + ((usable.w - w) / 2.0).round();
    Rect::new(x, usable.y + FIELD_GAP, w, FIELD.1)
}

/// Go to `target`. Nothing when the user is there: then the overview only closes.
#[must_use]
pub fn go_to(target: Target, wm: &WmState) -> Vec<WmCommand> {
    let named = |name: String| WmCommand::FocusWorkspaceNoBackAndForth {
        name,
        by_number: false,
    };
    match target {
        Target::Window(w) if wm.focused_window() == Some(w) => Vec::new(),
        // One that is put away comes to the user, and floats.
        Target::Window(w) if is_put_away(wm, w) => (wm.window_to_node.get(&w).into_iter())
            .map(|n| WmCommand::ToggleScratchpad.on_container(wm.toplevel(*n)))
            .collect(),
        Target::Window(w) => vec![WmCommand::FocusWindow(w)],
        Target::Workspace(ws) if wm.active_workspace_id() == Some(ws) => Vec::new(),
        Target::Workspace(ws) => {
            let ws = wm.workspaces.get(&ws);
            ws.map(|ws| named(ws.name.clone())).into_iter().collect()
        }
        // A new one opens on the output that has the focus.
        Target::NewWorkspace(output) => vec![
            WmCommand::FocusOutput(output),
            named(wm.free_workspace_name(output)),
        ],
    }
}

fn is_put_away(wm: &WmState, window: WindowId) -> bool {
    (wm.window_to_node.get(&window)).is_some_and(|n| wm.is_scratchpad_hidden(*n))
}

fn is_urgent(wm: &WmState, window: WindowId) -> bool {
    let node = wm.window_to_node.get(&window);
    let meta = node.and_then(|n| wm.containers.get(n)?.as_leaf());
    meta.is_some_and(|m| m.urgent)
}

fn count(windows: usize) -> String {
    if windows == 1 {
        "1 window".to_string()
    } else {
        format!("{windows} windows")
    }
}

/// What the user's `command` does to the container `top`, which is put away and marked. `None`: what
/// it always does. It has no place that it could move from.
fn for_put_away(command: &WmCommand, top: NodeId) -> Option<Vec<WmCommand>> {
    let to = match command {
        WmCommand::ToggleFloating | WmCommand::SetFloating(false) => Act::Tile.commands(top),
        WmCommand::MoveToWorkspace(name)
            if ["next", "prev", "next_on_output", "prev_on_output"].contains(&name.as_str()) =>
        {
            Vec::new()
        }
        WmCommand::ToggleScratchpad
        | WmCommand::KillFocused
        | WmCommand::MoveToWorkspace(_)
        | WmCommand::MoveToWorkspaceNumber(_)
        | WmCommand::MoveToOutput(_)
        | WmCommand::MoveToMark(_) => vec![command.clone().on_container(top)],
        WmCommand::MoveToScratchpad | WmCommand::SetFloating(true) => Vec::new(),
        command if moves(command) => Vec::new(),
        _ => return None,
    };
    Some(to)
}

/// Whether `command` is for the marked window only when that is put away.
const fn shows_or_tiles(command: &WmCommand) -> bool {
    matches!(
        command,
        WmCommand::ToggleScratchpad | WmCommand::ToggleFloating | WmCommand::SetFloating(_)
    )
}

/// Whether `command` is for the marked window, or moves the mark.
pub(crate) const fn means_the_mark(command: &WmCommand) -> bool {
    matches!(
        command,
        WmCommand::FocusDirection(_)
            | WmCommand::MoveToWorkspace(_)
            | WmCommand::MoveToWorkspaceNumber(_)
            | WmCommand::MoveToOutput(_)
            | WmCommand::MoveToMark(_)
            | WmCommand::MoveToScratchpad
            | WmCommand::KillFocused
    ) || moves(command)
        || shows_or_tiles(command)
}

/// Whether `command` moves the marked window, alone or with its workspace, which then stays marked
/// wherever the focus goes.
const fn moves(command: &WmCommand) -> bool {
    matches!(
        command,
        WmCommand::MoveDirection(_)
            | WmCommand::MoveDirectionBy { .. }
            | WmCommand::MoveWorkspaceToOutput(_)
    )
}

/// The keys that go to a workspace, as the user has bound them, with the text on the key.
pub(crate) fn workspace_keys(keymap: &Keymap) -> Vec<(BoundWorkspace, String)> {
    let bindings = keymap.bindings.iter().filter(|b| b.mode == "default");
    bindings
        .filter_map(|b| {
            let workspace = BoundWorkspace::from_command(&b.raw_command)?;
            Some((workspace, key_text(&b.key)?))
        })
        .collect()
}

/// What stands on the key that shows what is put away, as the user has bound it.
fn scratchpad_key(keymap: &Keymap) -> Option<String> {
    let shows = |b: &&poise_config::Keybinding| {
        b.mode == "default" && b.raw_command.trim() == "scratchpad show"
    };
    let key = &keymap.bindings.iter().find(shows)?.key;
    // `minus` is what the config calls it, and `-` is what the key says.
    match crate::bindings::typed_char(key).filter(|c| !c.is_whitespace()) {
        Some(c) => Some(c.to_uppercase().to_string()),
        None => key_text(key),
    }
}

/// What stands on the key named `key`. `None` for a key code, which tells nobody anything.
fn key_text(key: &str) -> Option<String> {
    let mut chars = key.chars();
    match (chars.next()?, chars.next()) {
        (c, None) => Some(c.to_uppercase().to_string()),
        _ if key.chars().any(|c| !c.is_alphanumeric()) => None,
        (first, _) => Some(first.to_uppercase().to_string() + &key[first.len_utf8()..]),
    }
}

pub(crate) fn key_of(
    keys: &[(BoundWorkspace, String)],
    name: &str,
    num: Option<i32>,
) -> Option<String> {
    let goes = |b: &BoundWorkspace| {
        b.name == name
            || (b.by_number && num.is_some() && poise_wm::parse_workspace_num(&b.name) == num)
    };
    keys.iter().find(|(b, _)| goes(b)).map(|(_, k)| k.clone())
}

/// What the workspace is called below its picture: the title it was given, or its name without
/// the number, or the number. What the key says already is left out: the number, or the last word
/// of the title.
pub(crate) fn name_of(
    title: Option<&str>,
    name: &str,
    num: Option<i32>,
    key: Option<&str>,
) -> String {
    let label = poise_wm::workspace_label(title, name, num);
    let is_num = num.is_some_and(|num| num.to_string() == label);
    if title.is_none() && !is_num {
        return label;
    }
    let (rest, last) = (label.trim_end())
        .rsplit_once(char::is_whitespace)
        .unwrap_or(("", label.trim_end()));
    if key.is_some_and(|key| key.to_lowercase() == last.to_lowercase()) {
        rest.trim_end().to_string()
    } else {
        label
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flick_opens_and_a_slow_short_drag_does_not() {
        // 90 px in 40 ms: 0.3 of the way, fast.
        let mut flick = OverviewMode::held(0);
        for i in 1..=4 {
            flick.follow(-22.5, i * 10);
        }
        assert!(flick.progress < 0.5);
        assert_eq!(flick.release(false, 45), Released::Open);
        assert_eq!(flick.progress, 1.0);

        // The same travel, then held still before the release: no speed.
        let mut slow = OverviewMode::held(0);
        for i in 1..=4 {
            slow.follow(-22.5, i * 10);
        }
        assert_eq!(slow.release(false, 200), Released::Closed);

        // Past half, slowly: opens.
        let mut far = OverviewMode::held(0);
        far.follow(-200.0, 300);
        assert_eq!(far.release(false, 600), Released::Open);

        // Past half, flicked back down: closes.
        let mut back = OverviewMode::held(0);
        back.follow(-200.0, 100);
        for i in 1..=4 {
            back.follow(10.0, 400 + i * 10);
        }
        assert!(back.progress > 0.5);
        assert_eq!(back.release(false, 445), Released::Closed);
    }

    #[test]
    fn a_cancelled_swipe_goes_back() {
        let mut open = OverviewMode::default();
        open.hold(0);
        open.follow(250.0, 10);
        assert_eq!(open.release(true, 20), Released::Open);
        let mut closed = OverviewMode::held(0);
        closed.follow(-250.0, 10);
        assert_eq!(closed.release(true, 20), Released::Closed);
    }

    #[test]
    fn a_key_has_its_text_and_a_key_code_has_none() {
        assert_eq!(key_text("n").as_deref(), Some("N"));
        assert_eq!(key_text("1").as_deref(), Some("1"));
        assert_eq!(key_text("space").as_deref(), Some("Space"));
        assert_eq!(key_text("code:42"), None);
    }

    #[test]
    fn a_name_does_not_say_what_the_key_says() {
        let of = |name: &str, num, key| name_of(None, name, num, key);
        assert_eq!(of("3", Some(3), Some("3")), "");
        assert_eq!(of("3", Some(3), Some("E")), "3");
        assert_eq!(of("3: mail", Some(3), Some("3")), "mail");
        assert_eq!(of("web", None, Some("W")), "web");
    }

    #[test]
    fn a_title_does_not_end_with_what_the_key_says() {
        let of = |title: &str, key| name_of(Some(title), "3: mail", Some(3), key);
        assert_eq!(of("Taxes", Some("3")), "Taxes");
        assert_eq!(of("✉ m", Some("M")), "✉");
        assert_eq!(of("Mail 3", Some("3")), "Mail");
        assert_eq!(of("m", Some("M")), "");
        assert_eq!(of("✉ m", None), "✉ m");
        assert_eq!(of("m mail", Some("M")), "m mail");
        assert_eq!(of("team", Some("M")), "team");
        assert_eq!(of("", Some("M")), "");
    }
}
