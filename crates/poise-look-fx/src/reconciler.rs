use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use poise_desktop::{
    Desktop, FrameKind, FrameMetrics, GroupId, GroupInsets, GroupKind, Insets, Item, ItemKey,
    LookMetrics, Motion, Placement, PreviewKind, Shown, SpaceId, StyleOverrides, View,
};
use poise_math::{LinearRgba, Mat4, Oklch, Rect, SpringConfig, SpringRect, Squircle};
use poise_scene::{
    BufferHandle, CrossfadeParams, HitTag, NodeView, OverlayState, ResizeSnapshot, SceneGraph,
    SceneNodeId, SceneNodeKind, SurfaceId, TextFont, Transition,
};
use poise_shell::{Edges, World};
use poise_types::{
    FontDescription, FontFamily, GlassSurfaceKind, LayerEffects, OutputId, TextMeasure, TitleBars,
    TitleClass, WindowBlur, WindowId, WindowShadow,
};

use crate::cover::{self, Covers, DrawnPlace, Dress};
use crate::edge::{self, EdgeState, EdgeStyle, Place};
use crate::overlays::OverlayNodes;
use crate::settle::Settle;

/// Height of the titles of tabs and stacks, as long as the config does not say otherwise.
pub const DEFAULT_TAB_BAR_HEIGHT: f32 = 26.0;

/// Visual tuning for `SceneReconciler`.
#[derive(Debug, Clone)]
pub struct ReconcilerConfig {
    pub spring: SpringConfig,
    pub border_width: f32,
    /// Height of one row of titles in a tabbed or stacked group. Layout reads it through
    /// [`ReconcilerConfig::metrics`].
    pub tab_bar_height: f32,
    pub corner_radius: f32,
    /// Superellipse exponent of window corners (`2.0` is a circular arc, as in SwayFX).
    pub corner_exponent: f32,
    pub focused_border: Oklch,
    pub unfocused_border: Oklch,
    pub blur: WindowBlur,
    pub shadow: WindowShadow,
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
    /// Draw titles and window borders as sway does, with these colours and paddings. `None`
    /// keeps the look's own tabs.
    pub titles: Option<TitleBars>,
    /// The configured font of titles (sway's `font`). Its size and its height, as `text_measure`
    /// gives it, make the height of sway title bars.
    pub font: Option<FontDescription>,
    /// How the renderer measures text. Without it, sway title bars keep `tab_bar_height`.
    pub text_measure: Option<Arc<dyn TextMeasure>>,
    /// Draw as the look "Edge, lift, glass" does ([`crate::edge`]).
    pub edge: Option<EdgeStyle>,
}

/// Every field counts, so that a change of the config always draws anew; the measure counts by
/// identity, as it has no value to compare. A new field fails to compile here until it is added.
impl PartialEq for ReconcilerConfig {
    fn eq(&self, other: &Self) -> bool {
        let Self {
            spring,
            border_width,
            tab_bar_height,
            corner_radius,
            corner_exponent,
            focused_border,
            unfocused_border,
            blur,
            shadow,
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
            && *tab_bar_height == other.tab_bar_height
            && *corner_radius == other.corner_radius
            && *corner_exponent == other.corner_exponent
            && *focused_border == other.focused_border
            && *unfocused_border == other.unfocused_border
            && *blur == other.blur
            && *shadow == other.shadow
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
            tab_bar_height: DEFAULT_TAB_BAR_HEIGHT,
            corner_radius: 0.0,
            corner_exponent: Squircle::smooth(0.0).exponent,
            focused_border: Oklch::new(0.74, 0.14, 235.0, 1.0),
            unfocused_border: Oklch::new(0.36, 0.02, 240.0, 1.0),
            blur: WindowBlur::default(),
            shadow: WindowShadow::default(),
            background_color: LinearRgba::new(0.025, 0.03, 0.045, 1.0),
            animate_layout: true,
            animation_duration_ms: 250.0,
            open_scale: 0.92,
            settle_timeout_ms: 0,
            titles: None,
            font: None,
            text_measure: None,
            edge: None,
        }
    }
}

impl ReconcilerConfig {
    pub(crate) fn window_corner(&self, radius: f32) -> Squircle {
        Squircle::new(radius, self.corner_exponent)
    }

    /// The size in pixels titles are drawn at, in sway's title bars.
    #[must_use]
    pub fn title_font_px(&self) -> f32 {
        self.font
            .as_ref()
            .and_then(FontDescription::size_px)
            .unwrap_or(SWAY_DEFAULT_FONT_PX)
    }

    /// The font of titles in sway's title bars: the configured one, else sway's `monospace`.
    #[must_use]
    pub fn title_font(&self) -> TextFont {
        TextFont {
            family: if self.font.is_some() {
                FontFamily::Configured
            } else {
                FontFamily::Monospace
            },
            ..TextFont::default()
        }
    }

    /// Height of one row of titles. Sway's bars are the font's height and twice the vertical
    /// padding (`container_titlebar_height`); the look's own tabs are `tab_bar_height`, or higher
    /// for a configured font that needs it.
    #[must_use]
    pub fn title_bar_height(&self) -> f32 {
        if let Some(style) = &self.edge {
            return edge::row_height(self, style);
        }
        match (&self.titles, &self.text_measure) {
            (Some(titles), Some(measure)) => {
                let font_height = measure.line_height(&self.title_font(), self.title_font_px());
                titles.bar_height(font_height)
            }
            // The look's own tabs grow when a configured font would not fit with sway's
            // default padding.
            (None, Some(measure)) if self.font.is_some() => {
                let font_height = measure.line_height(&self.title_font(), self.title_font_px());
                self.tab_bar_height
                    .max(TitleBars::default().bar_height(font_height))
            }
            _ => self.tab_bar_height,
        }
    }

    /// What decides [`Self::metrics`]: when it is the same, so are they.
    fn metrics_key(&self) -> MetricsKey {
        MetricsKey {
            border_width: self.border_width,
            tab_bar_height: self.tab_bar_height,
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
            per_slot: self.title_bar_height(),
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
    tab_bar_height: f32,
    titles: Option<TitleBars>,
    font: Option<FontDescription>,
    edge: Option<EdgeStyle>,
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
    halo_node: Option<SceneNodeId>,
    rim_node: Option<SceneNodeId>,
    badge_glass_node: Option<SceneNodeId>,
    badge_rim_node: Option<SceneNodeId>,
    badge_dot_node: Option<SceneNodeId>,
    badge_bar_node: Option<SceneNodeId>,
    pulse_node: Option<SceneNodeId>,
    /// Between the space and the window group while `Placement.view` shows the window moved or
    /// scaled: `move_view` runs on it, so the open scale on the group composes with it.
    view_node: Option<SceneNodeId>,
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
        if let Some(view) = self.view_node.take() {
            let parent = scene.get(view).and_then(|n| n.parent).unwrap_or(scene.root);
            scene.reparent(self.group_node, parent);
            scene.remove_node(view);
        }
    }
}

/// A preview the look draws, and whether it is going away.
#[derive(Debug, Clone, Copy)]
struct PreviewNode {
    node: SceneNodeId,
    leaving: bool,
}

/// What the look drew of one space last time.
#[derive(Debug, Clone, Copy)]
struct SpaceSeen {
    /// On screen, or about to be.
    visible: bool,
}

/// The title bars as last drawn, with the hovered slot and the colours they were drawn with.
type LastBars = (Vec<BarDraw>, Option<(GroupId, ItemKey)>, BarStyle);

/// What title bars are drawn with, beside their content.
#[derive(Debug, Clone, PartialEq)]
struct BarStyle {
    focused: Oklch,
    unfocused: Oklch,
    corner_radius: f32,
    titles: Option<TitleBars>,
    font_px: f32,
}

/// One title bar as drawn, to know when it has to be drawn anew.
#[derive(Debug, Clone, PartialEq)]
struct BarDraw {
    group: GroupId,
    parent: SceneNodeId,
    z: i32,
    /// How much of it shows, below something fullscreen that comes.
    shows: f32,
    rect: Rect,
    slots: Vec<SlotDraw>,
}

#[derive(Debug, Clone, PartialEq)]
struct SlotDraw {
    item: ItemKey,
    window: Option<WindowId>,
    rect: Rect,
    label: String,
    active: bool,
    focused: bool,
    urgent: bool,
    dot: Option<Oklch>,
}

/// Bands of heights at the root, low to high. Each item takes [`Z_STEP`] of them, so that the
/// track, slots, indicators and labels of a title bar stay between it and the next item.
const Z_TILES: (i32, i32) = (10, 249);
/// Above the veil of a spotlight (250), below its rims and the callouts (from 390).
const Z_RAISED: (i32, i32) = (270, 389);
/// Fullscreen and what is above it, below the `top` layer (600).
const Z_FULLSCREEN: (i32, i32) = (500, 599);
const Z_STEP: i32 = 4;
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
    ease: fn(f32) -> f32,
}

/// Fast at first, then slower: how windows open and close in the SwayFX look.
fn ease_out_cubic(t: f32) -> f32 {
    1.0 - (1.0 - t).powi(3)
}

impl OpenAnim {
    fn eval(self, now_ms: u64) -> (f32, f32, bool) {
        let t = ((now_ms.saturating_sub(self.started_ms) as f32) / self.duration_ms.max(1.0))
            .clamp(0.0, 1.0);
        let eased = (self.ease)(t);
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

/// Draws a [`Desktop`] into `poise-scene`: frames, borders, shadows, blur, titles, halos, badges,
/// pulses, the spotlight, callouts and the walkthrough HUD, and how all of them move.
#[derive(Debug, Clone)]
pub struct SceneReconciler {
    pub config: ReconcilerConfig,
    background_node: Option<SceneNodeId>,
    window_nodes: BTreeMap<WindowId, WindowNodes>,
    window_surfaces: BTreeMap<WindowId, SurfaceId>,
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
    /// `Desktop.previews` as drawn, by space and kind.
    previews: Vec<((Option<SpaceId>, PreviewKind), PreviewNode)>,
    /// Height of each item of the desktop drawn last, in its order. Kept to reuse the memory.
    pub(crate) heights: Vec<i32>,
    /// What the look "Edge, lift, glass" drew.
    pub(crate) edge: EdgeState,
    /// Windows that become fullscreen, or stop being it.
    pub(crate) covers: Covers,
    metrics: (MetricsKey, LookMetrics),
    output_metrics: BTreeMap<OutputId, LookMetrics>,
    overlays: OverlayState,
    overlay_nodes: OverlayNodes,
    tab_bar_nodes: Vec<SceneNodeId>,
    hovered_tab: Option<(GroupId, ItemKey)>,
    last_bars: Option<LastBars>,
    last_tab_glass: Option<LayerEffects>,
    /// Bumped by every change of the look's own state made from outside (hover, overlays,
    /// surfaces bound), so [`Self::reconcile_if_changed`] sees it.
    revision: u64,
    /// What `reconcile` read the last time it ran.
    last_inputs: Option<LastInputs>,
    /// New windows not drawn yet, and the windows that keep their old rect meanwhile.
    settle: Settle,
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
            window_visuals: BTreeMap::new(),
            open_anims: BTreeMap::new(),
            resize_crossfades: BTreeMap::new(),
            closing_windows: Vec::new(),
            space_groups: BTreeMap::new(),
            space_clips: BTreeMap::new(),
            spaces_seen: BTreeMap::new(),
            previews: Vec::new(),
            heights: Vec::new(),
            edge: EdgeState::default(),
            covers: Covers::default(),
            metrics,
            output_metrics: BTreeMap::new(),
            overlays: OverlayState::default(),
            overlay_nodes: OverlayNodes::default(),
            tab_bar_nodes: Vec::new(),
            hovered_tab: None,
            last_bars: None,
            last_tab_glass: None,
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

    /// Return all scene node IDs currently projected for `Tabbed` / `Stacked` header bars.
    #[must_use]
    pub fn tab_bar_node_ids(&self) -> &[SceneNodeId] {
        &self.tab_bar_nodes
    }

    #[must_use]
    pub fn overlays(&self) -> &OverlayState {
        &self.overlays
    }

    pub fn overlays_mut(&mut self) -> &mut OverlayState {
        self.revision += 1;
        &mut self.overlays
    }

    /// Return all scene node IDs currently projected for Spotlight Focus Dimming.
    #[must_use]
    pub fn spotlight_node_ids(&self) -> &[SceneNodeId] {
        self.overlay_nodes.spotlight()
    }

    /// Return scene node IDs currently projected for a specific [`SpatialCallout`] `id`.
    ///
    /// [`SpatialCallout`]: poise_scene::SpatialCallout
    #[must_use]
    pub fn callout_node_ids(&self, id: &str) -> Option<&[SceneNodeId]> {
        self.overlay_nodes.callout(id)
    }

    /// Return all scene node IDs currently projected for the active walkthrough HUD bar.
    #[must_use]
    pub fn walkthrough_node_ids(&self) -> &[SceneNodeId] {
        self.overlay_nodes.walkthrough()
    }

    /// Total number of projected overlay scene nodes (spotlight + callouts + walkthrough HUD).
    #[must_use]
    pub fn projected_overlay_node_count(&self) -> usize {
        self.overlay_nodes.count()
    }

    pub fn bind_surface(&mut self, window: WindowId, surface: SurfaceId) {
        self.window_surfaces.insert(window, surface);
        self.revision += 1;
    }

    pub fn unbind_surface(&mut self, window: WindowId) {
        self.window_surfaces.remove(&window);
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

    #[must_use]
    pub fn halo_node_for_window(&self, window: WindowId) -> Option<SceneNodeId> {
        self.window_nodes.get(&window).and_then(|n| n.halo_node)
    }

    #[must_use]
    pub fn badge_node_for_window(&self, window: WindowId) -> Option<SceneNodeId> {
        self.window_nodes
            .get(&window)
            .and_then(|n| n.badge_glass_node)
    }

    #[must_use]
    pub fn pulse_node_for_window(&self, window: WindowId) -> Option<SceneNodeId> {
        self.window_nodes.get(&window).and_then(|n| n.pulse_node)
    }

    /// The group node that the windows of `space` are in while it shows moved.
    #[must_use]
    pub fn space_group(&self, space: SpaceId) -> Option<SceneNodeId> {
        self.space_groups.get(&space).copied()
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

    /// Whether a timed effect of the look still runs: an open, close or resize animation, or a
    /// callout that animates or expires (a still spotlight is not one). The loop keeps drawing
    /// while it does (step 7a); a settling window is [`Self::is_settling`]. Springs of nodes and
    /// views are the scene's (`SceneGraph::has_active_animations`).
    #[must_use]
    pub fn has_running_effects(&self, now_ms: u64) -> bool {
        !self.open_anims.is_empty()
            || !self.closing_windows.is_empty()
            || !self.resize_crossfades.is_empty()
            || self.edge.running()
            || self.covers.running()
            || self.overlays.has_animated_or_expiring_callouts(now_ms)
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

    /// Whether something the look started still runs: an open, close or resize animation, or an
    /// animated callout or one waiting to expire on a window that is on screen. Springs of nodes
    /// and views are the scene's (`SceneGraph::has_active_animations`).
    #[must_use]
    pub fn has_active_visual_effects(&self, desktop: &Desktop, now_ms: u64) -> bool {
        if !self.open_anims.is_empty()
            || self.settle.is_settling()
            || self.settle.has_below()
            || !self.closing_windows.is_empty()
            || !self.resize_crossfades.is_empty()
            || self.edge.running()
            || self.covers.running()
        {
            return true;
        }
        self.overlays.callouts.iter().any(|c| {
            !c.is_expired(now_ms)
                && (c.kind.is_animated() || c.expires_at_ms.is_some())
                && desktop
                    .placement(c.window_id)
                    .is_some_and(|p| desktop.is_visible(&Item::Window(p.clone())))
        })
    }

    /// Whether a pass with only the clock moved would write nothing new for `window`: it was drawn
    /// before, and no open or show animation, crossfade, WM view or hiding ghost of it runs on
    /// time, and it is not waiting to be revealed or to take its normal height. Its springs run in the scene on their own.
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
        if !self.config.animate_layout {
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

    /// Draw `Desktop.previews`: a translucent accent rect with the window corners, above the items
    /// of its space, fading in and out.
    fn reconcile_previews(&mut self, desktop: &Desktop, scene: &mut SceneGraph, now_ms: u64) {
        let fade = Transition::Spring(SpringConfig::critically_damped(
            (self.config.spring.stiffness * 2.0).max(1.0),
        ));
        let mut color = self.config.focused_border;
        color.alpha = 0.28;
        let color = color.to_linear_rgba();
        let clip = (self.config.corner_radius > 0.0)
            .then(|| self.config.window_corner(self.config.corner_radius));
        for (_, drawn) in &mut self.previews {
            drawn.leaving = true;
        }
        for preview in &desktop.previews {
            let key = (preview.space, preview.kind);
            let parent = preview
                .space
                .and_then(|s| self.space_groups.get(&s).copied())
                .unwrap_or(scene.root);
            // Above every item of its space.
            let z = desktop
                .items
                .iter()
                .enumerate()
                .filter(|(_, i)| i.space() == preview.space)
                .map(|(index, _)| self.heights[index])
                .max()
                .unwrap_or(Z_TILES.0)
                + Z_STEP;
            let node = match self.previews.iter_mut().find(|(k, _)| *k == key) {
                Some((_, drawn)) if scene.get(drawn.node).is_some() => {
                    drawn.leaving = false;
                    drawn.node
                }
                _ => {
                    let node =
                        scene.add_node(parent, SceneNodeKind::SolidRect { color }, preview.rect);
                    scene.move_view(
                        node,
                        NodeView {
                            opacity: 0.0,
                            ..NodeView::REST
                        },
                        preview.rect.center(),
                        Transition::Jump,
                        now_ms,
                    );
                    self.previews.retain(|(k, _)| *k != key);
                    self.previews.push((
                        key,
                        PreviewNode {
                            node,
                            leaving: false,
                        },
                    ));
                    node
                }
            };
            if scene.get(node).and_then(|n| n.parent) != Some(parent) {
                scene.reparent(node, parent);
            }
            if let Some(n) = scene.get_mut(node)
                && (n.local_rect != preview.rect || n.z_index != z || n.clip != clip)
            {
                n.local_rect = preview.rect;
                n.z_index = z;
                n.clip = clip;
                n.visible = true;
            }
            scene.move_view(node, NodeView::REST, preview.rect.center(), fade, now_ms);
        }
        self.previews.retain(|(_, drawn)| {
            if !drawn.leaving {
                return true;
            }
            let center = scene.get(drawn.node).map(|n| n.local_rect.center());
            let Some(center) = center else {
                return false;
            };
            scene.move_view(
                drawn.node,
                NodeView {
                    opacity: 0.0,
                    ..NodeView::REST
                },
                center,
                fade,
                now_ms,
            );
            if scene.node_view_settled(drawn.node) {
                scene.remove_node(drawn.node);
                false
            } else {
                true
            }
        });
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
            let target = space.view;
            let at_place = target.offset == poise_math::Point::ZERO && target.scale == 1.0;
            // Kept to part of the desktop at rest, as a strip whose viewport is at its start.
            let clipped = target.is_visible() && all_outputs.is_some_and(|all| space.clip != all);
            let moved = target.is_visible() && !(at_place && target.opacity == 1.0) || clipped;
            let has_items = desktop.items.iter().any(|i| i.space() == Some(space.id));
            let seen = self.spaces_seen.get(&space.id).copied();
            let to = NodeView {
                offset: target.offset,
                scale: target.scale,
                opacity: target.opacity,
            };
            let transition = self.spring_for(target.motion);
            let group = match self.space_groups.get(&space.id).copied() {
                Some(group) => Some(group),
                None if has_items && moved => {
                    let clip = scene.add_node(
                        scene.root,
                        SceneNodeKind::Group {
                            offscreen_required: false,
                        },
                        space.clip,
                    );
                    if let Some(n) = scene.get_mut(clip) {
                        n.clip_rect = Some(space.clip);
                    }
                    self.space_clips.insert(space.id, clip);
                    let group = scene.add_node(
                        clip,
                        SceneNodeKind::Group {
                            offscreen_required: false,
                        },
                        space.clip,
                    );
                    // From where it was last drawn: at rest, or out of sight at the place it
                    // comes in from.
                    let start = if seen.is_some_and(|s| s.visible) {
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
                scene.move_view(group, to, space.pivot, transition, now_ms);
                let back = !moved && scene.node_view_settled(group);
                if !has_items || back {
                    self.drop_space_group(space.id, scene);
                } else if moved {
                    if let Some(clip) = self.space_clips.get(&space.id).copied()
                        && let Some(n) = scene.get_mut(clip)
                        && (n.clip_rect != Some(space.clip) || n.local_rect != space.clip)
                    {
                        n.clip_rect = Some(space.clip);
                        n.local_rect = space.clip;
                    }
                    // Drawn only where its output is, until it is back at rest: on the way
                    // back the desktop already says all outputs.
                    let only_output = Some(space.clip);
                    if let Some(n) = scene.get_mut(group)
                        && (n.only_output != only_output || n.local_rect != space.clip)
                    {
                        n.only_output = only_output;
                        n.local_rect = space.clip;
                    }
                }
            }
            self.spaces_seen.insert(
                space.id,
                SpaceSeen {
                    visible: target.is_visible(),
                },
            );
        }

        // Spaces that show moved are below what is at the root, in the order of their items.
        let mut z = Z_SPACES.0;
        let mut placed: Vec<SpaceId> = Vec::new();
        for item in &desktop.items {
            let Some(space) = item.space() else {
                continue;
            };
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

    /// The height of each item, in the order of `desktop.items`: by its place in that order,
    /// within the band of tiles, of what a spotlight raises, or of what is fullscreen and above.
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
        let mut next = [Z_TILES.0, Z_RAISED.0, Z_FULLSCREEN.0];
        let tops = [Z_TILES.1, Z_RAISED.1, Z_FULLSCREEN.1];
        let mut floor = 0;
        // The height of the run of tiles that the last ranked item belongs to, and whether that
        // run is what the user moved last: those are above the others, never in their run.
        let mut tiles_at: Option<(i32, bool)> = None;
        for item in &desktop.items {
            let fullscreen = match item {
                Item::Window(p) => p.in_fullscreen,
                Item::Group(g) => g.in_fullscreen,
            };
            let covered = item.shown() == Shown::Covered && self.item_shows(item) > 0.0;
            let raised = matches!(item, Item::Window(p) if p.frame.style.raise);
            let own = if fullscreen {
                2
            } else if raised {
                1
            } else {
                0
            };
            let band = own.max(floor);
            let high = |w| {
                let seen: Option<&WindowVisualState> = self.window_visuals.get(&w);
                seen.is_some_and(|v| v.last_visible && v.last_base_z >= Z_FULLSCREEN.0)
            };
            if self.covers.stays_above(item, high) {
                let z = next[2];
                next[2] = (z + Z_STEP).min(tops[2] - (Z_STEP - 1));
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
            let tile =
                band != 1 && matches!(item, Item::Window(p) if p.plan.states.tiled == Edges::ALL);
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
            self.heights.push(z);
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
        let moving = scene.has_active_animations()
            || self.has_active_visual_effects(desktop, now_ms)
            || self.overlays.has_active_overlays(now_ms)
            || self.overlay_nodes.count() > 0;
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
        // moved, the windows that nothing animates are drawn as they were (step 7b).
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
    #[must_use]
    pub fn surface_facts(&self, scene: &SceneGraph) -> u64 {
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

    /// Draw `desktop` into `scene`: spring targets, heights, borders, halos, badges and pulses
    /// from the style overrides, the spaces that show moved, the titles of groups, the spotlight,
    /// callouts and the walkthrough HUD.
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
    /// most of the cost of each frame of a transition (docs/EFFICIENCY.md, step 7b item 0).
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
        self.overlays.prune_expired(now_ms);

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
        self.update_spaces(desktop, world, scene, now_ms);
        self.step_covers(desktop, world, around.held, scene, now_ms);
        self.update_heights(desktop);
        self.look_metrics();
        let is_edge = self.config.edge.is_some();
        if is_edge {
            self.edge.begin(desktop, &self.config);
        }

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
            if let Some(mut nodes) = self.window_nodes.remove(&win) {
                // The close animation runs on the window group, at its layout place.
                nodes.unwrap_view(scene);
                // The engine keeps the picture of a window that went under an id of its own.
                let sid = scene
                    .get(nodes.surface_node)
                    .and_then(|n| n.kind.surface_id())
                    .or(sid);
                let spawned_close = self.config.animate_layout
                    && self.config.animation_duration_ms > 0.0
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

        let open_duration_ms = self.config.animation_duration_ms.max(1.0);
        let close_duration_ms = self.close_duration_ms();
        let open_scale_cfg = self.config.open_scale.clamp(0.5, 1.0);

        // A settle can end on its timeout with nothing else changed: then every window may move.
        let skip_at_rest = only_time_moved && !self.settle.is_settling();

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
            if skip_at_rest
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
                    !is_floating && !is_fullscreen,
                    prev_vis.map(|pv| (pv.last_target_rect, pv.last_content_rect)),
                )
            }
            .unwrap_or((p.outer, p.content));
            // Held by the pointer (`Follow`) or let go by it (`Jump`): each new place is drawn at
            // once, with everything of the window, for a move as for a resize.
            let placed_at_once = matches!(p.motion, Motion::Follow | Motion::Jump)
                && prev_vis.is_some_and(|pv| pv.last_target_rect != target_rect);
            // What nobody sees below something fullscreen is in its place when it shows again.
            let shows = self.window_shows(p);
            let under_cover = matches!(p.shown, Shown::Covered | Shown::Normal) && shows <= 0.0;
            let unseen = under_cover || prev_vis.is_some_and(|pv| pv.under_cover);
            let animate_node = self.config.animate_layout
                && (!in_moved_space || crossing)
                && !placed_at_once
                && !unseen;
            let surface_id = *self
                .window_surfaces
                .entry(win)
                .or_insert_with(|| scene.surfaces.create_surface());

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
                    self.config.corner_radius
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

            let border_color = self.border_color(p);

            // A ring, not a filled rectangle: nothing may sit behind a translucent window but
            // the desktop.
            let edge_frame = is_edge.then(|| {
                let moving = self.window_nodes.get(&win).is_some_and(|n| {
                    scene
                        .get(n.group_node)
                        .and_then(|g| g.anim_rect.as_ref())
                        .is_some_and(|s| !s.is_settled())
                });
                self.edge_frame(p, desktop, goal.border, moving, now_ms)
            });
            let border_color = edge_frame.map_or(border_color, |f| f.ring);
            let border_kind = SceneNodeKind::HaloOutline {
                color: border_color,
                thickness: border_w,
                rim_highlight: if outer_clip.is_some() && !is_edge {
                    0.06
                } else {
                    0.0
                },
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
                xray: blur.xray || !is_floating,
            };
            let mut shadow = self.config.shadow;
            if let Some(override_shadows) = style.shadow {
                shadow.enabled = override_shadows;
            }
            if let Some(frame) = &edge_frame {
                shadow = frame.shadow;
            }
            let shadow_color = shadow.color_for(p.in_focus);
            let shadow_kind = SceneNodeKind::WindowShadow {
                color: shadow_color,
                blur_radius: shadow.blur_radius,
                offset: shadow.offset,
            };
            // Tiles without gaps get `shadow: Some(false)` from the WM, as in SwayFX.
            let has_shadow = shadow.enabled && shadow_color.a > 0.0;
            // Tabs and their window cast one shadow.
            let shadow_base = p
                .group
                .filter(|_| !is_edge)
                .and_then(|g| desktop.groups().find(|o| o.id == g))
                .map_or(target_rect, |g| g.outer);
            let shadow_rect = shadow_rect(shadow_base, &shadow);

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
                    halo_node: None,
                    rim_node: None,
                    badge_glass_node: None,
                    badge_rim_node: None,
                    badge_dot_node: None,
                    badge_bar_node: None,
                    pulse_node: None,
                    view_node: None,
                }
            });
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
                let node = scene.add_node(
                    parent,
                    SceneNodeKind::Group {
                        offscreen_required: false,
                    },
                    target_rect,
                );
                // A new view starts at rest, so the first change animates from the window as it was.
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
                    scene.reparent(node, parent);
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
                scene.move_view(
                    node,
                    NodeView {
                        offset: view.offset,
                        scale: view.scale,
                        opacity: view.opacity,
                    },
                    target_rect.center(),
                    self.spring_for(motion),
                    now_ms,
                );
                if view_at_rest && scene.node_view_settled(node) {
                    entry.unwrap_view(scene);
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

            // Cancel any hiding ghost for this window if it became visible again (e.g. rapid tab flip).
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
                ease: if is_edge {
                    edge::arriving
                } else {
                    ease_out_cubic
                },
            };

            if is_new_window {
                if animate_node && self.config.animation_duration_ms > 0.0 {
                    if visible && has_buffer {
                        self.open_anims.insert(win, open_anim);
                        next_open_pending = false;
                    } else {
                        next_open_pending = true;
                    }
                }
            } else if next_open_pending {
                if !animate_node || rect_size_changed {
                    // Already resized before first observed buffer or animations disabled.
                    next_open_pending = false;
                } else if visible && has_buffer {
                    self.open_anims.insert(win, open_anim);
                    next_open_pending = false;
                }
            } else if let Some(pv) = prev_vis {
                // Show / Hide on an already-mapped window (tab switch or scratchpad toggle).
                if !pv.last_visible && visible && animate_node && has_buffer && !is_fullscreen {
                    // Another tab shows in one frame in the edge look.
                    if (in_tabbed && !is_edge) || is_floating {
                        self.open_anims.insert(win, open_anim);
                    }
                } else if pv.last_visible
                    && !visible
                    && space_stays
                    && animate_node
                    && pv.had_buffer
                    && !is_fullscreen
                    && p.shown != Shown::Covered
                    && ((pv.last_in_tabbed && !is_edge) || pv.last_floating)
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

            if !animate_node || !visible {
                self.open_anims.remove(&win);
            }
            // A window going to or from fullscreen changes size like any other: it cross-fades.
            if (!animate_node || !visible) && self.resize_crossfades.remove(&win).is_some() {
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

            if animate_node && visible && rect_size_changed && has_buffer {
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
                        let duration_ms = if resized_by_key {
                            (self.config.animation_duration_ms * 0.35).max(50.0)
                        } else {
                            self.config.animation_duration_ms.max(80.0)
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
                dress.parts,
                None,
                outer_clip,
                Mat4::IDENTITY,
                shadow_kind,
            );
            update_node_if_changed(
                scene,
                entry.border_node,
                visible && border_w > 0.01 && edge_frame.is_none_or(|f| f.ring_opacity > 0.001),
                0,
                edge_frame.map_or(1.0, |f| f.ring_opacity),
                None,
                outer_clip,
                Mat4::IDENTITY,
                border_kind,
            );
            update_node_if_changed(
                scene,
                entry.surface_node,
                visible,
                1,
                1.0,
                None,
                inner_clip,
                Mat4::IDENTITY,
                surface_kind,
            );

            // Animate or snap WindowGroup and primary children in lockstep in unscaled layout space.
            let animate_rect = animate_node && !open_scaling && !open_just_finished;
            for (id, rect) in [
                (entry.group_node, target_rect),
                (entry.blur_node, content_rect),
                (entry.shadow_node, shadow_rect),
                (entry.border_node, target_rect),
                (entry.surface_node, content_rect),
            ] {
                set_node_rect(scene, id, rect, animate_rect, active_spring);
            }

            // Input is where the window goes, and what is covered has none.
            let hit_place = if p.shown == Shown::Covered {
                Some(Rect::ZERO)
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

            if let Some(frame) = &edge_frame {
                let place = Place {
                    group: entry.group_node,
                    visible,
                    outer: target_rect,
                    content: content_rect,
                    border_w,
                    radius: outer_clip.map_or(0.0, |c| c.radius),
                    parts: dress.parts,
                    animate: animate_rect,
                    spring: active_spring,
                };
                self.draw_edge_window(scene, p, frame, &place, around.layer_effects);
                self.window_nodes.insert(win, entry);
                continue;
            }

            let decorated = WindowDecor {
                visible,
                animate: animate_node,
                target_rect,
                content_rect,
                outer_clip,
                border_color,
                lit_halo: style.halo.map(|h| lit(h.color, p.in_focus)),
                parts: dress.parts,
            };
            let bare = dress.parts <= 0.001;
            self.reconcile_decorations(scene, &mut entry, style, bare, &decorated);
            self.window_nodes.insert(win, entry);
        }
        self.window_order = order;

        // Reconcile Tabbed / Stacked container header bars (each above its own windows).
        if is_edge {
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
            self.draw_edge_panels(desktop, glass, bounds, scene, now_ms);
        } else {
            let last = self.tab_bar_nodes.first().copied();
            self.reconcile_tab_bars(desktop, around, scene);
            if self.tab_bar_nodes.first().copied() != last {
                self.take_bars_along(desktop, scene);
            }
            self.reconcile_previews(desktop, scene, now_ms);
        }
        self.place_panels(world, scene);

        // Reconcile Spotlight Focus Dimming, Spatial Callouts, and Walkthrough Progress HUD.
        // Where the windows that overlays point at are, while they are on screen.
        let mut shown: BTreeMap<WindowId, Rect> = BTreeMap::new();
        if self.overlay_nodes.count() > 0 || self.overlays.has_active_overlays(now_ms) {
            let spotlight = &self.overlays.spotlight;
            let pointed = (spotlight.focus_windows.iter().copied())
                .chain(spotlight.focus_regions.iter().map(|(w, _)| *w))
                .chain(self.overlays.callouts.iter().map(|c| c.window_id));
            for win in pointed {
                if let Some(p) = desktop.placement(win)
                    && self.placement_visible(desktop, p, scene)
                {
                    shown.insert(win, p.outer);
                }
            }
        }
        self.overlay_nodes.reconcile(
            &self.overlays,
            &self.config,
            &shown,
            scene,
            output_rect,
            now_ms,
        );
    }

    /// The colour of a window's ring.
    fn border_color(&self, p: &Placement) -> LinearRgba {
        if let Some(accent) = p.frame.style.accent {
            lit(accent, p.in_focus)
        } else if let Some(titles) = &self.config.titles {
            // Sway's `child_border` of the window's class.
            let class = TitleClass::of(p.urgent, p.in_focus, p.focused_inactive);
            titles.colors(class).child_border.to_linear()
        } else if p.in_focus {
            self.config.focused_border.to_linear_rgba()
        } else {
            self.config.unfocused_border.to_linear_rgba()
        }
    }

    /// Draw a window that the pointer holds at its new place, when that is all that differs
    /// between the desktop drawn last (`from`) and `desktop` (`to`): only its own nodes are
    /// written, and nothing is allocated. Then [`Self::reconcile_if_changed`] has nothing left to
    /// do, unless something else changed as well. Returns `false`, with nothing written, when
    /// the window needs a full pass.
    pub fn move_held_window(
        &mut self,
        window: WindowId,
        (from, to): (u64, u64),
        desktop: &Desktop,
        around: &Surroundings<'_>,
        scene: &mut SceneGraph,
        now_ms: u64,
    ) -> bool {
        let drawn = self
            .last_inputs
            .as_ref()
            .is_some_and(|l| l.desktop_rev == from && l.revision == self.revision);
        if !drawn
            || !self.at_rest(window)
            || around.held.contains(&window)
            || self.settle.is_held(window)
            || self.overlay_nodes.count() > 0
            || self.overlays.has_active_overlays(now_ms)
        {
            return false;
        }
        let (Some(p), Some(mut entry), Some(seen)) = (
            desktop.placement(window),
            self.window_nodes.get(&window).copied(),
            self.window_visuals.get(&window).copied(),
        ) else {
            return false;
        };
        let same_size = |a: Rect, b: Rect| (a.w - b.w).abs() < 0.01 && (a.h - b.h).abs() < 0.01;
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
        let edge_frame = (self.config.edge.is_some())
            .then(|| self.edge_frame(p, desktop, border_w, false, now_ms));
        let shadow = edge_frame.map_or(self.config.shadow, |f| f.shadow);
        for (id, rect) in [
            (entry.group_node, p.outer),
            (entry.blur_node, p.content),
            (entry.shadow_node, shadow_rect(p.outer, &shadow)),
            (entry.border_node, p.outer),
            (entry.surface_node, p.content),
        ] {
            set_node_rect(scene, id, rect, false, self.config.spring);
        }
        if let Some(frame) = &edge_frame {
            let place = Place {
                group: entry.group_node,
                visible: true,
                outer: p.outer,
                content: p.content,
                border_w,
                radius: seen.last_outer_clip.map_or(0.0, |c| c.radius),
                parts: seen.dress.parts,
                animate: false,
                spring: self.config.spring,
            };
            self.draw_edge_window(scene, p, frame, &place, around.layer_effects);
        } else {
            let decorated = WindowDecor {
                visible: true,
                animate: false,
                target_rect: p.outer,
                content_rect: p.content,
                outer_clip: seen.last_outer_clip,
                border_color: self.border_color(p),
                lit_halo: style.halo.map(|h| lit(h.color, p.in_focus)),
                parts: 1.0,
            };
            let is_fullscreen = p.frame.kind == FrameKind::Fullscreen;
            self.reconcile_decorations(scene, &mut entry, style, is_fullscreen, &decorated);
            self.window_nodes.insert(window, entry);
        }
        self.window_visuals.insert(
            window,
            WindowVisualState {
                last_target_rect: p.outer,
                last_content_rect: p.content,
                ..seen
            },
        );
        if let Some(last) = &mut self.last_inputs {
            last.desktop_rev = to;
        }
        true
    }

    /// Halo, badge and pulse inside a window's group, from what the shell set on it.
    fn reconcile_decorations(
        &self,
        scene: &mut SceneGraph,
        entry: &mut WindowNodes,
        style: &StyleOverrides,
        is_fullscreen: bool,
        d: &WindowDecor,
    ) {
        let WindowDecor {
            visible,
            animate: animate_node,
            target_rect,
            content_rect,
            outer_clip,
            border_color,
            lit_halo,
            parts,
        } = *d;

        // A soft glow behind the frame, with a line on the frame where one is asked for.
        match (style.halo, lit_halo) {
            (Some(halo), Some(halo_color)) if !is_fullscreen => {
                let halo_rect = target_rect.expand(halo.expand);
                let halo_clip = Some(Squircle::smooth(
                    (self.config.corner_radius + halo.expand).max(6.0),
                ));
                let halo_kind = SceneNodeKind::SolidRect { color: halo_color };
                let halo_id = ensure_aux_node(
                    scene,
                    entry.group_node,
                    &mut entry.halo_node,
                    halo_kind.clone(),
                    halo_rect,
                );
                update_node_if_changed(
                    scene,
                    halo_id,
                    visible,
                    -1,
                    halo.opacity * parts,
                    None,
                    halo_clip,
                    Mat4::IDENTITY,
                    halo_kind,
                );
                set_node_rect(scene, halo_id, halo_rect, animate_node, self.config.spring);

                if let Some(rim) = halo.rim {
                    let rim_kind = SceneNodeKind::HaloOutline {
                        color: rim.color.to_linear_rgba(),
                        thickness: rim.thickness,
                        rim_highlight: rim.highlight,
                    };
                    let rim_id = ensure_aux_node(
                        scene,
                        entry.group_node,
                        &mut entry.rim_node,
                        rim_kind.clone(),
                        target_rect,
                    );
                    update_node_if_changed(
                        scene,
                        rim_id,
                        visible,
                        2,
                        parts,
                        None,
                        outer_clip.or(Some(Squircle::smooth(4.0))),
                        Mat4::IDENTITY,
                        rim_kind,
                    );
                    set_node_rect(scene, rim_id, target_rect, animate_node, self.config.spring);
                } else {
                    remove_aux_node(scene, &mut entry.rim_node);
                }
            }
            _ => {
                remove_aux_node(scene, &mut entry.halo_node);
                remove_aux_node(scene, &mut entry.rim_node);
            }
        }

        // Frosted Liquid Glass sign in the top right corner of the content.
        if let Some(badge) = style.badge.as_ref().filter(|_| !is_fullscreen) {
            let show_pill = visible && content_rect.w >= 72.0 && content_rect.h >= 40.0;
            let pill_h = 20.0_f32;
            let label_chars = badge.text.len();
            let desired_w = (36.0 + (label_chars.min(12) as f32) * 4.5).clamp(52.0, 92.0);
            let pill_w = desired_w.min((content_rect.w - 16.0).max(44.0));
            let margin = if content_rect.w < 180.0 { 6.0 } else { 8.0 };
            let pill_rect = Rect::new(
                content_rect.right() - pill_w - margin,
                content_rect.y + margin,
                pill_w,
                pill_h,
            );
            let pill_r = pill_h * 0.5;

            let glass_kind = SceneNodeKind::LiquidGlassRect {
                material: Box::new(badge_glass_material(badge.fill)),
                radii: [pill_r; 4],
                feather: 1.0,
            };
            let glass_id = ensure_aux_node(
                scene,
                entry.group_node,
                &mut entry.badge_glass_node,
                glass_kind.clone(),
                pill_rect,
            );
            update_node_if_changed(
                scene,
                glass_id,
                show_pill,
                4,
                0.96 * parts,
                None,
                None,
                Mat4::IDENTITY,
                glass_kind,
            );
            set_node_rect(scene, glass_id, pill_rect, animate_node, self.config.spring);

            // Oklch specular rim around the Liquid Glass pill.
            let pill_rim_kind = SceneNodeKind::HaloOutline {
                color: border_color,
                thickness: 1.3,
                rim_highlight: 0.25,
            };
            let pill_rim_id = ensure_aux_node(
                scene,
                entry.group_node,
                &mut entry.badge_rim_node,
                pill_rim_kind.clone(),
                pill_rect,
            );
            update_node_if_changed(
                scene,
                pill_rim_id,
                show_pill,
                5,
                0.90 * parts,
                None,
                Some(Squircle::new(pill_r, 2.2)),
                Mat4::IDENTITY,
                pill_rim_kind,
            );
            set_node_rect(
                scene,
                pill_rim_id,
                pill_rect,
                animate_node,
                self.config.spring,
            );

            // Luminous Oklch dot inside the left side of the pill.
            let dot_sz = 7.0_f32;
            let dot_rect = Rect::new(
                pill_rect.x + 7.0,
                pill_rect.y + (pill_h - dot_sz) * 0.5,
                dot_sz,
                dot_sz,
            );
            let dot_kind = SceneNodeKind::SolidRect {
                color: badge.dot.to_linear_rgba(),
            };
            let dot_id = ensure_aux_node(
                scene,
                entry.group_node,
                &mut entry.badge_dot_node,
                dot_kind.clone(),
                dot_rect,
            );
            update_node_if_changed(
                scene,
                dot_id,
                show_pill,
                6,
                parts,
                None,
                Some(Squircle::new(dot_sz * 0.5, 2.0)),
                Mat4::IDENTITY,
                dot_kind,
            );
            set_node_rect(scene, dot_id, dot_rect, animate_node, self.config.spring);

            // Crisp micro-label capsule inside the right side of the pill.
            let bar_w = (pill_w - 26.0).max(12.0);
            let bar_h = 4.5_f32;
            let bar_rect = Rect::new(
                dot_rect.right() + 5.0,
                pill_rect.y + (pill_h - bar_h) * 0.5,
                bar_w,
                bar_h,
            );
            let bar_color = Oklch::new(0.92, 0.03, badge.dot.h, 0.88).to_linear_rgba();
            let bar_kind = SceneNodeKind::SolidRect { color: bar_color };
            let bar_id = ensure_aux_node(
                scene,
                entry.group_node,
                &mut entry.badge_bar_node,
                bar_kind.clone(),
                bar_rect,
            );
            update_node_if_changed(
                scene,
                bar_id,
                show_pill,
                6,
                0.92 * parts,
                None,
                Some(Squircle::new(bar_h * 0.5, 2.0)),
                Mat4::IDENTITY,
                bar_kind,
            );
            set_node_rect(scene, bar_id, bar_rect, animate_node, self.config.spring);
        } else {
            remove_aux_node(scene, &mut entry.badge_glass_node);
            remove_aux_node(scene, &mut entry.badge_rim_node);
            remove_aux_node(scene, &mut entry.badge_dot_node);
            remove_aux_node(scene, &mut entry.badge_bar_node);
        }

        // A short glow on the frame that fades away.
        if let Some(pulse) = style.pulse {
            let pulse_expand = 1.5_f32;
            let pulse_rect = target_rect.expand(pulse_expand);
            let pulse_clip = outer_clip
                .map(|c| Squircle::new(c.radius + pulse_expand, c.exponent))
                .or(Some(Squircle::smooth(4.0)));
            let pulse_kind = SceneNodeKind::HaloOutline {
                color: pulse.color.to_linear_rgba(),
                thickness: 3.0,
                rim_highlight: 0.36,
            };
            let pulse_id = ensure_aux_node(
                scene,
                entry.group_node,
                &mut entry.pulse_node,
                pulse_kind.clone(),
                pulse_rect,
            );
            update_node_if_changed(
                scene,
                pulse_id,
                visible,
                7,
                pulse.intensity,
                None,
                pulse_clip,
                Mat4::IDENTITY,
                pulse_kind,
            );
            set_node_rect(
                scene,
                pulse_id,
                pulse_rect,
                animate_node,
                self.config.spring,
            );
        } else {
            remove_aux_node(scene, &mut entry.pulse_node);
        }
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
        while idx < self.closing_windows.len() {
            let anim = &self.closing_windows[idx];
            let t = ((now_ms.saturating_sub(anim.started_ms) as f32) / anim.duration_ms.max(1.0))
                .clamp(0.0, 1.0);
            if t >= 1.0 {
                let done = self.closing_windows.swap_remove(idx);
                scene.remove_node(done.group_node);
                continue;
            }
            let eased = if self.config.edge.is_some() {
                edge::leaving(t)
            } else {
                ease_out_cubic(t)
            };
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

        // Remove auxiliary AI overlay nodes immediately; keep WindowGroup + primary children for fade.
        for aux in [
            nodes.halo_node,
            nodes.rim_node,
            nodes.badge_glass_node,
            nodes.badge_rim_node,
            nodes.badge_dot_node,
            nodes.badge_bar_node,
            nodes.pulse_node,
        ]
        .into_iter()
        .flatten()
        {
            scene.remove_node(aux);
        }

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
        let duration_ms = self.close_duration_ms();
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
        for id in [nodes.shadow_node, nodes.border_node] {
            let Some(n) = scene.get(id).filter(|n| n.visible) else {
                continue;
            };
            let rect = n.anim_rect.as_ref().map_or(n.local_rect, |s| s.target());
            let (kind, clip) = (n.kind.clone(), n.clip);
            let copy = scene.add_node(ghost_group, kind, rect);
            if let Some(n) = scene.get_mut(copy) {
                n.clip = clip;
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

    /// swaypplet's windows take 300 ms to open and 200 to close.
    fn close_duration_ms(&self) -> f32 {
        let part = if self.config.edge.is_some() {
            2.0 / 3.0
        } else {
            0.85
        };
        (self.config.animation_duration_ms * part).max(1.0)
    }

    /// Take everything drawn out of the scene, as when another look takes over.
    pub fn clear(&mut self, scene: &mut SceneGraph) {
        self.overlay_nodes.clear(scene);
        self.clear_tab_bar_nodes(scene);
        let edge = std::mem::take(&mut self.edge);
        let groups = std::mem::take(&mut self.space_groups);
        let clips = std::mem::take(&mut self.space_clips);
        let nodes = edge
            .nodes()
            .chain(self.closing_windows.drain(..).map(|w| w.group_node))
            .chain(self.previews.drain(..).map(|(_, p)| p.node))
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
        self.last_bars = None;
        self.invalidate();
    }

    fn clear_tab_bar_nodes(&mut self, scene: &mut SceneGraph) {
        for id in self.tab_bar_nodes.drain(..) {
            scene.remove_node(id);
        }
    }

    /// After the titles were made anew: those of a group that becomes fullscreen, or stops being
    /// it, go along with its window, and those below something fullscreen show as much as that
    /// lets them.
    fn take_bars_along(&mut self, desktop: &Desktop, scene: &mut SceneGraph) {
        let Some((bars, _, _)) = &self.last_bars else {
            return;
        };
        for bar in bars {
            let window = desktop
                .placements()
                .filter(|p| p.group == Some(bar.group) && self.covers.is_crossing(p.window))
                .find_map(|p| {
                    scene
                        .get(self.window_nodes.get(&p.window)?.group_node)?
                        .anim_rect
                });
            if window.is_none() && bar.shows >= 1.0 {
                continue;
            }
            for &id in &self.tab_bar_nodes {
                let Some(node) = scene
                    .get_mut(id)
                    .filter(|n| bar.rect.contains(n.local_rect.center()))
                else {
                    continue;
                };
                node.opacity *= bar.shows;
                if let Some(window) = &window {
                    let spring = beside(window, node.local_rect);
                    node.local_rect = spring.current();
                    node.anim_rect = Some(spring);
                }
            }
        }
    }

    /// The titles of each group that shows them, each above its own windows.
    fn reconcile_tab_bars(
        &mut self,
        desktop: &Desktop,
        around: &Surroundings<'_>,
        scene: &mut SceneGraph,
    ) {
        let mut bars: Vec<BarDraw> = Vec::new();
        for (index, item) in desktop.items.iter().enumerate() {
            let Item::Group(g) = item else {
                continue;
            };
            let shows = self.group_shows(g);
            if g.slots.is_empty() || shows <= 0.0 || !self.space_visible(desktop, g.space, scene) {
                continue;
            }
            let parent = g
                .space
                .and_then(|s| self.space_groups.get(&s).copied())
                .unwrap_or(scene.root);
            bars.push(BarDraw {
                group: g.id,
                parent,
                z: self.heights[index],
                shows,
                rect: Rect::new(g.outer.x, g.outer.y, g.outer.w, g.body.y - g.outer.y),
                slots: g
                    .slots
                    .iter()
                    .map(|s| SlotDraw {
                        item: s.item,
                        window: s.window,
                        rect: s.rect,
                        label: s.label.clone(),
                        active: s.active,
                        focused: s.focused,
                        urgent: s.urgent,
                        dot: s.style.badge.as_ref().map(|b| b.dot),
                    })
                    .collect(),
            });
        }
        let tab_glass = around
            .layer_effects
            .get("tab-strip")
            .filter(|fx| fx.has_backdrop_effect())
            .cloned();
        let style_key = BarStyle {
            focused: self.config.focused_border,
            unfocused: self.config.unfocused_border,
            corner_radius: self.config.corner_radius,
            titles: self.config.titles,
            font_px: self.config.title_font_px(),
        };

        let unchanged = self.last_bars.as_ref().is_some_and(|(last, hover, style)| {
            *last == bars && *hover == self.hovered_tab && *style == style_key
        }) && self.last_tab_glass == tab_glass
            && self.tab_bar_nodes.iter().all(|id| scene.get(*id).is_some());
        if unchanged {
            return;
        }

        self.clear_tab_bar_nodes(scene);
        self.last_tab_glass.clone_from(&tab_glass);
        let bars = &self.last_bars.insert((bars, self.hovered_tab, style_key)).0;
        if bars.is_empty() {
            return;
        }
        if let Some(titles) = &self.config.titles {
            self.tab_bar_nodes = sway_title_bars(
                bars,
                titles,
                &self.config.title_font(),
                self.config.title_font_px(),
                self.config.text_measure.as_deref(),
                scene,
            );
            return;
        }

        let is_glass_strip = tab_glass.is_some();
        let accent = self.config.focused_border;
        let unfocused_accent = self.config.unfocused_border;
        let track_color = Oklch::new(0.18, 0.014, accent.h, 0.96).to_linear_rgba();
        let focused_fill = if is_glass_strip {
            // SwayFX PR #49 glass tab strip: translucent accent-tinted pill over frosted glass.
            Oklch::new(0.42, (accent.c * 0.65).min(0.11), accent.h, 0.42).to_linear_rgba()
        } else {
            Oklch::new(0.30, (accent.c * 0.45).min(0.08), accent.h, 1.0).to_linear_rgba()
        };
        let active_unfocused_fill = if is_glass_strip {
            Oklch::new(0.68, 0.012, unfocused_accent.h, 0.16).to_linear_rgba()
        } else {
            Oklch::new(0.26, 0.022, unfocused_accent.h, 1.0).to_linear_rgba()
        };
        let inactive_fill = if is_glass_strip {
            // Transparent inactive slot so titles sit directly on the glass strip while remaining
            // hit-testable via `SceneNodeKind::TabSlot`.
            LinearRgba::new(0.0, 0.0, 0.0, 0.0)
        } else {
            Oklch::new(0.21, 0.012, accent.h, 0.96).to_linear_rgba()
        };
        let hovered_fill = if is_glass_strip {
            Oklch::new(0.70, 0.018, accent.h, 0.12).to_linear_rgba()
        } else {
            Oklch::new(0.26, 0.028, accent.h, 0.98).to_linear_rgba()
        };
        let focused_indicator = accent.to_linear_rgba();
        let unfocused_indicator = Oklch::new(
            (unfocused_accent.l + 0.14).min(0.75),
            unfocused_accent.c,
            unfocused_accent.h,
            0.9,
        )
        .to_linear_rgba();
        let active_text_color = Oklch::new(0.95, 0.01, accent.h, 1.0).to_linear_rgba();
        let inactive_text_color = Oklch::new(0.74, 0.015, accent.h, 1.0).to_linear_rgba();
        let hovered_text_color = Oklch::new(0.88, 0.015, accent.h, 1.0).to_linear_rgba();

        let mut added = Vec::new();
        for bar in bars {
            let z = bar.z;
            let parent = bar.parent;
            let mut add = |scene: &mut SceneGraph, kind: SceneNodeKind, rect: Rect| {
                let id = scene.add_node(parent, kind, rect);
                added.push(id);
                id
            };
            let track_radius = self.config.corner_radius.min(6.0);
            let tab_radius = if is_glass_strip {
                self.config.corner_radius.clamp(6.0, 10.0)
            } else {
                self.config.corner_radius.clamp(3.0, 5.0)
            };
            // Recessed track behind all tabs in this container (`z`): frosted `LiquidGlassRect`
            // when `layer_effects "tab-strip"` is configured, or crisp solid track otherwise.
            if let Some(glass_fx) = &tab_glass {
                let mut mat = glass_fx.clone();
                if mat.fill_color == "none" && mat.fill_alpha < 0.0 {
                    if mat.fill_key != "none" && mat.fill_key_alpha > 0.0 {
                        mat.fill_color = mat.fill_key.clone();
                        mat.fill_alpha = mat.fill_key_alpha;
                    } else {
                        mat.fill_color = "#1c1e26".to_string();
                        mat.fill_alpha = 0.42;
                    }
                }
                let strip_r = if mat.corner_radius > 0.0 {
                    mat.corner_radius
                } else {
                    self.config.corner_radius
                };
                let max_r = (bar.rect.h * 0.5).min(bar.rect.w * 0.5);
                let top_r = strip_r.min(max_r);
                let bottom_r = (top_r * 0.25).min(3.0);
                let id = add(
                    scene,
                    SceneNodeKind::LiquidGlassRect {
                        material: Box::new(mat),
                        radii: [top_r, top_r, bottom_r, bottom_r],
                        feather: 0.75,
                    },
                    bar.rect,
                );
                if let Some(tn) = scene.get_mut(id) {
                    tn.z_index = z;
                }
            } else {
                let id = add(
                    scene,
                    SceneNodeKind::SolidRect { color: track_color },
                    bar.rect,
                );
                if let Some(tn) = scene.get_mut(id) {
                    tn.z_index = z;
                    tn.clip = (track_radius > 0.5).then(|| Squircle::smooth(track_radius));
                }
            }

            for tab in &bar.slots {
                let pad = if is_glass_strip { 4.0_f32 } else { 2.0_f32 };
                let slot_rect = Rect::new(
                    tab.rect.x + pad,
                    tab.rect.y + pad,
                    (tab.rect.w - pad * 2.0).max(4.0),
                    (tab.rect.h - pad * 2.0).max(4.0),
                );
                let is_hovered = self.hovered_tab == Some((bar.group, tab.item));
                let fill_color = if tab.focused {
                    focused_fill
                } else if tab.active {
                    active_unfocused_fill
                } else if is_hovered {
                    hovered_fill
                } else {
                    inactive_fill
                };

                // Interactive TabSlot node (`z + 1`): rendered, and tagged for the shell, which
                // turns the tag back into a slot with [`SceneReconciler::slot_of_tag`].
                let (child, is_leaf) = match tab.item {
                    ItemKey::Window(w) => (w.raw(), true),
                    ItemKey::Group(g) => (g.raw(), false),
                };
                let slot_id = add(
                    scene,
                    SceneNodeKind::TabSlot {
                        container: bar.group.raw(),
                        child,
                        window: tab.window,
                        is_leaf,
                        active: tab.active,
                        focused: tab.focused,
                        color: fill_color,
                    },
                    slot_rect,
                );
                if let Some(sn) = scene.get_mut(slot_id) {
                    sn.z_index = z + 1;
                    sn.clip = Some(Squircle::smooth(tab_radius));
                    sn.hit = HitTag::Shell(Self::tab_tag(bar.group, tab.item));
                }

                // Crisp bottom accent indicator + subtle outline on active/focused tabs (`z + 2`).
                if tab.active || tab.focused {
                    let ind_color = if tab.focused {
                        focused_indicator
                    } else {
                        unfocused_indicator
                    };
                    let ind_h = 2.5_f32.min((slot_rect.h * 0.25).max(1.0));
                    let ind_inset_x = (slot_rect.w * 0.08).clamp(4.0, 12.0).min(slot_rect.w * 0.3);
                    let ind_rect = Rect::new(
                        slot_rect.x + ind_inset_x,
                        slot_rect.bottom() - ind_h,
                        (slot_rect.w - ind_inset_x * 2.0).max(2.0),
                        ind_h,
                    );
                    let ind_id = add(
                        scene,
                        SceneNodeKind::SolidRect { color: ind_color },
                        ind_rect,
                    );
                    if let Some(in_node) = scene.get_mut(ind_id) {
                        in_node.z_index = z + 2;
                        in_node.clip = Some(Squircle::new(ind_h * 0.5, 2.0));
                    }

                    if tab.focused {
                        let rim_id = add(
                            scene,
                            SceneNodeKind::HaloOutline {
                                color: focused_indicator,
                                thickness: 1.0,
                                rim_highlight: 0.20,
                            },
                            slot_rect,
                        );
                        if let Some(rn) = scene.get_mut(rim_id) {
                            rn.z_index = z + 2;
                            rn.opacity = 0.65;
                            rn.clip = Some(Squircle::smooth(tab_radius));
                        }
                    }
                }

                // A dot inside the left edge of the slot, where the window has a badge (`z + 3`).
                let mut text_left_pad = 10.0_f32;
                if let Some(dot) = tab.dot
                    && slot_rect.w >= 36.0
                {
                    let dot_sz = 6.0_f32;
                    let dot_rect = Rect::new(
                        slot_rect.x + 8.0,
                        slot_rect.y + (slot_rect.h - dot_sz) * 0.5,
                        dot_sz,
                        dot_sz,
                    );
                    let dot_id = add(
                        scene,
                        SceneNodeKind::SolidRect {
                            color: dot.to_linear_rgba(),
                        },
                        dot_rect,
                    );
                    if let Some(dn) = scene.get_mut(dot_id) {
                        dn.z_index = z + 3;
                        dn.clip = Some(Squircle::new(dot_sz * 0.5, 2.0));
                    }
                    text_left_pad = 20.0;
                }

                // Crisp single-line tab title (`z + 3`).
                let text_w = (slot_rect.w - text_left_pad - 8.0).max(0.0);
                if text_w >= 8.0 && slot_rect.h >= 8.0 {
                    let text_rect = Rect::new(
                        slot_rect.x + text_left_pad,
                        slot_rect.y,
                        text_w,
                        (slot_rect.h - 2.0).max(6.0),
                    );
                    let text_color = if tab.focused || tab.active {
                        active_text_color
                    } else if is_hovered {
                        hovered_text_color
                    } else {
                        inactive_text_color
                    };
                    let font_size = (slot_rect.h * 0.58).clamp(8.0, 14.0);
                    let label_id = add(
                        scene,
                        SceneNodeKind::TextLabel {
                            text: tab.label.clone(),
                            color: text_color,
                            font_size,
                            font: TextFont::default(),
                        },
                        text_rect,
                    );
                    if let Some(ln) = scene.get_mut(label_id) {
                        ln.z_index = z + 3;
                    }
                }
            }
        }
        self.tab_bar_nodes = added;
    }
}

/// Title bars as sway 1.12 draws them (`container_arrange_title_bar`, `container_update`): for
/// each slot a frame `border_thickness` wide in the class's `border` colour, its inside in
/// `background`, and the title in `text`, placed by `title_align` between the horizontal
/// paddings and centred in height. Returns the nodes it added.
fn sway_title_bars(
    bars: &[BarDraw],
    titles: &TitleBars,
    font: &TextFont,
    font_px: f32,
    measure: Option<&dyn TextMeasure>,
    scene: &mut SceneGraph,
) -> Vec<SceneNodeId> {
    let mut added = Vec::new();
    for bar in bars {
        let mut add = |scene: &mut SceneGraph, kind: SceneNodeKind, rect: Rect, z: i32| {
            let id = scene.add_node(bar.parent, kind, rect);
            if let Some(node) = scene.get_mut(id) {
                node.z_index = z;
            }
            added.push(id);
            id
        };
        for slot in &bar.slots {
            let class = TitleClass::of(slot.urgent, slot.focused, slot.active);
            let colors = titles.colors(class);
            let r = slot.rect;
            let t = titles
                .border_thickness
                .min(r.w * 0.5)
                .min(r.h * 0.5)
                .max(0.0);
            let inside = Rect::new(r.x + t, r.y + t, r.w - 2.0 * t, r.h - 2.0 * t);
            let border = colors.border.to_linear();
            if t > 0.0 {
                // Four edges, so that a translucent frame never lies over the background.
                for edge in [
                    Rect::new(r.x, r.y, r.w, t),
                    Rect::new(r.x, r.bottom() - t, r.w, t),
                    Rect::new(r.x, inside.y, t, inside.h),
                    Rect::new(inside.right(), inside.y, t, inside.h),
                ] {
                    add(
                        scene,
                        SceneNodeKind::SolidRect { color: border },
                        edge,
                        bar.z,
                    );
                }
            }
            // The slot itself carries the hit tag the shell turns back into a slot.
            let (child, is_leaf) = match slot.item {
                ItemKey::Window(w) => (w.raw(), true),
                ItemKey::Group(g) => (g.raw(), false),
            };
            let slot_id = add(
                scene,
                SceneNodeKind::TabSlot {
                    container: bar.group.raw(),
                    child,
                    window: slot.window,
                    is_leaf,
                    active: slot.active,
                    focused: slot.focused,
                    color: colors.background.to_linear(),
                },
                inside,
                bar.z + 1,
            );
            if let Some(node) = scene.get_mut(slot_id) {
                node.hit = HitTag::Shell(SceneReconciler::tab_tag(bar.group, slot.item));
            }
            let text_w = measure.map_or(r.w, |m| m.text_width(&slot.label, font, font_px));
            let (x, width) = titles.title_place(r.w, text_w.ceil());
            // The label may take all the room up to the far padding: the renderer starts the
            // text at its left edge and cuts it with `…` only where it really does not fit.
            let room = (r.w - x - titles.padding_h).max(0.0);
            if width >= 1.0 && inside.h >= 1.0 {
                add(
                    scene,
                    SceneNodeKind::TextLabel {
                        text: slot.label.clone(),
                        color: colors.text.to_linear(),
                        font_size: font_px,
                        font: font.clone(),
                    },
                    Rect::new(r.x + x, inside.y, room, inside.h),
                    bar.z + 3,
                );
            }
        }
    }
    added
}

/// What [`SceneReconciler::reconcile_decorations`] needs to know about a window as drawn.
#[derive(Debug, Clone, Copy)]
struct WindowDecor {
    visible: bool,
    animate: bool,
    target_rect: Rect,
    content_rect: Rect,
    outer_clip: Option<Squircle>,
    border_color: LinearRgba,
    /// The halo's colour, lit like the border.
    lit_halo: Option<LinearRgba>,
    /// How much of all this shows: less and less as the window becomes fullscreen.
    parts: f32,
}

/// Frosted glass for a badge tinted with `fill`, an sRGB colour.
#[must_use]
pub fn badge_glass_material(fill: [u8; 3]) -> LayerEffects {
    LayerEffects {
        blur: true,
        liquid_glass: true,
        surface: GlassSurfaceKind::ConvexSquircle,
        refraction: 1.48,
        reflection: 0.36,
        frost_radius: 10.0,
        frost: 0.56,
        absorb: 0.16,
        bezel: 8.0,
        thickness: 24.0,
        fill_color: format!("#{:02x}{:02x}{:02x}", fill[0], fill[1], fill[2]),
        fill_alpha: 0.44,
        ..LayerEffects::default()
    }
}

/// Give what is in the group of a space back to the root, and remove the group.
fn ungroup(scene: &mut SceneGraph, group: SceneNodeId) {
    let children = scene
        .get(group)
        .map(|n| n.children.clone())
        .unwrap_or_default();
    for child in children {
        scene.reparent(child, scene.root);
    }
    scene.remove_node(group);
}

/// The spring of something above a window that ends at `end`: it is as wide a part of the window
/// all the way, at the same distance of its top.
fn beside(window: &SpringRect, end: Rect) -> SpringRect {
    let goal = window.target();
    let width = goal.w.max(1.0);
    let (from, part) = (
        f64::from((end.x - goal.x) / width),
        f64::from(end.w / width),
    );
    let mut spring = SpringRect::new(end, window.x.config);
    spring.x.value = window.x.value + from * window.w.value;
    spring.x.velocity = window.x.velocity + from * window.w.velocity;
    spring.w.value = part * window.w.value;
    spring.w.velocity = part * window.w.velocity;
    spring.y.value = window.y.value + f64::from(end.y - goal.y);
    spring.y.velocity = window.y.velocity;
    spring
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

pub(crate) fn ensure_aux_node(
    scene: &mut SceneGraph,
    parent: SceneNodeId,
    slot: &mut Option<SceneNodeId>,
    kind: SceneNodeKind,
    rect: Rect,
) -> SceneNodeId {
    match *slot {
        Some(id) if scene.get(id).is_some() => id,
        _ => {
            let id = scene.add_node(parent, kind, rect);
            *slot = Some(id);
            id
        }
    }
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
        n.visible = visible;
        n.z_index = z_index;
        n.opacity = opacity;
        n.only_output = only_output;
        n.clip = clip;
        n.transform = transform;
        n.kind = kind;
    }
}

/// A colour of its own is a little brighter while the window is in focus.
fn lit(mut color: Oklch, in_focus: bool) -> LinearRgba {
    if in_focus {
        color.l = (color.l + 0.04).min(0.92);
    }
    color.to_linear_rgba()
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

    use poise_presence::{Presence, ProvenanceKind};
    use poise_scene::{CalloutAccent, CalloutKind, SpatialCallout};
    use poise_wm::desktop::DesktopCache;
    use poise_wm::{AgentAnnotation, SplitOrientation, WmCommand, WmState};

    use super::*;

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

    /// What the backend keeps beside the look (a copy of `poise_testkit::Fx`, which unit tests
    /// cannot use: it links its own copy of this crate).
    struct Fx {
        look: SceneReconciler,
        cache: DesktopCache,
        presence: Presence,
        /// The windows the engine's transactions hold (step 7c).
        held: BTreeSet<WindowId>,
    }

    impl Fx {
        fn new(config: ReconcilerConfig) -> Self {
            Self {
                look: SceneReconciler::new(config),
                cache: DesktopCache::default(),
                presence: Presence::default(),
                held: BTreeSet::new(),
            }
        }

        fn reconcile(&mut self, wm: &WmState, scene: &mut SceneGraph, now_ms: u64) {
            let styles = self
                .presence
                .styles(wm, &self.look.overlays().spotlight, now_ms);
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
            let styles = self
                .presence
                .styles(wm, &self.look.overlays().spotlight, now_ms);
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
            let styles = self
                .presence
                .styles(wm, &self.look.overlays().spotlight, now_ms);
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
        fn content_of(&mut self, wm: &WmState, window: WindowId, now_ms: u64) -> Rect {
            let styles = self
                .presence
                .styles(wm, &self.look.overlays().spotlight, now_ms);
            let metrics = self.look.output_metrics(wm.outputs.keys().copied());
            let desktop = self.cache.desktop(wm, metrics, &styles);
            let p = desktop.placement(window).expect("placed");
            self.look
                .metrics_of(p.plan.output)
                .content_rect(p.frame.kind, &p.frame.style, p.outer)
        }

        fn has_active_visual_effects(&mut self, wm: &WmState, now_ms: u64) -> bool {
            let styles = self
                .presence
                .styles(wm, &self.look.overlays().spotlight, now_ms);
            let metrics = self.look.output_metrics(wm.outputs.keys().copied());
            let desktop = self.cache.desktop(wm, metrics, &styles);
            self.look.has_active_visual_effects(desktop, now_ms)
                || self.presence.is_animated(wm, now_ms)
        }
    }

    impl Deref for Fx {
        type Target = SceneReconciler;
        fn deref(&self) -> &SceneReconciler {
            &self.look
        }
    }

    impl DerefMut for Fx {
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
        let mut reconciler = Fx::new(ReconcilerConfig {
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

        // Mid-flight interruption: split vertically and open a 3rd window; velocity persists and settles cleanly.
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

    #[test]
    fn agent_annotations_project_living_oklch_halos_and_liquid_glass_badges() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (w1, _) = wm.open_window("worker", "foot");
        let (w2, _) = wm.open_window("approval", "helix");

        let mut scene = SceneGraph::new();
        let mut reconciler = Fx::new(ReconcilerConfig {
            border_width: 3.0,
            corner_radius: 10.0,
            animate_layout: false,
            ..ReconcilerConfig::default()
        });

        // Unannotated windows produce ZERO halo/badge/provenance nodes.
        reconciler.reconcile(&wm, &mut scene, 0);
        assert!(reconciler.halo_node_for_window(w1).is_none());
        assert!(reconciler.badge_node_for_window(w1).is_none());
        assert!(!reconciler.has_active_visual_effects(&wm, 0));

        // Annotate w1 as `working` and w2 as `needs_approval`.
        wm.annotate_window(
            w1,
            AgentAnnotation {
                badge: Some("AI".into()),
                status: Some("working".into()),
                owner: Some("claude".into()),
                ..AgentAnnotation::default()
            },
        );
        wm.annotate_window(
            w2,
            AgentAnnotation {
                badge: Some("REVIEW".into()),
                status: Some("needs_approval".into()),
                owner: Some("claude".into()),
                ..AgentAnnotation::default()
            },
        );

        reconciler.reconcile(&wm, &mut scene, 0);
        assert!(reconciler.halo_node_for_window(w1).is_some());
        assert!(reconciler.badge_node_for_window(w1).is_some());
        assert!(reconciler.halo_node_for_window(w2).is_some());
        assert!(reconciler.badge_node_for_window(w2).is_some());
        assert!(reconciler.has_active_visual_effects(&wm, 0));

        // Verify Liquid Glass resolved on badge pills in paint order.
        let paint_t0 = scene.collect_paint_order();
        let glass_count = paint_t0.iter().filter(|n| n.glass.is_some()).count();
        assert_eq!(
            glass_count, 2,
            "expected 2 frosted Liquid Glass badge pills"
        );

        // Verify `working` halo breathes deterministically across `now_ms`.
        let border_t0 = match scene
            .get(reconciler.border_node_for_window(w1).unwrap())
            .unwrap()
            .kind
        {
            SceneNodeKind::HaloOutline { color, .. } => color,
            _ => panic!("expected a border ring"),
        };
        reconciler.reconcile(&wm, &mut scene, 600);
        let border_t600 = match scene
            .get(reconciler.border_node_for_window(w1).unwrap())
            .unwrap()
            .kind
        {
            SceneNodeKind::HaloOutline { color, .. } => color,
            _ => panic!("expected a border ring"),
        };
        assert!(
            (border_t0.g - border_t600.g).abs() > 0.02,
            "working halo must modulate smoothly with now_ms: t0={border_t0:?} t600={border_t600:?}"
        );

        // Clearing annotation removes all halo/badge nodes cleanly.
        wm.annotate_window(w1, AgentAnnotation::default());
        reconciler.reconcile(&wm, &mut scene, 650);
        assert!(reconciler.halo_node_for_window(w1).is_none());
        assert!(reconciler.badge_node_for_window(w1).is_none());
    }

    #[test]
    fn provenance_pulse_decays_deterministically_and_expires() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (w1, _) = wm.open_window("captured", "foot");

        let mut scene = SceneGraph::new();
        let mut reconciler = Fx::new(ReconcilerConfig {
            animate_layout: false,
            ..ReconcilerConfig::default()
        });
        reconciler.presence.pulse_duration_ms = 1_000;

        reconciler
            .presence
            .trigger(w1, ProvenanceKind::Capture, 100);
        reconciler.reconcile(&wm, &mut scene, 100);
        let p_node = reconciler
            .pulse_node_for_window(w1)
            .expect("provenance pulse node should exist at trigger time");
        let op_start = scene.get(p_node).unwrap().opacity;
        assert!((op_start - 1.0).abs() < 1e-3);

        // Halfway through decay window: still visible, attenuated intensity.
        reconciler.reconcile(&wm, &mut scene, 600);
        let op_mid = scene
            .get(reconciler.pulse_node_for_window(w1).unwrap())
            .unwrap()
            .opacity;
        assert!(op_mid > 0.1 && op_mid < op_start);

        // Past duration window: pruned cleanly.
        reconciler.reconcile(&wm, &mut scene, 1_150);
        assert!(reconciler.pulse_node_for_window(w1).is_none());
        assert!(reconciler.presence.active_pulse(w1, 1_150).is_none());
    }

    #[test]
    fn spatial_callouts_spotlight_and_expiration_reconcile_cleanly() {
        use poise_scene::{SpotlightConfig, WalkthroughGuide, WalkthroughStep};

        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (w1, _) = wm.open_window("editor", "helix");
        let (w2, _) = wm.open_window("terminal", "foot");

        let mut scene = SceneGraph::new();
        let mut reconciler = Fx::new(ReconcilerConfig {
            border_width: 2.0,
            corner_radius: 8.0,
            animate_layout: false,
            ..ReconcilerConfig::default()
        });

        // Baseline: zero overlay nodes.
        reconciler.reconcile(&wm, &mut scene, 100);
        assert_eq!(reconciler.projected_overlay_node_count(), 0);

        // Enable Spotlight on w1 + attach callouts with overflowing bounds & timed expiration.
        reconciler.overlays_mut().set_spotlight(SpotlightConfig {
            enabled: true,
            dim_opacity: 0.65,
            focus_windows: vec![w1],
            focus_regions: vec![],
        });
        reconciler.overlays_mut().set_callouts(
            vec![
                SpatialCallout {
                    id: "box-1".into(),
                    window_id: w1,
                    region: Rect::new(-40.0, 20.0, 1000.0, 200.0),
                    kind: CalloutKind::BoundingBox,
                    accent: CalloutAccent::Info,
                    label: Some("Review diff".into()),
                    step_index: Some(0),
                    expires_at_ms: Some(2_000),
                },
                SpatialCallout {
                    id: "card-1".into(),
                    window_id: w1,
                    region: Rect::new(40.0, 240.0, 200.0, 80.0),
                    kind: CalloutKind::CalloutCard,
                    accent: CalloutAccent::Warning,
                    label: Some("Verify tests".into()),
                    step_index: Some(0),
                    expires_at_ms: None,
                },
                SpatialCallout {
                    id: "beacon-1".into(),
                    window_id: w2,
                    region: Rect::new(80.0, 80.0, 0.0, 0.0),
                    kind: CalloutKind::PointerBeacon,
                    accent: CalloutAccent::Urgent,
                    label: None,
                    step_index: None,
                    expires_at_ms: None,
                },
            ],
            true,
        );

        reconciler.reconcile(&wm, &mut scene, 1_000);
        assert!(!reconciler.spotlight_node_ids().is_empty());
        assert!(reconciler.callout_node_ids("box-1").is_some());
        assert!(reconciler.callout_node_ids("card-1").is_some());
        assert!(reconciler.callout_node_ids("beacon-1").is_some());
        assert!(reconciler.has_active_visual_effects(&wm, 1_000));

        // Spotlight elevates w1's WindowGroup above the z=250 scrim while w2 remains dimmed below it.
        let z1 = scene
            .get(reconciler.group_node_for_window(w1).unwrap())
            .unwrap()
            .z_index;
        let z2 = scene
            .get(reconciler.group_node_for_window(w2).unwrap())
            .unwrap()
            .z_index;
        assert!(z1 > 250 && z2 < 250, "expected z1 ({z1}) > 250 > z2 ({z2})");

        // Verify box-1 primary outline is clamped to w1's window bounds.
        let w1_rect = wm.window_rect(w1).unwrap();
        let box_nodes = reconciler.callout_node_ids("box-1").unwrap();
        let primary_box = scene.get(box_nodes[1]).unwrap();
        assert!(
            primary_box.local_rect.x >= w1_rect.x - 0.5
                && primary_box.local_rect.right() <= w1_rect.right() + 0.5,
            "callout must clamp to window rect: box={:?} win={:?}",
            primary_box.local_rect,
            w1_rect
        );

        // Verify CalloutCard projected a LiquidGlassRect in paint order.
        let paint = scene.collect_paint_order();
        assert!(
            paint
                .iter()
                .any(|n| matches!(n.kind, SceneNodeKind::LiquidGlassRect { .. })
                    && n.glass.is_some()),
            "expected LiquidGlassRect callout card in paint order"
        );

        // At now_ms = 2_000, box-1 expires deterministically while card-1 & beacon-1 remain.
        reconciler.reconcile(&wm, &mut scene, 2_000);
        assert!(reconciler.callout_node_ids("box-1").is_none());
        assert!(reconciler.callout_node_ids("card-1").is_some());
        assert!(reconciler.callout_node_ids("beacon-1").is_some());

        // Guided walkthrough swaps overlays atomically and cleans up completely on stop.
        reconciler
            .overlays_mut()
            .start_walkthrough(WalkthroughGuide {
                id: "wt".into(),
                title: "Tour".into(),
                active_step: 0,
                steps: vec![WalkthroughStep {
                    title: Some("Only step".into()),
                    caption: "Focus terminal".into(),
                    spotlight: Some(SpotlightConfig {
                        enabled: true,
                        dim_opacity: 0.6,
                        focus_windows: vec![w2],
                        focus_regions: vec![],
                    }),
                    callouts: vec![SpatialCallout {
                        id: "wt-hl".into(),
                        window_id: w2,
                        region: Rect::new(10.0, 10.0, 150.0, 90.0),
                        kind: CalloutKind::Highlight,
                        accent: CalloutAccent::Success,
                        label: Some("Output".into()),
                        step_index: None,
                        expires_at_ms: None,
                    }],
                }],
            })
            .unwrap();
        reconciler.reconcile(&wm, &mut scene, 2_100);
        assert!(!reconciler.walkthrough_node_ids().is_empty());
        assert!(reconciler.callout_node_ids("wt-hl").is_some());
        assert!(reconciler.callout_node_ids("card-1").is_none());

        reconciler.overlays_mut().stop_walkthrough();
        reconciler.reconcile(&wm, &mut scene, 2_200);
        assert_eq!(reconciler.projected_overlay_node_count(), 0);
    }

    #[test]
    fn reconciler_projects_tab_bar_nodes_with_hover_and_zero_idle_churn() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (_w1, _) = wm.open_window("nvim — main.rs", "nvim");
        let (_w2, _) = wm.open_window("Alacritty", "alacritty");
        wm.apply(WmCommand::SetLayout(poise_wm::LayoutMode::Tabbed));

        let mut scene = SceneGraph::new();
        let mut reconciler = Fx::new(ReconcilerConfig {
            animate_layout: false,
            ..ReconcilerConfig::default()
        });
        reconciler.reconcile(&wm, &mut scene, 0);

        let initial_ids = reconciler.tab_bar_node_ids().to_vec();
        assert!(!initial_ids.is_empty());

        let paint = scene.collect_paint_order();
        let tab_slots: Vec<_> = paint
            .iter()
            .filter(|n| matches!(n.kind, SceneNodeKind::TabSlot { .. }))
            .collect();
        let text_labels: Vec<_> = paint
            .iter()
            .filter(|n| matches!(n.kind, SceneNodeKind::TextLabel { .. }))
            .collect();
        assert_eq!(tab_slots.len(), 2);
        assert_eq!(text_labels.len(), 2);

        // Idle reconcile must NOT recreate tab nodes or mark spurious damage.
        scene.damage.clear();
        reconciler.reconcile(&wm, &mut scene, 16);
        assert_eq!(reconciler.tab_bar_node_ids(), initial_ids.as_slice());
        assert!(!scene.damage.is_dirty());

        // Hovering an inactive tab updates the tab bar nodes cleanly.
        let bars = wm.visible_tab_bars();
        assert!(reconciler.set_hovered_tab(Some(slot_key(&bars[0].tabs[0]))));
        reconciler.reconcile(&wm, &mut scene, 32);
        assert_ne!(reconciler.tab_bar_node_ids(), initial_ids.as_slice());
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
    fn sway_title_bars_follow_the_font_and_the_client_colours() {
        let mut titles = TitleBars {
            padding_h: 16.0,
            padding_v: 10.0,
            border_thickness: 1.0,
            align: poise_types::TitleAlign::Center,
            ..TitleBars::default()
        };
        titles.urgent.background = poise_math::Srgba::new(1.0, 0.0, 0.0, 1.0);
        let config = ReconcilerConfig {
            animate_layout: false,
            titles: Some(titles),
            font: FontDescription::parse("Sans Medium 10"),
            text_measure: Some(Arc::new(FixedMeasure)),
            ..ReconcilerConfig::default()
        };
        assert_eq!(
            config.title_bar_height(),
            37.0,
            "17 + 2 × 10, the border inside"
        );

        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let mut fx = Fx::new(config);
        wm.take_look_metrics(&fx.config.metrics());
        let (a, _) = wm.open_window("abcd", "foot");
        wm.apply(WmCommand::SetLayout(poise_wm::LayoutMode::Tabbed));
        let (b, _) = wm.open_window("b", "foot");
        let _ = wm.set_urgent(a, true);
        let mut scene = SceneGraph::new();
        fx.reconcile(&wm, &mut scene, 0);

        let paint = scene.collect_paint_order();
        let slots: Vec<_> = paint
            .iter()
            .filter_map(|n| match n.kind {
                SceneNodeKind::TabSlot { window, color, .. } => Some((window, color, n.local_rect)),
                _ => None,
            })
            .collect();
        assert_eq!(slots.len(), 2);
        // The bar is 37 high and the background lies inside of the 1 px frame.
        let (_, urgent_bg, urgent_rect) = slots[0];
        assert_eq!(slots[0].0, Some(a));
        assert_eq!(urgent_rect.h, 35.0);
        assert_eq!(urgent_bg, titles.urgent.background.to_linear());
        assert_eq!(slots[1].0, Some(b));
        assert_eq!(slots[1].1, titles.focused.background.to_linear());
        let content = fx.content_of(&wm, b, 0);
        assert_eq!(content.y - urgent_rect.y, 36.0 + fx.config.border_width);

        // "abcd" is 32 px wide, centred in its tab.
        let label = paint
            .iter()
            .find_map(|n| match &n.kind {
                SceneNodeKind::TextLabel { text, color, .. } if text == "abcd" => {
                    Some((*color, n.local_rect))
                }
                _ => None,
            })
            .expect("a title");
        assert_eq!(label.0, titles.urgent.text.to_linear());
        let tab_x = urgent_rect.x - 1.0;
        let tab_w = urgent_rect.w + 2.0;
        let left = ((tab_w - 32.0) / 2.0).floor();
        assert_eq!(label.1.x - tab_x, left);
        assert_eq!(label.1.w, tab_w - left - 16.0);
    }

    #[test]
    fn only_the_desktop_is_behind_a_window() {
        let mut wm = WmState::new();
        wm.add_output("eDP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (unfocused, _) = wm.open_window("a", "A");
        wm.open_window("b", "B");
        let mut scene = SceneGraph::new();
        let mut reconciler = Fx::new(ReconcilerConfig {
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
        let mut reconciler = Fx::new(ReconcilerConfig {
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

        // Exact swaypplet-jump sequence: stage ws 2 off right edge, recede ws 1 left, pull ws 2 center.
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
        // Duplicate commands (as swaypplet sends) must not clobber staged entry.
        let (_, res) = wm.run_commands(
            r#"workspace_transform "1" 0.8 0.85 -1061 0; workspace_transform "2" 0.8 1 0 0"#,
        );
        assert!(res.iter().all(Result::is_ok), "duplicate row commands");

        // Mid-flight: ws 2 enters from dx=+1061 (positive x) and fades in smoothly via its WindowGroup Mat4.
        // Space motion runs on the scene's springs, which start a frame after the group is made.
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

    /// swaypplet's switcher leaves every workspace it did not pick at alpha 0, the one it came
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
        let mut reconciler = Fx::new(ReconcilerConfig {
            animate_layout: true,
            ..ReconcilerConfig::default()
        });
        let mut now = 0;
        let mut settle = |wm: &WmState, scene: &mut SceneGraph, reconciler: &mut Fx| {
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
            // Commit, in swaypplet's order: the ones not picked fade out first, then the switch,
            // then the picked one grows.
            r#"workspace_transform "1" 0.8 0 -1061 0; workspace 2; workspace_transform "2" 1 1 0 0"#,
        ];
        for cmd in cmds {
            let (_, res) = wm.run_commands(cmd);
            assert!(res.iter().all(Result::is_ok), "{cmd}");
            settle(&wm, &mut scene, &mut reconciler);
        }
        let drawn = |scene: &SceneGraph, reconciler: &Fx, w: WindowId| {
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
        let mut reconciler = Fx::new(ReconcilerConfig {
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
        let mut fx = Fx::new(ReconcilerConfig {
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
        // Global blur & shadow start disabled; override only w1 on.
        let mut reconciler = Fx::new(ReconcilerConfig {
            animate_layout: false,
            blur: WindowBlur {
                enabled: false,
                ..WindowBlur::default()
            },
            shadow: WindowShadow {
                enabled: false,
                ..WindowShadow::default()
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

        // Exiting fullscreen restores per-window effects; enabling global and disabling w2 works too.
        let (_, res) = wm.run_commands(r#"[app_id="foot"] fullscreen disable"#);
        assert!(res.iter().all(Result::is_ok));
        reconciler.config.blur.enabled = true;
        reconciler.config.shadow.enabled = true;
        let (_, res) = wm.run_commands(r#"[app_id="firefox"] blur disable, shadows disable"#);
        assert!(res.iter().all(Result::is_ok));
        reconciler.reconcile(&wm, &mut scene, 32);
        assert!(scene.get(w1_nodes.blur_node).unwrap().visible);
        assert!(scene.get(w1_nodes.shadow_node).unwrap().visible);
        assert!(!scene.get(w2_nodes.blur_node).unwrap().visible);
        assert!(!scene.get(w2_nodes.shadow_node).unwrap().visible);
    }

    #[test]
    fn glass_tab_strip_projects_liquid_glass_rect_when_configured_and_zero_churn() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (_w1, _) = wm.open_window("Editor", "nvim");
        let (_w2, _) = wm.open_window("Terminal", "foot");
        wm.apply(WmCommand::SetLayout(poise_wm::LayoutMode::Tabbed));

        let mut scene = SceneGraph::new();
        let mut reconciler = Fx::new(ReconcilerConfig {
            animate_layout: false,
            ..ReconcilerConfig::default()
        });
        reconciler.reconcile(&wm, &mut scene, 0);

        // Without `tab-strip` layer_effects, tab bar uses SolidRect (no LiquidGlassRect).
        assert!(
            !scene
                .collect_paint_order()
                .iter()
                .any(|n| matches!(n.kind, SceneNodeKind::LiquidGlassRect { .. })),
            "default tab strip must not emit LiquidGlassRect"
        );

        // Configure `tab-strip` glass material: track becomes LiquidGlassRect with ResolvedGlass,
        // inactive TabSlot stays present for hit-testing with transparent fill.
        let (_, res) = wm.run_commands(
            r#"layer_effects "tab-strip" "liquid_glass enable; liquid_glass_surface squircle; liquid_glass_fill_key #32302f; liquid_glass_fill_key_alpha 0.5""#,
        );
        assert!(res.iter().all(Result::is_ok));
        reconciler.reconcile(&wm, &mut scene, 16);

        let glass_ids = reconciler.tab_bar_node_ids().to_vec();
        let paint = scene.collect_paint_order();
        let glass_node = paint
            .iter()
            .find(|n| matches!(n.kind, SceneNodeKind::LiquidGlassRect { .. }))
            .expect("expected LiquidGlassRect tab strip");
        let resolved = glass_node.glass.as_ref().expect("resolved glass");
        assert_eq!(resolved.material.fill_color, "#32302f");
        assert!((resolved.material.fill_alpha - 0.5).abs() < 0.01);

        let slots: Vec<_> = paint
            .iter()
            .filter_map(|n| match n.kind {
                SceneNodeKind::TabSlot { focused, color, .. } => Some((focused, color)),
                _ => None,
            })
            .collect();
        assert_eq!(slots.len(), 2);
        assert!(
            slots.iter().any(|(focused, c)| *focused && c.a > 0.2),
            "focused tab pill should be visible over glass"
        );
        assert!(
            slots.iter().any(|(focused, c)| !*focused && c.a == 0.0),
            "inactive tab slot should be transparent on glass while remaining hit-testable"
        );

        // Idle reconcile must not churn tab bar nodes.
        reconciler.reconcile(&wm, &mut scene, 32);
        assert_eq!(reconciler.tab_bar_node_ids(), glass_ids.as_slice());

        // Disabling `tab-strip` glass reverts back to plain SolidRect track.
        let (_, res) = wm.run_commands(r#"layer_effects "tab-strip" "liquid_glass disable""#);
        assert!(res.iter().all(Result::is_ok));
        reconciler.reconcile(&wm, &mut scene, 48);
        assert!(
            !scene
                .collect_paint_order()
                .iter()
                .any(|n| matches!(n.kind, SceneNodeKind::LiquidGlassRect { .. })),
            "disabling tab-strip glass should remove LiquidGlassRect"
        );
    }

    #[test]
    fn tiled_open_waits_for_buffer_and_scales_while_tabbed_fades_only() {
        let mut wm = WmState::new();
        let out_rect = Rect::new(0.0, 0.0, 1280.0, 720.0);
        wm.add_output("DP-1", out_rect, 1.0);

        let mut scene = SceneGraph::new();
        let mut reconciler = Fx::new(ReconcilerConfig {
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

        // First frame with buffer starts tiled scale+fade open animation at t=10ms via WindowGroup Mat4.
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
        // Mid-flight tabbed open: opacity fades, scale stays strictly 1.0 and width flush with tab bar!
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
        let mut reconciler = Fx::new(ReconcilerConfig {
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
        let mut reconciler = Fx::new(ReconcilerConfig {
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
        let mut reconciler = Fx::new(ReconcilerConfig::default());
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
            let content = reconciler.content_of(&wm, f, 2000);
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
        let mut fx = Fx::new(ReconcilerConfig::default());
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
        let mut fx = Fx::new(ReconcilerConfig::default());
        let mut now = 0;
        let mut settle = |fx: &mut Fx, wm: &WmState, scene: &mut SceneGraph| {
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
        let mut fx = Fx::new(ReconcilerConfig::default());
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
        let preview = fx.look.previews.first().expect("drawn").1.node;
        let node = scene.get(preview).expect("node");
        assert!(matches!(node.kind, SceneNodeKind::SolidRect { .. }));
        assert_eq!(node.local_rect, wm.snap.preview.expect("preview").rect);
        let group = fx.look.group_node_for_window(w1).expect("group");
        assert!(node.z_index > scene.get(group).unwrap().z_index);
        assert!(scene.node_view(preview).expect("view").opacity > 0.95);

        wm.end_floating_drag(w1);
        for _ in 0..120 {
            now += 16;
            fx.reconcile(&wm, &mut scene, now);
            scene.tick(1.0 / 60.0);
        }
        assert!(fx.look.previews.is_empty());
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
        let mut fast = (Fx::new(config.clone()), SceneGraph::new());
        let mut full = (Fx::new(config), SceneGraph::new());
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
                        let content = fx.content_of(wm, w, now);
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

    /// The settle rule (step 7c): while the engine holds a layout change, the held windows and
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
        let mut fast = (Fx::new(config.clone()), SceneGraph::new());
        let mut full = (Fx::new(config), SceneGraph::new());
        let (a, _) = wm.open_window("a", "foot");
        let (b, _) = wm.open_window("b", "foot");
        let (c, _) = wm.open_window("c", "foot");
        let _ = wm.run_commands("move to workspace 2");
        let _ = wm.run_commands("workspace 1");
        let mut now = 0u64;
        fn frame(
            fast: &mut (Fx, SceneGraph),
            full: &mut (Fx, SceneGraph),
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
        let drawn = |fx: &Fx, scene: &SceneGraph, w: WindowId| -> Rect {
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

    /// A switcher fades workspace 1 out and workspace 2 in (swaypplet's Meta+Tab), as
    /// `poise-harness/tests/workspace_switch_visible.rs` does: the windows of a fading space are
    /// drawn or hidden as the space's fade, a spring in the scene, crosses zero, with nothing else
    /// changed. A pass that skips windows at rest must still see that.
    #[test]
    fn a_switcher_fade_draws_every_frame_as_a_full_pass_does() {
        let config = ReconcilerConfig::default();
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1920.0, 1080.0), 1.0);
        let mut fast = (Fx::new(config.clone()), SceneGraph::new());
        let mut full = (Fx::new(config), SceneGraph::new());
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
                        let content = fx.content_of(wm, w, now);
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
        let mut reconciler = Fx::new(ReconcilerConfig {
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
            reconciler.halo_node_for_window(w1),
            reconciler.badge_node_for_window(w1),
        ]
        .into_iter()
        .flatten()
        {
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

    fn settle_fx() -> Fx {
        Fx::new(ReconcilerConfig {
            border_width: 4.0,
            settle_timeout_ms: crate::settle::SETTLE_TIMEOUT_MS,
            ..ReconcilerConfig::default()
        })
    }

    fn commit(scene: &mut SceneGraph, reconciler: &Fx, window: WindowId, id: u64, w: u32) {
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

    fn group_of(scene: &SceneGraph, reconciler: &Fx, window: WindowId) -> (bool, Rect) {
        let n = scene
            .get(reconciler.window_nodes[&window].group_node)
            .unwrap();
        (n.visible, n.local_rect)
    }

    /// Reconcile and step springs a frame at a time from `t`, `frames` times, checking every frame
    /// that where `new` and `old` overlap, `new` is below. Returns the time after.
    fn run_frames(
        scene: &mut SceneGraph,
        reconciler: &mut Fx,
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
        let mut reconciler = settle_fx();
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
        let z = |scene: &SceneGraph, reconciler: &Fx, w: WindowId| {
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

    /// A window that is hidden (a tab, the scratchpad) fades out with its ring, not without it.
    #[test]
    fn a_hidden_window_fades_out_with_its_ring() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let mut scene = SceneGraph::new();
        let mut reconciler = settle_fx();
        let (w1, _) = wm.open_window("one", "app");
        let (_, res) = wm.run_commands("layout tabbed");
        assert!(res.iter().all(Result::is_ok));
        reconciler.reconcile(&wm, &mut scene, 0);
        commit(&mut scene, &reconciler, w1, 1, 1280);
        let t = run_frames(&mut scene, &mut reconciler, &wm, (w1, w1), 16, 60);
        let border = reconciler.border_node_for_window(w1).unwrap();
        let ring = scene.get(border).unwrap().local_rect;

        let (w2, _) = wm.open_window("two", "app");
        reconciler.reconcile(&wm, &mut scene, t);
        commit(&mut scene, &reconciler, w2, 2, 1280);
        reconciler.reconcile(&wm, &mut scene, t + 60);
        let ghost = &reconciler.closing_windows[0];
        assert_eq!(ghost.source_window, Some(w1));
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

    #[test]
    fn a_new_window_that_never_commits_applies_the_layout_after_the_timeout() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let mut scene = SceneGraph::new();
        let mut reconciler = settle_fx();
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
        let mut reconciler = settle_fx();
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
        let mut reconciler = Fx::new(ReconcilerConfig::default());
        let (w1, _) = wm.open_window("one", "app");
        reconciler.reconcile(&wm, &mut scene, 0);
        assert!(group_of(&scene, &reconciler, w1).0);
        assert!(!reconciler.is_settling());
    }

    /// A drag step that writes one window alone leaves the scene as a full pass does, node for
    /// node, also with a halo, a badge and a glow on the window.
    #[test]
    fn moving_the_held_window_alone_draws_what_a_full_pass_draws() {
        moving_the_held_window_alone_draws_what_a_full_pass_draws_with(None);
    }

    #[test]
    fn moving_the_held_window_alone_draws_what_a_full_pass_draws_in_the_edge_look() {
        moving_the_held_window_alone_draws_what_a_full_pass_draws_with(Some(EdgeStyle {
            shadows: true,
            ..EdgeStyle::default()
        }));
    }

    fn moving_the_held_window_alone_draws_what_a_full_pass_draws_with(edge: Option<EdgeStyle>) {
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
            shadow: WindowShadow {
                enabled: true,
                offset: [2.0, 5.0],
                ..WindowShadow::default()
            },
            edge,
            ..ReconcilerConfig::default()
        };
        let (mut cheap, mut full) = (Fx::new(config.clone()), Fx::new(config));
        let (mut scene, mut whole) = (SceneGraph::new(), SceneGraph::new());
        let mut now = 0;
        let mut both = |wm: &WmState, cheap: &mut Fx, scene: &mut SceneGraph, frames: u32| {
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
        // The edge look lifts the window at first, which takes full passes.
        let lifting = if edge.is_some() { 30 } else { 1 };
        both(&wm, &mut cheap, &mut scene, lifting);
        for step in 1_u8..30 {
            let from = cheap.cache.builds();
            // Two motions before the frame count as one move.
            wm.update_floating_drag(held, at(f32::from(step) * 3.0, 0.0));
            wm.update_floating_drag(held, at(f32::from(step) * 5.0, f32::from(step) * 2.0));
            assert!(
                cheap.move_held(&wm, &mut scene, from, u64::from(step)),
                "step {step} moves one window"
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
}
