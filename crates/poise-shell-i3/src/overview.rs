//! The overview ("Step back", docs/STEP_BACK.md): every workspace of an output, live, as a
//! picture in a grid on that output. No window is told.
//!
//! [`OverviewMode`] holds how far it is open (`progress`, 0 closed to 1 open), how that changes
//! ([`Motion::Follow`] while fingers hold it, [`Motion::Settle`] after), and what is marked.
//! [`OverviewMode::arrange`] turns the WM's desktop into the one the look draws: it writes one
//! view for each space, from where the space was to its place in the grid ([`crate::grid`]), and
//! says what is written below the pictures. `content`, `plan` and the desktop that the engine
//! reads stay the WM's. The stage ([`crate::stage`]) calls it.
//!
//! A swipe sets `progress` from the fingers' travel. On release it opens when it would land past
//! one half ([`Fingers::landing`]), so a short flick opens it and a slow, short drag does not.
//! The settle that follows starts at the speed of the fingers.
//!
//! Each output has one empty place, the last: the empty workspace that it shows ([`empty_on`]), or
//! else one that is not there yet. So the grid is the same from both. A window that the
//! pointer carries ([`crate::carry`]) hangs above all pictures at their size, and
//! [`OverviewMode::over`] says what it is over; the WM knows what a drop there does.
//!
//! Typing finds windows by title and app. The others fade, and only the found ones can be marked,
//! also one behind another tab: by its title there.

use std::collections::{BTreeMap, BTreeSet};

use poise_config::{InputAction, Keymap};
use poise_desktop::{
    Desktop, Item, ItemKey, Motion, Overview, PictureLabel, SearchField, Shown, Space, SpaceId,
    View,
};
use poise_input::{Modifiers, hit_test};
use poise_look_edge::SceneReconciler;
use poise_math::{Point, Rect};
use poise_scene::SceneGraph;
use poise_shell::World;
use poise_types::{OutputId, WindowId};
use poise_wm::{
    Beyond, BoundWorkspace, Direction, Over, WindowCriteria, WmCommand, WmState, WorkspaceId,
};

use crate::fingers::{Ends, Fingers};
use crate::grid::{Extent, Grid, between};
use crate::mode::{InputEvent, ModeOutcome, PointerButton};
use crate::stage::Place;

/// Finger travel, in logical pixels, from closed to open.
pub const SWIPE_DISTANCE: f32 = 300.0;

/// The space of the window that the pointer carries: no workspace has it.
const HAND: SpaceId = SpaceId(u64::MAX);

/// How much is left of a window that what was typed does not find, and of a whole picture with
/// nothing that it finds.
const FADED: f32 = 0.2;
/// The field with what was typed, at the top between the panels and the pictures.
const FIELD: (f32, f32) = (360.0, 28.0);
const FIELD_GAP: f32 = 6.0;
/// How far around a picture its windows' shadows are drawn: half of the gap to the next.
const PICTURE_EDGE: f32 = crate::grid::GAP / 2.0;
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
    /// What the mark was drawn on, as last arranged.
    mark_drawn: Option<Target>,
    /// What can be marked, in reading order, as last arranged.
    pub tiles: Vec<Tile>,
    /// Where the pictures are, as last arranged.
    pub(crate) pictures: Vec<(WorkspaceId, Rect)>,
    /// Which place of the grid each workspace has, as last arranged.
    places: BTreeMap<OutputId, Places>,
    /// It closed, and everything is on its way back.
    closing: bool,
    /// The empty last place of each output, and the size of the pictures there.
    pub(crate) new_places: Vec<(OutputId, Rect, f32)>,
    /// The key and the name of the workspace that is or would be there.
    pub(crate) new_names: Vec<(OutputId, Option<String>, String)>,
    /// The window that the pointer carries, and where that is.
    hand: Option<(WindowId, Point)>,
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
            mark_drawn: None,
            tiles: Vec::new(),
            pictures: Vec::new(),
            places: BTreeMap::new(),
            closing: false,
            new_places: Vec::new(),
            new_names: Vec::new(),
            hand: None,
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
    hand: Option<(u32, u32)>,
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
            hand: self.hand.map(|(_, at)| (at.x.to_bits(), at.y.to_bits())),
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
        let drag = wm.tiled_drag().filter(|d| d.over().is_some());
        self.hand = drag.map(|d| (d.window(), d.drawn_at()));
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
    pub fn arrange(&mut self, desktop: &mut Desktop, wm: &WmState, world: &World) {
        self.tiles.clear();
        let before = std::mem::take(&mut self.pictures);
        let mut places_before = std::mem::take(&mut self.places);
        self.new_places.clear();
        let t = self.progress.clamp(0.0, 1.0);
        for (&output, info) in &wm.outputs {
            let front = info.active_workspace;
            if !is_shown_on(output, wm) {
                continue;
            }
            let rect = info.rect;
            let usable = world.output(output).map_or(rect, |o| o.usable);
            let here = wm.workspaces_on_output(output);
            let places = (places_before.remove(&output))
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
            let last = places.count - 1;
            let mut labels = Vec::with_capacity(places.count);
            let mut outlines = Vec::new();
            let under = (wm.tiled_drag().and_then(poise_wm::TiledDrag::over))
                .filter(|_| self.hand.is_some());
            for (i, &ws) in places.order.iter().enumerate() {
                if !here.contains(&ws) {
                    continue;
                }
                // One that comes while the others are here already comes in its place.
                let joins = !before.is_empty() && before.iter().all(|(w, _)| *w != ws);
                self.show_picture(desktop, wm, &grid, (ws, i, front), rect, joins);
                self.add_tiles(desktop, wm, &grid, (ws, i), output, rect);
                self.pictures.push((ws, grid.pictures[i]));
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
                    });
                }
            }
            let taken = places.order.get(last).is_some_and(|ws| here.contains(ws));
            self.places.insert(output, places);
            let new_place = grid.pictures[last];
            self.new_places
                .push((output, new_place, new_place.w / rect.w));
            if self.found.is_none() && !taken {
                self.tiles.push(Tile {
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
                });
            }
            let near = grid.camera(front);
            desktop.overviews.push(Overview {
                output,
                rect,
                view: between(near, View::REST, t, self.motion),
                enter_from: near,
                labels,
                new_place: Some(new_place),
                outlines,
                mark: None,
                mark_stays: false,
                search,
            });
        }
        if !self.tiles.iter().any(|t| Some(t.target) == self.marked) {
            // What was marked is gone, or behind a tab: the first of the workspace in front.
            let front = |t: &&Tile| match t.target {
                Target::NewWorkspace(_) => false,
                Target::Workspace(ws) => Some(ws) == wm.active_workspace_id(),
                Target::Window(w) => {
                    let node = wm.window_to_node.get(&w).copied();
                    node.and_then(|n| wm.workspace_of(n)) == wm.active_workspace_id()
                }
            };
            self.marked = self
                .tiles
                .iter()
                .find(front)
                .or(self.tiles.first())
                .map(|t| t.target);
        }
        // While something is carried only the place where it would open a workspace is marked: the
        // look shows the others itself.
        let marked = if self.hand.is_some() {
            let over = wm.tiled_drag().and_then(poise_wm::TiledDrag::over);
            (self.tiles.iter()).find(|t| match (over, t.target) {
                (Some(Over::NewWorkspace(o)), Target::NewWorkspace(place)) => o == place,
                _ => false,
            })
        } else {
            self.marked_tile()
        };
        if let Some(tile) = marked
            && let Some(overview) = (desktop.overviews.iter_mut()).find(|o| o.output == tile.output)
        {
            overview.mark = Some(tile.rect);
            overview.mark_stays = self.mark_drawn == Some(tile.target);
        }
        self.mark_drawn = marked.map(|t| t.target);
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
        self.lift(desktop, wm);
    }

    /// Hang the carried window under the pointer, above all pictures and at the size it has in the
    /// one below it: a long strip is smaller than the others.
    fn lift(&self, desktop: &mut Desktop, wm: &WmState) {
        let Some((window, at)) = self.hand else {
            return;
        };
        let output = wm.tiled_drag().and_then(poise_wm::TiledDrag::output);
        let place = (self.new_places.iter())
            .find(|(o, ..)| Some(*o) == output)
            .or(self.new_places.first());
        let placement = desktop.items.iter_mut().find_map(|item| match item {
            Item::Window(p) if p.window == window => Some(p),
            _ => None,
        });
        let (Some(&(_, _, scale)), Some(p), Some(drag)) = (place, placement, wm.tiled_drag())
        else {
            return;
        };
        let below = match drag.over() {
            Some(Over::Workspace(ws, _)) => (self.pictures.iter())
                .find(|(of, _)| *of == ws)
                .and_then(|(_, r)| Some(r.h / wm.workspace_output_rect(ws)?.h)),
            _ => None,
        };
        let scale = below.unwrap_or(scale);
        let held = drag.held(p.outer);
        p.space = Some(HAND);
        p.shown = Shown::Normal;
        p.carried = Some(held);
        p.view = Some(View {
            offset: Point::new(at.x - held.x, at.y - held.y),
            scale: scale * p.zoom,
            opacity: 1.0,
            motion: Motion::Follow,
        });
        let everywhere = wm.outputs.values().map(|o| o.rect).reduce(Rect::union);
        let everywhere = everywhere.unwrap_or_default();
        desktop.spaces.push(Space {
            id: HAND,
            output,
            clip: everywhere,
            pivot: everywhere.center(),
            view: View::REST,
            enter_from: None,
            picture: None,
        });
    }

    /// What the pointer is over at `at`, for something that it carries.
    #[must_use]
    pub fn over(&self, at: Point, wm: &WmState) -> Over {
        if let Some((ws, picture)) = self.pictures.iter().find(|(_, r)| r.contains(at)) {
            let output = wm.workspaces.get(ws).and_then(|w| w.output);
            let Some(output) = output.and_then(|o| wm.outputs.get(&o)) else {
                return Over::Nothing;
            };
            // The strip's own place, without its scroll, is where it is on the screen.
            let scroll = wm.strip_scroll(*ws).unwrap_or(0.0);
            let scale = output.rect.h / picture.h;
            return Over::Workspace(
                *ws,
                Point::new(
                    output.rect.x + (at.x - picture.x) * scale - scroll,
                    output.rect.y + (at.y - picture.y) * scale,
                ),
            );
        }
        let place = self.new_places.iter().find(|(_, r, _)| r.contains(at));
        place.map_or(Over::Nothing, |(output, ..)| Over::NewWorkspace(*output))
    }

    /// Whether it is all the way open and no finger holds it: only then the pictures are where a
    /// drag takes them to be.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.held.is_none() && self.progress >= 1.0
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
        rect: Rect,
        joins: bool,
    ) {
        let t = self.progress.clamp(0.0, 1.0);
        let scroll = wm.strip_scroll(ws).unwrap_or(0.0);
        let more = wm.strip_overflow(ws);
        for space in &mut desktop.spaces {
            if WorkspaceId::from(space.id) != ws {
                continue;
            }
            // All of the strip is in the picture. The still space above it is where the output is
            // on the strip, so what floats stays above the same windows.
            let at = if space.id == SpaceId::from(ws) {
                0.0
            } else {
                scroll
            };
            let shifted = |v: View| View {
                offset: Point::new(v.offset.x + at * v.scale, v.offset.y),
                ..v
            };
            let start = if space.view.is_visible() {
                space.view
            } else {
                shifted(grid.near(i, front))
            };
            let view = between(start, shifted(grid.far(i)), t, self.motion);
            Place {
                view,
                clip: rect,
                enter_from: Some(match (joins, self.closing) {
                    (true, true) => shifted(grid.far(i)),
                    (true, false) => view,
                    (false, _) => start,
                }),
            }
            .put(space);
            // The shadows of its windows go into the gap.
            let edge = PICTURE_EDGE / grid.far(i).scale;
            let whole = Rect::new(rect.x - at, rect.y, rect.w + more, rect.h);
            space.picture = Some(whole.expand(edge));
        }
    }

    /// What of workspace `ws` can be marked, by rows from the top and then from the left.
    fn add_tiles(
        &mut self,
        desktop: &Desktop,
        wm: &WmState,
        grid: &Grid,
        (ws, i): (WorkspaceId, usize),
        output: OutputId,
        rect: Rect,
    ) {
        let picture = grid.pictures[i];
        let scale = picture.h / rect.h;
        let scroll = wm.strip_scroll(ws).unwrap_or(0.0);
        let first = self.tiles.len();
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
            // What floats does not scroll with the strip.
            let at = if space == SpaceId::from(ws) {
                0.0
            } else {
                scroll
            };
            let drawn = Rect::new(
                picture.x + (place.x + at - rect.x) * scale,
                picture.y + (place.y - rect.y) * scale,
                place.w * scale,
                place.h * scale,
            );
            if let Some(rect) = drawn.intersection(picture)
                && rect.w >= 1.0
                && rect.h >= 1.0
            {
                self.tiles.push(Tile {
                    target: Target::Window(p.window),
                    output,
                    rect,
                });
            }
        }
        self.tiles[first..]
            .sort_by(|a, b| (a.rect.y.total_cmp(&b.rect.y)).then(a.rect.x.total_cmp(&b.rect.x)));
        if self.tiles.len() == first && self.found.is_none() {
            self.tiles.push(Tile {
                target: Target::Workspace(ws),
                output,
                rect: picture,
            });
        }
    }

    fn marked_tile(&self) -> Option<&Tile> {
        let marked = self.marked?;
        self.tiles.iter().find(|t| t.target == marked)
    }

    /// Mark the next one in reading order, going round.
    fn step(&mut self, forward: bool) {
        let n = self.tiles.len();
        let at = self
            .tiles
            .iter()
            .position(|t| Some(t.target) == self.marked);
        let next = match (at, forward) {
            _ if n == 0 => return,
            (Some(i), true) => (i + 1) % n,
            (Some(i), false) => (i + n - 1) % n,
            (None, true) => 0,
            (None, false) => n - 1,
        };
        self.marked = Some(self.tiles[next].target);
    }

    /// Mark the nearest one in the direction (`dx`, `dy`), also on another output. What is
    /// straight ahead comes before what is nearer but to the side.
    fn go(&mut self, dx: f32, dy: f32) {
        let Some(from) = self.marked_tile().map(|t| t.rect) else {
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
        let near = self
            .tiles
            .iter()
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
        let hit = hit_test(scene, pos).and_then(|h| h.window_id);
        let window = hit.or_else(|| match poise_input::hit_test_scene(scene, pos)? {
            poise_input::SceneHit::Shell { tag, .. } => match SceneReconciler::slot_of_tag(tag)? {
                (_, ItemKey::Window(w)) => Some(w),
                (_, ItemKey::Group(_)) => None,
            },
            _ => None,
        });
        window.map(Target::Window).or_else(|| {
            // Its frame, which not every look has a window's name on.
            let frame = self.tiles.iter().rfind(|t| t.rect.contains(pos));
            if let Some(tile) = frame {
                return Some(tile.target);
            }
            let inside = |(_, r): &&(WorkspaceId, Rect)| r.contains(pos);
            let picture = self.pictures.iter().find(inside)?;
            Some(Target::Workspace(picture.0))
        })
    }

    /// It takes every key and all of the pointer while it is up. `Pop` closes it.
    pub fn handle_event(
        &mut self,
        event: &InputEvent,
        scene: &SceneGraph,
        keymap: &Keymap,
        wm: &WmState,
    ) -> ModeOutcome {
        match event {
            InputEvent::PointerMotion { pos } | InputEvent::PointerButton { pos, .. }
                if on_panel(scene, *pos) =>
            {
                ModeOutcome::ForwardToClient {
                    hit: hit_test(scene, *pos),
                }
            }
            InputEvent::PointerMotion { pos } => {
                let at = self.at(scene, *pos);
                if at.is_some() && self.tiles.iter().any(|t| Some(t.target) == at) {
                    self.marked = at;
                }
                ModeOutcome::Consumed
            }
            InputEvent::PointerButton {
                pos,
                button: PointerButton::Left,
                pressed: true,
            } => ModeOutcome::Pop {
                commit: self.at(scene, *pos).and_then(|t| go_to_action(t, wm)),
            },
            InputEvent::Key {
                modifiers,
                key,
                pressed: true,
            } => self.key_pressed(*modifiers, key, keymap, wm),
            _ => ModeOutcome::Consumed,
        }
    }

    fn key_pressed(
        &mut self,
        modifiers: Modifiers,
        key: &str,
        keymap: &Keymap,
        wm: &WmState,
    ) -> ModeOutcome {
        let bound = keymap.lookup(modifiers, key);
        if matches!(bound, Some(InputAction::ToggleOverview)) {
            return ModeOutcome::Pop { commit: None };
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
                "escape" => return ModeOutcome::Pop { commit: None },
                "backspace" => {
                    let mut typed = self.typed.clone();
                    typed.pop();
                    self.type_over(typed);
                }
                // Nothing was found: there is nowhere to go, and the user goes on typing.
                "return" | "kp_enter" if self.found.is_some() && self.marked.is_none() => {}
                "return" | "kp_enter" => {
                    let commit = self.marked.and_then(|t| go_to_action(t, wm));
                    return ModeOutcome::Pop { commit };
                }
                "left" => self.go(-1.0, 0.0),
                "right" => self.go(1.0, 0.0),
                "up" => self.go(0.0, -1.0),
                "down" => self.go(0.0, 1.0),
                "tab" => self.step(!shift),
                "iso_left_tab" => self.step(false),
                // The keys of the machine, such as those for the volume, work as always.
                name if name.starts_with("xf86") => {
                    if let Some(action) = bound {
                        return ModeOutcome::Action(action.clone());
                    }
                }
                name => {
                    let typed = crate::bindings::typed_char(name);
                    // What is in the hand stays where it is seen.
                    if let Some(c) = typed.filter(|_| self.hand.is_none())
                        && !(c == ' ' && self.typed.is_empty())
                        && self.typed.chars().count() < TYPED_MAX
                    {
                        self.type_over(format!("{}{c}", self.typed));
                    }
                }
            }
            return ModeOutcome::Consumed;
        }
        let Some(action) = bound else {
            return ModeOutcome::Consumed;
        };
        let Some(action) = self.marks(action) else {
            return ModeOutcome::Consumed;
        };
        let action = self.aimed(&action, wm);
        if keeps_the_mark(&action) {
            self.moving = self.marked_window().or(wm.focused_window());
        }
        if goes_to_a_workspace(&action) {
            ModeOutcome::Pop {
                commit: Some(action),
            }
        } else {
            ModeOutcome::Action(action)
        }
    }

    /// The field now says `typed`. What that finds is looked up before it is drawn.
    fn type_over(&mut self, typed: String) {
        if typed != self.typed {
            self.typed = typed;
            self.label_changes += 1;
        }
    }

    /// Do what the user's binding `action` does to the mark: `focus <direction>` goes on from what
    /// is marked, as the plain arrows do, and the focus stays. Returns what else it does.
    fn marks(&mut self, action: &InputAction) -> Option<InputAction> {
        let mut is_other = |command: &WmCommand| {
            match command {
                WmCommand::FocusDirection(Direction::Left) => self.go(-1.0, 0.0),
                WmCommand::FocusDirection(Direction::Right) => self.go(1.0, 0.0),
                WmCommand::FocusDirection(Direction::Up) => self.go(0.0, -1.0),
                WmCommand::FocusDirection(Direction::Down) => self.go(0.0, 1.0),
                _ => return true,
            }
            false
        };
        match action {
            InputAction::Wm(command) => is_other(command).then(|| action.clone()),
            InputAction::WmSequence {
                commands,
                raw_command,
            } => {
                let others: Vec<_> = commands.iter().filter(|c| is_other(c)).cloned().collect();
                (!others.is_empty()).then(|| InputAction::WmSequence {
                    commands: others,
                    raw_command: raw_command.clone(),
                })
            }
            _ => Some(action.clone()),
        }
    }

    /// The user's binding `action`, with what moves or closes a window aimed at the marked one,
    /// and with nothing to do when something else than a window is marked. What moves it goes from
    /// where that window is, as the workspaces are shown. `move workspace to output` takes the
    /// marked window's workspace, or the empty one in front when that is marked. The others work
    /// on what has the focus, as always.
    fn aimed(&self, action: &InputAction, wm: &WmState) -> InputAction {
        // Until it is first drawn nothing is marked, and the focus says what is meant.
        let drawn = self.marked.is_some() || self.found.is_some();
        let window = if drawn {
            self.marked_window()
        } else {
            wm.focused_window()
        };
        let node = window
            .filter(|w| wm.focused_window() != Some(*w))
            .and_then(|w| wm.window_to_node.get(&w));
        let from = window.and_then(|w| wm.workspace_of(*wm.window_to_node.get(&w)?));
        let in_front = matches!(self.marked, Some(Target::Workspace(ws)) if wm.active_workspace_id() == Some(ws));
        let aim = |command: &WmCommand| match self.as_shown(command, from, wm) {
            command @ (WmCommand::MoveToWorkspace(_)
            | WmCommand::MoveToWorkspaceNumber(_)
            | WmCommand::MoveToOutput(_)
            | WmCommand::MoveToMark(_)
            | WmCommand::MoveToScratchpad
            | WmCommand::MoveDirectionBy { .. }
            | WmCommand::MoveWorkspaceToOutput(_)
            | WmCommand::KillFocused) => match node {
                Some(node) => WmCommand::WithCriteria {
                    criteria: Box::new(WindowCriteria {
                        con_id: Some(node.raw()),
                        ..WindowCriteria::default()
                    }),
                    same_match: false,
                    inner: Box::new(command),
                },
                None if matches!(command, WmCommand::MoveWorkspaceToOutput(_)) && in_front => {
                    command
                }
                None if drawn && window.is_none() => WmCommand::Nop(None),
                None => command,
            },
            other => other,
        };
        match action {
            InputAction::Wm(command) => InputAction::Wm(aim(command)),
            InputAction::WmSequence {
                commands,
                raw_command,
            } => InputAction::WmSequence {
                commands: commands.iter().map(aim).collect(),
                raw_command: raw_command.clone(),
            },
            other => other.clone(),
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
        let from = self.pictures.iter().find(|(w, _)| *w == ws)?.1;
        let ahead = |r: &Rect| {
            if dir.is_forward() {
                r.y - from.y
            } else {
                from.y - r.y
            }
        };
        let nearest = |on: OutputId| {
            let those = with_windows(on);
            let there = (self.pictures.iter()).filter(|(w, r)| ahead(r) > 1.0 && those.contains(w));
            let aside = |r: &Rect| (r.center().x - from.center().x).abs();
            let by_row = |a: &Rect, b: &Rect| {
                (ahead(a).total_cmp(&ahead(b))).then(aside(a).total_cmp(&aside(b)))
            };
            there.min_by(|a, b| by_row(&a.1, &b.1)).map(|(w, _)| *w)
        };
        nearest(output).or_else(|| {
            let next = next_screen()?;
            nearest(next).or_else(|| empty_on(wm, next))
        })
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

fn go_to_action(target: Target, wm: &WmState) -> Option<InputAction> {
    let mut commands = go_to(target, wm);
    match commands.len() {
        0 => None,
        1 => commands.pop().map(InputAction::Wm),
        _ => Some(InputAction::WmSequence {
            commands,
            raw_command: String::new(),
        }),
    }
}

/// Whether a panel is under `pos`: it stays above the overview and works as always. What lies on
/// the wallpaper is part of the pictures.
#[must_use]
pub fn on_panel(scene: &SceneGraph, pos: Point) -> bool {
    hit_test(scene, pos)
        .filter(|h| h.is_layer)
        .and_then(|h| scene.get(h.node_id))
        .is_some_and(|n| n.z_index >= 0)
}

/// Whether `action` moves the marked window, alone or with its workspace, which then stays marked
/// wherever the focus goes.
fn keeps_the_mark(action: &InputAction) -> bool {
    let moves = |c: &WmCommand| {
        let c = match c {
            WmCommand::WithCriteria { inner, .. } => &**inner,
            other => other,
        };
        match c {
            WmCommand::MoveDirectionBy { beyond, .. } => *beyond != Beyond::Output,
            other => matches!(other, WmCommand::MoveWorkspaceToOutput(_)),
        }
    };
    match action {
        InputAction::Wm(command) => moves(command),
        InputAction::WmSequence { commands, .. } => commands.iter().any(moves),
        _ => false,
    }
}

fn goes_to_a_workspace(action: &InputAction) -> bool {
    let goes = |c: &WmCommand| {
        matches!(
            c,
            WmCommand::FocusWorkspace(_)
                | WmCommand::FocusWorkspaceNumber(_)
                | WmCommand::FocusWorkspaceNoBackAndForth { .. }
        )
    };
    match action {
        InputAction::Wm(command) => goes(command),
        InputAction::WmSequence { commands, .. } => commands.iter().any(goes),
        _ => false,
    }
}

/// The keys that go to a workspace, as the user has bound them, with the text on the key.
fn workspace_keys(keymap: &Keymap) -> Vec<(BoundWorkspace, String)> {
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

fn key_of(keys: &[(BoundWorkspace, String)], name: &str, num: Option<i32>) -> Option<String> {
    let goes = |b: &BoundWorkspace| {
        b.name == name
            || (b.by_number && num.is_some() && poise_wm::parse_workspace_num(&b.name) == num)
    };
    keys.iter().find(|(b, _)| goes(b)).map(|(_, k)| k.clone())
}

/// What the workspace is called below its picture: the title it was given, or its name without
/// the number, or the number when the key does not say it already.
fn name_of(title: Option<&str>, name: &str, num: Option<i32>, key: Option<&str>) -> String {
    if let Some(title) = title {
        return title.to_string();
    }
    let Some(num) = num else {
        return name.to_string();
    };
    let num = num.to_string();
    let rest = name.strip_prefix(&num).unwrap_or(name);
    let rest = rest.trim_start_matches([':', ' ']);
    if !rest.is_empty() {
        rest.to_string()
    } else if key == Some(num.as_str()) {
        String::new()
    } else {
        num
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
        let titled = name_of(Some("Taxes"), "3: mail", Some(3), Some("3"));
        assert_eq!(titled, "Taxes");
    }
}
