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

pub mod grid;

use std::collections::{BTreeMap, BTreeSet};

use poise_config::{InputAction, Keymap};
use poise_desktop::{
    Camera, Desktop, Item, ItemKey, Motion, Overview, PictureLabel, SearchField, Shown, SpaceId,
    View,
};
use poise_input::Modifiers;
use poise_math::{Point, Rect};
use poise_scene::SceneGraph;
use poise_shell::World;
use poise_types::{OutputId, WindowId};
use poise_wm::{
    Beyond, BoundWorkspace, Direction, Over, TiledDrag, WindowCriteria, WmCommand, WmState,
    WorkspaceId,
};

use crate::fingers::{Ends, Fingers};
use crate::pointer::window_drawn_at;
use crate::stage::Place;
use grid::{Extent, Grid, between};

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

/// The grid as it is on the screen: what the pointer and the keys find.
#[derive(Debug, Clone, Default)]
pub struct Arranged {
    /// Each grid as it was laid out, and the place that it opens from.
    grids: BTreeMap<OutputId, (Grid, usize)>,
    /// What can be marked, in reading order.
    pub tiles: Vec<Tile>,
    pub(crate) pictures: Vec<Picture>,
    pub(crate) new_places: Vec<NewPlace>,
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
            .unwrap_or(Over::Nothing)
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
    keys: Option<Vec<(BoundWorkspace, String)>>,
    /// The window that had the focus when it was last arranged: the mark goes along with it.
    focused: Option<Option<WindowId>>,
    /// A key moves this one: it keeps the mark, also when the focus stays behind.
    moving: Option<WindowId>,
    /// What stands below the pictures, and how many times that has changed.
    pub(crate) labels: Vec<Words>,
    label_changes: u64,
    /// What the user typed, and the windows that finds. `None` when nothing was typed.
    pub(crate) typed: String,
    found: Option<BTreeSet<WindowId>>,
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
        let keys = self.keys.get_or_insert_with(|| workspace_keys(keymap));
        let marked = self.marked.and_then(Target::window).and_then(|w| {
            let node = wm.window_to_node.get(&w)?;
            Some((wm.workspace_of(*node)?, wm.window_title(w)?, w))
        });
        let words = wm.outputs.keys().flat_map(|&o| wm.workspaces_on_output(o));
        let labels: Vec<Words> = words
            .filter_map(|id| {
                let ws = wm.workspaces.get(&id)?;
                let key = key_of(keys, &ws.name, ws.num);
                let note = match marked {
                    Some((at, title, _)) if at == id => title.to_string(),
                    _ => match wm.window_count_on(id) {
                        0 => String::new(),
                        1 => "1 window".to_string(),
                        n => format!("{n} windows"),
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
        if labels != self.labels || new_names != self.new_names {
            self.labels = labels;
            self.new_names = new_names;
            self.label_changes += 1;
        }
    }

    /// Find the windows for what was typed. When the marked one is not among them, the first that
    /// is gets the mark: on the workspace the user came from, or else in the order of the pictures.
    fn find(&mut self, wm: &WmState) {
        let found = (!self.typed.trim().is_empty()).then(|| {
            let typed = self.typed.to_lowercase();
            let words: Vec<&str> = typed.split_whitespace().collect();
            let is_found = |w: &&WindowId| finds(&words, wm, **w);
            wm.window_to_node.keys().filter(is_found).copied().collect()
        });
        if found != self.found {
            self.found = found;
            self.label_changes += 1;
        }
        let Some(found) = &self.found else {
            return;
        };
        if self.marked_window().is_some_and(|w| found.contains(&w)) {
            return;
        }
        let spaces = wm.outputs.keys().flat_map(|&o| wm.workspaces_on_output(o));
        let spaces: Vec<_> = spaces.collect();
        let place = |w: &WindowId| {
            let node = *wm.window_to_node.get(w)?;
            let ws = wm.workspace_of(node)?;
            let rect = wm.containers.get(&node)?.rect;
            let at = spaces.iter().position(|s| *s == ws)?;
            let away = wm.active_workspace_id() != Some(ws);
            Some((away, at, rect.y as i32, rect.x as i32, *w))
        };
        self.marked = (found.iter().filter_map(place).min()).map(|p| Target::Window(p.4));
    }

    /// Show the workspaces of every output as pictures: `desktop` has each space where it is
    /// without the overview, and gets it where the overview has it now. An output with something
    /// fullscreen and without the focus is left alone ([`is_shown_on`]).
    ///
    /// While it closes the places stay as the user last saw them, so that it goes nearer to what
    /// was picked also when that made a workspace or removed the empty one that was left.
    #[must_use]
    pub fn arrange(&self, desktop: &mut Desktop, wm: &WmState, world: &World) -> Arranged {
        let mut now = Arranged::default();
        let before = &self.arranged;
        // What the pointer carries is over that.
        let under = wm.tiled_drag().and_then(TiledDrag::over);
        let t = self.progress.clamp(0.0, 1.0);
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
            let grid = Grid::new(rect, usable, (0..places.count).map(extent).collect());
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
                self.add_tiles(&mut now.tiles, desktop, wm, &grid, (ws, i), output);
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
                        centered: false,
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
                        1 => "1 window".to_string(),
                        n => format!("{n} windows"),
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
                    centered: false,
                    pinned: false,
                });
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
                search,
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
            Some(Over::Workspace(..) | Over::Nothing) => None,
            None => now.tile(now.marked),
        };
        if let Some(tile) = marked
            && let Some(overview) = (desktop.overviews.iter_mut()).find(|o| o.output == tile.output)
        {
            overview.mark = Some(tile.rect);
            overview.mark_stays = before.mark_drawn == Some(tile.target);
        }
        now.mark_drawn = marked.map(|t| t.target);
        if let Some(found) = &self.found {
            let nodes = found.iter().filter_map(|w| wm.window_to_node.get(w));
            let lit: BTreeSet<_> = nodes.filter_map(|n| wm.workspace_of(*n)).collect();
            let is_lit = |s: SpaceId| lit.contains(&WorkspaceId::from(s));
            for space in &mut desktop.spaces {
                if space.picture.is_some() && !is_lit(space.id) {
                    space.view.opacity *= FADED;
                }
            }
            for item in &mut desktop.items {
                if let Item::Window(p) = item
                    && !found.contains(&p.window)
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
        tiles: &mut Vec<Tile>,
        desktop: &Desktop,
        wm: &WmState,
        grid: &Grid,
        (ws, i): (WorkspaceId, usize),
        output: OutputId,
    ) {
        let (picture, camera) = (grid.pictures[i], grid.far(i));
        let first = tiles.len();
        for p in desktop.placements() {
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
            let drawn = camera
                .scrolled(-scroll_in_picture(space, ws, wm))
                .rect_to_screen(place);
            if let Some(rect) = drawn.intersection(picture)
                && rect.w >= 1.0
                && rect.h >= 1.0
            {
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
        let at = self.at(scene, pos);
        if at.is_some() && self.arranged.tile(at).is_some() {
            self.marked = at;
        }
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
            match command {
                WmCommand::FocusDirection(Direction::Left) => self.go(-1.0, 0.0),
                WmCommand::FocusDirection(Direction::Right) => self.go(1.0, 0.0),
                WmCommand::FocusDirection(Direction::Up) => self.go(0.0, -1.0),
                WmCommand::FocusDirection(Direction::Down) => self.go(0.0, 1.0),
                command if means_the_mark(&command) => {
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
            Some(node) => WmCommand::WithCriteria {
                criteria: Box::new(WindowCriteria {
                    con_id: Some(node.raw()),
                    ..WindowCriteria::default()
                }),
                same_match: false,
                inner: Box::new(command),
            },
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
