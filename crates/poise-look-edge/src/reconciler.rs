use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use poise_desktop::{
    Desktop, FrameKind, FrameMetrics, GroupId, GroupInsets, GroupKind, Insets, Item, ItemKey,
    LookMetrics, Motion, Placement, Shown, Space, SpaceId, View,
};
use poise_math::{LinearRgba, Mat4, Oklch, Point, Rect, SpringConfig, Squircle};
use poise_scene::{
    BufferHandle, CrossfadeParams, NodeView, ResizeSnapshot, SceneGraph, SceneNode, SceneNodeId,
    SceneNodeKind, SurfaceId, Transition,
};
use poise_shell::{Edges, World};
use poise_types::{
    FontDescription, MotionTime, OutputId, TextMeasure, TitleBars, WindowBlur, WindowId,
    WindowShadow,
};

use crate::cover::{self, Covers, DrawnPlace, Dress};
use crate::edge::{self, EdgeState, EdgeStyle, Place};
use crate::journey::{Flight, Journeys};
use crate::overview::OverviewState;
use crate::passage::{self, Part, Passages};
use crate::settle::Settle;

/// Visual tuning for `SceneReconciler`.
#[derive(Debug, Clone)]
pub struct ReconcilerConfig {
    pub spring: SpringConfig,
    pub border_width: f32,
    pub corner_radius: f32,
    /// Superellipse exponent of window corners (`2.0` is a circular arc, as in SwayFX).
    pub corner_exponent: f32,
    pub focused_border: Oklch,
    pub blur: WindowBlur,
    pub background_color: LinearRgba,
    pub animate_layout: bool,
    /// Base duration in milliseconds for open/close and resize crossfade transitions
    /// (matches SwayFX `animation_duration_ms`, default `250.0`).
    pub animation_duration_ms: f32,
    /// Starting/ending scale factor for tiled & floating window open/close animations
    /// (tabbed/stacked windows always fade without scaling; default `0.92`).
    pub open_scale: f32,
    /// How long a new window without a buffer (one that came back after a live switch) may wait
    /// for one before it is drawn, and how long a resized window's cross-fade waits for its new
    /// buffer. The layout itself waits for the engine's transactions ([`crate::settle`]). `0`
    /// draws new windows at once, as scene-only callers expect; the compositor uses
    /// [`crate::settle::SETTLE_TIMEOUT_MS`].
    pub settle_timeout_ms: u64,
    /// The `client.*` colours and the title paddings of the config. `None` keeps the look's own.
    pub titles: Option<TitleBars>,
    /// The configured font of titles (sway's `font`), which also makes them higher when it needs
    /// it.
    pub font: Option<FontDescription>,
    /// How the renderer measures text. Without it the font counts for no height.
    pub text_measure: Option<Arc<dyn TextMeasure>>,
    /// What the config says about titles and shadows ([`crate::edge`]).
    pub edge: EdgeStyle,
}

/// Every field counts, so that a change of the config always draws anew; the measure counts by
/// identity, as it has no value to compare. A new field fails to compile here until it is added.
impl PartialEq for ReconcilerConfig {
    fn eq(&self, other: &Self) -> bool {
        let Self {
            spring,
            border_width,
            corner_radius,
            corner_exponent,
            focused_border,
            blur,
            background_color,
            animate_layout,
            animation_duration_ms,
            open_scale,
            settle_timeout_ms,
            titles,
            font,
            text_measure,
            edge,
        } = self;
        let same_measure = match (text_measure, &other.text_measure) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        };
        same_measure
            && *spring == other.spring
            && *border_width == other.border_width
            && *corner_radius == other.corner_radius
            && *corner_exponent == other.corner_exponent
            && *focused_border == other.focused_border
            && *blur == other.blur
            && *background_color == other.background_color
            && *animate_layout == other.animate_layout
            && *animation_duration_ms == other.animation_duration_ms
            && *open_scale == other.open_scale
            && *settle_timeout_ms == other.settle_timeout_ms
            && *titles == other.titles
            && *font == other.font
            && *edge == other.edge
    }
}

/// Sway's default font, `monospace 10`, is 10 points: this many pixels.
const SWAY_DEFAULT_FONT_PX: f32 = 10.0 * 96.0 / 72.0;

impl Default for ReconcilerConfig {
    fn default() -> Self {
        Self {
            spring: SpringConfig::snappy(),
            border_width: 2.0,
            corner_radius: 0.0,
            corner_exponent: Squircle::smooth(0.0).exponent,
            focused_border: Oklch::new(0.74, 0.14, 235.0, 1.0),
            blur: WindowBlur::default(),
            background_color: LinearRgba::new(0.025, 0.03, 0.045, 1.0),
            animate_layout: true,
            animation_duration_ms: 250.0,
            open_scale: 0.92,
            settle_timeout_ms: 0,
            titles: None,
            font: None,
            text_measure: None,
            edge: EdgeStyle::default(),
        }
    }
}

impl ReconcilerConfig {
    pub(crate) fn window_corner(&self, radius: f32) -> Squircle {
        Squircle::new(radius, self.corner_exponent)
    }

    /// Whether windows and workspaces glide to their places (`animation move`).
    #[must_use]
    pub fn moves(&self) -> bool {
        let moving = self.edge.settings.animation.moving;
        self.animate_layout && moving.is_none_or(|t| t.0 > 0.0)
    }

    /// A time of `animation`, else `other`; 0 when nothing moves at all.
    fn time(&self, set: Option<MotionTime>, other: f32) -> f32 {
        if !self.animate_layout || self.animation_duration_ms <= 0.0 {
            return 0.0;
        }
        set.map_or(other, |t| t.0)
    }

    fn open_ms(&self) -> f32 {
        self.time(
            self.edge.settings.animation.open,
            self.animation_duration_ms,
        )
    }

    /// Windows take 300 ms to open and 200 to close.
    fn close_ms(&self) -> f32 {
        let other = self.animation_duration_ms * (2.0 / 3.0);
        self.time(self.edge.settings.animation.close, other)
    }

    /// How long a ring, the fill of a tab and the dimming take to change.
    pub(crate) fn ring_ms(&self) -> f32 {
        self.time(self.edge.settings.animation.ring, edge::STATE_MS)
    }

    /// The size in pixels of the configured font, or of sway's default one.
    #[must_use]
    pub fn title_font_px(&self) -> f32 {
        self.font
            .as_ref()
            .and_then(FontDescription::size_px)
            .unwrap_or(SWAY_DEFAULT_FONT_PX)
    }

    /// What decides [`Self::metrics`]: when it is the same, so are they.
    fn metrics_key(&self) -> MetricsKey {
        MetricsKey {
            border_width: self.border_width,
            titles: self.titles,
            font: self.font.clone(),
            edge: self.edge,
            measure: self
                .text_measure
                .as_ref()
                .map(|m| Arc::as_ptr(m).cast::<()>() as usize),
        }
    }

    /// What layout must know about this look: a border on every edge, and one row of titles per
    /// group. The same on every output, as sway's font height is.
    #[must_use]
    pub fn metrics(&self) -> LookMetrics {
        let mut metrics = LookMetrics::default();
        let frame = FrameMetrics {
            border: self.border_width,
            inner: Insets::default(),
        };
        metrics.frames.insert(FrameKind::Normal, frame);
        let titles = GroupInsets {
            insets: Insets::default(),
            per_slot: edge::row_height(self),
        };
        metrics.groups.insert(GroupKind::Tabs, titles);
        metrics.groups.insert(GroupKind::Stack, titles);
        metrics
    }
}

pub use poise_desktop::Surroundings;

/// The config values that [`ReconcilerConfig::metrics`] depends on.
#[derive(Debug, Clone, PartialEq)]
struct MetricsKey {
    border_width: f32,
    titles: Option<TitleBars>,
    font: Option<FontDescription>,
    edge: EdgeStyle,
    /// Which measure, by address.
    measure: Option<usize>,
}

#[derive(Debug, Clone, Copy)]
struct WindowNodes {
    group_node: SceneNodeId,
    blur_node: SceneNodeId,
    shadow_node: SceneNodeId,
    border_node: SceneNodeId,
    surface_node: SceneNodeId,
    /// Between the space and the window group while `Placement.view` shows the window moved or
    /// scaled: `move_view` runs on it, so the open scale on the group composes with it.
    view_node: Option<SceneNodeId>,
    /// The pointer carries the window, or let it go and it is not back at rest, or it flies from
    /// one picture to another: the view node goes on from where the copy was drawn.
    carried: bool,
}

impl WindowNodes {
    fn remove_all(self, scene: &mut SceneGraph) {
        // Removing the unified WindowGroup recursively removes all child visual & subsurface nodes.
        scene.remove_node(self.group_node);
        if let Some(view) = self.view_node {
            scene.remove_node(view);
        }
    }

    /// Put the window group back where its view node is, and drop the view node.
    fn unwrap_view(&mut self, scene: &mut SceneGraph) {
        self.carried = false;
        if let Some(view) = self.view_node.take() {
            let parent = scene.get(view).and_then(|n| n.parent).unwrap_or(scene.root);
            scene.reparent(self.group_node, parent);
            scene.remove_node(view);
        }
    }
}

/// What the look drew of one space last time.
#[derive(Debug, Clone, Copy)]
struct SpaceSeen {
    /// On screen, or about to be.
    visible: bool,
    output: Option<OutputId>,
}

/// Bands of heights at the root, low to high. Each item takes [`Z_STEP`] of them, so that the
/// track, slots, indicators and labels of a title bar stay between it and the next item.
const Z_TILES: (i32, i32) = (10, 249);
/// Fullscreen and what is above it, below the `top` layer (600).
const Z_FULLSCREEN: (i32, i32) = (500, 599);
const Z_STEP: i32 = 4;
/// How much higher the tiles of a workspace are that goes to another output: above the windows of
/// every output it passes.
const Z_TRAVELS: i32 = 120;
/// Spaces that show moved are drawn in a group of their own, from here, above the `bottom` layer.
const Z_SPACES: (i32, i32) = (-80, -11);

/// Direction class of a window resize transition (SwayFX PR #48 / PR #54).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeKind {
    /// Both axes shrink or stay constant (at least one shrinks).
    Shrink,
    /// Both axes grow or stay constant (at least one grows).
    Grow,
    /// One axis grows while the other shrinks (e.g. `layout toggle split`).
    Mixed,
}

impl ResizeKind {
    #[must_use]
    pub fn classify(from: Rect, to: Rect) -> Option<Self> {
        let dw = to.w - from.w;
        let dh = to.h - from.h;
        if dw.abs() <= 0.5 && dh.abs() <= 0.5 {
            return None;
        }
        if dw <= 0.5 && dh <= 0.5 {
            Some(Self::Shrink)
        } else if dw >= -0.5 && dh >= -0.5 {
            Some(Self::Grow)
        } else {
            Some(Self::Mixed)
        }
    }

    /// Asymmetric crossfade blend curve matching SwayFX PR #48 (`p^2` on shrink,
    /// `1 - (1 - e)^2` on grow, linear when one axis grows and the other shrinks).
    #[must_use]
    pub fn blend(self, progress: f32) -> f32 {
        let p = progress.clamp(0.0, 1.0);
        match self {
            Self::Shrink => p * p,
            Self::Grow => {
                let inv = 1.0 - p;
                1.0 - inv * inv
            }
            Self::Mixed => p,
        }
    }
}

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
struct ResizeCrossfadeAnim {
    kind: ResizeKind,
    to_rect: Rect,
    started_ms: u64,
    duration_ms: f32,
    snapshot: ResizeSnapshot,
    /// `true` when driven by incremental keyboard `resize grow|shrink` (`Alt+Super+Arrows`),
    /// running all affected siblings in lockstep on a snappy ~0.35× spring.
    snappy_spring: bool,
    /// When the content starts to cross-fade: the client's buffer at the new size arrived, or
    /// the settle timeout passed. Until then the old snapshot shows, clipped.
    fade_from_ms: Option<u64>,
    /// How much of the new buffer shows when that fade starts.
    from_blend: f32,
    /// The change was called back while it faded. It holds there, until the buffer at the old
    /// size comes: then it fades from this one, which showed as the new one until now.
    turned: Option<ResizeSnapshot>,
}

impl ResizeCrossfadeAnim {
    /// Whether the client has drawn the window again since the snapshot, at a size other than
    /// the snapshot's or at the size it is going to.
    fn new_buffer_arrived(&self, surface: Option<&poise_scene::SurfaceSource>) -> bool {
        let Some(s) = surface else {
            return false;
        };
        let Some(buffer) = s.effective_buffer(false) else {
            return false;
        };
        let last = self.turned.unwrap_or(self.snapshot);
        if s.commit_count <= last.commit_count {
            return false;
        }
        let content = s.content_bounds(buffer);
        let (ow, oh) = last.logical_size;
        let resized = (content.w - ow).abs() > 0.5 || (content.h - oh).abs() > 0.5;
        let at_target =
            (content.w - self.to_rect.w).abs() <= 1.0 && (content.h - self.to_rect.h).abs() <= 1.0;
        resized || at_target
    }

    /// How far the content has cross-faded from the old snapshot to the new buffer, `0..=1`.
    /// The fade takes what is left of the clip's animation, and never less than half of it.
    fn fade(&self, now_ms: u64) -> f32 {
        let Some(from) = self.fade_from_ms else {
            return 0.0;
        };
        let end = self.started_ms as f32 + self.duration_ms;
        let fade_ms = (end - from as f32).max(self.duration_ms * 0.5).max(1.0);
        ((now_ms.saturating_sub(from) as f32) / fade_ms).clamp(0.0, 1.0)
    }

    /// How much of the live buffer shows over the snapshot.
    fn blend(&self, now_ms: u64) -> f32 {
        let faded = self.kind.blend(self.fade(now_ms));
        self.from_blend + (1.0 - self.from_blend) * faded
    }

    /// The buffer at the old size came back: what showed as the new one is the old one now.
    fn turn(&mut self) {
        if let Some(shown) = self.turned.take() {
            self.snapshot = shown;
            self.from_blend = 1.0 - self.from_blend;
        }
    }
}

#[derive(Debug, Clone)]
struct ClosingWindowAnim {
    source_window: Option<WindowId>,
    buffer: BufferHandle,
    group_node: SceneNodeId,
    center_rect: Rect,
    started_ms: u64,
    duration_ms: f32,
    /// `true` when closing/hiding inside a `Tabbed` / `Stacked` container (fade only, no scale).
    fade_only: bool,
    scale_start: f32,
    scale_end: f32,
    alpha_start: f32,
    /// It was fullscreen, and still is above the panels.
    was_fullscreen: bool,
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

    #[must_use]
    pub fn closing_animation_count(&self) -> usize {
        self.closing_windows.len()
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

    /// The group node that the windows of `space` are in while it shows moved.
    #[must_use]
    pub fn space_group(&self, space: SpaceId) -> Option<SceneNodeId> {
        self.space_groups.get(&space).copied()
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

    /// Whether `space` has stopped moving, wherever it is drawn.
    #[must_use]
    pub fn space_settled(&self, space: SpaceId, scene: &SceneGraph) -> bool {
        self.space_groups
            .get(&space)
            .is_none_or(|&group| scene.node_view_settled(group))
    }

    /// Whether `space` is drawn where it is, neither moved nor on the way back. A space that is
    /// only clipped (a strip whose viewport is at its start) is at rest.
    #[must_use]
    pub fn space_at_rest(&self, space: SpaceId, scene: &SceneGraph) -> bool {
        self.space_groups.get(&space).is_none_or(|&group| {
            scene.node_view_settled(group)
                && scene
                    .node_view(group)
                    .is_none_or(|v| v == poise_scene::NodeView::REST)
        })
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

    /// Whether the pointer carried `window` in the last pass, and nothing else of it changes with
    /// time but the size of the copy, which is a spring in the scene.
    fn is_carried(&self, window: WindowId) -> bool {
        (self.window_nodes.get(&window)).is_some_and(|n| n.carried && n.view_node.is_some())
            && !self.settle.is_opening(window)
            && !self.settle.is_below(window)
            && !self.open_anims.contains_key(&window)
    }

    /// The way of window `p`, that the pointer has let go or that was in another picture, to its
    /// place in `picture`, whose group is `group`. `None` when it is there, or does not fly.
    fn flight(
        &self,
        p: &Placement,
        picture: Option<&Space>,
        group: SceneNodeId,
        scene: &SceneGraph,
    ) -> Option<Flight> {
        let nodes = self.window_nodes.get(&p.window)?;
        if !nodes.carried || p.carried.is_some() || p.view.is_some_and(|v| v.scale != 1.0) {
            return None;
        }
        let (space, node) = (picture?, nodes.view_node?);
        let above = scene.get(node)?.parent.filter(|above| *above != group)?;
        let flight = Flight::new(above, space);
        (!flight.is_over(node, scene)?).then_some(flight)
    }

    /// Take window `p` out of the picture it is drawn in, to fly to another one from there
    /// ([`Self::flight`]). One that is not drawn, or that the pointer has, is left alone.
    pub(crate) fn lift_window(&mut self, p: &Placement, scene: &mut SceneGraph, now_ms: u64) {
        if !self.was_drawn(p.window)
            || p.shown != Shown::Normal
            || p.carried.is_some()
            || p.view.is_some_and(|v| v.scale != 1.0)
        {
            return;
        }
        let Some(nodes) = self.window_nodes.get_mut(&p.window) else {
            return;
        };
        let Some(group) = scene.get(nodes.group_node) else {
            return;
        };
        let (rect, parent, z) = (group.local_rect, group.parent, group.z_index);
        let view = nodes.view_node.unwrap_or_else(|| {
            let view = scene.add_node(parent.unwrap_or(scene.root), edge::GROUP, rect);
            if let Some(n) = scene.get_mut(view) {
                n.z_index = z;
            }
            let (rest, at) = (NodeView::REST, rect.center());
            scene.move_view(view, rest, at, Transition::Jump, now_ms);
            scene.reparent(nodes.group_node, view);
            view
        });
        scene.reparent_view(view, scene.root);
        nodes.view_node = Some(view);
        nodes.carried = true;
    }

    /// Whether `window` is about to fly to another picture, once the clients there are ready.
    pub(crate) fn waits_to_fly(&self, window: WindowId) -> bool {
        self.settle.is_held(window) && (self.window_nodes.get(&window)).is_some_and(|n| n.carried)
    }

    /// The height of the item at `index` of the desktop.
    pub(crate) fn height_of(&self, index: usize) -> i32 {
        self.heights[index]
    }

    /// Whether a shown tiled window other than `window`, under `parent`, is still drawn over
    /// `rect`, the frame `window` will take, and is on its way out of it: held at its old rect
    /// or moving. One at rest stays where it is, so waiting for it would gain nothing.
    fn covers_shown_tiled(
        &self,
        window: WindowId,
        parent: SceneNodeId,
        rect: Rect,
        scene: &SceneGraph,
    ) -> bool {
        self.window_nodes.iter().any(|(&other, nodes)| {
            other != window
                && !self.settle.is_opening(other)
                && self
                    .window_visuals
                    .get(&other)
                    .is_some_and(|v| v.last_visible && !v.last_floating)
                && scene.get(nodes.group_node).is_some_and(|g| {
                    g.visible
                        && g.parent == Some(parent)
                        && (self.settle.is_held(other)
                            || g.anim_rect.as_ref().is_some_and(|s| !s.is_settled()))
                        && g.local_rect
                            .intersection(rect)
                            .is_some_and(|i| i.w > 1.0 && i.h > 1.0)
                })
        })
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

    /// Whether what is on `space` is on screen now: always for no space, else while the space is
    /// meant to be, or still fades out.
    pub(crate) fn space_visible(
        &self,
        desktop: &Desktop,
        space: Option<SpaceId>,
        scene: &SceneGraph,
    ) -> bool {
        let Some(id) = space else {
            return true;
        };
        let Some(space) = desktop.space(id) else {
            return false;
        };
        let fading = self
            .space_groups
            .get(&id)
            .and_then(|&g| scene.node_view(g))
            .is_some_and(|v| v.opacity > 0.001);
        space.view.is_visible() || fading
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

    /// Where windows close that were fullscreen.
    pub(crate) fn fullscreen_ghosts(&self) -> impl Iterator<Item = Rect> + '_ {
        let ghosts = self.closing_windows.iter().filter(|c| c.was_fullscreen);
        ghosts.map(|c| c.center_rect)
    }

    /// Whether `p` is drawn now.
    fn placement_visible(&self, desktop: &Desktop, p: &Placement, scene: &SceneGraph) -> bool {
        self.window_shows(p) > 0.0
            && p.view.is_none_or(|v| v.is_visible())
            && self.space_visible(desktop, p.space, scene)
    }

    /// Give the windows of `id` back to the root and drop its group and clip.
    fn drop_space_group(&mut self, id: SpaceId, scene: &mut SceneGraph) {
        if let Some(group) = self.space_groups.remove(&id) {
            ungroup(scene, group);
        }
        if let Some(clip) = self.space_clips.remove(&id) {
            ungroup(scene, clip);
        }
    }

    /// Give a group node to each space that shows moved, scaled or faded, and move it with
    /// `move_view`. A space that is back at rest gives its windows back to the root.
    fn update_spaces(
        &mut self,
        desktop: &Desktop,
        world: &World,
        scene: &mut SceneGraph,
        now_ms: u64,
    ) {
        let all_outputs = world.outputs().map(|(_, o)| o.rect).reduce(Rect::union);
        // Spaces that are gone.
        let gone: Vec<SpaceId> = self
            .space_groups
            .keys()
            .copied()
            .filter(|id| desktop.space(*id).is_none())
            .collect();
        for id in gone {
            self.drop_space_group(id, scene);
        }
        self.spaces_seen
            .retain(|id, _| desktop.space(*id).is_some());

        for space in &desktop.spaces {
            let part = self.passages.part(space.id);
            let waits = self.passages.waits(space.id);
            let below_other = matches!(part, Some(Part::Sinks | Part::Rises));
            let target = match part {
                Some(Part::Sinks) => passage::below(space),
                Some(Part::Rises | Part::Travels) => passage::whole(space),
                None => space.view,
            };
            // What sinks or rises stays on its own output.
            let clip_to = (space.output.filter(|_| below_other))
                .and_then(|o| world.output(o))
                .map_or(space.clip, |o| o.rect);
            let at_place = target.offset == poise_math::Point::ZERO && target.scale == 1.0;
            // Kept to part of the desktop at rest, as a strip whose viewport is at its start.
            let clipped = target.is_visible() && all_outputs.is_some_and(|all| space.clip != all);
            let moved = target.is_visible() && !(at_place && target.opacity == 1.0)
                || below_other
                || clipped
                || space.picture.is_some();
            let has_items = desktop.items.iter().any(|i| i.space() == Some(space.id));
            let seen = self.spaces_seen.get(&space.id).copied();
            let to = NodeView {
                offset: target.offset,
                scale: target.scale,
                opacity: target.opacity,
            };
            let transition = if self.journeys.crossed(space.id) {
                Transition::Jump
            } else {
                self.spring_for(target.motion)
            };
            let group = match self.space_groups.get(&space.id).copied() {
                Some(group) => Some(group),
                None if has_items && moved => {
                    let clip = scene.add_node(
                        scene.root,
                        SceneNodeKind::Group {
                            offscreen_required: false,
                        },
                        clip_to,
                    );
                    if let Some(n) = scene.get_mut(clip) {
                        n.clip_rect = Some(clip_to);
                    }
                    self.space_clips.insert(space.id, clip);
                    let group = scene.add_node(
                        clip,
                        SceneNodeKind::Group {
                            offscreen_required: false,
                        },
                        clip_to,
                    );
                    // From where it was last drawn: at rest, or out of sight at the place it
                    // comes in from.
                    let start = if part == Some(Part::Sinks) {
                        passage::whole(space)
                    } else if part == Some(Part::Rises) {
                        passage::below(space)
                    } else if seen.is_some_and(|s| s.visible) {
                        View::REST
                    } else {
                        space.enter_from.unwrap_or(View {
                            opacity: 0.0,
                            ..target
                        })
                    };
                    let from = NodeView {
                        offset: start.offset,
                        scale: start.scale,
                        opacity: start.opacity,
                    };
                    scene.move_view(group, from, space.pivot, Transition::Jump, now_ms);
                    self.space_groups.insert(space.id, group);
                    Some(group)
                }
                None => None,
            };
            if let Some(group) = group {
                if !waits {
                    // Scaled around another output's middle it would jump.
                    let pivot = (part == Some(Part::Travels))
                        .then(|| scene.view_pivot(group))
                        .flatten()
                        .unwrap_or(space.pivot);
                    scene.move_view(group, to, pivot, transition, now_ms);
                }
                // Nobody means what goes away.
                let hits = (part == Some(Part::Sinks)).then_some(Rect::ZERO);
                scene.set_hit_place(group, hits);
                let back = !moved && scene.node_view_settled(group);
                if !has_items || back {
                    self.drop_space_group(space.id, scene);
                } else if part == Some(Part::Travels) {
                    if !waits {
                        self.move_cut(space, clipped, group, scene);
                    }
                } else if moved {
                    if let Some(clip) = self.space_clips.get(&space.id).copied()
                        && let Some(n) = scene.get_mut(clip)
                        && (n.clip_rect != Some(clip_to)
                            || n.local_rect != clip_to
                            || n.anim_rect.is_some())
                    {
                        n.clip_rect = Some(clip_to);
                        n.local_rect = clip_to;
                        n.anim_rect = None;
                    }
                    // Drawn only where its output is, until it is back at rest: on the way
                    // back the desktop already says all outputs.
                    let only_output = Some(clip_to);
                    if let Some(n) = scene.get_mut(group)
                        && (n.only_output != only_output || n.local_rect != clip_to)
                    {
                        n.only_output = only_output;
                        n.local_rect = clip_to;
                    }
                    // Unlike the clip above it, this one moves with the picture.
                    let part = space.picture;
                    if let Some(n) = scene.get_mut(group)
                        && n.clip_rect != part
                    {
                        n.clip_rect = part;
                    }
                }
            }
            self.spaces_seen.insert(
                space.id,
                SpaceSeen {
                    visible: space.view.is_visible(),
                    output: space.output,
                },
            );
        }

        // Spaces that show moved are below what is at the root, in the order of their items.
        let mut z = Z_SPACES.0;
        let mut placed: Vec<SpaceId> = Vec::new();
        // What goes to another output is above all of them.
        let spaces = |travels: bool| {
            let passages = &self.passages;
            (desktop.items.iter().filter_map(Item::space))
                .filter(move |s| passages.travels(Some(*s)) == travels)
        };
        for space in spaces(false).chain(spaces(true)) {
            let Some(&group) = self.space_groups.get(&space) else {
                continue;
            };
            if placed.contains(&space) {
                continue;
            }
            placed.push(space);
            // The clip parent stacks among the root's children; the group keeps the same
            // height so that it reads as the space's.
            for node in [Some(group), self.space_clips.get(&space).copied()]
                .into_iter()
                .flatten()
            {
                if let Some(n) = scene.get_mut(node)
                    && n.z_index != z
                {
                    n.z_index = z;
                }
            }
            z = (z + 1).min(Z_SPACES.1);
        }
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

    /// The height of each item, in the order of `desktop.items`: by its place in that order,
    /// within the band of tiles, or of what is fullscreen and above.
    /// The items are in the order they are drawn in, so no item takes a lower band than one
    /// before it: what comes after something fullscreen is above it too. Tiles next to each other
    /// in that order never overlap and share one height, as they always did, so that a hidden
    /// tab's ghost (two below) stays under all of them. What the user moved last
    /// ([`Placement::lifted`]) does overlap the tiles it passes, so it starts a run of its own,
    /// above them: the WM puts it after them. What is not drawn takes no rank, so that
    /// windows on other workspaces neither use up a band nor move what is on screen.
    ///
    /// What is not fullscreen any more keeps to that band until it is in its place, and lifts
    /// nothing that comes after it.
    fn update_heights(&mut self, desktop: &Desktop) {
        self.heights.clear();
        let mut next = [Z_TILES.0, Z_FULLSCREEN.0];
        let tops = [Z_TILES.1, Z_FULLSCREEN.1];
        let mut floor = 0;
        // The height of the run of tiles that the last ranked item belongs to, and whether that
        // run is what the user moved last: those are above the others, never in their run.
        let mut tiles_at: Option<(i32, bool)> = None;
        let mut sinking = Z_TILES.0;
        for item in &desktop.items {
            if self.passages.sinks(item.space()) {
                // In a group of its own: they keep their order, and lift nothing outside of it.
                self.heights.push(sinking);
                sinking = (sinking + Z_STEP).min(Z_TILES.1 - (Z_STEP - 1));
                continue;
            }
            let fullscreen = match item {
                Item::Window(p) => p.in_fullscreen,
                Item::Group(g) => g.in_fullscreen,
            };
            let covered = item.shown() == Shown::Covered && self.item_shows(item) > 0.0;
            let band = usize::from(fullscreen).max(floor);
            let high = |w| {
                let seen: Option<&WindowVisualState> = self.window_visuals.get(&w);
                seen.is_some_and(|v| v.last_visible && v.last_base_z >= Z_FULLSCREEN.0)
            };
            if self.covers.stays_above(item, high) {
                let z = next[1];
                next[1] = (z + Z_STEP).min(tops[1] - (Z_STEP - 1));
                self.heights.push(z);
                continue;
            }
            if !desktop.is_visible(item) && !covered {
                self.heights.push(next[band]);
                continue;
            }
            if band != floor {
                tiles_at = None;
            }
            floor = band;
            let tile = matches!(item, Item::Window(p) if p.plan.states.tiled == Edges::ALL);
            let lifted = matches!(item, Item::Window(p) if p.lifted);
            let z = match tiles_at {
                Some((z, run_lifted)) if tile && run_lifted == lifted => z,
                _ => {
                    let z = next[band];
                    next[band] = (z + Z_STEP).min(tops[band] - (Z_STEP - 1));
                    z
                }
            };
            tiles_at = tile.then_some((z, lifted));
            let above = if band == 0 && self.passages.travels(item.space()) {
                Z_TRAVELS
            } else {
                0
            };
            self.heights
                .push((z + above).min(tops[band] - (Z_STEP - 1)));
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
        let skip_at_rest = only_time_moved && !self.settle.is_settling() && !self.passages.ended;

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

    /// Draw a window that the pointer holds at its new place, when that is all that differs
    /// between the desktop drawn last (`from`) and `desktop` (`to_rev`): only its own nodes are
    /// written, and nothing is allocated. Then [`Self::reconcile_if_changed`] has nothing left to
    /// do, unless something else changed as well. Returns `false`, with nothing written, when
    /// the window needs a full pass.
    pub fn move_held_window(
        &mut self,
        window: WindowId,
        (from, to_rev): (u64, u64),
        desktop: &Desktop,
        around: &Surroundings<'_>,
        scene: &mut SceneGraph,
        now_ms: u64,
    ) -> bool {
        let drawn = self
            .last_inputs
            .as_ref()
            .is_some_and(|l| l.desktop_rev == from && l.revision == self.revision);
        let carried = desktop.placement(window).and_then(|p| p.carried);
        if !drawn
            || !(self.at_rest(window) || carried.is_some() && self.is_carried(window))
            || around.held.contains(&window)
            || self.settle.is_held(window)
        {
            return false;
        }
        let (Some(p), Some(entry), Some(seen)) = (
            desktop.placement(window),
            self.window_nodes.get(&window).copied(),
            self.window_visuals.get(&window).copied(),
        ) else {
            return false;
        };
        let same_size = |a: Rect, b: Rect| (a.w - b.w).abs() < 0.01 && (a.h - b.h).abs() < 0.01;
        if let Some(pivot) = carried {
            // Only where the pointer is differs: the whole copy hangs under its view node.
            let (Some(node), Some(view)) = (entry.view_node, p.view) else {
                return false;
            };
            if !seen.last_visible
                || seen.last_target_rect != p.outer
                || seen.last_content_rect != p.content
            {
                return false;
            }
            let to = NodeView {
                offset: view.offset,
                scale: view.scale,
                opacity: view.opacity,
            };
            scene.carry_view(node, to, pivot, self.spring_for(Motion::Settle), now_ms);
            if let Some(last) = &mut self.last_inputs {
                last.desktop_rev = to_rev;
            }
            return true;
        }
        if p.motion != Motion::Follow
            || p.group.is_some()
            || !seen.last_visible
            || !self.placement_visible(desktop, p, scene)
            || !same_size(seen.last_target_rect, p.outer)
            || !same_size(seen.last_content_rect, p.content)
        {
            return false;
        }

        let style = &p.frame.style;
        let border_w = self.metrics.1.border_width(p.frame.kind, style);
        let frame = self.edge_frame(p, desktop, border_w, false, true, now_ms);
        for (id, rect) in [
            (entry.group_node, p.outer),
            (entry.blur_node, p.content),
            (entry.shadow_node, shadow_rect(p.outer, &frame.shadow)),
            (entry.border_node, p.outer),
            (entry.surface_node, p.content),
        ] {
            set_node_rect(scene, id, rect, false, self.config.spring);
        }
        let place = Place {
            group: entry.group_node,
            visible: true,
            outer: p.outer,
            content: p.content,
            border_w,
            ring_out: 0.0,
            radius: seen.last_outer_clip.map_or(0.0, |c| c.radius),
            opacity: style.opacity.unwrap_or(1.0),
            parts: seen.dress.parts,
            animate: false,
            spring: self.config.spring,
        };
        self.draw_edge_window(scene, p, &frame, &place, around.layer_effects);
        self.window_visuals.insert(
            window,
            WindowVisualState {
                last_target_rect: p.outer,
                last_content_rect: p.content,
                ..seen
            },
        );
        if let Some(last) = &mut self.last_inputs {
            last.desktop_rev = to_rev;
        }
        true
    }

    fn cancel_hiding_ghost(&mut self, scene: &mut SceneGraph, win: WindowId) {
        let mut idx = 0;
        while idx < self.closing_windows.len() {
            if self.closing_windows[idx].source_window == Some(win) {
                let anim = self.closing_windows.swap_remove(idx);
                scene.remove_node(anim.group_node);
            } else {
                idx += 1;
            }
        }
    }

    fn step_closing_windows(&mut self, scene: &mut SceneGraph, now_ms: u64) {
        let mut idx = 0;
        let closes = self.config.close_ms() > 0.0;
        while idx < self.closing_windows.len() {
            let anim = &self.closing_windows[idx];
            let t = ((now_ms.saturating_sub(anim.started_ms) as f32) / anim.duration_ms.max(1.0))
                .clamp(0.0, 1.0);
            if t >= 1.0 || !closes {
                let done = self.closing_windows.swap_remove(idx);
                scene.remove_node(done.group_node);
                continue;
            }
            let eased = edge::leaving(t);
            let alpha = (anim.alpha_start * (1.0 - eased)).clamp(0.0, 1.0);
            let scale = if anim.fade_only {
                1.0
            } else {
                anim.scale_start + (anim.scale_end - anim.scale_start) * eased
            };
            let transform = if anim.fade_only || (scale - 1.0).abs() <= 1e-4 {
                Mat4::IDENTITY
            } else {
                Mat4::scale_around(scale, scale, anim.center_rect.center())
            };
            if let Some(group) = scene.get_mut(anim.group_node) {
                group.anim_rect = None;
                group.transform = transform;
                group.opacity = alpha;
            }
            idx += 1;
        }
    }

    fn try_spawn_closing_from_nodes(
        &mut self,
        scene: &mut SceneGraph,
        nodes: WindowNodes,
        surface_id: SurfaceId,
        prev_vis: WindowVisualState,
        prev_open: Option<OpenAnim>,
        now_ms: u64,
    ) -> bool {
        let Some(buffer) = scene
            .surfaces
            .get(surface_id)
            .and_then(|s| s.effective_buffer(true))
        else {
            return false;
        };
        // Freeze the last valid buffer on the surface so the closing ghost never renders blank.
        scene.surfaces.freeze_current_frame(surface_id);
        scene.surfaces.clear_resize_snapshot(surface_id);

        let fade_only = prev_vis.last_in_tabbed;
        let (scale_start, alpha_start) =
            prev_open.map_or((prev_vis.last_open_scale, prev_vis.last_open_alpha), |oa| {
                let (s, a, _) = oa.eval(now_ms);
                (s, a)
            });
        let scale_start = if fade_only { 1.0 } else { scale_start };
        let scale_end = if fade_only {
            1.0
        } else {
            self.config.open_scale.clamp(0.5, 1.0)
        };
        let duration_ms = self.config.close_ms();
        let center_rect = prev_vis.last_target_rect;

        let init_transform = if fade_only || (scale_start - 1.0).abs() <= 1e-4 {
            Mat4::IDENTITY
        } else {
            Mat4::scale_around(scale_start, scale_start, center_rect.center())
        };
        if let Some(group) = scene.get_mut(nodes.group_node) {
            group.anim_rect = None;
            group.z_index = group.z_index.saturating_sub(2);
            group.opacity = alpha_start;
            group.transform = init_transform;
        }
        for id in [
            nodes.blur_node,
            nodes.shadow_node,
            nodes.border_node,
            nodes.surface_node,
        ] {
            if let Some(node) = scene.get_mut(id) {
                node.anim_rect = None;
                if id == nodes.surface_node {
                    node.kind = SceneNodeKind::SurfaceInstance {
                        surface: surface_id,
                        window: None,
                        use_frozen_snapshot: true,
                    };
                }
            }
        }
        self.closing_windows.push(ClosingWindowAnim {
            source_window: None,
            buffer,
            group_node: nodes.group_node,
            center_rect,
            started_ms: now_ms,
            duration_ms,
            fade_only,
            scale_start,
            scale_end,
            alpha_start,
            was_fullscreen: prev_vis.last_base_z >= Z_FULLSCREEN.0,
        });
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn try_spawn_hiding_ghost(
        &mut self,
        scene: &mut SceneGraph,
        win: WindowId,
        nodes: WindowNodes,
        surface_id: SurfaceId,
        prev_vis: WindowVisualState,
        prev_open: Option<OpenAnim>,
        now_ms: u64,
        duration_ms: f32,
    ) {
        let Some(buffer) = scene
            .surfaces
            .get(surface_id)
            .and_then(|s| s.effective_buffer(true))
        else {
            return;
        };
        self.cancel_hiding_ghost(scene, win);
        scene.surfaces.freeze_current_frame(surface_id);
        let opacity = scene.get(nodes.surface_node).map_or(1.0, |n| n.opacity);

        let fade_only = prev_vis.last_in_tabbed;
        let (scale_start, alpha_start) =
            prev_open.map_or((prev_vis.last_open_scale, prev_vis.last_open_alpha), |oa| {
                let (s, a, _) = oa.eval(now_ms);
                (s, a)
            });
        let scale_start = if fade_only { 1.0 } else { scale_start };
        let scale_end = if fade_only {
            1.0
        } else {
            self.config.open_scale.clamp(0.5, 1.0)
        };

        let center_rect = prev_vis.last_target_rect;
        let ghost_group = scene.add_node(
            scene.root,
            SceneNodeKind::Group {
                offscreen_required: false,
            },
            center_rect,
        );
        if let Some(gn) = scene.get_mut(ghost_group) {
            gn.z_index = prev_vis.last_base_z.saturating_sub(2);
            gn.opacity = alpha_start;
            gn.clip = prev_vis.last_outer_clip;
            gn.transform = if fade_only || (scale_start - 1.0).abs() <= 1e-4 {
                Mat4::IDENTITY
            } else {
                Mat4::scale_around(scale_start, scale_start, center_rect.center())
            };
        }
        // Its shadow and ring go with it, as they were last drawn.
        let dimmer = self.edge.dim_node(win);
        for id in [nodes.shadow_node, nodes.border_node]
            .into_iter()
            .chain(dimmer)
        {
            let Some(n) = scene.get(id).filter(|n| n.visible) else {
                continue;
            };
            let rect = n.anim_rect.as_ref().map_or(n.local_rect, |s| s.target());
            let (kind, clip) = (n.kind.clone(), n.clip);
            // The dimming lies over the content, as strong as it was.
            let over = (Some(id) == dimmer).then_some((n.opacity, 2));
            let copy = scene.add_node(ghost_group, kind, rect);
            if let Some(n) = scene.get_mut(copy) {
                n.clip = clip;
                (n.opacity, n.z_index) = over.unwrap_or((opacity, 0));
            }
        }
        let ghost_surface = scene.add_node(
            ghost_group,
            SceneNodeKind::SurfaceInstance {
                surface: surface_id,
                window: None,
                use_frozen_snapshot: true,
            },
            prev_vis.last_content_rect,
        );
        if let Some(sn) = scene.get_mut(ghost_surface) {
            sn.z_index = 1;
            sn.opacity = opacity;
            sn.clip = prev_vis.last_inner_clip;
        }
        self.closing_windows.push(ClosingWindowAnim {
            source_window: Some(win),
            buffer,
            group_node: ghost_group,
            center_rect,
            started_ms: now_ms,
            duration_ms,
            fade_only,
            scale_start,
            scale_end,
            alpha_start,
            was_fullscreen: false,
        });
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

/// Give what is in the group of a space back to the root, and remove the group.
pub(crate) fn ungroup(scene: &mut SceneGraph, group: SceneNodeId) {
    let children = scene
        .get(group)
        .map(|n| n.children.clone())
        .unwrap_or_default();
    for child in children {
        scene.reparent(child, scene.root);
    }
    scene.remove_node(group);
}

/// The room a shadow of `rect` takes: as far as it reaches, moved by its offset.
pub(crate) fn shadow_rect(rect: Rect, shadow: &WindowShadow) -> Rect {
    let reach = rect.expand(shadow.blur_radius);
    Rect::new(
        reach.x + shadow.offset[0],
        reach.y + shadow.offset[1],
        reach.w,
        reach.h,
    )
}

pub(crate) fn remove_aux_node(scene: &mut SceneGraph, slot: &mut Option<SceneNodeId>) {
    if let Some(id) = slot.take() {
        scene.remove_node(id);
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn update_node_if_changed(
    scene: &mut SceneGraph,
    id: SceneNodeId,
    visible: bool,
    z_index: i32,
    opacity: f32,
    only_output: Option<Rect>,
    clip: Option<Squircle>,
    transform: Mat4,
    kind: SceneNodeKind,
) {
    let unchanged = scene.get(id).is_some_and(|n| {
        n.visible == visible
            && n.z_index == z_index
            && (n.opacity - opacity).abs() <= 1e-5
            && n.only_output == only_output
            && n.clip == clip
            && n.transform.approx_eq(transform, 1e-5)
            && n.kind == kind
    });
    if unchanged {
        return;
    }
    if let Some(n) = scene.get_mut(id) {
        reach_at_once(n, &kind);
        n.visible = visible;
        n.z_index = z_index;
        n.opacity = opacity;
        n.only_output = only_output;
        n.clip = clip;
        n.transform = transform;
        n.kind = kind;
    }
}

/// A shadow that reaches further or less far than it did has the room for that at once, also on
/// the way to another place. The fade of the lift moves the reach already: with a spring on it as
/// well, the shadow of a window that is put down swelled and bounced back.
fn reach_at_once(node: &mut SceneNode, to: &SceneNodeKind) {
    let room = |kind: &SceneNodeKind| match *kind {
        SceneNodeKind::WindowShadow {
            blur_radius: reach,
            offset: [x, y],
            ..
        } => Some([x - reach, y - reach, 2.0 * reach, 2.0 * reach]),
        _ => None,
    };
    let (Some(from), Some(to)) = (room(&node.kind), room(to)) else {
        return;
    };
    if from == to {
        return;
    }
    let [x, y, w, h] = std::array::from_fn(|i| to[i] - from[i]);
    let rect = &mut node.local_rect;
    *rect = Rect::new(rect.x + x, rect.y + y, rect.w + w, rect.h + h);
    if let Some(s) = &mut node.anim_rect {
        for (side, by) in [(&mut s.x, x), (&mut s.y, y), (&mut s.w, w), (&mut s.h, h)] {
            side.value += f64::from(by);
            side.target += f64::from(by);
        }
    }
}

pub(crate) fn set_node_rect(
    scene: &mut SceneGraph,
    id: SceneNodeId,
    rect: Rect,
    animate: bool,
    spring: SpringConfig,
) {
    if animate {
        let already_targeting = scene.get(id).is_some_and(|n| match &n.anim_rect {
            Some(s) => s.target().approx_eq(rect, 0.01) && s.x.config == spring,
            None => n.local_rect.approx_eq(rect, 0.01),
        });
        if !already_targeting {
            scene.animate_rect_to(id, rect, spring);
        }
    } else {
        let unchanged = scene
            .get(id)
            .is_some_and(|n| n.local_rect.approx_eq(rect, 1e-4) && n.anim_rect.is_none());
        if !unchanged && let Some(n) = scene.get_mut(id) {
            n.local_rect = rect;
            n.anim_rect = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::ops::{Deref, DerefMut};

    use poise_presence::Presence;
    use poise_scene::TextFont;
    use poise_wm::desktop::DesktopCache;
    use poise_wm::{AgentAnnotation, SplitOrientation, WmCommand, WmState};

    use super::*;
    use poise_desktop::PreviewKind;
    use poise_math::Srgba;

    /// A tab slot's hit tag turns back into its group and slot, and no other tag does.
    #[test]
    fn tab_tags_round_trip() {
        for (group, item) in [
            (GroupId(7), ItemKey::Window(WindowId(42))),
            (GroupId(1), ItemKey::Group(GroupId(3))),
            (
                GroupId((1 << 31) - 1),
                ItemKey::Window(WindowId((1 << 31) - 1)),
            ),
        ] {
            let tag = SceneReconciler::tab_tag(group, item);
            assert_eq!(SceneReconciler::slot_of_tag(tag), Some((group, item)));
        }
        assert_eq!(SceneReconciler::slot_of_tag(5), None, "not a tab slot");
    }

    /// What the backend keeps beside the look (a copy of `poise_testkit::LookRig`, which unit tests
    /// cannot use: it links its own copy of this crate).
    struct LookRig {
        look: SceneReconciler,
        cache: DesktopCache,
        presence: Presence,
        /// The windows the engine's transactions hold.
        held: BTreeSet<WindowId>,
    }

    impl LookRig {
        fn new(config: ReconcilerConfig) -> Self {
            Self {
                look: SceneReconciler::new(config),
                cache: DesktopCache::default(),
                presence: Presence::default(),
                held: BTreeSet::new(),
            }
        }

        fn reconcile(&mut self, wm: &WmState, scene: &mut SceneGraph, now_ms: u64) {
            let styles = self.presence.styles(wm);
            let metrics = self.look.output_metrics(wm.outputs.keys().copied());
            let desktop = self.cache.desktop(wm, metrics, &styles);
            let world = poise_testkit::world_of(wm);
            let around = Surroundings {
                held: &self.held,
                layer_effects: &wm.layer_effects,
            };
            self.look.reconcile(desktop, &world, &around, scene, now_ms);
        }

        /// One frame as the backend draws it (`sync_scene`): the look only when something it
        /// reads changed or moves, then the springs, then one damage diff, which it returns.
        fn draw(
            &mut self,
            wm: &WmState,
            scene: &mut SceneGraph,
            now_ms: u64,
            dt_secs: f32,
        ) -> Vec<Rect> {
            let styles = self.presence.styles(wm);
            let metrics = self.look.output_metrics(wm.outputs.keys().copied());
            let (desktop, builds) = self.cache.desktop_with_builds(wm, metrics, &styles);
            let world = poise_testkit::world_of(wm);
            let around = Surroundings {
                held: &self.held,
                layer_effects: &wm.layer_effects,
            };
            self.look
                .reconcile_if_changed(builds, desktop, &world, &around, scene, now_ms);
            scene.tick(dt_secs);
            scene.commit_damage_diff()
        }

        /// Draw the held window's new place alone, as the shell does before
        /// `reconcile_if_changed`. `from` is the build drawn last.
        fn move_held(
            &mut self,
            wm: &WmState,
            scene: &mut SceneGraph,
            from: u64,
            now_ms: u64,
        ) -> bool {
            let styles = self.presence.styles(wm);
            let metrics = self.look.output_metrics(wm.outputs.keys().copied());
            self.cache.desktop(wm, metrics, &styles);
            let now = self.cache.builds();
            let new_step = |m: &poise_wm::desktop::Moved| (m.since..now).contains(&from);
            let Some(moved) = self.cache.moved().filter(new_step) else {
                return false;
            };
            let (desktop, builds) = self.cache.desktop_with_builds(wm, metrics, &styles);
            let around = Surroundings {
                held: &self.held,
                layer_effects: &wm.layer_effects,
            };
            self.look.move_held_window(
                moved.window,
                (from, builds),
                desktop,
                &around,
                scene,
                now_ms,
            )
        }

        /// One frame as main drew it before step 7b: the whole look, a diff, the springs, a diff.
        fn draw_full(&mut self, wm: &WmState, scene: &mut SceneGraph, now_ms: u64, dt_secs: f32) {
            self.reconcile(wm, scene, now_ms);
            scene.tick(dt_secs);
            let _ = scene.commit_damage_diff();
        }

        /// Where the client of `window` draws, as the backend configures it.
        fn content_of(&mut self, wm: &WmState, window: WindowId) -> Rect {
            let styles = self.presence.styles(wm);
            let metrics = self.look.output_metrics(wm.outputs.keys().copied());
            let desktop = self.cache.desktop(wm, metrics, &styles);
            let p = desktop.placement(window).expect("placed");
            self.look
                .metrics_of(p.plan.output)
                .content_rect(p.frame.kind, &p.frame.style, p.outer)
        }
    }

    impl Deref for LookRig {
        type Target = SceneReconciler;
        fn deref(&self) -> &SceneReconciler {
            &self.look
        }
    }

    impl DerefMut for LookRig {
        fn deref_mut(&mut self) -> &mut SceneReconciler {
            &mut self.look
        }
    }

    fn slot_key(tab: &poise_wm::TabSlotLayout) -> (GroupId, ItemKey) {
        let child = if tab.is_leaf {
            tab.target_window.map_or(0, WindowId::raw)
        } else {
            tab.child_id.raw()
        };
        SceneReconciler::slot_of(tab.container_id.raw(), child, tab.is_leaf)
    }
    #[test]
    fn reconciler_drives_springs_smoothly_across_split() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (w1, _) = wm.open_window("one", "app");

        let mut scene = SceneGraph::new();
        let mut reconciler = LookRig::new(ReconcilerConfig {
            border_width: 0.0,
            ..ReconcilerConfig::default()
        });
        reconciler.reconcile(&wm, &mut scene, 0);

        let n1 = reconciler.node_for_window(w1).unwrap();
        assert!(
            scene
                .get(n1)
                .unwrap()
                .local_rect
                .approx_eq(Rect::new(0.0, 0.0, 1280.0, 720.0), 0.5)
        );

        // Opening a second window splits w1 to 640px width; spring animates smoothly.
        let (_w2, _) = wm.open_window("two", "app");
        reconciler.reconcile(&wm, &mut scene, 16);
        assert!(scene.tick(1.0 / 60.0));
        let mid_w = scene.get(n1).unwrap().local_rect.w;
        assert!(
            mid_w < 1280.0 && mid_w > 640.0,
            "expected animated width, got {mid_w}"
        );

        // Mid-flight interruption: split vertically and open a 3rd window; velocity persists and
        // settles cleanly.
        wm.apply(WmCommand::Split(SplitOrientation::Vertical));
        let (_w3, _) = wm.open_window("three", "app");
        reconciler.reconcile(&wm, &mut scene, 32);
        for _ in 0..240 {
            scene.tick(1.0 / 60.0);
        }
        assert!(
            scene
                .get(n1)
                .unwrap()
                .local_rect
                .approx_eq(Rect::new(0.0, 0.0, 640.0, 720.0), 0.5)
        );
    }

    /// An agent has a tag of glass on its window, and a ring where it waits for the user. Both
    /// hold still.
    #[test]
    fn an_agent_has_a_tag_and_a_ring_when_it_asks() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (w1, _) = wm.open_window("worker", "foot");
        let (w2, _) = wm.open_window("approval", "helix");
        let (_w3, _) = wm.open_window("mine", "foot");

        let mut scene = SceneGraph::new();
        let mut reconciler = LookRig::new(ReconcilerConfig {
            border_width: 3.0,
            corner_radius: 10.0,
            animate_layout: false,
            ..ReconcilerConfig::default()
        });
        let ring = |reconciler: &LookRig, scene: &SceneGraph, w: WindowId| {
            let node = scene
                .get(reconciler.border_node_for_window(w).unwrap())
                .unwrap();
            match node.kind {
                SceneNodeKind::HaloOutline { color, .. } if node.visible => Some(color),
                _ => None,
            }
        };

        reconciler.reconcile(&wm, &mut scene, 0);
        assert!(reconciler.tag_node_for_window(w1).is_none());
        assert!(!reconciler.has_running_effects());

        for (window, badge, status) in [(w1, "AI", "working"), (w2, "REVIEW", "needs_approval")] {
            wm.annotate_window(
                window,
                AgentAnnotation {
                    badge: Some(badge.into()),
                    status: Some(status.into()),
                    owner: Some("claude".into()),
                    ..AgentAnnotation::default()
                },
            );
        }
        reconciler.reconcile(&wm, &mut scene, 0);
        assert!(reconciler.tag_node_for_window(w1).is_some());
        assert!(reconciler.tag_node_for_window(w2).is_some());
        assert_eq!(ring(&reconciler, &scene, w1), None);
        assert!(ring(&reconciler, &scene, w2).is_some());
        let paint = scene.collect_paint_order();
        let glass = paint.iter().filter(|n| n.glass.is_some()).count();
        assert_eq!(glass, 2, "a tag on each");

        scene.damage.clear();
        reconciler.reconcile(&wm, &mut scene, 600);
        assert!(!scene.damage.is_dirty(), "a tag does not breathe");
        assert!(!reconciler.has_running_effects());

        wm.annotate_window(w1, AgentAnnotation::default());
        reconciler.reconcile(&wm, &mut scene, 650);
        assert!(reconciler.tag_node_for_window(w1).is_none());
    }

    #[test]
    fn titles_keep_their_nodes_and_follow_the_pointer() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (_w1, _) = wm.open_window("nvim — main.rs", "nvim");
        let (_w2, _) = wm.open_window("Alacritty", "alacritty");
        wm.apply(WmCommand::SetLayout(poise_wm::LayoutMode::Tabbed));

        let mut scene = SceneGraph::new();
        let mut reconciler = LookRig::new(ReconcilerConfig {
            animate_layout: false,
            ..ReconcilerConfig::default()
        });
        reconciler.reconcile(&wm, &mut scene, 0);
        let nodes = |r: &LookRig| r.edge.nodes().collect::<Vec<_>>();
        let first = nodes(&reconciler);
        let slots = |scene: &mut SceneGraph| -> Vec<f32> {
            let paint = scene.collect_paint_order();
            let fills = paint.iter().filter_map(|n| match n.kind {
                SceneNodeKind::TabSlot { color, .. } => Some(color.a),
                _ => None,
            });
            fills.collect()
        };
        assert_eq!(slots(&mut scene).len(), 2);
        let labels = scene.collect_paint_order();
        let labels = labels
            .iter()
            .filter(|n| matches!(n.kind, SceneNodeKind::TextLabel { .. }));
        assert_eq!(labels.count(), 2);

        // Idle: neither new nodes nor damage.
        scene.damage.clear();
        reconciler.reconcile(&wm, &mut scene, 16);
        assert_eq!(nodes(&reconciler), first);
        assert!(!scene.damage.is_dirty());

        // The pill below the pointer fills a little, in the node it has.
        let empty = slots(&mut scene)[0];
        let bars = wm.visible_tab_bars();
        assert!(reconciler.set_hovered_tab(Some(slot_key(&bars[0].tabs[0]))));
        reconciler.reconcile(&wm, &mut scene, 32);
        assert_eq!(nodes(&reconciler), first);
        assert!(slots(&mut scene)[0] > empty);
        assert!(scene.damage.is_dirty());
    }

    /// Every text is 8 px per character and the font 17 px high, as Sans 10 is in Pango.
    #[derive(Debug)]
    struct FixedMeasure;

    impl TextMeasure for FixedMeasure {
        fn text_width(&self, text: &str, _font: &TextFont, _size_px: f32) -> f32 {
            text.chars().count() as f32 * 8.0
        }
        fn line_height(&self, _font: &TextFont, _size_px: f32) -> f32 {
            17.0
        }
    }

    #[test]
    fn titles_follow_the_font_and_titlebar_padding() {
        let config = ReconcilerConfig {
            animate_layout: false,
            titles: Some(TitleBars {
                padding_h: 16.0,
                padding_v: 10.0,
                ..TitleBars::default()
            }),
            edge: EdgeStyle {
                title_padding: true,
                title_align: Some(poise_types::TitleAlign::Left),
                ..EdgeStyle::default()
            },
            font: FontDescription::parse("Sans Medium 10"),
            text_measure: Some(Arc::new(FixedMeasure)),
            ..ReconcilerConfig::default()
        };
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let mut fx = LookRig::new(config);
        wm.take_look_metrics(&fx.config.metrics());
        let (a, _) = wm.open_window("abcd", "foot");
        wm.apply(WmCommand::SetLayout(poise_wm::LayoutMode::Tabbed));
        let (b, _) = wm.open_window("b", "foot");
        let mut scene = SceneGraph::new();
        fx.reconcile(&wm, &mut scene, 0);

        let paint = scene.collect_paint_order();
        let strip = paint
            .iter()
            .find(|n| matches!(n.kind, SceneNodeKind::LiquidGlassRect { .. }))
            .expect("a strip")
            .local_rect;
        assert_eq!(strip.h, 37.0, "17 + 2 × 10");
        let content = fx.content_of(&wm, b);
        assert_eq!(content.y - strip.y, 37.0 + 2.0 + fx.config.border_width);
        let slots: Vec<_> = paint
            .iter()
            .filter_map(|n| match n.kind {
                SceneNodeKind::TabSlot { window, .. } => Some((window, n.local_rect)),
                _ => None,
            })
            .collect();
        assert_eq!([slots[0].0, slots[1].0], [Some(a), Some(b)]);

        // Aligned left, the padding from the strip's edge.
        let label = paint
            .iter()
            .find(|n| matches!(&n.kind, SceneNodeKind::TextLabel { text, .. } if text == "abcd"))
            .expect("a title")
            .local_rect;
        assert_eq!(label.x - strip.x, 16.0);
        assert_eq!(label.right(), slots[0].1.right() - 12.0);
    }

    #[test]
    fn titles_go_left_to_the_middle_or_right_as_title_align_says() {
        use poise_types::TitleAlign;
        let place = |align| {
            let mut wm = WmState::new();
            wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
            let mut look = LookRig::new(ReconcilerConfig {
                animate_layout: false,
                edge: EdgeStyle {
                    title_align: align,
                    ..EdgeStyle::default()
                },
                text_measure: Some(Arc::new(FixedMeasure)),
                ..ReconcilerConfig::default()
            });
            wm.take_look_metrics(&look.config.metrics());
            wm.open_window("abcd", "foot");
            wm.apply(WmCommand::SetLayout(poise_wm::LayoutMode::Tabbed));
            wm.open_window("b", "foot");
            let mut scene = SceneGraph::new();
            look.reconcile(&wm, &mut scene, 0);
            let paint = scene.collect_paint_order();
            paint
                .iter()
                .find(
                    |n| matches!(&n.kind, SceneNodeKind::TextLabel { text, .. } if text == "abcd"),
                )
                .expect("a title")
                .local_rect
                .x
        };
        let [left, center, right] =
            [TitleAlign::Left, TitleAlign::Center, TitleAlign::Right].map(|a| place(Some(a)));
        assert!(right - left > 100.0, "room to the right: {left} {right}");
        assert!(
            (center - (left + right) * 0.5).abs() <= 1.0,
            "{left} {center} {right}"
        );
        assert_eq!(place(None), center, "in the middle when it is not set");
    }

    #[test]
    fn only_the_desktop_is_behind_a_window() {
        let mut wm = WmState::new();
        wm.add_output("eDP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (unfocused, _) = wm.open_window("a", "A");
        wm.open_window("b", "B");
        let mut scene = SceneGraph::new();
        let mut reconciler = LookRig::new(ReconcilerConfig {
            animate_layout: false,
            ..ReconcilerConfig::default()
        });
        reconciler.reconcile(&wm, &mut scene, 0);

        // A filled border would show through a translucent window and hide the wallpaper.
        let rect = wm.window_rect(unfocused).unwrap();
        let filled = scene
            .collect_paint_order()
            .iter()
            .filter(|n| matches!(n.kind, SceneNodeKind::SolidRect { .. }))
            .filter(|n| n.world_bounds.approx_eq(rect, 4.0))
            .count();
        assert_eq!(filled, 0);
        let border = scene
            .get(reconciler.border_node_for_window(unfocused).unwrap())
            .unwrap();
        assert!(matches!(
            border.kind,
            SceneNodeKind::HaloOutline { thickness: 2.0, .. }
        ));
    }

    #[test]
    fn workspace_transform_switcher_row_peeking_and_staged_entry() {
        let mut wm = WmState::new();
        let out_rect = Rect::new(0.0, 0.0, 1280.0, 720.0);
        wm.add_output("eDP-1", out_rect, 1.0);
        let (w1, _) = wm.open_window("term-1", "Alacritty");
        let _ = wm.run_commands("workspace 2");
        let (w2, _) = wm.open_window("term-2", "Alacritty");
        let _ = wm.run_commands("workspace 1");

        let mut scene = SceneGraph::new();
        let mut reconciler = LookRig::new(ReconcilerConfig {
            animate_layout: true,
            ..ReconcilerConfig::default()
        });
        reconciler.reconcile(&wm, &mut scene, 0);
        assert!(
            scene
                .get(reconciler.node_for_window(w1).unwrap())
                .unwrap()
                .visible
        );
        assert!(
            !scene
                .get(reconciler.node_for_window(w2).unwrap())
                .unwrap()
                .visible
        );

        // Exact posture-jump sequence: stage ws 2 off right edge, recede ws 1 left, pull ws 2
        // center.
        let (_, res) = wm.run_commands(r#"workspace_transform "2" 0.8 0 1061 0"#);
        assert!(res.iter().all(Result::is_ok), "stage ws 2");
        reconciler.reconcile(&wm, &mut scene, 16);
        // Staged hidden workspace must remain invisible.
        assert!(
            !scene
                .get(reconciler.node_for_window(w2).unwrap())
                .unwrap()
                .visible
        );

        let (_, res) = wm.run_commands(
            r#"workspace_transform "1" 0.8 0.85 -1061 0; workspace_transform "2" 0.8 1 0 0"#,
        );
        assert!(res.iter().all(Result::is_ok), "open switcher row");
        // Duplicate commands (as Posture sends) must not clobber staged entry.
        let (_, res) = wm.run_commands(
            r#"workspace_transform "1" 0.8 0.85 -1061 0; workspace_transform "2" 0.8 1 0 0"#,
        );
        assert!(res.iter().all(Result::is_ok), "duplicate row commands");

        // Mid-flight: ws 2 enters from dx=+1061 (positive x) and fades in smoothly via its
        // WindowGroup Mat4. Space motion runs on the scene's springs, which start a frame after the
        // group is made.
        for now in [32, 48, 64] {
            scene.tick(1.0 / 60.0);
            reconciler.reconcile(&wm, &mut scene, now);
        }
        let paint_mid = scene.collect_paint_order();
        let mid_w2_id = reconciler.node_for_window(w2).unwrap();
        let mid_w2 = paint_mid
            .iter()
            .find(|n| n.id == mid_w2_id)
            .expect("peeking ws 2 must be visible mid-flight");
        assert!(
            mid_w2.world_bounds.x > 200.0,
            "ws 2 should enter from staged dx=+1061, got x={}",
            mid_w2.world_bounds.x
        );
        assert!(
            mid_w2.opacity > 0.05 && mid_w2.opacity < 0.99,
            "ws 2 should fade in smoothly, got alpha={}",
            mid_w2.opacity
        );
        assert_eq!(mid_w2.only_output, Some(out_rect));

        // Tick until springs settle (~1s).
        for step in 5..80 {
            scene.tick(1.0 / 60.0);
            reconciler.reconcile(&wm, &mut scene, step * 16);
        }
        let paint_settled = scene.collect_paint_order();
        let w1_surf = reconciler.node_for_window(w1).unwrap();
        let w2_surf = reconciler.node_for_window(w2).unwrap();
        let settled_w1 = paint_settled
            .iter()
            .find(|n| n.id == w1_surf)
            .expect("w1 visible");
        let settled_w2 = paint_settled
            .iter()
            .find(|n| n.id == w2_surf)
            .expect("w2 visible");
        assert!((settled_w1.opacity - 0.85).abs() < 0.01);
        assert!((settled_w2.opacity - 1.0).abs() < 0.01);
        // The active workspace's space group renders above the peeking one's.
        let space_z = |w: WindowId| {
            let ws = wm.containers[&wm.window_to_node[&w]].workspace;
            let group = reconciler.space_group(ws.into()).expect("moved space");
            scene.get(group).unwrap().z_index
        };
        assert!(space_z(w1) > space_z(w2));
        // w2 is centered at 80% of 1280x720 (inset by 2px border scaled by 0.8 via Mat4).
        let expected_w2_w = (1280.0 - 4.0) * 0.8;
        assert!(
            (settled_w2.world_bounds.w - expected_w2_w).abs() < 1.5,
            "expected w2 world width ~{expected_w2_w}, got {}",
            settled_w2.world_bounds.w
        );
        // w1 is shifted left by 1061px from center.
        assert!(
            settled_w1.world_bounds.x < -800.0,
            "expected w1 shifted left, got x={}",
            settled_w1.world_bounds.x
        );

        // Commit to ws 2: fade out ws 1, restore ws 2 to identity.
        let (_, res) = wm.run_commands(
            r#"workspace 2; workspace_transform "1" 0.8 0 -1061 0; workspace_transform "2" 1 1 0 0"#,
        );
        assert!(res.iter().all(Result::is_ok), "commit ws 2");
        for step in 80..180 {
            scene.tick(1.0 / 60.0);
            reconciler.reconcile(&wm, &mut scene, step * 16);
        }
        let final_w1 = scene
            .get(reconciler.group_node_for_window(w1).unwrap())
            .unwrap();
        let final_w2_grp = scene
            .get(reconciler.group_node_for_window(w2).unwrap())
            .unwrap();
        let final_w2 = scene.get(reconciler.node_for_window(w2).unwrap()).unwrap();
        assert!(!final_w1.visible, "ws 1 must hide after fading to alpha 0");
        assert!(final_w2_grp.visible);
        assert!((final_w2_grp.opacity - 1.0).abs() < 0.01);
        assert_eq!(final_w2_grp.only_output, None);
        assert!(final_w2_grp.transform.is_identity());
        assert!(
            final_w2
                .local_rect
                .approx_eq(Rect::new(2.0, 2.0, 1276.0, 716.0), 1.0)
        );
    }

    /// Posture's switcher leaves every workspace it did not pick at alpha 0, the one it came
    /// from included, while that one is still shown. A plain `workspace 1` later (a binding, not
    /// the switcher) must show that workspace's windows, as sway does.
    #[test]
    fn a_workspace_left_at_alpha_0_by_the_switcher_shows_again_when_switched_to() {
        let mut wm = WmState::new();
        wm.add_output("eDP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (w1, _) = wm.open_window("term-1", "Alacritty");
        let _ = wm.run_commands("workspace 2");
        let (w2, _) = wm.open_window("spotify", "Spotify");
        let _ = wm.run_commands("workspace 1");

        let mut scene = SceneGraph::new();
        let mut reconciler = LookRig::new(ReconcilerConfig {
            animate_layout: true,
            ..ReconcilerConfig::default()
        });
        let mut now = 0;
        let mut settle = |wm: &WmState, scene: &mut SceneGraph, reconciler: &mut LookRig| {
            for _ in 0..120 {
                now += 16;
                scene.tick(1.0 / 60.0);
                reconciler.reconcile(wm, scene, now);
            }
        };
        settle(&wm, &mut scene, &mut reconciler);

        // Open: stage ws 2 off the right edge, then lay out the row.
        let cmds = [
            r#"workspace_transform "2" 0.8 0 1061 0"#,
            r#"workspace_transform "1" 0.8 1 0 0; workspace_transform "2" 0.8 0.85 1061 0"#,
            // Tab: ws 2 in the middle.
            r#"workspace_transform "1" 0.8 0.85 -1061 0; workspace_transform "2" 0.8 1 0 0"#,
            // Commit, in Posture's order: the ones not picked fade out first, then the switch,
            // then the picked one grows.
            r#"workspace_transform "1" 0.8 0 -1061 0; workspace 2; workspace_transform "2" 1 1 0 0"#,
        ];
        for cmd in cmds {
            let (_, res) = wm.run_commands(cmd);
            assert!(res.iter().all(Result::is_ok), "{cmd}");
            settle(&wm, &mut scene, &mut reconciler);
        }
        let drawn = |scene: &SceneGraph, reconciler: &LookRig, w: WindowId| {
            let id = reconciler.node_for_window(w).unwrap();
            scene
                .collect_paint_order()
                .iter()
                .find(|n| n.id == id)
                .map(|n| n.opacity)
        };
        assert_eq!(drawn(&scene, &reconciler, w1), None, "ws 1 is away");
        assert!(drawn(&scene, &reconciler, w2).is_some_and(|o| o > 0.99));

        // A plain switch back, and on again.
        for (cmd, shown, away) in [("workspace 1", w1, w2), ("workspace 2", w2, w1)] {
            let (_, res) = wm.run_commands(cmd);
            assert!(res.iter().all(Result::is_ok), "{cmd}");
            settle(&wm, &mut scene, &mut reconciler);
            let opacity = drawn(&scene, &reconciler, shown);
            assert!(
                opacity.is_some_and(|o| o > 0.99),
                "after `{cmd}` its window must be drawn opaque, got {opacity:?}"
            );
            assert_eq!(drawn(&scene, &reconciler, away), None, "after `{cmd}`");
        }
    }

    #[test]
    fn workspace_transform_fullscreen_drops_below_top_and_restores() {
        let mut wm = WmState::new();
        let out_rect = Rect::new(0.0, 0.0, 1280.0, 720.0);
        wm.add_output("eDP-1", out_rect, 1.0);
        let (fs_win, _) = wm.open_window("game", "Game");
        let (_, res) = wm.run_commands("fullscreen enable");
        assert!(res.iter().all(Result::is_ok), "fullscreen");

        let mut scene = SceneGraph::new();
        let mut reconciler = LookRig::new(ReconcilerConfig {
            animate_layout: false,
            ..ReconcilerConfig::default()
        });
        reconciler.reconcile(&wm, &mut scene, 0);
        let g_fs = scene
            .get(reconciler.group_node_for_window(fs_win).unwrap())
            .unwrap();
        assert!(
            g_fs.z_index >= 500,
            "untransformed fullscreen WindowGroup stays at fullscreen z"
        );

        let (_, res) = wm.run_commands(r#"workspace_transform "1" 0.8 0.85 -1061 0"#);
        assert!(res.iter().all(Result::is_ok), "transform fullscreen ws");
        reconciler.reconcile(&wm, &mut scene, 16);
        let g_tx = scene
            .get(reconciler.group_node_for_window(fs_win).unwrap())
            .unwrap();
        assert!(g_tx.visible);
        // The moved space is drawn in a group of its own, below the `top` layer.
        let space: SpaceId = wm.outputs.values().next().unwrap().active_workspace.into();
        let space_group = reconciler
            .space_group(space)
            .expect("a moved space has a group");
        assert_eq!(g_tx.parent, Some(space_group));
        let z = scene.get(space_group).unwrap().z_index;
        assert!(
            z < 100,
            "transformed fullscreen must drop below Top/Overlay layers, got z={z}"
        );
        let paint_tx = scene.collect_paint_order();
        let surf_id = reconciler.node_for_window(fs_win).unwrap();
        let r_tx = paint_tx.iter().find(|n| n.id == surf_id).unwrap();
        assert!((r_tx.world_bounds.w - 1280.0 * 0.8).abs() < 1.0);
        assert!((r_tx.opacity - 0.85).abs() < 0.01);

        let (_, res) = wm.run_commands(r#"workspace_transform "1" 1 1 0 0"#);
        assert!(res.iter().all(Result::is_ok), "restore fullscreen ws");
        reconciler.reconcile(&wm, &mut scene, 32);
        assert!(
            reconciler.space_group(space).is_none(),
            "a space at rest has no group"
        );
        let g_restored = scene
            .get(reconciler.group_node_for_window(fs_win).unwrap())
            .unwrap();
        assert!(
            g_restored.z_index >= 500,
            "restored fullscreen must return to fullscreen z, got {}",
            g_restored.z_index
        );
        assert!(g_restored.transform.is_identity());
        assert_eq!(g_restored.only_output, None);
        let r_restored = scene
            .collect_paint_order()
            .iter()
            .find(|n| n.id == surf_id)
            .unwrap()
            .world_bounds;
        assert!(r_restored.approx_eq(out_rect, 0.5));
    }

    #[test]
    fn a_space_clipped_at_rest_is_drawn_only_on_its_output_and_counts_as_at_rest() {
        // A scrolling strip whose viewport is at its start: no view, but clipped to its output.
        let mut wm = WmState::new();
        let left = Rect::new(0.0, 0.0, 1000.0, 600.0);
        wm.add_output("O0", left, 1.0);
        wm.add_output("O1", Rect::new(1000.0, 0.0, 800.0, 600.0), 1.0);
        let (w, _) = wm.open_window("strip", "foot");
        let mut scene = SceneGraph::new();
        let mut fx = LookRig::new(ReconcilerConfig {
            animate_layout: false,
            ..ReconcilerConfig::default()
        });
        let styles = BTreeMap::new();
        let metrics = fx.look.output_metrics(wm.outputs.keys().copied()).clone();
        let mut desktop = fx.cache.desktop(&wm, &metrics, &styles).clone();
        let space: SpaceId = wm.containers[&wm.window_to_node[&w]].workspace.into();
        desktop
            .spaces
            .iter_mut()
            .find(|s| s.id == space)
            .expect("space")
            .clip = left;
        let world = poise_testkit::world_of(&wm);
        let held = BTreeSet::new();
        let around = Surroundings {
            held: &held,
            layer_effects: &wm.layer_effects,
        };
        fx.look.reconcile(&desktop, &world, &around, &mut scene, 0);
        let group = fx
            .look
            .space_group(space)
            .expect("a clipped space has a group");
        assert_eq!(scene.get(group).unwrap().only_output, Some(left));
        assert!(fx.look.space_at_rest(space, &scene));
        let surface = fx.look.node_for_window(w).unwrap();
        let drawn = scene.collect_paint_order();
        let node = drawn.iter().find(|n| n.id == surface).expect("drawn");
        assert_eq!(node.only_output, Some(left));

        // Back to all outputs: the group gives the window back to the root.
        let desktop = fx.cache.desktop(&wm, &metrics, &styles).clone();
        fx.look.reconcile(&desktop, &world, &around, &mut scene, 16);
        assert!(fx.look.space_group(space).is_none());
    }

    #[test]
    fn per_window_blur_and_shadow_overrides_respect_fullscreen_bypass() {
        let mut wm = WmState::new();
        wm.set_gaps(4.0, 0.0);
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (w1, _) = wm.open_window("Term", "foot");
        let (w2, _) = wm.open_window("Browser", "firefox");

        let mut scene = SceneGraph::new();
        // Blur starts disabled, and a tile has no shadow: a rule gives w1 both.
        let mut reconciler = LookRig::new(ReconcilerConfig {
            animate_layout: false,
            blur: WindowBlur {
                enabled: false,
                ..WindowBlur::default()
            },
            edge: EdgeStyle {
                shadows: true,
                ..EdgeStyle::default()
            },
            ..ReconcilerConfig::default()
        });
        let (_, res) = wm.run_commands(r#"[app_id="foot"] blur enable, shadows enable"#);
        assert!(res.iter().all(Result::is_ok));
        reconciler.reconcile(&wm, &mut scene, 0);

        let w1_nodes = reconciler.window_nodes[&w1];
        let w2_nodes = reconciler.window_nodes[&w2];
        assert!(scene.get(w1_nodes.blur_node).unwrap().visible);
        assert!(scene.get(w1_nodes.shadow_node).unwrap().visible);
        assert!(!scene.get(w2_nodes.blur_node).unwrap().visible);
        assert!(!scene.get(w2_nodes.shadow_node).unwrap().visible);

        // Fullscreen bypasses both even when explicitly enabled per window.
        let (_, res) = wm.run_commands(r#"[app_id="foot"] fullscreen enable"#);
        assert!(res.iter().all(Result::is_ok));
        reconciler.reconcile(&wm, &mut scene, 16);
        assert!(!scene.get(w1_nodes.blur_node).unwrap().visible);
        assert!(!scene.get(w1_nodes.shadow_node).unwrap().visible);

        // Exiting fullscreen restores per-window effects; enabling blur and disabling w2 works too.
        let (_, res) = wm.run_commands(r#"[app_id="foot"] fullscreen disable"#);
        assert!(res.iter().all(Result::is_ok));
        reconciler.config.blur.enabled = true;
        let (_, res) = wm.run_commands(r#"[app_id="firefox"] blur disable, shadows disable"#);
        assert!(res.iter().all(Result::is_ok));
        reconciler.reconcile(&wm, &mut scene, 32);
        assert!(scene.get(w1_nodes.blur_node).unwrap().visible);
        assert!(scene.get(w1_nodes.shadow_node).unwrap().visible);
        assert!(!scene.get(w2_nodes.blur_node).unwrap().visible);
        assert!(!scene.get(w2_nodes.shadow_node).unwrap().visible);
    }

    #[test]
    fn the_tab_strip_is_made_of_the_configured_glass() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (_w1, _) = wm.open_window("Editor", "nvim");
        let (_w2, _) = wm.open_window("Terminal", "foot");
        wm.apply(WmCommand::SetLayout(poise_wm::LayoutMode::Tabbed));

        let mut scene = SceneGraph::new();
        let mut reconciler = LookRig::new(ReconcilerConfig {
            animate_layout: false,
            ..ReconcilerConfig::default()
        });
        let material = |scene: &mut SceneGraph| {
            let paint = scene.collect_paint_order();
            let strip = paint
                .iter()
                .find(|n| matches!(n.kind, SceneNodeKind::LiquidGlassRect { .. }))
                .expect("a strip of glass");
            let glass = strip.glass.as_ref().expect("resolved glass");
            (glass.material.fill_color.clone(), glass.material.fill_alpha)
        };
        // The look's own glass, in the tone of the desktop.
        reconciler.reconcile(&wm, &mut scene, 0);
        let own = material(&mut scene);

        // The fill of a material is often only a key, which the client paints itself.
        let (_, res) = wm.run_commands(
            r#"layer_effects "tab-strip" "liquid_glass enable; liquid_glass_surface squircle; liquid_glass_fill_key #405060; liquid_glass_fill_key_alpha 0.5""#,
        );
        assert!(res.iter().all(Result::is_ok));
        reconciler.reconcile(&wm, &mut scene, 16);
        assert_eq!(material(&mut scene), ("#405060".to_string(), 0.5));

        scene.damage.clear();
        reconciler.reconcile(&wm, &mut scene, 32);
        assert!(!scene.damage.is_dirty(), "nothing changed");

        let (_, res) = wm.run_commands(r#"layer_effects "tab-strip" "liquid_glass disable""#);
        assert!(res.iter().all(Result::is_ok));
        reconciler.reconcile(&wm, &mut scene, 48);
        assert_eq!(material(&mut scene), own);
    }

    #[test]
    fn tiled_open_waits_for_buffer_and_scales_while_tabbed_fades_only() {
        let mut wm = WmState::new();
        let out_rect = Rect::new(0.0, 0.0, 1280.0, 720.0);
        wm.add_output("DP-1", out_rect, 1.0);

        let mut scene = SceneGraph::new();
        let mut reconciler = LookRig::new(ReconcilerConfig {
            border_width: 0.0,
            animate_layout: true,
            animation_duration_ms: 200.0,
            open_scale: 0.90,
            ..ReconcilerConfig::default()
        });

        // 1. Tiled window opens without a buffer yet: open anim waits for first buffer (correct
        //    size from frame 1).
        let (w1, _) = wm.open_window("term", "alacritty");
        reconciler.reconcile(&wm, &mut scene, 0);
        assert!(
            !reconciler.has_active_open_anim(w1),
            "must not waste open animation before first buffer commits"
        );
        let sid1 = reconciler.surface_for_window(w1).unwrap();
        let buf1 = BufferHandle {
            id: 101,
            width: 1280,
            height: 720,
            opaque: true,
            generation: 1,
        };
        scene.surfaces.commit_buffer(sid1, Some(buf1), vec![]);

        // First frame with buffer starts tiled scale+fade open animation at t=10ms via WindowGroup
        // Mat4.
        reconciler.reconcile(&wm, &mut scene, 10);
        assert!(reconciler.has_active_open_anim(w1));
        reconciler.reconcile(&wm, &mut scene, 60);
        let w1_surf = reconciler.node_for_window(w1).unwrap();
        let paint_open = scene.collect_paint_order();
        let r1 = paint_open.iter().find(|n| n.id == w1_surf).unwrap();
        let (sx, sy) = r1.world_transform.approx_2d_scale();
        assert!(
            sx > 0.90 && sx < 0.995 && (sx - sy).abs() < 1e-4,
            "tiled open should scale up smoothly via WindowGroup Mat4, got ({sx}, {sy})"
        );
        assert!(r1.opacity > 0.1 && r1.opacity < 0.99);

        // Settle open animation.
        reconciler.reconcile(&wm, &mut scene, 260);
        assert!(!reconciler.has_active_open_anim(w1));

        // 2. Switch container to Tabbed layout and open a new tab: must FADE ONLY (no scale!).
        let (_, res) = wm.run_commands("layout tabbed");
        assert!(res.iter().all(Result::is_ok));
        reconciler.reconcile(&wm, &mut scene, 300);
        for _ in 0..120 {
            scene.tick(1.0 / 60.0);
        }
        reconciler.reconcile(&wm, &mut scene, 700);

        let (w2, _) = wm.open_window("tab2", "foot");
        reconciler.reconcile(&wm, &mut scene, 710);
        let sid2 = reconciler.surface_for_window(w2).unwrap();
        let tab_rect = wm.window_rect(w2).unwrap();
        let buf2 = BufferHandle {
            id: 102,
            width: tab_rect.w as u32,
            height: tab_rect.h as u32,
            opaque: true,
            generation: 1,
        };
        scene.surfaces.commit_buffer(sid2, Some(buf2), vec![]);
        reconciler.reconcile(&wm, &mut scene, 720);
        assert!(reconciler.has_active_open_anim(w2));
        // Mid-flight tabbed open: opacity fades, scale stays strictly 1.0 and width flush with tab
        // bar!
        reconciler.reconcile(&wm, &mut scene, 770);
        let w2_surf = reconciler.node_for_window(w2).unwrap();
        let paint_tab = scene.collect_paint_order();
        let r2 = paint_tab.iter().find(|n| n.id == w2_surf).unwrap();
        let (sx2, sy2) = r2.world_transform.approx_2d_scale();
        assert!(
            (sx2 - 1.0).abs() < 1e-4 && (sy2 - 1.0).abs() < 1e-4,
            "new tab must NOT scale in, got ({sx2}, {sy2})"
        );
        assert!(
            r2.world_bounds.approx_eq(tab_rect, 0.5),
            "new tab must stay full size flush with tab bar: {:?} vs {:?}",
            r2.world_bounds,
            tab_rect
        );
        assert!(r2.opacity > 0.1 && r2.opacity < 0.99);

        // Settle tab 2, then close tab 2: closing ghost must also fade-only (scale == 1.0)!
        reconciler.reconcile(&wm, &mut scene, 1000);
        assert!(!reconciler.has_active_open_anim(w2));
        wm.close_window(w2);
        reconciler.reconcile(&wm, &mut scene, 1010);
        assert_eq!(reconciler.closing_animation_count(), 1);
        assert!(reconciler.retained_buffer_ids().contains(&buf2.id));
        reconciler.reconcile(&wm, &mut scene, 1060);
        let ghost = &reconciler.closing_windows[0];
        assert!(ghost.fade_only, "closing tab must be fade-only");
        let ghost_group = scene.get(ghost.group_node).unwrap();
        assert!(ghost_group.transform.is_identity());
        assert!(ghost_group.opacity < 0.95 && ghost_group.opacity > 0.05);

        // Once duration elapses, closing ghost is cleaned up and buffer ID released.
        reconciler.reconcile(&wm, &mut scene, 1300);
        assert_eq!(reconciler.closing_animation_count(), 0);
        assert!(!reconciler.retained_buffer_ids().contains(&buf2.id));
    }

    #[test]
    fn resize_crossfade_shrink_grow_mixed_edge_fill_keyboard_and_interactive() {
        let mut wm = WmState::new();
        let out_rect = Rect::new(0.0, 0.0, 1280.0, 720.0);
        wm.add_output("DP-1", out_rect, 1.0);

        let mut scene = SceneGraph::new();
        let mut reconciler = LookRig::new(ReconcilerConfig {
            border_width: 0.0,
            animate_layout: true,
            animation_duration_ms: 250.0,
            ..ReconcilerConfig::default()
        });

        let (w1, _) = wm.open_window("spotify", "Spotify");
        reconciler.reconcile(&wm, &mut scene, 0);
        let sid1 = reconciler.surface_for_window(w1).unwrap();
        let buf_full = BufferHandle {
            id: 201,
            width: 1280,
            height: 720,
            opaque: true,
            generation: 1,
        };
        scene.surfaces.commit_buffer(sid1, Some(buf_full), vec![]);
        let edge_dark = LinearRgba::new(0.01, 0.012, 0.016, 1.0);
        scene.surfaces.set_edge_color(sid1, Some(edge_dark));
        // Settle open animation.
        reconciler.reconcile(&wm, &mut scene, 10);
        reconciler.reconcile(&wm, &mut scene, 400);
        assert!(!reconciler.has_active_open_anim(w1));

        // 1. Pure Shrink (1 -> 2 split): adopts the pre-resize snapshot and starts from it.
        let (w2, _) = wm.open_window("term", "alacritty");
        reconciler.reconcile(&wm, &mut scene, 416);
        assert!(reconciler.has_active_resize_crossfade(w1));
        assert!(reconciler.retained_buffer_ids().contains(&buf_full.id));
        let n1_id = reconciler.node_for_window(w1).unwrap();
        match &scene.get(n1_id).unwrap().kind {
            SceneNodeKind::CrossfadeSurface { params, .. } => {
                assert_eq!(params.old_buffer, buf_full);
                assert!(params.blend < 1e-3, "the fade starts from the old snapshot");
            }
            other => panic!("expected CrossfadeSurface on shrink, got {other:?}"),
        }

        // Advance shrink to settle -> reverts to SurfaceInstance and releases old snapshot.
        let buf_half = BufferHandle {
            id: 202,
            width: 640,
            height: 720,
            opaque: true,
            generation: 2,
        };
        scene.surfaces.commit_buffer(sid1, Some(buf_half), vec![]);
        for step in 1..=60 {
            scene.tick(1.0 / 60.0);
            reconciler.reconcile(&wm, &mut scene, 416 + step * 16);
        }
        assert!(!reconciler.has_active_resize_crossfade(w1));
        assert!(matches!(
            scene.get(n1_id).unwrap().kind,
            SceneNodeKind::SurfaceInstance { .. }
        ));

        // 2. Pure Grow (close w2 -> w1 grows 640 -> 1280): the old content's edge colour fills
        //    what the old snapshot leaves uncovered, and the new frame fades in over it.
        wm.close_window(w2);
        reconciler.reconcile(&wm, &mut scene, 1500);
        assert!(reconciler.has_active_resize_crossfade(w1));
        match &scene.get(n1_id).unwrap().kind {
            SceneNodeKind::CrossfadeSurface { params, .. } => {
                assert_eq!(params.old_buffer, buf_half);
                assert_eq!(params.edge_fill_color, Some(edge_dark));
                assert!((params.edge_fill_alpha - 1.0).abs() < 1e-4);
            }
            other => panic!("expected CrossfadeSurface on grow, got {other:?}"),
        }

        // The new frame arrives and fades in.
        scene.tick(1.0 / 60.0);
        scene.surfaces.commit_buffer(
            sid1,
            Some(BufferHandle {
                id: 203,
                width: 1280,
                height: 720,
                opaque: true,
                generation: 3,
            }),
            vec![],
        );
        let blend_at = |scene: &SceneGraph| match &scene.get(n1_id).unwrap().kind {
            SceneNodeKind::CrossfadeSurface { params, .. } => params.blend,
            _ => 1.0,
        };
        reconciler.reconcile(&wm, &mut scene, 1516);
        let early = blend_at(&scene);
        scene.tick(1.0 / 60.0);
        reconciler.reconcile(&wm, &mut scene, 1600);
        assert!(blend_at(&scene) > early, "the new frame fades in");

        // Settle grow.
        for step in 1..=60 {
            scene.tick(1.0 / 60.0);
            reconciler.reconcile(&wm, &mut scene, 1532 + step * 16);
        }

        // 3. Mixed-sign resize (`layout toggle split`: 640x720 -> 1280x360): cross-fades too, each
        //    frame 1:1 (nothing scales), the edge colour filling what neither covers.
        let (_w3, _) = wm.open_window("side", "foot");
        for step in 0..=60 {
            scene.tick(1.0 / 60.0);
            reconciler.reconcile(&wm, &mut scene, 2600 + step * 16);
        }
        let (_, res) = wm.run_commands("layout toggle split");
        assert!(res.iter().all(Result::is_ok));
        reconciler.reconcile(&wm, &mut scene, 3600);
        match &scene.get(n1_id).unwrap().kind {
            SceneNodeKind::CrossfadeSurface { params, .. } => {
                assert!((params.edge_fill_alpha - 1.0).abs() < 1e-4);
            }
            other => panic!("expected CrossfadeSurface on mixed-sign resize, got {other:?}"),
        }

        // 5. Incremental keyboard `resize grow` engages snappy spring on all affected siblings.
        let (_, res) = wm.run_commands("layout toggle split");
        assert!(res.iter().all(Result::is_ok));
        for step in 0..=60 {
            scene.tick(1.0 / 60.0);
            reconciler.reconcile(&wm, &mut scene, 3700 + step * 16);
        }
        let (_, res) = wm.run_commands("resize grow width 40px");
        assert!(res.iter().all(Result::is_ok));
        reconciler.reconcile(&wm, &mut scene, 4800);
        assert!(
            reconciler
                .resize_crossfades
                .get(&w1)
                .is_some_and(|rc| rc.snappy_spring),
            "incremental keyboard resize must activate snappy spring"
        );
    }

    /// The look rule "Never stretch": until the client draws its new size, the old snapshot
    /// shows unfaded, clipped; the fade starts when the new buffer arrives, or for a client that
    /// never draws when the settle timeout passes; the cross-fade ends only once the fade is done
    /// and the clip has arrived.
    #[test]
    fn resize_crossfade_holds_the_old_snapshot_until_the_new_buffer_arrives() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let mut scene = SceneGraph::new();
        let mut reconciler = LookRig::new(ReconcilerConfig {
            border_width: 0.0,
            animate_layout: true,
            animation_duration_ms: 250.0,
            settle_timeout_ms: 200,
            ..ReconcilerConfig::default()
        });
        let buffer = |id, width, height| BufferHandle {
            id,
            width,
            height,
            opaque: true,
            generation: id,
        };
        let (w1, _) = wm.open_window("a", "a");
        reconciler.reconcile(&wm, &mut scene, 0);
        let s1 = reconciler.surface_for_window(w1).unwrap();
        scene
            .surfaces
            .commit_buffer(s1, Some(buffer(1, 1280, 720)), vec![]);
        let (w2, _) = wm.open_window("b", "b");
        reconciler.reconcile(&wm, &mut scene, 16);
        let s2 = reconciler.surface_for_window(w2).unwrap();
        scene
            .surfaces
            .commit_buffer(s2, Some(buffer(2, 640, 720)), vec![]);
        scene
            .surfaces
            .commit_buffer(s1, Some(buffer(3, 640, 720)), vec![]);
        let mut now = 16;
        for _ in 0..80 {
            now += 16;
            scene.tick(1.0 / 60.0);
            reconciler.reconcile(&wm, &mut scene, now);
        }
        assert!(!reconciler.has_active_resize_crossfade(w1));

        let (_, res) = wm.run_commands("resize grow width 100px");
        assert!(res.iter().all(Result::is_ok));
        let start = now + 16;
        reconciler.reconcile(&wm, &mut scene, start);
        assert!(reconciler.has_active_resize_crossfade(w1));
        assert!(reconciler.has_active_resize_crossfade(w2));
        assert!(reconciler.is_settling(), "waits for the new buffers");
        let n1 = reconciler.node_for_window(w1).unwrap();
        let n2 = reconciler.node_for_window(w2).unwrap();
        let blend = |scene: &SceneGraph, node| match &scene.get(node).unwrap().kind {
            SceneNodeKind::CrossfadeSurface { params, .. } => Some(params.blend),
            _ => None,
        };

        // No new buffer yet: the clip moves, the old snapshot shows unfaded.
        now = start;
        for _ in 0..5 {
            now += 16;
            scene.tick(1.0 / 60.0);
            reconciler.reconcile(&wm, &mut scene, now);
            assert_eq!(blend(&scene, n1), Some(0.0), "w1 holds its old snapshot");
            assert_eq!(blend(&scene, n2), Some(0.0), "w2 holds its old snapshot");
        }

        // w1 draws its new size: it fades in; w2 still holds.
        let to = reconciler.resize_crossfades[&w1].to_rect;
        scene
            .surfaces
            .commit_buffer(s1, Some(buffer(4, to.w as u32, to.h as u32)), vec![]);
        now += 16;
        scene.tick(1.0 / 60.0);
        reconciler.reconcile(&wm, &mut scene, now);
        now += 16;
        scene.tick(1.0 / 60.0);
        reconciler.reconcile(&wm, &mut scene, now);
        assert!(blend(&scene, n1).is_some_and(|b| b > 0.0), "w1 fades in");
        assert_eq!(blend(&scene, n2), Some(0.0), "w2 still holds");

        // The settle timeout passes for w2, which never draws: it fades too.
        while now < start + 200 {
            now += 16;
            scene.tick(1.0 / 60.0);
            reconciler.reconcile(&wm, &mut scene, now);
        }
        now += 16;
        scene.tick(1.0 / 60.0);
        reconciler.reconcile(&wm, &mut scene, now);
        assert!(
            blend(&scene, n2).is_some_and(|b| b > 0.0),
            "w2 fades after the timeout"
        );
        assert!(!reconciler.is_settling());

        // Both settle and go back to plain surfaces.
        for _ in 0..80 {
            now += 16;
            scene.tick(1.0 / 60.0);
            reconciler.reconcile(&wm, &mut scene, now);
        }
        assert!(!reconciler.has_active_resize_crossfade(w1));
        assert!(!reconciler.has_active_resize_crossfade(w2));
    }

    #[test]
    fn a_window_resized_by_the_pointer_follows_it_with_no_lag_and_no_crossfade() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        wm.open_window("tiled", "foot");
        let (f, _) = wm.open_window("float", "foot");
        let (_, res) = wm.run_commands("floating enable");
        assert!(res.iter().all(Result::is_ok));

        let mut scene = SceneGraph::new();
        let mut reconciler = LookRig::new(ReconcilerConfig::default());
        reconciler.reconcile(&wm, &mut scene, 0);
        for step in 1..=60 {
            scene.tick(1.0 / 60.0);
            reconciler.reconcile(&wm, &mut scene, step * 16);
        }
        let node = reconciler.node_for_window(f).expect("drawn");

        let start = wm.begin_floating_drag(f).expect("floats");
        for (i, grow) in [40.0, 90.0, 150.0].into_iter().enumerate() {
            let rect = Rect::new(start.x, start.y, start.w + grow, start.h + grow / 2.0);
            wm.update_floating_drag(f, rect);
            reconciler.reconcile(&wm, &mut scene, 2000 + i as u64 * 16);
            assert!(!reconciler.has_active_resize_crossfade(f));
            let content = reconciler.content_of(&wm, f);
            assert!(
                (content.w - rect.w).abs() < 8.0,
                "the content is the dragged rect"
            );
            let drawn = scene.get(node).unwrap().local_rect;
            assert!(
                drawn.approx_eq(content, 0.5),
                "a pointer resize must follow 1:1 with no animation lag: {drawn:?} vs {content:?}"
            );
        }
        wm.end_floating_drag(f);
    }

    #[test]
    fn a_window_scaled_by_the_wm_is_drawn_through_a_view_node() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (w1, _) = wm.open_window("video", "mpv");
        let mut scene = SceneGraph::new();
        let mut fx = LookRig::new(ReconcilerConfig::default());
        fx.reconcile(&wm, &mut scene, 0);
        let group = fx.look.group_node_for_window(w1).expect("group");
        assert_eq!(scene.get(group).unwrap().parent, Some(scene.root));

        wm.run_commands("poise_window_scale 0.5");
        let mut now = 16;
        fx.reconcile(&wm, &mut scene, now);
        scene.tick(1.0 / 60.0);
        let first = scene.get(group).unwrap().parent.expect("a parent");
        let first = scene.node_view(first).expect("a view");
        assert!(first.scale > 0.9, "the scale animates from 1: {first:?}");
        for _ in 0..240 {
            now += 16;
            fx.reconcile(&wm, &mut scene, now);
            scene.tick(1.0 / 60.0);
        }
        let view_node = scene.get(group).unwrap().parent.expect("a parent");
        assert_ne!(view_node, scene.root);
        let view = scene.node_view(view_node).expect("a view");
        assert!((view.scale - 0.5).abs() < 0.01, "{view:?}");
        // The surface is drawn at half size around the window's center.
        let surface = fx.look.node_for_window(w1).expect("surface");
        let world = scene.world_transform(surface).expect("transform");
        let rect = wm.window_rect(w1).expect("rect");
        let corner = world.transform_point_2d(poise_math::Point::new(rect.x, rect.y));
        let center = rect.center();
        assert!(
            (corner.x - (center.x - rect.w / 4.0)).abs() < 2.0,
            "{corner:?}"
        );

        // Back to 1: it settles back and the group returns to its space.
        wm.run_commands("poise_window_scale reset");
        for _ in 0..240 {
            now += 16;
            fx.reconcile(&wm, &mut scene, now);
            scene.tick(1.0 / 60.0);
        }
        assert_eq!(scene.get(group).unwrap().parent, Some(scene.root));
        assert!(scene.get(view_node).is_none());
    }

    /// A strip is cut to `Space.clip`, its output, by a still parent of its space group: the
    /// cut stays on the output while the strip scrolls under it, and a column off screen is
    /// neither drawn nor hit outside it.
    #[test]
    fn a_strip_is_cut_to_its_output_while_it_scrolls() {
        let output = Rect::new(0.0, 0.0, 1280.0, 720.0);
        let mut wm = WmState::new();
        wm.add_output("DP-1", output, 1.0);
        wm.run_commands("poise_engine scrolling");
        let (w1, _) = wm.open_window("a", "foot");
        let (_w2, _) = wm.open_window("b", "foot");
        let (w3, _) = wm.open_window("c", "foot");
        let space: SpaceId = wm.active_workspace_id().expect("a workspace").into();
        let mut scene = SceneGraph::new();
        let mut fx = LookRig::new(ReconcilerConfig::default());
        let mut now = 0;
        let mut settle = |fx: &mut LookRig, wm: &WmState, scene: &mut SceneGraph| {
            for _ in 0..240 {
                now += 16;
                fx.reconcile(wm, scene, now);
                scene.tick(1.0 / 60.0);
            }
        };
        settle(&mut fx, &wm, &mut scene);

        let group = fx
            .look
            .space_group(space)
            .expect("a scrolled strip has a group");
        let clip = scene.get(group).unwrap().parent.expect("a parent");
        assert_ne!(clip, scene.root);
        let cut = |scene: &SceneGraph| {
            let n = scene.get(clip).expect("the clip node");
            (n.parent, n.clip_rect, n.transform)
        };
        assert_eq!(
            cut(&scene),
            (Some(scene.root), Some(output), Mat4::IDENTITY)
        );
        assert_ne!(
            scene.node_view(group).expect("a view").offset,
            poise_math::Point::ZERO,
            "the strip is scrolled to its last column"
        );

        // The first column is off screen to the left: nothing of it shows inside the cut.
        let shown = |scene: &SceneGraph, w: WindowId| -> Vec<Rect> {
            scene
                .collect_paint_order()
                .iter()
                .filter(|n| n.window_id() == Some(w))
                .filter_map(|n| {
                    n.clip_rect
                        .map_or(Some(n.world_bounds), |c| c.intersection(n.world_bounds))
                })
                .filter(|r| r.w > 0.0 && r.h > 0.0)
                .collect()
        };
        assert!(shown(&scene, w1).is_empty(), "{:?}", shown(&scene, w1));
        let last = shown(&scene, w3);
        assert!(!last.is_empty());
        assert!(
            last.iter().all(|r| output.intersection(*r) == Some(*r)),
            "{last:?}"
        );

        // Scrolled back to the start, the cut has not moved with the strip.
        wm.run_commands("focus left");
        wm.run_commands("focus left");
        settle(&mut fx, &wm, &mut scene);
        if fx.look.space_group(space).is_some() {
            assert_eq!(
                cut(&scene),
                (Some(scene.root), Some(output), Mat4::IDENTITY)
            );
        }
        assert!(
            !shown(&scene, w1).is_empty(),
            "the first column shows again"
        );
    }

    #[test]
    fn a_snap_preview_fades_in_above_its_space_and_out_again() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1000.0, 600.0), 1.0);
        let (w1, _) = wm.open_window("a", "foot");
        wm.run_commands("floating enable; floating_snap on");
        let mut scene = SceneGraph::new();
        let mut fx = LookRig::new(ReconcilerConfig::default());
        fx.reconcile(&wm, &mut scene, 0);
        let start = wm.begin_floating_drag(w1).expect("floats");
        wm.pointer = Some(poise_math::Point::new(2.0, 300.0));
        wm.update_floating_drag(w1, Rect::new(-100.0, start.y, start.w, start.h));
        let mut now = 0;
        for _ in 0..60 {
            now += 16;
            fx.reconcile(&wm, &mut scene, now);
            scene.tick(1.0 / 60.0);
        }
        let preview = fx.look.edge.preview_groups().next().expect("drawn");
        let node = scene.get(preview).expect("node");
        assert_eq!(node.local_rect, wm.snap.preview.expect("preview").rect);
        let group = fx.look.group_node_for_window(w1).expect("group");
        assert!(
            node.z_index < scene.get(group).unwrap().z_index,
            "below what is carried"
        );
        assert!(scene.node_view(preview).expect("view").opacity > 0.95);

        wm.end_floating_drag(w1);
        for _ in 0..120 {
            now += 16;
            fx.reconcile(&wm, &mut scene, now);
            scene.tick(1.0 / 60.0);
        }
        assert_eq!(fx.look.edge.preview_groups().count(), 0);
        assert!(scene.get(preview).is_none());
    }

    /// Step 7b draws only what changed: a frame where only time moved skips the windows that
    /// nothing animates, and the scene reuses what did not change. Every frame of an open and a
    /// close must still look exactly as main drew it, with the whole look run every frame.
    #[test]
    fn open_and_close_draw_every_frame_as_a_full_pass_does() {
        let config = ReconcilerConfig {
            border_width: 2.0,
            animate_layout: true,
            animation_duration_ms: 250.0,
            open_scale: 0.9,
            blur: poise_types::WindowBlur {
                enabled: true,
                ..poise_types::WindowBlur::default()
            },
            ..ReconcilerConfig::default()
        };
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1920.0, 1080.0), 1.0);
        let mut fast = (LookRig::new(config.clone()), SceneGraph::new());
        let mut full = (LookRig::new(config), SceneGraph::new());
        let mut next_buffer = 1000u64;
        let mut now = 0u64;

        // Every client draws at the size it is told, a frame after it is told.
        let mut frame = |wm: &WmState, now: u64, next_buffer: &mut u64, commit: bool| {
            for (fx, scene, is_full) in [
                (&mut fast.0, &mut fast.1, false),
                (&mut full.0, &mut full.1, true),
            ] {
                if commit {
                    let windows: Vec<WindowId> = wm.window_to_node.keys().copied().collect();
                    for (i, w) in windows.into_iter().enumerate() {
                        let Some(sid) = fx.surface_for_window(w) else {
                            continue;
                        };
                        let content = fx.content_of(wm, w);
                        let buffer = BufferHandle {
                            id: *next_buffer + i as u64,
                            width: content.w.max(1.0) as u32,
                            height: content.h.max(1.0) as u32,
                            opaque: false,
                            generation: 1,
                        };
                        scene.surfaces.commit_buffer(sid, Some(buffer), vec![]);
                    }
                }
                if is_full {
                    fx.draw_full(wm, scene, now, 1.0 / 60.0);
                } else {
                    fx.draw(wm, scene, now, 1.0 / 60.0);
                }
            }
            if commit {
                *next_buffer += 100;
            }
            let (a, b) = (fast.1.collect_paint_order(), full.1.collect_paint_order());
            assert_eq!(a.len(), b.len(), "frame at {now} ms: node count");
            for (x, y) in a.iter().zip(b.iter()) {
                assert_eq!(x, y, "frame at {now} ms differs from a full pass");
            }
        };

        // A desktop of six tiles in two columns, at rest.
        for i in 0..6 {
            wm.open_window(format!("w{i}"), "foot");
            if i == 2 {
                let _ = wm.run_commands("splith");
            }
        }
        for step in 0..60 {
            frame(&wm, now, &mut next_buffer, step % 20 == 1);
            now += 16;
        }

        // A window opens next to the focused one: it settles, zooms in, and its neighbours move.
        let (opened, _) = wm.open_window("new", "foot");
        for step in 0..40 {
            frame(&wm, now, &mut next_buffer, step == 2 || step == 3);
            now += 16;
        }

        // It closes again: its ghost zooms out and the neighbours take its place.
        wm.close_window(opened);
        for step in 0..40 {
            frame(&wm, now, &mut next_buffer, step == 2);
            now += 16;
        }
    }

    /// The settle rule: while the engine holds a layout change, the held windows and
    /// the tiled windows of their spaces keep the rects they were drawn with; when it lets them
    /// go they take their new rects in one frame, and that frame's damage covers both the old
    /// and the new rects. Every frame matches a full pass.
    #[test]
    fn a_held_layout_applies_in_one_frame_and_damages_old_and_new_rects() {
        let config = ReconcilerConfig {
            animate_layout: false,
            ..ReconcilerConfig::default()
        };
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1920.0, 1080.0), 1.0);
        let mut fast = (LookRig::new(config.clone()), SceneGraph::new());
        let mut full = (LookRig::new(config), SceneGraph::new());
        let (a, _) = wm.open_window("a", "foot");
        let (b, _) = wm.open_window("b", "foot");
        let (c, _) = wm.open_window("c", "foot");
        let _ = wm.run_commands("move to workspace 2");
        let _ = wm.run_commands("workspace 1");
        let mut now = 0u64;
        fn frame(
            fast: &mut (LookRig, SceneGraph),
            full: &mut (LookRig, SceneGraph),
            wm: &WmState,
            now: u64,
            held: &[WindowId],
        ) -> Vec<Rect> {
            let mut damage = Vec::new();
            for (fx, scene, is_full) in [
                (&mut fast.0, &mut fast.1, false),
                (&mut full.0, &mut full.1, true),
            ] {
                fx.held = held.iter().copied().collect();
                for w in wm.window_to_node.keys().copied() {
                    if let Some(sid) = fx.surface_for_window(w)
                        && scene
                            .surfaces
                            .get(sid)
                            .and_then(|s| s.live_buffer)
                            .is_none()
                    {
                        let buffer = BufferHandle {
                            id: 5000 + w.raw(),
                            width: 400,
                            height: 400,
                            opaque: false,
                            generation: 1,
                        };
                        scene.surfaces.commit_buffer(sid, Some(buffer), vec![]);
                    }
                }
                if is_full {
                    fx.draw_full(wm, scene, now, 1.0 / 60.0);
                } else {
                    damage = fx.draw(wm, scene, now, 1.0 / 60.0);
                }
            }
            let (x, y) = (fast.1.collect_paint_order(), full.1.collect_paint_order());
            assert_eq!(x, y, "frame at {now} ms differs from a full pass");
            damage
        }
        let drawn = |fx: &LookRig, scene: &SceneGraph, w: WindowId| -> Rect {
            let node = poise_desktop::Look::anchor_node(&fx.look, w).expect("drawn");
            scene.world_bounds(node).expect("bounds")
        };
        for _ in 0..4 {
            frame(&mut fast, &mut full, &wm, now, &[]);
            now += 16;
        }
        let old = (drawn(&fast.0, &fast.1, a), drawn(&fast.0, &fast.1, b));

        // `b` (focused) grows; the engine holds `b` alone, and `a` waits with it as a tile of its
        // space. `c`, on another space, is not held.
        let _ = wm.run_commands("resize grow width 200 px");
        for _ in 0..6 {
            frame(&mut fast, &mut full, &wm, now, &[b]);
            now += 16;
            assert_eq!(drawn(&fast.0, &fast.1, a), old.0, "a keeps its rect");
            assert_eq!(drawn(&fast.0, &fast.1, b), old.1, "b keeps its rect");
        }
        assert!(!fast.0.look.settle.is_held(c));

        let damage = frame(&mut fast, &mut full, &wm, now, &[]);
        let new = (drawn(&fast.0, &fast.1, a), drawn(&fast.0, &fast.1, b));
        assert!(
            new.0.w < old.0.w - 100.0 && new.1.w > old.1.w + 100.0,
            "{old:?} -> {new:?}"
        );
        let covered = |r: Rect| {
            (0..5).all(|i| {
                (0..5).all(|j| {
                    let p = poise_math::Point::new(
                        r.x + 1.0 + (r.w - 2.0) * i as f32 / 4.0,
                        r.y + 1.0 + (r.h - 2.0) * j as f32 / 4.0,
                    );
                    damage.iter().any(|d| d.contains(p))
                })
            })
        };
        for r in [old.0, old.1, new.0, new.1] {
            assert!(covered(r), "the apply frame damages {r:?}: {damage:?}");
        }
    }

    /// A switcher fades workspace 1 out and workspace 2 in (Posture's Meta+Tab), as
    /// `poise-harness/tests/workspace_switch_visible.rs` does: the windows of a fading space are
    /// drawn or hidden as the space's fade, a spring in the scene, crosses zero, with nothing else
    /// changed. A pass that skips windows at rest must still see that.
    #[test]
    fn a_switcher_fade_draws_every_frame_as_a_full_pass_does() {
        let config = ReconcilerConfig::default();
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1920.0, 1080.0), 1.0);
        let mut fast = (LookRig::new(config.clone()), SceneGraph::new());
        let mut full = (LookRig::new(config), SceneGraph::new());
        let mut next_buffer = 1000u64;
        let mut now = 0u64;

        // Every client draws at the size it is told, a frame after it is told.
        let mut frame = |wm: &WmState, now: u64, next_buffer: &mut u64, commit: bool| {
            for (fx, scene, is_full) in [
                (&mut fast.0, &mut fast.1, false),
                (&mut full.0, &mut full.1, true),
            ] {
                if commit {
                    let windows: Vec<WindowId> = wm.window_to_node.keys().copied().collect();
                    for (i, w) in windows.into_iter().enumerate() {
                        let Some(sid) = fx.surface_for_window(w) else {
                            continue;
                        };
                        let content = fx.content_of(wm, w);
                        let buffer = BufferHandle {
                            id: *next_buffer + i as u64,
                            width: content.w.max(1.0) as u32,
                            height: content.h.max(1.0) as u32,
                            opaque: false,
                            generation: 1,
                        };
                        scene.surfaces.commit_buffer(sid, Some(buffer), vec![]);
                    }
                }
                if is_full {
                    fx.draw_full(wm, scene, now, 1.0 / 60.0);
                } else {
                    fx.draw(wm, scene, now, 1.0 / 60.0);
                }
            }
            if commit {
                *next_buffer += 100;
            }
            let (a, b) = (fast.1.collect_paint_order(), full.1.collect_paint_order());
            assert_eq!(a.len(), b.len(), "frame at {now} ms: node count");
            for (x, y) in a.iter().zip(b.iter()) {
                assert_eq!(x, y, "frame at {now} ms differs from a full pass");
            }
        };

        wm.open_window("term", "foot");
        let _ = wm.run_commands("workspace 2");
        wm.open_window("other", "foot");
        let _ = wm.run_commands("workspace 1");
        for step in 0..90 {
            frame(&wm, now, &mut next_buffer, step == 2);
            now += 16;
        }
        for cmd in [
            r#"workspace_transform "2" 0.8 0 1061 0"#,
            r#"workspace_transform "1" 0.8 1 0 0; workspace_transform "2" 0.8 0.85 1061 0"#,
            r#"workspace_transform "1" 0.8 0.85 -1061 0; workspace_transform "2" 0.8 1 0 0"#,
            r#"workspace_transform "1" 0.8 0 -1061 0; workspace 2; workspace_transform "2" 1 1 0 0"#,
            "workspace 1",
            "workspace 2",
        ] {
            let _ = wm.run_commands(cmd);
            for _ in 0..90 {
                frame(&wm, now, &mut next_buffer, false);
                now += 16;
            }
        }
    }

    #[test]
    fn window_group_wraps_all_visuals_and_idle_reconcile_preserves_paint_cache_and_zero_damage() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (w1, _) = wm.open_window("editor", "nvim");
        wm.annotate_window(
            w1,
            poise_wm::AgentAnnotation {
                status: Some("done".into()),
                badge: Some("OK".into()),
                ..poise_wm::AgentAnnotation::default()
            },
        );

        let mut scene = SceneGraph::new();
        let mut reconciler = LookRig::new(ReconcilerConfig {
            animate_layout: false,
            corner_radius: 12.0,
            ..ReconcilerConfig::default()
        });
        reconciler.reconcile(&wm, &mut scene, 0);

        let group_id = reconciler.group_node_for_window(w1).expect("WindowGroup");
        let group = scene.get(group_id).unwrap();
        assert!(matches!(group.kind, SceneNodeKind::Group { .. }));
        assert_eq!(group.parent, Some(scene.root));
        assert!(
            group.clip.is_some(),
            "WindowGroup must hold shared squircle clip"
        );

        // Every visual child of the window must be parented directly under its WindowGroup.
        for child_id in [
            reconciler.node_for_window(w1),
            reconciler.border_node_for_window(w1),
            reconciler.tag_node_for_window(w1),
        ] {
            let child_id = child_id.expect("drawn");
            assert_eq!(
                scene.get(child_id).unwrap().parent,
                Some(group_id),
                "window visual child must live inside unified WindowGroup"
            );
        }

        // Prime paint cache and clear initial damage.
        let _ = scene.collect_paint_order();
        scene.damage.clear();
        let rebuilds = scene.paint_order_cache_rebuilds();

        // Repeated idle reconciles must neither rebuild the paint cache nor emit damage.
        reconciler.reconcile(&wm, &mut scene, 16);
        reconciler.reconcile(&wm, &mut scene, 32);
        let _ = scene.collect_paint_order();
        assert_eq!(
            scene.paint_order_cache_rebuilds(),
            rebuilds,
            "idle reconciles must keep generation-cached paint list hot"
        );
        assert!(
            !scene.damage.is_dirty(),
            "idle reconciles must emit zero world-space diff damage"
        );
    }

    fn settle_rig() -> LookRig {
        LookRig::new(ReconcilerConfig {
            border_width: 4.0,
            settle_timeout_ms: crate::settle::SETTLE_TIMEOUT_MS,
            ..ReconcilerConfig::default()
        })
    }

    fn commit(scene: &mut SceneGraph, reconciler: &LookRig, window: WindowId, id: u64, w: u32) {
        let sid = reconciler.surface_for_window(window).unwrap();
        let buf = BufferHandle {
            id,
            width: w,
            height: 720,
            opaque: true,
            generation: 1,
        };
        scene.surfaces.commit_buffer(sid, Some(buf), vec![]);
    }

    fn group_of(scene: &SceneGraph, reconciler: &LookRig, window: WindowId) -> (bool, Rect) {
        let n = scene
            .get(reconciler.window_nodes[&window].group_node)
            .unwrap();
        (n.visible, n.local_rect)
    }

    /// Reconcile and step springs a frame at a time from `t`, `frames` times, checking every frame
    /// that where `new` and `old` overlap, `new` is below. Returns the time after.
    fn run_frames(
        scene: &mut SceneGraph,
        reconciler: &mut LookRig,
        wm: &WmState,
        (old, new): (WindowId, WindowId),
        mut t: u64,
        frames: usize,
    ) -> u64 {
        for _ in 0..frames {
            reconciler.reconcile(wm, scene, t);
            let (new_shown, new_rect) = group_of(scene, reconciler, new);
            let border_shown = scene
                .get(reconciler.border_node_for_window(new).unwrap())
                .is_some_and(|b| b.visible);
            let (_, old_rect) = group_of(scene, reconciler, old);
            let z = |w| {
                scene
                    .get(reconciler.window_nodes[&w].group_node)
                    .map(|n| n.z_index)
            };
            if old != new && new_shown && border_shown {
                assert!(
                    z(new) < z(old) || old_rect.intersection(new_rect).is_none_or(|i| i.w <= 1.0),
                    "t={t}: new ring at {new_rect:?} drawn over the old window at {old_rect:?}"
                );
            }
            scene.tick(1.0 / 60.0);
            t += 16;
        }
        t
    }

    #[test]
    fn a_new_window_holds_the_layout_until_it_commits_and_opens_below_the_old_one() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let mut scene = SceneGraph::new();
        let mut reconciler = settle_rig();
        let (w1, _) = wm.open_window("one", "app");
        reconciler.reconcile(&wm, &mut scene, 0);
        assert!(
            !group_of(&scene, &reconciler, w1).0,
            "no buffer yet: nothing drawn"
        );
        commit(&mut scene, &reconciler, w1, 1, 1280);
        let t = run_frames(&mut scene, &mut reconciler, &wm, (w1, w1), 16, 60);
        assert!(group_of(&scene, &reconciler, w1).0);

        let (w2, _) = wm.open_window("two", "app");
        let t = run_frames(&mut scene, &mut reconciler, &wm, (w1, w2), t, 5);
        let (shown, _) = group_of(&scene, &reconciler, w2);
        assert!(!shown, "the new window waits for its first buffer");
        assert!(
            group_of(&scene, &reconciler, w1)
                .1
                .approx_eq(Rect::new(0.0, 0.0, 1280.0, 720.0), 0.5),
            "the old window keeps its rect while the new one settles"
        );
        assert!(reconciler.is_settling());

        commit(&mut scene, &reconciler, w2, 2, 640);
        let z = |scene: &SceneGraph, reconciler: &LookRig, w: WindowId| {
            let group = reconciler.window_nodes[&w].group_node;
            scene.get(group).unwrap().z_index
        };
        let t = run_frames(&mut scene, &mut reconciler, &wm, (w1, w2), t, 1);
        assert!(
            group_of(&scene, &reconciler, w2).0 && reconciler.has_active_open_anim(w2),
            "it opens in the first frame that has its buffer"
        );
        assert!(!reconciler.settle.is_settling());
        let t = run_frames(&mut scene, &mut reconciler, &wm, (w1, w2), t, 1);
        assert!(
            group_of(&scene, &reconciler, w1).1.w < 1280.0,
            "the layout applies once the new window committed"
        );
        assert!(
            z(&scene, &reconciler, w2) < z(&scene, &reconciler, w1),
            "below the old window while that moves away"
        );
        let _ = run_frames(&mut scene, &mut reconciler, &wm, (w1, w2), t, 90);
        assert_eq!(
            z(&scene, &reconciler, w2),
            z(&scene, &reconciler, w1),
            "its normal height once the old window arrived"
        );
        assert!(!reconciler.settle.has_below());
    }

    /// A floating window that is hidden (the scratchpad) fades out with its ring, not without it.
    #[test]
    fn a_hidden_window_fades_out_with_its_ring() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let mut scene = SceneGraph::new();
        let mut reconciler = settle_rig();
        // A ring needs a choice of windows.
        let (tile, _) = wm.open_window("tile", "app");
        reconciler.reconcile(&wm, &mut scene, 0);
        commit(&mut scene, &reconciler, tile, 1, 1280);
        let (w, _) = wm.open_window("loose", "app");
        let (_, res) = wm.run_commands("floating enable");
        assert!(res.iter().all(Result::is_ok));
        reconciler.reconcile(&wm, &mut scene, 16);
        commit(&mut scene, &reconciler, w, 2, 640);
        let t = run_frames(&mut scene, &mut reconciler, &wm, (tile, tile), 32, 60);
        let border = reconciler.border_node_for_window(w).unwrap();
        let ring = scene.get(border).unwrap();
        assert!(ring.visible);
        let ring = ring.local_rect;

        let (_, res) = wm.run_commands("move scratchpad");
        assert!(res.iter().all(Result::is_ok));
        reconciler.reconcile(&wm, &mut scene, t);
        reconciler.reconcile(&wm, &mut scene, t + 60);
        let ghost = &reconciler.closing_windows[0];
        assert_eq!(ghost.source_window, Some(w));
        let group = scene.get(ghost.group_node).unwrap();
        assert!(group.opacity > 0.05 && group.opacity < 0.95);
        let shown = scene.collect_paint_order();
        let of_ghost = |outline: bool| {
            shown.iter().find(|n| {
                group.children.contains(&n.id)
                    && matches!(n.kind, SceneNodeKind::HaloOutline { .. }) == outline
                    && matches!(
                        n.kind,
                        SceneNodeKind::HaloOutline { .. } | SceneNodeKind::SurfaceInstance { .. }
                    )
            })
        };
        let (drawn, content) = (of_ghost(true).expect("a ring"), of_ghost(false).unwrap());
        assert_eq!(drawn.opacity, content.opacity);
        assert_eq!(drawn.local_rect, ring);
    }

    /// Another tab shows in one frame: nothing of the old one stays, and nothing fades.
    #[test]
    fn another_tab_shows_in_one_frame() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let mut scene = SceneGraph::new();
        let mut reconciler = settle_rig();
        let (w1, _) = wm.open_window("one", "app");
        let (_, res) = wm.run_commands("layout tabbed");
        assert!(res.iter().all(Result::is_ok));
        reconciler.reconcile(&wm, &mut scene, 0);
        commit(&mut scene, &reconciler, w1, 1, 1280);
        // Both have opened: the first time a window shows, it fades in.
        let t = run_frames(&mut scene, &mut reconciler, &wm, (w1, w1), 16, 60);
        let (w2, _) = wm.open_window("two", "app");
        reconciler.reconcile(&wm, &mut scene, t);
        commit(&mut scene, &reconciler, w2, 2, 1280);
        let t = run_frames(&mut scene, &mut reconciler, &wm, (w1, w2), t + 16, 60);
        assert!(group_of(&scene, &reconciler, w2).0);

        wm.apply(WmCommand::FocusWindow(w1));
        reconciler.reconcile(&wm, &mut scene, t);
        assert!(group_of(&scene, &reconciler, w1).0 && !group_of(&scene, &reconciler, w2).0);
        assert!(reconciler.closing_windows.is_empty());
        let group = reconciler.window_nodes[&w1].group_node;
        assert_eq!(scene.get(group).unwrap().opacity, 1.0);
    }

    #[test]
    fn a_new_window_that_never_commits_applies_the_layout_after_the_timeout() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let mut scene = SceneGraph::new();
        let mut reconciler = settle_rig();
        let (w1, _) = wm.open_window("one", "app");
        reconciler.reconcile(&wm, &mut scene, 0);
        commit(&mut scene, &reconciler, w1, 1, 1280);
        let t = run_frames(&mut scene, &mut reconciler, &wm, (w1, w1), 16, 60);

        let (w2, _) = wm.open_window("two", "app");
        let start = t;
        let t = run_frames(&mut scene, &mut reconciler, &wm, (w1, w2), t, 10);
        assert!(t - start < crate::settle::SETTLE_TIMEOUT_MS);
        assert!(!group_of(&scene, &reconciler, w2).0);
        assert!(group_of(&scene, &reconciler, w1).1.w > 1279.0);
        let _ = run_frames(&mut scene, &mut reconciler, &wm, (w1, w2), t, 80);
        assert!(
            group_of(&scene, &reconciler, w1)
                .1
                .approx_eq(Rect::new(0.0, 0.0, 640.0, 720.0), 0.5),
            "the layout applied after the timeout"
        );
        assert!(group_of(&scene, &reconciler, w2).0, "its frame shows");
        assert!(!reconciler.is_settling());
    }

    #[test]
    fn a_window_that_opens_on_a_hidden_space_stops_settling() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let mut scene = SceneGraph::new();
        let mut reconciler = settle_rig();
        let (w1, _) = wm.open_window("one", "app");
        reconciler.reconcile(&wm, &mut scene, 0);
        commit(&mut scene, &reconciler, w1, 1, 1280);
        wm.apply(WmCommand::FocusWorkspace("2".into()));
        let (w2, _) = wm.open_window("two", "app");
        wm.apply(WmCommand::FocusWorkspace("1".into()));
        let t = run_frames(&mut scene, &mut reconciler, &wm, (w1, w2), 16, 5);
        assert!(reconciler.is_settling(), "waits for its buffer first");
        commit(&mut scene, &reconciler, w2, 2, 1280);
        let _ = run_frames(&mut scene, &mut reconciler, &wm, (w1, w2), t, 2);
        assert!(
            !reconciler.is_settling(),
            "a committed window on a hidden space must not keep the loop awake"
        );
    }

    #[test]
    fn without_a_settle_timeout_new_windows_draw_at_once() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let mut scene = SceneGraph::new();
        let mut reconciler = LookRig::new(ReconcilerConfig::default());
        let (w1, _) = wm.open_window("one", "app");
        reconciler.reconcile(&wm, &mut scene, 0);
        assert!(group_of(&scene, &reconciler, w1).0);
        assert!(!reconciler.is_settling());
    }

    /// A drag step that writes one window alone leaves the scene as a full pass does, node for
    /// node, also with a tag on the window.
    #[test]
    fn moving_the_held_window_alone_draws_what_a_full_pass_draws() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let mut windows = Vec::new();
        for _ in 0..3 {
            let (w, _) = wm.open_window("w", "app");
            wm.run_commands("floating enable");
            windows.push(w);
        }
        let held = windows[2];
        wm.annotate_window(
            held,
            AgentAnnotation {
                badge: Some("AI".into()),
                status: Some("done".into()),
                owner: Some("claude".into()),
                ..AgentAnnotation::default()
            },
        );
        let config = ReconcilerConfig {
            border_width: 3.0,
            corner_radius: 10.0,
            edge: EdgeStyle {
                shadows: true,
                ..EdgeStyle::default()
            },
            ..ReconcilerConfig::default()
        };
        let (mut cheap, mut full) = (LookRig::new(config.clone()), LookRig::new(config));
        let (mut scene, mut whole) = (SceneGraph::new(), SceneGraph::new());
        let mut now = 0;
        let mut both = |wm: &WmState, cheap: &mut LookRig, scene: &mut SceneGraph, frames: u32| {
            for _ in 0..frames {
                now += 16;
                cheap.draw(wm, scene, now, 1.0 / 60.0);
                full.draw_full(wm, &mut whole, now, 1.0 / 60.0);
            }
            let rects = |look: &SceneReconciler, scene: &SceneGraph| {
                let mut all = Vec::new();
                for nodes in look.window_nodes.values() {
                    let mut stack = vec![nodes.group_node];
                    while let Some(id) = stack.pop() {
                        let n = scene.get(id).expect("node");
                        all.push((n.local_rect, n.visible, n.z_index, n.anim_rect.is_some()));
                        stack.extend(n.children.iter().copied());
                    }
                }
                all
            };
            assert_eq!(rects(cheap, scene), rects(&full, &whole));
        };
        // Everything opened, and at rest.
        both(&wm, &mut cheap, &mut scene, 120);

        let start = wm.begin_floating_drag(held).expect("floats");
        let at = |x: f32, y: f32| Rect::new(start.x + x, start.y + y, start.w, start.h);
        wm.update_floating_drag(held, at(1.0, 0.0));
        // The window is lifted at first, which takes full passes.
        both(&wm, &mut cheap, &mut scene, 30);
        for step in 1_u8..30 {
            let from = cheap.cache.builds();
            // Two motions before the frame count as one move.
            wm.update_floating_drag(held, at(f32::from(step) * 3.0, 0.0));
            wm.update_floating_drag(held, at(f32::from(step) * 5.0, f32::from(step) * 2.0));
            let _ = scene.commit_damage_diff();
            let patches = scene.paint_order_patches();
            assert!(
                cheap.move_held(&wm, &mut scene, from, u64::from(step)),
                "step {step} moves one window"
            );
            // The paint order follows by a patch where the window's nodes are, not a walk.
            let _ = scene.commit_damage_diff();
            assert_eq!(
                scene.paint_order_patches(),
                patches + 1,
                "step {step} patches the paint order"
            );
            both(&wm, &mut cheap, &mut scene, 1);
        }

        // A new size, and another build than the one drawn, need the full pass.
        let from = cheap.cache.builds();
        assert!(!cheap.move_held(&wm, &mut scene, from, 0), "nothing moved");
        wm.update_floating_drag(held, at(200.0, 60.0));
        assert!(!cheap.move_held(&wm, &mut scene, from - 1, 0), "not drawn");
        let grown = Rect::new(start.x, start.y, start.w + 40.0, start.h);
        wm.update_floating_drag(held, grown);
        assert!(!cheap.move_held(&wm, &mut scene, from, 0), "a resize");
        both(&wm, &mut cheap, &mut scene, 60);
    }

    /// The kept surface facts are what the surfaces say, after any change in any order: buffers
    /// that come and go, subsurfaces, windows bound to other surfaces.
    #[test]
    fn kept_surface_facts_follow_every_surface_change() {
        let mut state = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = move |n: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % n
        };
        let mut look = SceneReconciler::new(ReconcilerConfig::default());
        let mut scene = SceneGraph::new();
        let surfaces: Vec<SurfaceId> = (0..8).map(|_| scene.surfaces.create_surface()).collect();
        let mut buffer = 0;
        let mut kept = 0;
        for step in 0..2000 {
            let sid = surfaces[next(8) as usize];
            match next(7) {
                0 => look.bind_surface(WindowId(next(5)), sid),
                1 => look.unbind_surface(WindowId(next(5))),
                2 | 3 => {
                    buffer += 1;
                    scene.surfaces.commit_buffer(
                        sid,
                        Some(poise_scene::BufferHandle {
                            id: buffer,
                            width: 10,
                            height: 10,
                            opaque: true,
                            generation: 1,
                        }),
                        vec![],
                    );
                }
                4 => scene.surfaces.clear_buffers(sid),
                5 => {
                    let child = surfaces[next(8) as usize];
                    let children = if next(2) == 0 { vec![] } else { vec![child] };
                    scene.surfaces.set_subsurfaces(sid, children);
                }
                // Nothing changes: the kept value answers.
                _ => kept += 1,
            }
            assert_eq!(
                look.surface_facts(&scene),
                look.surface_facts_anew(&scene),
                "step {step}"
            );
            // Asked twice, as the engine does.
            assert_eq!(look.surface_facts(&scene), look.surface_facts_anew(&scene));
        }
        assert!(kept > 100);
    }

    /// Two tiles beside each other, drawn and at rest.
    fn two_tiles(engine: Option<&str>) -> (WmState, WindowId, WindowId, LookRig, SceneGraph, u64) {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        if let Some(engine) = engine {
            wm.run_commands(&format!("poise_engine {engine}"));
        }
        let (w1, _) = wm.open_window("one", "app");
        let (w2, _) = wm.open_window("two", "app");
        let mut fx = LookRig::new(ReconcilerConfig {
            corner_radius: 10.0,
            ..ReconcilerConfig::default()
        });
        let mut scene = SceneGraph::new();
        let mut now = 0;
        for _ in 0..200 {
            now += 8;
            fx.draw(&wm, &mut scene, now, 0.008);
        }
        (wm, w1, w2, fx, scene, now)
    }

    /// Where the window is drawn on screen.
    fn drawn(fx: &LookRig, scene: &SceneGraph, window: WindowId) -> Rect {
        let group = fx.look.group_node_for_window(window).expect("group");
        scene.world_bounds(group).expect("bounds")
    }

    /// The point of the window that the pointer has it by is under the pointer in every frame,
    /// while the copy gets small around it; and when it is let go or given back, on a strip as
    /// anywhere, no frame shows it jump.
    #[test]
    fn a_carried_tile_is_under_the_pointer_and_goes_on_from_there() {
        for engine in [None, Some("scrolling")] {
            for drop in [true, false] {
                let (mut wm, w1, w2, mut fx, mut scene, mut now) = two_tiles(engine);
                let start = drawn(&fx, &scene, w2);
                // A quarter into the window.
                let from = Point::new(start.x + start.w / 4.0, start.y + start.h / 4.0);
                assert!(wm.begin_tiled_drag(w2, from), "{engine:?}");
                let goal = drawn(&fx, &scene, w1).center();
                let mut last = start;
                for step in 0..=60_u8 {
                    let t = f32::from(step) / 60.0;
                    let at = Point::new(
                        (from.x + (goal.x - from.x) * t).round(),
                        (from.y + (goal.y - from.y) * t).round(),
                    );
                    wm.carry_tile(at);
                    now += 8;
                    fx.draw(&wm, &mut scene, now, 0.008);
                    last = drawn(&fx, &scene, w2);
                    let held = Point::new(last.x + last.w / 4.0, last.y + last.h / 4.0);
                    assert!(
                        (held.x - at.x).abs() < 0.6 && (held.y - at.y).abs() < 0.6,
                        "{engine:?} step {step}: {held:?} for {at:?}"
                    );
                }
                assert!((last.w / start.w - 0.55).abs() < 0.03, "a small copy");
                assert_eq!(
                    drawn(&fx, &scene, w1).size(),
                    start.size(),
                    "the other stays"
                );

                if drop {
                    assert!(!wm.end_tiled_drag().is_empty(), "it lands");
                } else {
                    wm.cancel_tiled_drag();
                }
                // The engine waits for the clients for some frames.
                fx.held = if drop {
                    BTreeSet::from([w1, w2])
                } else {
                    BTreeSet::new()
                };
                let mut before = last;
                for frame in 0..400 {
                    if frame == 4 {
                        fx.held.clear();
                    }
                    now += 8;
                    fx.draw(&wm, &mut scene, now, 0.008);
                    let is = drawn(&fx, &scene, w2);
                    let (a, b) = (before.center(), is.center());
                    let step = (a.x - b.x).hypot(a.y - b.y);
                    assert!(
                        step < 90.0,
                        "{engine:?} {drop} frame {frame}: jumped {step}"
                    );
                    before = is;
                }
                let rest = if drop { fx.content_of(&wm, w2) } else { start };
                let (a, b) = (before.center(), rest.center());
                let scroll = engine.is_some() && drop;
                assert!(scroll || (a.x - b.x).abs() < 1.0, "{before:?} {rest:?}");
                let nodes = fx.look.window_nodes[&w2];
                assert!(nodes.view_node.is_none() && !nodes.carried, "at rest again");
                assert!(!fx.look.edge.running() && !scene.has_active_animations());
                assert_eq!(fx.look.edge.preview_groups().count(), 0);
            }
        }
    }

    /// A step of the drag writes the view of the copy alone, and that is what a full pass draws.
    /// Held still, nothing runs.
    #[test]
    fn a_step_with_a_carried_tile_draws_what_a_full_pass_draws() {
        let (mut wm, w1, w2, mut cheap, mut scene, mut now) = two_tiles(None);
        let (_, _, _, mut full, mut whole, _) = two_tiles(None);
        let from = drawn(&cheap, &scene, w2).center();
        assert!(wm.begin_tiled_drag(w2, from));
        let on = drawn(&cheap, &scene, w1).center();
        wm.carry_tile(on);
        let bounds = |look: &SceneReconciler, scene: &SceneGraph| {
            let nodes = look.window_nodes[&w2];
            [nodes.group_node, nodes.surface_node, nodes.shadow_node]
                .map(|id| scene.world_bounds(id).expect("bounds"))
        };
        for _ in 0..200 {
            now += 8;
            cheap.draw(&wm, &mut scene, now, 0.008);
            full.draw_full(&wm, &mut whole, now, 0.008);
        }
        assert!(!cheap.look.edge.running() && !scene.has_active_animations());
        for step in 1..30_u8 {
            let from = cheap.cache.builds();
            wm.carry_tile(Point::new(on.x + f32::from(step), on.y));
            now += 8;
            assert!(cheap.move_held(&wm, &mut scene, from, now), "step {step}");
            cheap.draw(&wm, &mut scene, now, 0.008);
            full.draw_full(&wm, &mut whole, now, 0.008);
            assert_eq!(bounds(&cheap.look, &scene), bounds(&full.look, &whole));
        }
        // Another target needs the preview drawn as well.
        let from = cheap.cache.builds();
        wm.carry_tile(Point::new(3.0, on.y));
        assert!(!cheap.move_held(&wm, &mut scene, from, now));
    }

    /// The desktop turns light while a tile is carried: the copy, its place and where it would
    /// land fade like the rest, on a window as on a strip of tabs, also while the pointer moves,
    /// and end as if the desktop had been light all along.
    #[test]
    fn a_tile_carried_through_a_change_of_colours_takes_the_new_ones() {
        let light = {
            let mut titles = TitleBars::default();
            titles.focused.child_border = Srgba::new(0.1, 0.3, 0.2, 1.0);
            titles.unfocused.child_border = Srgba::new(0.9, 0.9, 0.9, 1.0);
            titles
        };
        let kinds = |scene: &SceneGraph, from: SceneNodeId| {
            let (mut found, mut next) = (Vec::new(), vec![from]);
            while let Some(id) = next.pop() {
                let node = scene.get(id).expect("node");
                next.extend(node.children.iter().copied());
                found.push(node.kind.clone());
            }
            found
        };
        let parts = |rig: &LookRig, scene: &SceneGraph, window: WindowId| {
            let copy = rig.look.window_nodes[&window].group_node;
            let previews = rig.look.edge.preview_groups();
            let groups = previews.chain([copy]);
            groups.map(|id| kinds(scene, id)).collect::<Vec<_>>()
        };
        // On the window at the left, and on the strip of tabs at the right.
        for (at, target, drawn) in [
            (Point::new(320.0, 360.0), PreviewKind::Drop, 3),
            // Its title there as well.
            (Point::new(700.0, 10.0), PreviewKind::DropTitle, 4),
        ] {
            let mut wm = WmState::new();
            wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
            wm.open_window("left", "app");
            wm.open_window("tab", "app");
            wm.run_commands("splith; layout tabbed");
            let (carried, _) = wm.open_window("carried", "app");
            let rig = |titles: TitleBars| {
                LookRig::new(ReconcilerConfig {
                    corner_radius: 10.0,
                    titles: Some(titles),
                    ..ReconcilerConfig::default()
                })
            };
            let (mut fx, mut scene) = (rig(TitleBars::default()), SceneGraph::new());
            let (mut other, mut whole) = (rig(light), SceneGraph::new());
            let mut now = 0;
            fx.draw(&wm, &mut scene, now, 0.008);
            other.draw(&wm, &mut whole, now, 0.008);
            assert!(wm.begin_tiled_drag(carried, Point::new(960.0, 400.0)));
            wm.carry_tile(at);
            for _ in 0..200 {
                now += 8;
                fx.draw(&wm, &mut scene, now, 0.008);
                other.draw(&wm, &mut whole, now, 0.008);
            }
            let (dark, wanted) = (parts(&fx, &scene, carried), parts(&other, &whole, carried));
            assert_eq!(
                dark.len(),
                drawn,
                "{target:?}: a well, a target and the copy"
            );
            fx.look.config.titles = Some(light);
            for step in 0..100_u8 {
                let from = fx.cache.builds();
                now += 8;
                if step % 2 == 1 {
                    wm.carry_tile(Point::new(at.x + f32::from(step % 3), at.y));
                    fx.move_held(&wm, &mut scene, from, now);
                }
                fx.draw(&wm, &mut scene, now, 0.008);
                if step == 25 {
                    let half = parts(&fx, &scene, carried);
                    for (i, half) in half.iter().enumerate() {
                        assert_ne!(half, &dark[i], "{target:?} {i} has not begun");
                        assert_ne!(half, &wanted[i], "{target:?} {i} does not fade");
                    }
                }
            }
            assert_eq!(parts(&fx, &scene, carried), wanted, "{target:?}");
            assert!(!fx.look.edge.running() && !scene.has_active_animations());
        }
    }

    /// The copy is above the preview, that is above the tiles, and the well is below them.
    #[test]
    fn the_preview_of_a_drop_is_below_the_copy_and_the_well_below_the_tiles() {
        let (mut wm, w1, w2, mut fx, mut scene, mut now) = two_tiles(None);
        assert!(wm.begin_tiled_drag(w2, drawn(&fx, &scene, w2).center()));
        wm.carry_tile(drawn(&fx, &scene, w1).center());
        for _ in 0..200 {
            now += 8;
            fx.draw(&wm, &mut scene, now, 0.008);
        }
        let z = |id| scene.get(id).expect("node").z_index;
        let copy = z(fx.look.window_nodes[&w2].view_node.expect("carried"));
        let tile = z(fx.look.window_nodes[&w1].group_node);
        let previews: Vec<_> = fx.look.edge.preview_groups().collect();
        let [well, drop] = previews[..] else {
            panic!("a well and a target: {previews:?}")
        };
        assert!(z(well) < tile && tile < z(drop) && z(drop) < copy);
        let rect = |id| scene.get(id).expect("node").local_rect;
        assert_eq!(rect(well), drawn_rest(&wm, w2));
        assert_eq!(
            rect(drop),
            wm.tiled_drag()
                .and_then(|d| d.landing())
                .expect("lands")
                .1
                .rect
        );
    }

    fn drawn_rest(wm: &WmState, window: WindowId) -> Rect {
        wm.window_rect(window).expect("rect")
    }
}
