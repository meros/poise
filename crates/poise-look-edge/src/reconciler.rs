//! The look as a whole: takes a desktop and the time, and gives the nodes of the scene new goals.
//! What is on and around the windows is drawn by [`crate::edge`].

mod config;
mod ghosts;
mod held;
mod nodes;
mod resize;
mod spaces;

use std::collections::{BTreeMap, BTreeSet};

use poise_desktop::{
    Desktop, FrameKind, GroupId, Item, ItemKey, LookMetrics, Motion, Placement, Shown, Space,
    SpaceId, View,
};
use poise_math::{Mat4, Point, Rect, SpringConfig, Squircle};
use poise_scene::{
    CrossfadeParams, NodeView, SceneGraph, SceneNodeId, SceneNodeKind, SurfaceId, Transition,
};
use poise_shell::{Edges, World};
use poise_types::{OutputId, WindowId};

use crate::cover::{self, Covers, DrawnPlace, Dress};
use crate::edge::{self, EdgeState, Place};
use crate::journey::Journeys;
use crate::overview::OverviewState;
use crate::passage::Passages;
use crate::settle::Settle;
use config::MetricsKey;
use ghosts::ClosingWindowAnim;
use nodes::WindowNodes;
use resize::ResizeCrossfadeAnim;
use spaces::SpaceSeen;

pub use config::ReconcilerConfig;
pub(crate) use nodes::{
    remove_aux_node, set_node_rect, shadow_rect, ungroup, update_node_if_changed,
};
pub use poise_desktop::Surroundings;
pub use resize::ResizeKind;

#[derive(Debug, Clone, Copy)]
struct OpenAnim {
    started_ms: u64,
    duration_ms: f32,
    /// `true` inside `Tabbed` / `Stacked` containers: fade in at full width flush with the tab
    /// bar without scaling (SwayFX PR #48).
    fade_only: bool,
    scale_start: f32,
}

impl OpenAnim {
    fn eval(self, now_ms: u64) -> (f32, f32, bool) {
        let t = ((now_ms.saturating_sub(self.started_ms) as f32) / self.duration_ms.max(1.0))
            .clamp(0.0, 1.0);
        let eased = edge::arriving(t);
        let scale = if self.fade_only {
            1.0
        } else {
            self.scale_start + (1.0 - self.scale_start) * eased
        };
        (scale, eased, t >= 1.0)
    }
}

#[derive(Debug, Clone, Copy)]
struct WindowVisualState {
    last_target_rect: Rect,
    last_content_rect: Rect,
    last_visible: bool,
    last_in_tabbed: bool,
    last_floating: bool,
    last_base_z: i32,
    last_outer_clip: Option<Squircle>,
    last_inner_clip: Option<Squircle>,
    had_buffer: bool,
    /// Waiting for the client's first buffer so open animation starts on frame 1 at target size.
    open_pending: bool,
    last_open_scale: f32,
    last_open_alpha: f32,
    /// The frame it has where it is going.
    dress: Dress,
    /// How much of it showed, below something fullscreen that comes.
    last_shows: f32,
    /// Not drawn only because something fullscreen covers it.
    under_cover: bool,
}

/// Marks the hit tags of tab slots ([`SceneReconciler::tab_tag`]).
const TAB_TAG: u64 = 1 << 63;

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
    /// Bumped by every change of the look's own state made from outside (hover, surfaces
    /// bound), so [`Self::reconcile_if_changed`] sees it.
    revision: u64,
    /// What `reconcile` read the last time it ran.
    last_inputs: Option<LastInputs>,
    /// New windows not drawn yet, and the windows that keep their old rect meanwhile.
    pub(crate) settle: Settle,
    /// The order windows are drawn in this frame, those that open last. Kept to reuse the memory.
    window_order: Vec<usize>,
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
            heights: Vec::new(),
            edge: EdgeState::default(),
            covers: Covers::default(),
            overview: OverviewState::default(),
            passages: Passages::default(),
            journeys: Journeys::default(),
            metrics,
            output_metrics: BTreeMap::new(),
            hovered_tab: None,
            revision: 0,
            last_inputs: None,
            settle: Settle::default(),
            window_order: Vec::new(),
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

    /// The hit tag of a tab slot (contract 1, `HitTag::Shell`): the engine hands it to the shell,
    /// which turns it back with [`Self::slot_of_tag`]. Bit 63 marks a tab slot of this look,
    /// bit 62 a window, bits 31 to 61 the group and bits 0 to 30 the window or inner group. Ids
    /// are counters that never come near 2^31 in one session.
    #[must_use]
    pub const fn tab_tag(group: GroupId, item: ItemKey) -> u64 {
        const MASK: u64 = (1 << 31) - 1;
        let (leaf, child) = match item {
            ItemKey::Window(w) => (1, w.raw()),
            ItemKey::Group(g) => (0, g.raw()),
        };
        debug_assert!(group.raw() <= MASK && child <= MASK);
        TAB_TAG | (leaf << 62) | ((group.raw() & MASK) << 31) | (child & MASK)
    }

    /// The group and the slot a [`Self::tab_tag`] stands for; `None` for any other tag.
    #[must_use]
    pub const fn slot_of_tag(tag: u64) -> Option<(GroupId, ItemKey)> {
        const MASK: u64 = (1 << 31) - 1;
        if tag & TAB_TAG == 0 {
            return None;
        }
        let child = tag & MASK;
        let group = (tag >> 31) & MASK;
        Some(Self::slot_of(group, child, tag & (1 << 62) != 0))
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
        self.window_visuals.contains_key(&window)
            && !self.settle.is_opening(window)
            && !self.settle.is_below(window)
            && self.edge.at_rest(window)
            && self.covers.at_rest(window)
            && self
                .window_nodes
                .get(&window)
                .is_some_and(|n| n.view_node.is_none())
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
            Motion::Follow => Transition::Follow,
            Motion::Settle => Transition::Spring(SpringConfig {
                epsilon: self.config.spring.epsilon.max(0.25),
                ..self.config.spring
            }),
            Motion::SettleFast => Transition::Spring(self.snappy_spring()),
            Motion::Jump => Transition::Jump,
        }
    }

    /// The spring of a resize key: about three times as stiff, and critically damped.
    fn snappy_spring(&self) -> SpringConfig {
        SpringConfig::critically_damped(
            (self.config.spring.stiffness * 3.2).max(self.config.spring.stiffness),
        )
    }

    /// Where `window` is drawn, if it is.
    pub(crate) fn drawn_place(&self, window: WindowId, scene: &SceneGraph) -> Option<DrawnPlace> {
        let seen = self
            .window_visuals
            .get(&window)
            .filter(|v| v.last_visible)?;
        let node = scene.get(self.window_nodes.get(&window)?.group_node)?;
        Some(DrawnPlace {
            drawn: node.local_rect,
            goal: seen.last_target_rect,
            dress: seen.dress,
            settled: node.anim_rect.as_ref().is_none_or(|s| s.is_settled()),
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
    #[allow(clippy::too_many_lines)]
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

        // Background and root cover the output where the user is.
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

        self.note_crossing_places(desktop, scene);
        self.step_journeys(desktop, scene, now_ms);
        self.step_passages(desktop, world, around.held, scene);
        self.update_spaces(desktop, world, scene, now_ms);
        self.step_covers(desktop, world, around.held, scene, now_ms);
        self.update_heights(desktop);
        self.look_metrics();
        self.edge.begin(desktop, &self.config, now_ms);

        let live_windows: BTreeSet<WindowId> = desktop.placements().map(|p| p.window).collect();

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

        // Advance and prune active closing/hiding window ghost animations.
        self.step_closing_windows(scene, now_ms);

        // Remove stale window nodes, spawning a closing animation when appropriate.
        let stale: Vec<WindowId> = self
            .window_nodes
            .keys()
            .copied()
            .filter(|w| !live_windows.contains(w))
            .collect();
        for win in stale {
            let prev_vis = self.window_visuals.remove(&win);
            let prev_open = self.open_anims.remove(&win);
            self.resize_crossfades.remove(&win);
            self.edge.forget(win);
            let sid = self.window_surfaces.remove(&win);
            self.window_surfaces_rev += 1;
            if let Some(mut nodes) = self.window_nodes.remove(&win) {
                // The close animation runs on the window group, at its layout place.
                nodes.unwrap_view(scene);
                // The engine keeps the picture of a window that went under an id of its own.
                let sid = scene
                    .get(nodes.surface_node)
                    .and_then(|n| n.kind.surface_id())
                    .or(sid);
                let spawned_close = self.config.close_ms() > 0.0
                    && prev_vis.is_some_and(|v| v.last_visible && v.had_buffer)
                    && sid.is_some_and(|s| {
                        self.try_spawn_closing_from_nodes(
                            scene,
                            nodes,
                            s,
                            prev_vis.expect("checked"),
                            prev_open,
                            now_ms,
                        )
                    });
                if !spawned_close {
                    nodes.remove_all(scene);
                }
            }
        }

        let open_duration_ms = self.config.open_ms();
        let close_duration_ms = self.config.close_ms();
        let moves = self.config.moves();
        let open_scale_cfg = self.config.open_scale.clamp(0.5, 1.0);

        // A settle can end on its timeout with nothing else changed: then every window may move.
        let skip_at_rest = only_time_moved
            && !self.settle.is_settling()
            && !self.passages.ended
            && !self.covers.ended;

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
            let win = p.window;
            // A space that fades in or out is a spring in the scene: a window at rest in it is
            // drawn or hidden as that fade crosses zero, so its pass runs when that flips.
            let travels = self.passages.travels(p.space);
            if skip_at_rest
                && !travels
                && self.at_rest(win)
                && self.window_visuals.get(&win).is_some_and(|pv| {
                    pv.last_visible == self.placement_visible(desktop, p, scene)
                        && pv.last_shows == self.window_shows(p)
                })
            {
                continue;
            }
            let parent = p
                .space
                .and_then(|s| self.space_groups.get(&s).copied())
                .unwrap_or(scene.root);
            // Let go over a picture, or moved from another one, it flies there above all of them,
            // and is in it once it is there: the picture would cut it.
            let picture = (p.space.and_then(|s| desktop.space(s))).filter(|s| s.picture.is_some());
            let flight = self.flight(p, picture, parent, scene);
            let parent = flight.map_or(parent, |f| f.above);
            let in_moved_space = parent != scene.root;
            let visible = self.placement_visible(desktop, p, scene);
            // Its space stays on screen: the window itself went, by a tab or the scratchpad.
            let space_stays = p
                .space
                .is_none_or(|s| desktop.space(s).is_some_and(|s| s.view.is_visible()));
            let in_tabbed = p.group.is_some();
            // Covers its output alone, and is drawn without any decoration.
            let is_fullscreen = p.frame.kind == FrameKind::Fullscreen;
            let is_floating = p.plan.states.tiled == Edges::NONE && !p.plan.states.fullscreen;
            let prev_vis = self.window_visuals.get(&win).copied();
            let crossing = self.covers.is_crossing(win);
            // While the engine holds it, or a tiled window of its space, it keeps the rect it had.
            // One that becomes fullscreen, or stops being it, starts at once: its old content
            // goes along until the client has drawn the new one.
            let (target_rect, content_rect) = if crossing {
                self.settle.let_go(win);
                None
            } else {
                self.settle.hold(
                    win,
                    p.space,
                    travels || !is_floating && !is_fullscreen,
                    prev_vis.map(|pv| (pv.last_target_rect, pv.last_content_rect)),
                )
            }
            .unwrap_or((p.outer, p.content));
            // Held by the pointer (`Follow`) or let go by it (`Jump`): each new place is drawn at
            // once, with everything of the window, for a move as for a resize.
            let placed_at_once = (matches!(p.motion, Motion::Follow | Motion::Jump)
                || p.carried.is_some())
                && prev_vis.is_some_and(|pv| pv.last_target_rect != target_rect);
            // What nobody sees below something fullscreen is in its place when it shows again.
            let shows = self.window_shows(p);
            let under_cover = matches!(p.shown, Shown::Covered | Shown::Normal) && shows <= 0.0;
            let unseen = under_cover || prev_vis.is_some_and(|pv| pv.under_cover);
            let animate_node = self.config.animate_layout
                && (!in_moved_space || crossing || picture.is_some() || travels)
                && !placed_at_once
                && !unseen;
            // Its picture grows and fades, and its rect glides: each has a time of its own.
            let opens = animate_node && open_duration_ms > 0.0;
            let glides = animate_node && moves;
            let surface_id = match self.window_surfaces.get(&win) {
                Some(&sid) => sid,
                None => {
                    let sid = scene.surfaces.create_surface();
                    self.window_surfaces.insert(win, sid);
                    self.window_surfaces_rev += 1;
                    sid
                }
            };

            let has_buffer = scene
                .surfaces
                .get(surface_id)
                .and_then(|s| s.effective_buffer(false))
                .is_some();
            let has_subsurfaces = scene
                .surfaces
                .get(surface_id)
                .is_some_and(poise_scene::SurfaceSource::has_subsurfaces);
            // A new window is drawn, frame and ring with it, once its client committed (or the
            // settle timeout passed): below the windows that still cover its rect, until they are
            // gone. Decided also while hidden, so a window that opens on a hidden space stops
            // settling.
            let visible = self.settle.reveal(win) && visible;
            let covered = self.settle.is_below(win)
                && !is_floating
                && !is_fullscreen
                && self.covers_shown_tiled(win, parent, target_rect, scene);
            let base_z = self
                .settle
                .height_below(win, covered)
                .unwrap_or(self.heights[index]);
            let use_frozen = around.held.contains(&win);
            let style = &p.frame.style;

            let goal = Dress {
                border: self.metrics.1.border_width(p.frame.kind, style),
                radius: if is_fullscreen {
                    0.0
                } else {
                    style.corner_radius.unwrap_or(self.config.corner_radius)
                },
                parts: if is_fullscreen { 0.0 } else { 1.0 },
            };
            let drawn_now = self
                .window_nodes
                .get(&win)
                .and_then(|n| scene.get(n.group_node))
                .map_or(target_rect, |n| n.local_rect);
            let dress = self
                .covers
                .crossing(win)
                .map_or(goal, |c| c.dress(goal, drawn_now));
            let border_w = dress.border;
            let corner_radius = dress.radius;
            let outer_clip = if corner_radius > 0.01 {
                Some(self.config.window_corner(corner_radius))
            } else {
                None
            };
            let inner_radius = (corner_radius - border_w).max(0.0);
            let inner_clip = if inner_radius > 0.01 {
                Some(self.config.window_corner(inner_radius))
            } else {
                None
            };

            // A ring, not a filled rectangle: nothing may sit behind a translucent window but
            // the desktop.
            let moving = self.window_nodes.get(&win).is_some_and(|n| {
                scene
                    .get(n.group_node)
                    .and_then(|g| g.anim_rect.as_ref())
                    .is_some_and(|s| !s.is_settled())
                    || (n.carried && p.carried.is_none())
            });
            let frame = self.edge_frame(p, desktop, goal.border, moving, visible, now_ms);
            // On the small copy the ring keeps its width on screen: it grows outwards.
            let ring_out = match (p.carried, p.view) {
                (Some(_), Some(view)) => border_w * (1.0 / view.scale.max(0.1) - 1.0),
                _ => 0.0,
            };
            let ring_clip = outer_clip.map(|_| self.config.window_corner(corner_radius + ring_out));
            let border_kind = SceneNodeKind::HaloOutline {
                color: frame.ring,
                thickness: border_w + ring_out,
                rim_highlight: 0.0,
                heavy: frame.heavy.clone(),
            };

            let mut blur = self.config.blur;
            if let Some(override_blur) = style.blur {
                blur.enabled = override_blur;
            }
            let blur_kind = SceneNodeKind::BackdropBlur {
                surface: surface_id,
                blur,
                // A tiled window has nothing but the desktop behind it, except while tiles move
                // across each other: the scene shows what is under it then.
                xray: blur.xray || !(is_floating || p.carried.is_some()),
            };
            let shadow = frame.shadow;
            let shadow_color = shadow.color_for(p.in_focus);
            let shadow_kind = SceneNodeKind::WindowShadow {
                color: shadow_color,
                blur_radius: shadow.blur_radius,
                offset: shadow.offset,
            };
            let has_shadow = shadow.enabled && shadow_color.a > 0.0;
            let shadow_rect = shadow_rect(target_rect, &shadow);

            let group_kind = SceneNodeKind::Group {
                offscreen_required: outer_clip.is_some_and(|c| !c.is_sharp()) && has_subsurfaces,
            };

            let is_new_window = !self.window_nodes.contains_key(&win);

            let mut entry = *self.window_nodes.entry(win).or_insert_with(|| {
                let group_node = scene.add_node(parent, group_kind.clone(), target_rect);
                // Of one height inside the WindowGroup, nodes are painted in this order.
                let blur_node = scene.add_node(group_node, blur_kind.clone(), content_rect);
                let shadow_node = scene.add_node(group_node, shadow_kind.clone(), shadow_rect);
                let border_node = scene.add_node(group_node, border_kind.clone(), target_rect);
                let surface_node = scene.add_node(
                    group_node,
                    SceneNodeKind::SurfaceInstance {
                        surface: surface_id,
                        window: Some(win),
                        use_frozen_snapshot: use_frozen,
                    },
                    content_rect,
                );
                WindowNodes {
                    group_node,
                    blur_node,
                    shadow_node,
                    border_node,
                    surface_node,
                    view_node: None,
                    carried: false,
                }
            });
            // Where the copy that the pointer let go of was drawn last.
            let let_go_at = (entry.carried && p.carried.is_none())
                .then(|| scene.world_bounds(entry.group_node))
                .flatten();
            // Shown moved or scaled by the WM (`poise_window_scale`, an overview): a view node
            // between the space and the window group. The client is not told; hits go through
            // the drawn scene. Back at rest, the group goes back to its space.
            if entry.view_node.is_some_and(|n| scene.get(n).is_none()) {
                entry.view_node = None;
            }
            let view_at_rest = p.view.is_none_or(|v| {
                v.scale == 1.0 && v.offset == poise_math::Point::ZERO && v.opacity == 1.0
            });
            if !view_at_rest && entry.view_node.is_none() {
                // Picked up from a picture, it starts from there.
                let from = (scene.get(entry.group_node).and_then(|n| n.parent))
                    .filter(|_| p.carried.is_some())
                    .unwrap_or(parent);
                let node = scene.add_node(
                    from,
                    SceneNodeKind::Group {
                        offscreen_required: false,
                    },
                    target_rect,
                );
                // A new view starts at rest, so the first change animates from the window as it
                // was.
                scene.move_view(
                    node,
                    NodeView::REST,
                    target_rect.center(),
                    Transition::Jump,
                    now_ms,
                );
                entry.view_node = Some(node);
            }
            if let Some(node) = entry.view_node {
                if scene.get(node).and_then(|n| n.parent) != Some(parent) {
                    if p.carried.is_some() || entry.carried {
                        scene.reparent_view(node, parent);
                    } else {
                        scene.reparent(node, parent);
                    }
                }
                if let Some(n) = scene.get_mut(node)
                    && (n.z_index != base_z || n.local_rect != target_rect)
                {
                    n.z_index = base_z;
                    n.local_rect = target_rect;
                }
                let view = p.view.unwrap_or(View::REST);
                let motion = if p.view.is_some() {
                    view.motion
                } else {
                    Motion::Settle
                };
                let to = NodeView {
                    offset: view.offset,
                    scale: view.scale,
                    opacity: view.opacity,
                };
                if let Some(pivot) = p.carried {
                    entry.carried = true;
                    let rest = self.spring_for(Motion::Settle);
                    scene.carry_view(node, to, pivot, rest, now_ms);
                } else if entry.carried && self.settle.is_held(win) {
                    // Let go, and its new place waits for the clients: so does the copy.
                } else {
                    // Another pivot would move what is drawn scaled.
                    let pivot = entry
                        .carried
                        .then_some(node)
                        .and_then(|n| scene.view_pivot(n))
                        .unwrap_or(target_rect.center());
                    let to = flight.map_or(to, |f| f.view(pivot));
                    scene.move_view(node, to, pivot, self.spring_for(motion), now_ms);
                    if view_at_rest && flight.is_none() && scene.node_view_settled(node) {
                        entry.unwrap_view(scene);
                    }
                }
            }
            let group_parent = entry.view_node.unwrap_or(parent);
            if scene.get(entry.group_node).and_then(|n| n.parent) != Some(group_parent) {
                scene.reparent(entry.group_node, group_parent);
            }
            // The still space above a strip has other coordinates than the strip: it stays where
            // it was on screen, and goes on from there.
            if let Some(before) = self.covers.take_drawn_at(win)
                && let Some(now) = scene.world_bounds(entry.group_node)
                && let Some(c) = self.covers.crossing(win)
            {
                let (dx, dy) = (before.x - now.x, before.y - now.y);
                if dx.abs() > 0.5 || dy.abs() > 0.5 {
                    cover::shift_tree(scene, entry.group_node, dx, dy);
                    c.shift(dx, dy);
                }
            }

            // Cancel any hiding ghost for this window if it became visible again (e.g. rapid tab
            // flip).
            if visible {
                self.cancel_hiding_ghost(scene, win);
            }

            // 1. Open / Show / Hide transition state machine (SwayFX PR #48):
            //    - New windows wait until their first buffer commits (correct size from frame 1).
            //    - Tabbed/stacked windows fade in/out at full size without scaling.
            //    - Tiled/floating windows scale + fade smoothly.
            let rect_size_changed = prev_vis.is_some_and(|pv| {
                (pv.last_content_rect.w - content_rect.w).abs() > 0.5
                    || (pv.last_content_rect.h - content_rect.h).abs() > 0.5
            });
            let mut next_open_pending = prev_vis.is_some_and(|pv| pv.open_pending);
            let open_anim = OpenAnim {
                started_ms: now_ms,
                duration_ms: open_duration_ms,
                fade_only: in_tabbed,
                scale_start: if in_tabbed { 1.0 } else { open_scale_cfg },
            };

            if is_new_window {
                if opens {
                    if visible && has_buffer {
                        self.open_anims.insert(win, open_anim);
                        next_open_pending = false;
                    } else {
                        next_open_pending = true;
                    }
                }
            } else if next_open_pending {
                if !opens || rect_size_changed {
                    // Already resized before first observed buffer or animations disabled.
                    next_open_pending = false;
                } else if visible && has_buffer {
                    self.open_anims.insert(win, open_anim);
                    next_open_pending = false;
                }
            } else if let Some(pv) = prev_vis {
                // Show / Hide on an already-mapped window (tab switch or scratchpad toggle).
                if !pv.last_visible && visible && opens && has_buffer && !is_fullscreen {
                    // Another tab shows in one frame.
                    if is_floating {
                        self.open_anims.insert(win, open_anim);
                    }
                } else if pv.last_visible
                    && !visible
                    && space_stays
                    && animate_node
                    && close_duration_ms > 0.0
                    && pv.had_buffer
                    && !is_fullscreen
                    && p.shown != Shown::Covered
                    && pv.last_floating
                {
                    let prev_open = self.open_anims.remove(&win);
                    self.try_spawn_hiding_ghost(
                        scene,
                        win,
                        entry,
                        surface_id,
                        pv,
                        prev_open,
                        now_ms,
                        close_duration_ms,
                    );
                }
            }

            if !opens || !visible {
                self.open_anims.remove(&win);
            }
            // A window going to or from fullscreen changes size like any other: it cross-fades.
            if (!glides || !visible) && self.resize_crossfades.remove(&win).is_some() {
                scene.surfaces.clear_resize_snapshot(surface_id);
            }

            // Evaluate active Open/Show animation (if any).
            let mut open_just_finished = false;
            let (open_scale, open_alpha) = if let Some(anim) = self.open_anims.get(&win).copied() {
                let (s, a, done) = anim.eval(now_ms);
                if done || rect_size_changed {
                    self.open_anims.remove(&win);
                    open_just_finished = done && !rect_size_changed;
                    (1.0, 1.0)
                } else {
                    (s, a)
                }
            } else {
                (1.0, 1.0)
            };
            let open_scaling = (open_scale - 1.0).abs() > 1e-4;

            // 2. A size change never stretches (docs/ENGINE_AND_SHELL.md, "Never stretch"): the
            //    clip moves from the old rect to the new one, and the content cross-fades from a
            //    snapshot of the old buffer to the new buffer, each drawn 1:1 at its own size. The
            //    fade starts when the client's new buffer arrives, or when the settle timeout
            //    passes for a client that is slow to draw.
            let current_anim_rect = scene
                .get(entry.surface_node)
                .map_or(content_rect, |n| n.local_rect);
            let resized_by_key = p.motion == Motion::SettleFast
                && prev_vis.is_some_and(|pv| pv.last_target_rect != target_rect);

            if glides && visible && rect_size_changed && has_buffer {
                if let Some(kind) = ResizeKind::classify(current_anim_rect, content_rect) {
                    // Adopt the pre-resize snapshot (reuse existing valid snapshot on rapid
                    // mid-flight interruptions if the client hasn't committed a fresh frame yet).
                    let running = self.resize_crossfades.get(&win).copied();
                    let existing_snap = running.map(|rc| rc.snapshot);
                    let cur_commits = scene.surfaces.get(surface_id).map_or(0, |s| s.commit_count);
                    // Called back while it fades: it stays at that mix of the two contents until
                    // the client has drawn the old size again.
                    let back = running.filter(|rc| {
                        let (w, h) = rc.snapshot.logical_size;
                        rc.turned.is_none()
                            && rc.fade_from_ms.is_some()
                            && cur_commits > rc.snapshot.commit_count
                            && (w - content_rect.w).abs() <= 1.0
                            && (h - content_rect.h).abs() <= 1.0
                    });
                    let turned =
                        back.and_then(|_| scene.surfaces.capture_resize_snapshot(surface_id));
                    let from_blend = back.map_or(0.0, |rc| rc.blend(now_ms));
                    let snapshot = match existing_snap {
                        Some(snap) if turned.is_some() => Some(snap),
                        Some(snap) if cur_commits == snap.commit_count => Some(snap),
                        _ => scene.surfaces.capture_resize_snapshot(surface_id),
                    };
                    if let Some(snapshot) = snapshot {
                        let moving = self.config.edge.settings.animation.moving;
                        let ms = moving.map_or(self.config.animation_duration_ms, |t| t.0);
                        let duration_ms = if resized_by_key {
                            (ms * 0.35).max(50.0)
                        } else {
                            ms.max(80.0)
                        };
                        self.resize_crossfades.insert(
                            win,
                            ResizeCrossfadeAnim {
                                kind,
                                to_rect: content_rect,
                                started_ms: now_ms,
                                duration_ms,
                                snapshot,
                                snappy_spring: resized_by_key,
                                fade_from_ms: None,
                                from_blend: if turned.is_some() { from_blend } else { 0.0 },
                                turned,
                            },
                        );
                    }
                }
            }

            // Pick spring speed: snappy 0.35× spring in lockstep for keyboard `resize grow|shrink`.
            let active_spring = if resized_by_key
                || self
                    .resize_crossfades
                    .get(&win)
                    .is_some_and(|rc| rc.snappy_spring)
            {
                self.snappy_spring()
            } else {
                self.config.spring
            };

            let effective_alpha = (open_alpha * shows).clamp(0.0, 1.0);
            // The blur stays whole: what shows through the window is still blurred.
            let opacity = style.opacity.unwrap_or(1.0);
            let group_transform = if open_scaling {
                Mat4::scale_around(open_scale, open_scale, target_rect.center())
            } else {
                Mat4::IDENTITY
            };

            // Determine whether this window renders via single-pass `CrossfadeSurface` or standard
            // `SurfaceInstance` this frame.
            let mut surface_kind = SceneNodeKind::SurfaceInstance {
                surface: surface_id,
                window: Some(win),
                use_frozen_snapshot: use_frozen,
            };
            if let Some(mut rc) = self.resize_crossfades.get(&win).copied() {
                let anim_settled = scene
                    .get(entry.surface_node)
                    .and_then(|n| n.anim_rect.as_ref())
                    .is_none_or(|s| s.is_settled());
                let cur_rect = scene
                    .get(entry.surface_node)
                    .map_or(content_rect, |n| n.local_rect);
                let waited_ms = now_ms.saturating_sub(rc.started_ms);
                if rc.fade_from_ms.is_none()
                    && (rc.new_buffer_arrived(scene.surfaces.get(surface_id))
                        || waited_ms >= self.config.settle_timeout_ms)
                {
                    rc.fade_from_ms = Some(now_ms);
                    rc.turn();
                    self.resize_crossfades.insert(win, rc);
                }
                let fade = rc.fade(now_ms);
                let timed_out = (waited_ms as f32)
                    >= self.config.settle_timeout_ms as f32 + rc.duration_ms * 2.5;
                let reached_target = cur_rect.approx_eq(rc.to_rect, 0.5) && anim_settled;
                if (reached_target && !rect_size_changed && fade >= 1.0) || timed_out {
                    self.resize_crossfades.remove(&win);
                    scene.surfaces.clear_resize_snapshot(surface_id);
                } else {
                    let blend = rc.blend(now_ms);
                    surface_kind = SceneNodeKind::CrossfadeSurface {
                        surface: surface_id,
                        window: Some(win),
                        params: Box::new(CrossfadeParams {
                            old_buffer: rc.snapshot.buffer,
                            old_src_rect: rc.snapshot.src_rect,
                            old_logical_size: rc.snapshot.logical_size,
                            blend,
                            // What one buffer leaves uncovered takes the old content's edge
                            // colour.
                            edge_fill_color: rc.snapshot.edge_color,
                            edge_fill_alpha: 1.0,
                        }),
                    };
                }
            }

            // Update unified WindowGroup (transform, shared opacity, z_index, squircle clip).
            // A space that shows moved carries the output's clip.
            update_node_if_changed(
                scene,
                entry.group_node,
                visible,
                base_z,
                effective_alpha,
                None,
                outer_clip,
                group_transform,
                group_kind,
            );

            let blur_shows = self.blur_shows(p);
            let want_blur_visible = visible && blur_shows > 0.0 && blur.is_active();
            update_node_if_changed(
                scene,
                entry.blur_node,
                want_blur_visible,
                0,
                blur_shows,
                None,
                inner_clip,
                Mat4::IDENTITY,
                blur_kind,
            );
            let want_shadow_visible = visible && dress.parts > 0.001 && has_shadow;
            update_node_if_changed(
                scene,
                entry.shadow_node,
                want_shadow_visible,
                0,
                dress.parts * opacity,
                None,
                outer_clip,
                Mat4::IDENTITY,
                shadow_kind,
            );
            update_node_if_changed(
                scene,
                entry.border_node,
                visible && border_w > 0.01 && frame.ring_opacity > 0.001,
                // A heavy side lies over the content.
                if frame.heavy.is_some() { 2 } else { 0 },
                frame.ring_opacity * opacity,
                None,
                ring_clip,
                Mat4::IDENTITY,
                border_kind,
            );
            update_node_if_changed(
                scene,
                entry.surface_node,
                visible,
                1,
                opacity,
                None,
                inner_clip,
                Mat4::IDENTITY,
                surface_kind,
            );

            // Animate or snap WindowGroup and primary children in lockstep in unscaled layout
            // space.
            let animate_rect = glides && !open_scaling && !open_just_finished;
            for (id, rect) in [
                (entry.group_node, target_rect),
                (entry.blur_node, content_rect),
                (entry.shadow_node, shadow_rect),
                (entry.border_node, target_rect.expand(ring_out)),
                (entry.surface_node, content_rect),
            ] {
                set_node_rect(scene, id, rect, animate_rect, active_spring);
            }

            // A strip has other coordinates than what is above it, and places its tiles at once:
            // the copy goes on from where it was.
            if let (Some(before), Some(node)) = (let_go_at, entry.view_node)
                && self.config.animate_layout
                && let Some(now) = scene.world_bounds(entry.group_node)
            {
                let (from, to) = (before.center(), now.center());
                let by = Point::new(from.x - to.x, from.y - to.y);
                if by.x.abs() > 0.5 || by.y.abs() > 0.5 {
                    scene.shift_view(node, by);
                }
            }

            // Input is where the window goes, and what is covered has none.
            let hit_place = if p.shown == Shown::Covered {
                Some(Rect::ZERO)
            } else if travels && !in_moved_space {
                Some(p.content)
            } else {
                crossing.then_some(content_rect)
            };
            scene.set_hit_place(entry.surface_node, hit_place);

            self.window_visuals.insert(
                win,
                WindowVisualState {
                    last_target_rect: target_rect,
                    last_content_rect: content_rect,
                    last_visible: visible,
                    last_in_tabbed: in_tabbed,
                    last_floating: is_floating,
                    last_base_z: base_z,
                    last_outer_clip: outer_clip,
                    last_inner_clip: inner_clip,
                    had_buffer: has_buffer,
                    open_pending: next_open_pending,
                    last_open_scale: open_scale,
                    last_open_alpha: open_alpha,
                    dress: goal,
                    last_shows: shows,
                    under_cover,
                },
            );

            let place = Place {
                group: entry.group_node,
                visible,
                outer: target_rect,
                content: content_rect,
                border_w,
                ring_out,
                radius: outer_clip.map_or(0.0, |c| c.radius),
                opacity,
                parts: dress.parts,
                animate: animate_rect,
                spring: active_spring,
            };
            self.draw_edge_window(scene, p, &frame, &place, around.layer_effects);
            self.window_nodes.insert(win, entry);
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
        self.draw_overviews(desktop, scene, now_ms);
        self.draw_edge_panels(desktop, glass, bounds, scene, now_ms);
        self.place_panels(world, scene);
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
            window.remove_all(scene);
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
        for seen in self.spaces_seen.values_mut() {
            // Where they go while another look draws is no move.
            seen.output = None;
        }
        self.invalidate();
    }
}

#[cfg(test)]
mod tests;
