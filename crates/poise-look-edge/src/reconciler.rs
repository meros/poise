//! The look as a whole: takes a desktop and the time, and gives the nodes of the scene new goals.
//! What is on and around the windows is drawn by [`crate::edge`].

mod config;
mod ghosts;
mod held;
mod nodes;
mod resize;
mod sight;
mod spaces;
mod window;

use std::collections::{BTreeMap, BTreeSet};

use poise_desktop::{
    Desktop, GroupId, Item, ItemKey, LookMetrics, Motion, Part, PartAt, Placement, Space, SpaceId,
    slot_of_tag, window_of_frame,
};
use poise_input::SceneHit;
use poise_math::{Point, Rect, SpringConfig};
use poise_scene::{Geometry, SceneGraph, SceneNodeId, SceneNodeKind, Transition};
use poise_shell::{Edges, World};
use poise_types::{OutputId, SurfaceId, WindowId};

use crate::cover::{Covers, DrawnPlace};
use crate::edge::{self, EdgeState};
use crate::journey::Journeys;
use crate::overview::OverviewState;
use crate::passage::Passages;
use crate::settle::Settle;
use config::MetricsKey;
use ghosts::ClosingWindowAnim;
use nodes::WindowNodes;
use resize::ResizeCrossfadeAnim;
use spaces::SpaceSeen;
use window::Unseen;

pub use config::ReconcilerConfig;
pub(crate) use nodes::{
    remove_aux_node, set_node_rect, shadow_part, ungroup, update_node_if_changed, write_part,
};
pub(crate) use sight::{is_seen, node_view};

pub use poise_desktop::Surroundings;
pub use resize::ResizeKind;

/// How a window comes into sight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Coming {
    /// It is new.
    Opens,
    /// It was hidden: the way it hides, backwards.
    Shows,
}

#[derive(Debug, Clone, Copy)]
struct OpenAnim {
    how: Coming,
    started_ms: u64,
    duration_ms: f32,
    /// `true` inside `Tabbed` / `Stacked` containers: fade in at full width flush with the tab
    /// bar without scaling (SwayFX PR #48).
    fade_only: bool,
    scale_start: f32,
    /// It comes out of its mark in a panel.
    flight: Option<Flight>,
}

/// The way of a window to the mark that a panel has for it while it is put away.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Flight {
    /// How large it is there, and how far that is from its place.
    scale: f32,
    by: Point,
}

impl Flight {
    fn new(place: Rect, mark: Rect) -> Self {
        let scale = (mark.w / place.w.max(1.0)).min(mark.h / place.h.max(1.0));
        let (from, to) = (place.center(), mark.center());
        Self {
            scale: scale.clamp(0.01, 1.0),
            by: Point::new(to.x - from.x, to.y - from.y),
        }
    }

    /// How it is drawn after `t` of its time on the way there. The way back is the same.
    fn at(self, t: f32) -> Pop {
        let gone = t * t * (3.0 - 2.0 * t);
        Pop {
            scale: 1.0 + (self.scale - 1.0) * gone,
            by: Point::new(self.by.x * gone, self.by.y * gone),
            // Whole for most of the way, so that the eye can follow it.
            alpha: ((1.0 - gone) / 0.4).min(1.0),
        }
    }
}

/// How a window is drawn while it comes or goes.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Pop {
    scale: f32,
    /// How far from its place.
    by: Point,
    alpha: f32,
}

impl Pop {
    const REST: Self = Self {
        scale: 1.0,
        by: Point::ZERO,
        alpha: 1.0,
    };
}

impl OpenAnim {
    /// How it is drawn at `now_ms`, and whether it is there.
    fn eval(self, now_ms: u64) -> (Pop, bool) {
        let t = part_of(now_ms, self.started_ms, self.duration_ms);
        if let Some(flight) = self.flight {
            return (flight.at(1.0 - t), t >= 1.0);
        }
        let eased = match self.how {
            Coming::Opens => edge::arriving(t),
            Coming::Shows => 1.0 - edge::leaving(1.0 - t),
        };
        let scale = if self.fade_only {
            1.0
        } else {
            self.scale_start + (1.0 - self.scale_start) * eased
        };
        let pop = Pop {
            scale,
            by: Point::ZERO,
            alpha: eased,
        };
        (pop, t >= 1.0)
    }

    /// How much of the time to hide it has already passed, for a window that hides now: it goes
    /// on from what shows of it.
    fn hidden_part(self, now_ms: u64) -> f32 {
        match self.how {
            Coming::Opens => edge::left_after(1.0 - self.eval(now_ms).0.alpha),
            Coming::Shows => 1.0 - part_of(now_ms, self.started_ms, self.duration_ms),
        }
    }
}

/// How much of `duration_ms` has passed at `now_ms`, from 0 to 1.
fn part_of(now_ms: u64, started_ms: u64, duration_ms: f32) -> f32 {
    (now_ms.saturating_sub(started_ms) as f32 / duration_ms.max(1.0)).clamp(0.0, 1.0)
}

/// When something started that has come `part` of its way at `now_ms`.
fn started(now_ms: u64, part: f32, duration_ms: f32) -> u64 {
    now_ms.saturating_sub((part * duration_ms).round() as u64)
}

#[derive(Debug, Clone, Copy)]
struct WindowVisualState {
    /// Where it goes: as the desktop said it, and as it is drawn there.
    outer: Rect,
    content: Rect,
    goal: Geometry,
    /// How far that is beside its place, as its strip waits ([`SceneReconciler::still_to_go`]).
    beside: Point,
    space: Option<SpaceId>,
    /// The desktop said that it is fullscreen, also while it waits where it was drawn.
    told_full: bool,
    /// The pointer carries it.
    carried: bool,
    last_visible: bool,
    /// It was behind another tab, or in the scratchpad.
    last_hidden: bool,
    /// Its space was on screen, or it had none: when it did not show, it was hidden itself.
    space_stayed: bool,
    last_in_tabbed: bool,
    last_floating: bool,
    last_base_z: i32,
    had_buffer: bool,
    /// Waiting for the client's first buffer so open animation starts on frame 1 at target size.
    open_pending: bool,
    last_open_scale: f32,
    last_open_alpha: f32,
    /// How much of it showed, below something fullscreen that comes.
    last_shows: f32,
    /// How much was drawn of what is around it ([`Geometry::parts`]).
    last_parts: f32,
    /// It had a ring, or the rest of one.
    last_framed: bool,
    /// Not drawn only because something fullscreen covers it.
    under_cover: bool,
}

/// `rect` where it is seen `by` farther on.
pub(crate) fn shifted(rect: Rect, by: Point) -> Rect {
    rect.translate(by.x, by.y)
}

/// Draws a [`Desktop`] into `poise-scene`: frames, rings, shadows, blur, titles, agent tags,
/// and how all of them move.
#[derive(Debug, Clone)]
pub struct SceneReconciler {
    pub config: ReconcilerConfig,
    background_node: Option<SceneNodeId>,
    window_nodes: BTreeMap<WindowId, WindowNodes>,
    window_surfaces: BTreeMap<WindowId, SurfaceId>,
    /// Counts the changes of `window_surfaces`.
    window_surfaces_rev: u64,
    /// The last [`Self::surface_facts`]: the scene's surface generation and
    /// `window_surfaces_rev` it was of, and the value. The engine asks twice a frame.
    facts_memo: std::cell::Cell<Option<(u64, u64, u64)>>,
    window_visuals: BTreeMap<WindowId, WindowVisualState>,
    open_anims: BTreeMap<WindowId, OpenAnim>,
    resize_crossfades: BTreeMap<WindowId, ResizeCrossfadeAnim>,
    closing_windows: Vec<ClosingWindowAnim>,
    /// Spaces that show moved, scaled or faded, each with the group node their windows are in.
    space_groups: BTreeMap<SpaceId, SceneNodeId>,
    /// The still parent of each space group: it cuts the space to `Space.clip` (`clip_rect`),
    /// which the group cannot do itself because its view transform would move the cut too.
    space_clips: BTreeMap<SpaceId, SceneNodeId>,
    spaces_seen: BTreeMap<SpaceId, SpaceSeen>,
    /// The arrangement drawn last ([`Desktop::arrangement`]).
    arrangement: u64,
    /// Spaces that go back to where the WM has them after the arrangement that moved them.
    returning: BTreeSet<SpaceId>,
    /// Spaces that came into sight with this pass: what is in them is in its place.
    entered: BTreeSet<SpaceId>,
    /// Height of each item of the desktop drawn last, in its order. Kept to reuse the memory.
    pub(crate) heights: Vec<i32>,
    /// What is on and around the windows: rings, titles, tags, previews.
    pub(crate) edge: EdgeState,
    /// Windows that become fullscreen, or stop being it.
    pub(crate) covers: Covers,
    /// The overview of the workspaces.
    pub(crate) overview: OverviewState,
    /// Workspaces that go to another output, and what they cover and uncover.
    pub(crate) passages: Passages,
    /// What flies from one picture of the overview to another.
    pub(crate) journeys: Journeys,
    metrics: (MetricsKey, LookMetrics),
    output_metrics: BTreeMap<OutputId, LookMetrics>,
    hovered_tab: Option<(GroupId, ItemKey)>,
    hovered_button: Option<(WindowId, Part)>,
    /// Bumped by every change of the look's own state made from outside (hover, surfaces
    /// bound), so [`Self::reconcile_if_changed`] sees it.
    revision: u64,
    /// What `reconcile` read the last time it ran.
    last_inputs: Option<LastInputs>,
    /// New windows not drawn yet, and the windows that keep their old rect meanwhile.
    pub(crate) settle: Settle,
    /// The order windows are drawn in this frame, those that open last. Kept to reuse the memory.
    window_order: Vec<usize>,
    /// Where the outputs are. Kept to reuse the memory.
    output_rects: Vec<(OutputId, Rect)>,
}

/// What [`SceneReconciler::reconcile`] reads, as it was the last time it ran: when all of it is
/// the same and nothing moves, running it again changes nothing.
#[derive(Debug, Clone)]
struct LastInputs {
    desktop_rev: u64,
    /// The outputs of `World`: id, rect and scale.
    outputs: Vec<(OutputId, Rect, f32)>,
    focused_output: Option<OutputId>,
    held: BTreeSet<WindowId>,
    /// Whether each window's surface has a buffer and subsurfaces, folded into one number.
    surfaces: u64,
    revision: u64,
    config: ReconcilerConfig,
    /// Something moved or ran on time: run once more after it stops, so that what waits for
    /// rest (a space group handing its windows back) happens.
    moving: bool,
}

impl SceneReconciler {
    #[must_use]
    pub fn new(config: ReconcilerConfig) -> Self {
        let metrics = (config.metrics_key(), config.metrics());
        Self {
            config,
            background_node: None,
            window_nodes: BTreeMap::new(),
            window_surfaces: BTreeMap::new(),
            window_surfaces_rev: 0,
            facts_memo: std::cell::Cell::new(None),
            window_visuals: BTreeMap::new(),
            open_anims: BTreeMap::new(),
            resize_crossfades: BTreeMap::new(),
            closing_windows: Vec::new(),
            space_groups: BTreeMap::new(),
            space_clips: BTreeMap::new(),
            spaces_seen: BTreeMap::new(),
            arrangement: 0,
            returning: BTreeSet::new(),
            entered: BTreeSet::new(),
            heights: Vec::new(),
            edge: EdgeState::default(),
            covers: Covers::default(),
            overview: OverviewState::default(),
            passages: Passages::default(),
            journeys: Journeys::default(),
            metrics,
            output_metrics: BTreeMap::new(),
            hovered_tab: None,
            hovered_button: None,
            revision: 0,
            last_inputs: None,
            settle: Settle::default(),
            window_order: Vec::new(),
            output_rects: Vec::new(),
        }
    }

    /// What layout must know about this look, for each of `outputs`. Kept until the outputs or
    /// the config change, so that asking every frame allocates nothing.
    pub fn output_metrics(
        &mut self,
        outputs: impl IntoIterator<Item = OutputId> + Clone,
    ) -> &BTreeMap<OutputId, LookMetrics> {
        self.look_metrics();
        let metrics = &self.metrics.1;
        let same = self.output_metrics.len() == outputs.clone().into_iter().count()
            && outputs
                .clone()
                .into_iter()
                .all(|o| self.output_metrics.get(&o) == Some(metrics));
        if !same {
            let fresh = outputs.into_iter().map(|o| (o, metrics.clone())).collect();
            self.output_metrics = fresh;
        }
        &self.output_metrics
    }

    /// What layout must know about this look on `output`, as [`Self::output_metrics`] last made it.
    #[must_use]
    pub fn metrics_of(&self, output: Option<OutputId>) -> &LookMetrics {
        output
            .and_then(|o| self.output_metrics.get(&o))
            .unwrap_or(&self.metrics.1)
    }

    /// Buffer IDs still referenced by active resize crossfade snapshots or closing/hiding ghosts
    /// so backend texture GC keeps their GPU textures alive until transitions settle.
    #[must_use]
    pub fn retained_buffer_ids(&self) -> Vec<u64> {
        let mut ids = Vec::with_capacity(self.resize_crossfades.len() + self.closing_windows.len());
        for anim in self.resize_crossfades.values() {
            ids.push(anim.snapshot.buffer.id);
            ids.extend(anim.turned.map(|t| t.buffer.id));
        }
        for anim in &self.closing_windows {
            ids.push(anim.buffer.id);
        }
        ids
    }

    #[must_use]
    pub fn has_active_resize_crossfade(&self, window: WindowId) -> bool {
        self.resize_crossfades.contains_key(&window)
    }

    /// Whether `window` still cross-fades to another size at `now_ms`. One that is over may not have
    /// been taken away yet: that takes a pass that draws the window.
    pub(crate) fn still_resizes(&self, window: WindowId, scene: &SceneGraph, now_ms: u64) -> bool {
        self.resize_crossfades.get(&window).is_some_and(|rc| {
            let group = self.group_node_for_window(window);
            rc.fade(now_ms) < 1.0 || group.is_some_and(|g| scene.frame_moves(g))
        })
    }

    /// Whether `window` stays where it was drawn, as clients are waited for.
    #[must_use]
    pub fn is_held(&self, window: WindowId) -> bool {
        self.settle.is_held(window)
    }

    #[must_use]
    pub fn has_active_open_anim(&self, window: WindowId) -> bool {
        self.open_anims.contains_key(&window)
    }

    /// Set the title slot under the pointer, for a subtle highlight. Returns whether it changed.
    pub fn set_hovered_tab(&mut self, hovered: Option<(GroupId, ItemKey)>) -> bool {
        if self.hovered_tab == hovered {
            return false;
        }
        self.hovered_tab = hovered;
        self.revision += 1;
        true
    }

    #[must_use]
    pub const fn hovered_tab(&self) -> Option<(GroupId, ItemKey)> {
        self.hovered_tab
    }

    /// Set the button of a title bar under the pointer. Returns whether it changed.
    pub fn set_hovered_button(&mut self, hovered: Option<(WindowId, Part)>) -> bool {
        if self.hovered_button == hovered {
            return false;
        }
        self.hovered_button = hovered;
        self.revision += 1;
        true
    }

    pub(crate) const fn hovered_button(&self) -> Option<(WindowId, Part)> {
        self.hovered_button
    }

    /// The part of a window's frame, or the title of a group, at `point` in the scene as last drawn.
    #[must_use]
    pub fn part_at(&self, scene: &SceneGraph, point: Point) -> Option<PartAt> {
        let SceneHit::Shell {
            node_id,
            tag,
            local,
        } = poise_input::hit_test_scene(scene, point)?
        else {
            return None;
        };
        if let Some((group, slot)) = slot_of_tag(tag) {
            return Some(PartAt {
                item: ItemKey::Group(group),
                part: Part::Slot(slot),
            });
        }
        let window = window_of_frame(tag)?;
        let part = self.edge.part_at(scene, window, node_id, local)?;
        Some(PartAt {
            item: ItemKey::Window(window),
            part,
        })
    }

    /// The group and the slot that a `SceneNodeKind::TabSlot` of this look stands for, from the
    /// numbers in it: `container` is the group, and `child` the window when `is_leaf`, else the
    /// container inside of the group.
    #[must_use]
    pub const fn slot_of(container: u64, child: u64, is_leaf: bool) -> (GroupId, ItemKey) {
        let item = if is_leaf {
            ItemKey::Window(WindowId(child))
        } else {
            ItemKey::Group(GroupId(child))
        };
        (GroupId(container), item)
    }

    pub fn bind_surface(&mut self, window: WindowId, surface: SurfaceId) {
        self.window_surfaces.insert(window, surface);
        self.window_surfaces_rev += 1;
        self.revision += 1;
    }

    pub fn unbind_surface(&mut self, window: WindowId) {
        self.window_surfaces.remove(&window);
        self.window_surfaces_rev += 1;
        self.revision += 1;
    }

    #[must_use]
    pub fn surface_for_window(&self, window: WindowId) -> Option<SurfaceId> {
        self.window_surfaces.get(&window).copied()
    }

    #[must_use]
    pub fn group_node_for_window(&self, window: WindowId) -> Option<SceneNodeId> {
        self.window_nodes.get(&window).map(|n| n.group_node)
    }

    #[must_use]
    pub fn node_for_window(&self, window: WindowId) -> Option<SceneNodeId> {
        self.window_nodes.get(&window).map(|n| n.surface_node)
    }

    #[must_use]
    pub fn border_node_for_window(&self, window: WindowId) -> Option<SceneNodeId> {
        self.window_nodes.get(&window).map(|n| n.border_node)
    }

    /// The glass of the tag that says what an agent does in `window`.
    #[must_use]
    pub fn tag_node_for_window(&self, window: WindowId) -> Option<SceneNodeId> {
        self.edge.tag_node(window)
    }

    /// The node that cuts `space` to its place, while it has one.
    pub(crate) fn space_clip(&self, space: SpaceId) -> Option<SceneNodeId> {
        self.space_clips.get(&space).copied()
    }

    /// The output that `space` showed on in the last pass, if it showed.
    pub(crate) fn last_shown_on(&self, space: SpaceId) -> Option<OutputId> {
        let seen = self.spaces_seen.get(&space).filter(|s| s.visible)?;
        seen.output
    }

    /// Whether the last pass had `space`, shown or not, and drew at all.
    pub(crate) fn is_known(&self, space: SpaceId) -> bool {
        let seen = self.spaces_seen.get(&space);
        seen.is_some_and(|s| s.output.is_some())
    }

    /// Whether a timed effect of the look still runs: an open, close or resize animation. The
    /// loop keeps drawing while it does; a settling window is [`Self::is_settling`].
    /// Springs of nodes and views are the scene's (`SceneGraph::has_active_animations`).
    #[must_use]
    pub fn has_running_effects(&self) -> bool {
        !self.open_anims.is_empty()
            || !self.closing_windows.is_empty()
            || !self.resize_crossfades.is_empty()
            || self.edge.running()
            || self.covers.running()
    }

    /// Whether a new window still waits to be drawn (`crate::settle`), or a resized one still
    /// shows its old snapshot while it waits for its buffer at the new size: the loop must keep
    /// making frames, even when nothing moves, until the client commits or the timeout passes.
    /// While the engine holds a transaction, the engine keeps the loop awake itself.
    #[must_use]
    pub fn is_settling(&self) -> bool {
        self.settle.is_settling()
            || self
                .resize_crossfades
                .values()
                .any(|rc| rc.fade_from_ms.is_none())
    }

    /// Whether something the look started still runs: an open, close or resize animation, or a
    /// window that settles. Springs of nodes and views are the scene's
    /// (`SceneGraph::has_active_animations`).
    #[must_use]
    pub fn has_active_visual_effects(&self) -> bool {
        !self.open_anims.is_empty()
            || self.settle.is_settling()
            || self.settle.has_below()
            || !self.closing_windows.is_empty()
            || !self.resize_crossfades.is_empty()
            || self.edge.running()
            || self.covers.running()
    }

    /// Whether a pass with only the clock moved would write nothing new for `window`: it was drawn
    /// before, and no open or show animation, crossfade, WM view or hiding ghost of it runs on
    /// time, and it is not waiting to be revealed or to take its normal height. Its springs run in
    /// the scene on their own.
    fn at_rest(&self, window: WindowId) -> bool {
        // What is around it is painted by the look, as much as shows on its way to fullscreen, and
        // its lines as long as it has a ring.
        let whole = |seen: &WindowVisualState| {
            seen.last_parts == seen.goal.parts as f32 && seen.last_framed == seen.goal.has_ring()
        };
        self.window_visuals.get(&window).is_some_and(whole)
            && !self.settle.is_opening(window)
            && !self.settle.is_below(window)
            && self.edge.at_rest(window)
            && self.covers.at_rest(window)
            && self.window_nodes.get(&window).is_some_and(|n| !n.loose)
            && !self.open_anims.contains_key(&window)
            && !self.resize_crossfades.contains_key(&window)
            && !self
                .closing_windows
                .iter()
                .any(|c| c.source_window == Some(window))
    }

    fn look_metrics(&mut self) -> &LookMetrics {
        let key = self.config.metrics_key();
        if self.metrics.0 != key {
            self.metrics = (key, self.config.metrics());
        }
        &self.metrics.1
    }

    pub(crate) fn spring_for(&self, motion: Motion) -> Transition {
        if !self.config.moves() {
            return Transition::Jump;
        }
        match motion {
            Motion::Follow => Transition::Take,
            Motion::Settle => Transition::Spring(SpringConfig {
                epsilon: self.config.spring.epsilon.max(0.25),
                ..self.config.spring
            }),
            Motion::SettleFast => Transition::Spring(self.resize_spring()),
            Motion::Jump => Transition::Jump,
        }
    }

    /// How a resize key moves something, unless that still `runs` on a softer spring: then it had a
    /// long way to go, and would jump there.
    pub(crate) fn fast_unless(&self, runs: Option<SpringConfig>) -> Transition {
        match (self.spring_for(Motion::SettleFast), runs) {
            (Transition::Spring(fast), Some(runs)) if runs.stiffness < fast.stiffness => {
                Transition::Spring(runs)
            }
            (how, _) => how,
        }
    }

    /// The spring of a resize key: critically damped, and there in about a frame (90 % of the way
    /// in 11 ms with the default `spring_stiffness`), so that the window keeps up with the key.
    fn resize_spring(&self) -> SpringConfig {
        SpringConfig::critically_damped(self.config.spring.stiffness * 320.0)
    }

    /// How a mark goes to what the user picks next: quicker than a window finds its place, slow
    /// enough for the eye to follow it across the screen.
    pub(crate) fn pick_spring(&self) -> Transition {
        if self.config.moves() {
            Transition::Spring(SpringConfig::critically_damped(
                self.config.spring.stiffness * 3.2,
            ))
        } else {
            Transition::Jump
        }
    }

    /// Where `window` is drawn, if it is.
    pub(crate) fn drawn_place(&self, window: WindowId, scene: &SceneGraph) -> Option<DrawnPlace> {
        let seen = self
            .window_visuals
            .get(&window)
            .filter(|v| v.last_visible)?;
        let node = self.window_nodes.get(&window)?.group_node;
        let in_strip = |rect: Rect| rect.translate(-seen.beside.x, -seen.beside.y);
        Some(DrawnPlace {
            drawn: in_strip(scene.frame(node)?.rect()),
            goal: in_strip(seen.goal.rect()),
            settled: !scene.frame_moves(node),
        })
    }

    /// Whether the last pass drew `window`.
    pub(crate) fn was_drawn(&self, window: WindowId) -> bool {
        let seen = self.window_visuals.get(&window);
        seen.is_some_and(|v| v.last_visible)
    }

    /// Whether the last pass drew nothing of `window` because something fullscreen covered it.
    pub(crate) fn was_under_cover(&self, window: WindowId) -> bool {
        let seen = self.window_visuals.get(&window);
        seen.is_some_and(|v| v.under_cover)
    }

    /// The surface whose picture is drawn for `window`.
    pub(crate) fn drawn_surface(&self, window: WindowId, scene: &SceneGraph) -> Option<SurfaceId> {
        scene
            .get(self.window_nodes.get(&window)?.surface_node)?
            .kind
            .surface_id()
            .or_else(|| self.surface_for_window(window))
    }

    /// Whether `window` has opened: it does not wait for its first buffer, nor grow or fade in.
    pub(crate) fn is_drawn_whole(&self, window: WindowId) -> bool {
        !self.settle.is_opening(window) && !self.open_anims.contains_key(&window)
    }

    /// Whether `p` is drawn now.
    fn placement_visible(&self, desktop: &Desktop, p: &Placement, scene: &SceneGraph) -> bool {
        self.window_shows(p) > 0.0
            && p.view.is_none_or(|v| v.is_visible())
            && self.space_visible(desktop, p.space, scene)
    }

    /// Let what cuts a space go along to its new output, in step with its windows. One that is not
    /// `clipped` there is not cut on the way either.
    fn move_cut(&self, space: &Space, clipped: bool, group: SceneNodeId, scene: &mut SceneGraph) {
        if let Some(clip) = self.space_clip(space.id) {
            if clipped {
                set_node_rect(scene, clip, space.clip, true, self.config.spring);
            } else if scene.get(clip).is_some_and(|n| n.clip_rect.is_some())
                && let Some(n) = scene.get_mut(clip)
            {
                n.clip_rect = None;
            }
        }
        if scene.get(group).is_some_and(|n| n.only_output.is_some())
            && let Some(n) = scene.get_mut(group)
        {
            n.only_output = None;
        }
    }

    /// [`Self::reconcile`], but only when it could change something: `desktop_rev` (how often
    /// the desktop was made, `DesktopCache::builds`), the outputs and focused output of `World`,
    /// the surroundings, the look's own state or
    /// a window's surface (whether it has a buffer or subsurfaces) changed, or something moves
    /// or runs on time. A buffer commit or a pointer motion that changes none of that walks
    /// nothing. Returns whether it ran. It leaves the damage diff to the caller, who diffs once
    /// per frame after the scene's springs moved ([`SceneGraph::commit_damage_diff`]).
    pub fn reconcile_if_changed(
        &mut self,
        desktop_rev: u64,
        desktop: &Desktop,
        world: &World,
        around: &Surroundings<'_>,
        scene: &mut SceneGraph,
        now_ms: u64,
    ) -> bool {
        let outputs = || world.outputs().map(|(id, o)| (id, o.rect, o.scale));
        let focused_output = world.seat().focused_output;
        let moving = scene.has_active_animations() || self.has_active_visual_effects();
        let surfaces = self.surface_facts(scene);
        // What the look reads is as it was; `same` also needs the last pass to have been at rest,
        // so that the pass after movement stops still runs.
        let inputs_same = self.last_inputs.as_ref().is_some_and(|last| {
            last.desktop_rev == desktop_rev
                && last.revision == self.revision
                && last.surfaces == surfaces
                && last.focused_output == focused_output
                && last.outputs.iter().copied().eq(outputs())
                && &last.held == around.held
                && last.config == self.config
                && &scene.layer_effects == around.layer_effects
        });
        let same = inputs_same && self.last_inputs.as_ref().is_some_and(|last| !last.moving);
        if same && !moving {
            return false;
        }
        // The caller diffs the damage once per frame, after the springs moved (`sync_scene`):
        // a diff here as well walked and fingerprinted every node twice a frame. When only time
        // moved, the windows that nothing animates are drawn as they were.
        self.reconcile_nodes(desktop, world, around, scene, now_ms, inputs_same);
        match &mut self.last_inputs {
            Some(last) => {
                last.desktop_rev = desktop_rev;
                last.revision = self.revision;
                last.surfaces = surfaces;
                last.focused_output = focused_output;
                if !last.outputs.iter().copied().eq(outputs()) {
                    last.outputs.clear();
                    last.outputs.extend(outputs());
                }
                if &last.held != around.held {
                    last.held.clone_from(around.held);
                }
                if last.config != self.config {
                    last.config.clone_from(&self.config);
                }
                last.moving = moving;
            }
            None => {
                self.last_inputs = Some(LastInputs {
                    desktop_rev,
                    outputs: outputs().collect(),
                    focused_output,
                    held: around.held.clone(),
                    surfaces,
                    revision: self.revision,
                    config: self.config.clone(),
                    moving,
                });
            }
        }
        true
    }

    /// Forget what was drawn last, so that the next [`Self::reconcile_if_changed`] runs.
    pub fn invalidate(&mut self) {
        self.revision += 1;
    }

    /// What `reconcile` reads of the windows' surfaces (which surface, whether it has a buffer
    /// and subsurfaces), and whether it is mapped, folded into one number.
    /// Kept while no surface and no window's surface changed (a drag step changes neither).
    #[must_use]
    pub fn surface_facts(&self, scene: &SceneGraph) -> u64 {
        let key = (scene.surfaces.generation(), self.window_surfaces_rev);
        if let Some((generation, rev, facts)) = self.facts_memo.get()
            && (generation, rev) == key
        {
            debug_assert_eq!(
                facts,
                self.surface_facts_anew(scene),
                "a surface changed unseen"
            );
            return facts;
        }
        let facts = self.surface_facts_anew(scene);
        self.facts_memo.set(Some((key.0, key.1, facts)));
        facts
    }

    /// [`Self::surface_facts`] from the surfaces themselves.
    fn surface_facts_anew(&self, scene: &SceneGraph) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = poise_scene::Fingerprint::default();
        for (&win, &sid) in &self.window_surfaces {
            let source = scene.surfaces.get(sid);
            let has_buffer = source.and_then(|s| s.effective_buffer(false)).is_some();
            let mapped = source.is_some_and(|s| s.live_buffer.is_some());
            let has_subsurfaces = source.is_some_and(poise_scene::SurfaceSource::has_subsurfaces);
            (win, sid, has_buffer, mapped, has_subsurfaces).hash(&mut hasher);
        }
        hasher.finish()
    }

    /// Draw `desktop` into `scene`: spring targets, heights, rings and tags with the style
    /// overrides, the spaces that show moved, and the titles of groups.
    pub fn reconcile(
        &mut self,
        desktop: &Desktop,
        world: &World,
        around: &Surroundings<'_>,
        scene: &mut SceneGraph,
        now_ms: u64,
    ) {
        self.reconcile_nodes(desktop, world, around, scene, now_ms, false);
        // Diff per-node world-space AABBs and visual fingerprints to emit exact tight damage.
        let _ = scene.commit_damage_diff();
    }

    /// [`Self::reconcile`] without the damage diff, for a caller that diffs once per frame.
    ///
    /// `only_time_moved`: nothing the look reads changed since the last pass, only the clock (an
    /// open or close transition, a crossfade, springs). A window that nothing animates is then
    /// left as it is: drawing it again would write what it already holds. At 40 windows that was
    /// most of the cost of each frame of a transition.
    fn reconcile_nodes(
        &mut self,
        desktop: &Desktop,
        world: &World,
        around: &Surroundings<'_>,
        scene: &mut SceneGraph,
        now_ms: u64,
        only_time_moved: bool,
    ) {
        scene.set_layer_effects(around.layer_effects.clone());
        let output_rect = self.draw_background(world, scene);
        self.output_rects.clear();
        self.output_rects
            .extend(world.outputs().map(|(id, o)| (id, o.rect)));

        if scene.is_between_frames() && !only_time_moved {
            self.catch_up(scene, now_ms);
        }
        self.step_journeys(desktop, scene, now_ms);
        self.loosen_windows(desktop, scene);
        self.step_passages(desktop, world, around.held, scene, now_ms);

        // Settle: the engine's held windows and the tiled windows of their spaces keep their old
        // rects; new windows wait until they are let go and have content.
        {
            let nodes = &self.window_nodes;
            let surfaces = &self.window_surfaces;
            self.settle.begin(
                desktop,
                |w| nodes.contains_key(&w),
                |w| {
                    surfaces
                        .get(&w)
                        .and_then(|&s| scene.surfaces.get(s))
                        .and_then(|s| s.effective_buffer(false))
                        .is_some()
                },
                around.held,
                self.config.settle_timeout_ms,
                now_ms,
            );
        }
        for space in self.passages.waiting_travellers() {
            self.settle.hold_space(space);
        }

        self.update_spaces(desktop, world, scene, now_ms);
        self.step_covers(desktop, world, around.held, scene, now_ms);
        self.update_heights(desktop);
        self.look_metrics();
        self.edge.begin(desktop, &self.config, now_ms);

        // Advance and prune active closing/hiding window ghost animations.
        self.step_closing_windows(scene, now_ms);
        self.drop_gone_windows(desktop, scene, now_ms);

        // A settle can end on its timeout with nothing else changed: then every window may move.
        let skip_at_rest = only_time_moved
            && !self.settle.is_settling()
            && !self.passages.ended
            && !self.covers.ended;

        // What comes out from behind a tab to a place of its own is uncovered as a new window is.
        for p in desktop.placements() {
            let tiled = p.plan.states.tiled != Edges::NONE && !p.plan.states.fullscreen;
            if tiled && self.changes_place_unseen(p) == Some(Unseen::Before) {
                self.settle.put_below(p.window);
            }
        }

        // New windows come last, so they see where the others are drawn this frame.
        let mut order = std::mem::take(&mut self.window_order);
        order.clear();
        let opening = |item: &Item| matches!(item, Item::Window(p) if self.settle.is_opening(p.window) || self.settle.is_below(p.window));
        order.extend((0..desktop.items.len()).filter(|&i| !opening(&desktop.items[i])));
        order.extend((0..desktop.items.len()).filter(|&i| opening(&desktop.items[i])));
        for &index in &order {
            let Item::Window(p) = &desktop.items[index] else {
                continue;
            };
            // A space that fades in or out is a spring in the scene: a window at rest in it is
            // drawn or hidden as that fade crosses zero, so its pass runs when that flips.
            let travels = self.passages.travels(p.space);
            if skip_at_rest
                && !travels
                && self.at_rest(p.window)
                && self.window_visuals.get(&p.window).is_some_and(|pv| {
                    pv.last_visible == self.placement_visible(desktop, p, scene)
                        && pv.last_shows == self.window_shows(p)
                })
            {
                continue;
            }
            self.reconcile_window(desktop, p, self.heights[index], around, scene, now_ms);
        }
        self.window_order = order;

        // Reconcile Tabbed / Stacked container header bars (each above its own windows).
        let glass = around.layer_effects;
        self.draw_edge_strips(desktop, glass, scene, now_ms);
        // The output that something is on, to keep a tag on it.
        let bounds = |rect: Rect| {
            let center = rect.center();
            world
                .outputs()
                .map(|(_, o)| o.rect)
                .find(|o| o.contains(center))
                .unwrap_or(output_rect)
        };
        self.draw_overviews(desktop, glass, scene, now_ms);
        self.draw_edge_panels(desktop, glass, bounds, scene, now_ms);
        self.place_panels(world, scene);
        self.arrangement = desktop.arrangement;
    }

    /// The background and the root cover the output where the user is. Returns its rect.
    fn draw_background(&mut self, world: &World, scene: &mut SceneGraph) -> Rect {
        let output_rect = world
            .seat()
            .focused_output
            .and_then(|o| world.output(o))
            .map(|o| o.rect)
            .unwrap_or_else(|| Rect::new(0.0, 0.0, 1280.0, 720.0));

        if scene
            .get(scene.root)
            .is_some_and(|root| !root.local_rect.approx_eq(output_rect, 1e-4))
            && let Some(root) = scene.get_mut(scene.root)
        {
            root.local_rect = output_rect;
        }

        // Ensure background node exists at bottom z_index.
        let bg_kind = SceneNodeKind::SolidRect {
            color: self.config.background_color,
        };
        let bg_id = match self.background_node {
            Some(id) if scene.get(id).is_some() => id,
            _ => {
                let id = scene.add_node(scene.root, bg_kind.clone(), output_rect);
                if let Some(n) = scene.get_mut(id) {
                    n.z_index = -1000;
                }
                self.background_node = Some(id);
                id
            }
        };
        if scene
            .get(bg_id)
            .is_some_and(|bg| !bg.local_rect.approx_eq(output_rect, 1e-4) || bg.kind != bg_kind)
            && let Some(bg) = scene.get_mut(bg_id)
        {
            bg.local_rect = output_rect;
            bg.kind = bg_kind;
        }
        output_rect
    }

    /// Take everything drawn out of the scene, as when another look takes over.
    pub fn clear(&mut self, scene: &mut SceneGraph) {
        let edge = std::mem::take(&mut self.edge);
        let groups = std::mem::take(&mut self.space_groups);
        let clips = std::mem::take(&mut self.space_clips);
        let nodes = edge
            .nodes()
            .chain(self.closing_windows.drain(..).map(|w| w.group_node))
            .chain(std::mem::take(&mut self.overview).nodes())
            .chain(std::mem::take(&mut self.journeys).nodes())
            .chain(self.background_node.take())
            .collect::<Vec<_>>();
        for (_, window) in std::mem::take(&mut self.window_nodes) {
            scene.remove_node(window.group_node);
        }
        // Spaces last: windows are in them.
        for id in nodes
            .into_iter()
            .chain(groups.into_values())
            .chain(clips.into_values())
        {
            scene.remove_node(id);
        }
        self.window_visuals.clear();
        self.open_anims.clear();
        self.resize_crossfades.clear();
        self.covers = Covers::default();
        self.passages = Passages::default();
        self.returning.clear();
        for seen in self.spaces_seen.values_mut() {
            // Where they go while another look draws is no move.
            seen.output = None;
        }
        self.invalidate();
    }
}

#[cfg(test)]
mod tests;
