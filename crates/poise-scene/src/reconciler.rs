use std::collections::{BTreeMap, BTreeSet};

use poise_math::{LinearRgba, Mat4, Oklch, Rect, Spring, SpringConfig, SpringUnit, Squircle};
use poise_wm::{
    AgentAnnotation, GlassSurfaceKind, LayerEffects, LayoutMode, NodeId, TabBarLayout, WindowBlur,
    WindowId, WindowShadow, WmState, WorkspaceId,
};
use serde::{Deserialize, Serialize};

use crate::graph::{CrossfadeParams, SceneGraph, SceneNodeId, SceneNodeKind};
use crate::overlay::{
    CalloutAccent, CalloutKind, OverlayState, SpatialCallout, clamp_local_rect, project_local_rect,
};
use crate::surface::{BufferHandle, ResizeSnapshot, SurfaceId};

/// Default decay window for a visual provenance pulse triggered by AI observation/actions.
pub const DEFAULT_PROVENANCE_PULSE_MS: u64 = 1_200;

/// Canonical AI-agent visual presence status projected from `WindowMeta::annotation`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentStatus {
    /// Luminous cyan/teal Oklch halo with deterministic time-phase breathing modulation.
    Working,
    /// Warm amber/gold Oklch halo with higher-contrast luminous rim awaiting human approval.
    NeedsApproval,
    /// Crisp emerald Oklch halo indicating completed agent work.
    Done,
    /// Vivid coral/crimson Oklch halo indicating agent failure or blocked state.
    Error,
    /// Soft violet-indigo Oklch halo indicating passive observation or generic annotation.
    Observing,
}

impl AgentStatus {
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "working" | "running" | "in_progress" | "busy" | "active" => Some(Self::Working),
            "needs_approval" | "approval" | "waiting" | "pending" | "review" => {
                Some(Self::NeedsApproval)
            }
            "done" | "complete" | "completed" | "ready" | "success" | "ok" | "checked" => {
                Some(Self::Done)
            }
            "error" | "failed" | "fail" | "blocked" => Some(Self::Error),
            "observing" | "watching" | "inspecting" | "peek" => Some(Self::Observing),
            _ => None,
        }
    }

    #[must_use]
    pub fn from_annotation(annotation: &AgentAnnotation) -> Option<Self> {
        if annotation.is_empty() {
            return None;
        }
        annotation
            .status
            .as_deref()
            .and_then(Self::parse)
            .or(Some(Self::Observing))
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::NeedsApproval => "needs_approval",
            Self::Done => "done",
            Self::Error => "error",
            Self::Observing => "observing",
        }
    }

    #[must_use]
    pub const fn is_animated(self) -> bool {
        matches!(self, Self::Working | Self::Observing)
    }

    /// Deterministic breathing modulation factor in `[0.0, 1.0]` driven by `now_ms`.
    #[must_use]
    pub fn breath_phase(self, now_ms: u64) -> f32 {
        let period_secs = match self {
            Self::Working => 2.4_f32,
            Self::Observing => 3.2_f32,
            _ => return 0.5,
        };
        let t = (now_ms as f32) / 1000.0;
        ((t * std::f32::consts::TAU / period_secs).sin() * 0.5 + 0.5).clamp(0.0, 1.0)
    }

    /// Perceptually uniform Oklch halo border color at `now_ms`.
    #[must_use]
    pub fn border_oklch(self, now_ms: u64) -> Oklch {
        match self {
            Self::Working => {
                let p = self.breath_phase(now_ms);
                Oklch::new(0.68 + 0.16 * p, 0.13 + 0.05 * p, 195.0, 1.0)
            }
            Self::NeedsApproval => Oklch::new(0.82, 0.17, 74.0, 1.0),
            Self::Done => Oklch::new(0.76, 0.16, 152.0, 1.0),
            Self::Error => Oklch::new(0.67, 0.21, 25.0, 1.0),
            Self::Observing => {
                let p = self.breath_phase(now_ms);
                Oklch::new(0.70 + 0.08 * p, 0.12 + 0.03 * p, 275.0, 1.0)
            }
        }
    }

    /// Brighter indicator dot Oklch color rendered inside the frosted Liquid Glass corner pill.
    #[must_use]
    pub fn dot_oklch(self, now_ms: u64) -> Oklch {
        let base = self.border_oklch(now_ms);
        Oklch::new(
            (base.l + 0.08).min(0.94),
            (base.c + 0.02).min(0.24),
            base.h,
            1.0,
        )
    }

    /// Subtle dark status-tinted glass fill hex for `LayerEffects::fill_color`.
    #[must_use]
    pub const fn glass_fill_hex(self) -> &'static str {
        match self {
            Self::Working => "#0d222b",
            Self::NeedsApproval => "#2c200d",
            Self::Done => "#0e261b",
            Self::Error => "#2c1116",
            Self::Observing => "#191730",
        }
    }

    /// Build a Liquid Glass material preset for this status indicator pill.
    #[must_use]
    pub fn badge_glass_material(self) -> LayerEffects {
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
            fill_color: self.glass_fill_hex().to_string(),
            fill_alpha: 0.44,
            ..LayerEffects::default()
        }
    }

    /// Optional high-contrast inner/outer specular rim override (`NeedsApproval` & `Error`).
    #[must_use]
    pub fn contrast_rim(self) -> Option<(Oklch, f32, f32)> {
        match self {
            Self::NeedsApproval => Some((Oklch::new(0.92, 0.15, 82.0, 0.96), 2.2, 0.34)),
            Self::Error => Some((Oklch::new(0.78, 0.20, 22.0, 0.90), 1.8, 0.24)),
            _ => None,
        }
    }
}

/// Kind of AI-agent action that triggered a visual provenance pulse on a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProvenanceKind {
    /// An AI agent visually captured/observed this window (`capture_window`).
    Capture,
    /// An AI agent arranged, moved, resized, or modified this window via a transaction.
    Arrange,
    /// An AI agent injected capability-scoped virtual pointer or keyboard input into this window.
    Input,
}

impl ProvenanceKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Capture => "capture",
            Self::Arrange => "arrange",
            Self::Input => "input",
        }
    }

    #[must_use]
    pub const fn pulse_oklch(self) -> Oklch {
        match self {
            Self::Capture => Oklch::new(0.89, 0.16, 200.0, 1.0),
            Self::Arrange => Oklch::new(0.86, 0.17, 155.0, 1.0),
            Self::Input => Oklch::new(0.87, 0.19, 300.0, 1.0),
        }
    }
}

/// Deterministic bounded-decay visual provenance pulse attached to a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProvenancePulse {
    pub window: WindowId,
    pub kind: ProvenanceKind,
    pub started_ms: u64,
    pub duration_ms: u64,
}

impl ProvenancePulse {
    /// Smoothly decaying pulse intensity in `[0.0, 1.0]` at `now_ms`.
    #[must_use]
    pub fn intensity_at(&self, now_ms: u64) -> f32 {
        if self.duration_ms == 0 || now_ms < self.started_ms {
            return 0.0;
        }
        let elapsed = now_ms - self.started_ms;
        if elapsed >= self.duration_ms {
            return 0.0;
        }
        let t = (elapsed as f32) / (self.duration_ms as f32);
        (1.0 - t).powf(1.5).clamp(0.0, 1.0)
    }

    #[must_use]
    pub fn is_active_at(&self, now_ms: u64) -> bool {
        self.intensity_at(now_ms) > 0.005
    }
}

/// Visual tuning for `SceneReconciler`.
#[derive(Debug, Clone)]
pub struct ReconcilerConfig {
    pub spring: SpringConfig,
    pub border_width: f32,
    pub floating_border_width: Option<f32>,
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
    pub provenance_duration_ms: u64,
}

impl Default for ReconcilerConfig {
    fn default() -> Self {
        Self {
            spring: SpringConfig::snappy(),
            border_width: 2.0,
            floating_border_width: None,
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
            provenance_duration_ms: DEFAULT_PROVENANCE_PULSE_MS,
        }
    }
}

impl ReconcilerConfig {
    fn window_corner(&self, radius: f32) -> Squircle {
        Squircle::new(radius, self.corner_exponent)
    }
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
    provenance_node: Option<SceneNodeId>,
}

impl WindowNodes {
    fn remove_all(self, scene: &mut SceneGraph) {
        // Removing the unified WindowGroup recursively removes all child visual & subsurface nodes.
        scene.remove_node(self.group_node);
    }
}

/// Active compositor-side presentation transform for one workspace (from `workspace_transform`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ActiveWorkspaceTransform {
    pub scale: f32,
    pub alpha: f32,
    pub dx: f32,
    pub dy: f32,
    pub output_rect: Rect,
    /// `true` when this workspace is not the active workspace of its output, only peeking.
    pub peeking: bool,
}

impl ActiveWorkspaceTransform {
    /// Express this workspace transform as a single `Mat4` (scale about `output_rect.center()`
    /// followed by `(dx, dy)` translation).
    #[must_use]
    pub fn to_mat4(&self) -> Mat4 {
        Mat4::translation(self.dx, self.dy, 0.0)
            * Mat4::scale_around(self.scale, self.scale, self.output_rect.center())
    }

    /// Scale `r` about `self.output_rect`'s center and offset by `(self.dx, self.dy)`.
    #[must_use]
    pub fn transform_rect(&self, r: Rect) -> Rect {
        let cx = self.output_rect.x + self.output_rect.w * 0.5;
        let cy = self.output_rect.y + self.output_rect.h * 0.5;
        Rect::new(
            cx + (r.x - cx) * self.scale + self.dx,
            cy + (r.y - cy) * self.scale + self.dy,
            (r.w * self.scale).max(1.0),
            (r.h * self.scale).max(1.0),
        )
    }
}

#[derive(Debug, Clone)]
struct WorkspaceTransformAnim {
    scale: Spring,
    alpha: Spring,
    dx: Spring,
    dy: Spring,
    output_rect: Rect,
    entry_id: u64,
    last_revision: u64,
    hidden: bool,
}

impl WorkspaceTransformAnim {
    fn new(
        start: (f64, f64, f64, f64),
        target: (f64, f64, f64, f64),
        scalar_cfg: SpringConfig,
        offset_cfg: SpringConfig,
        output_rect: Rect,
        entry_id: u64,
        revision: u64,
    ) -> Self {
        let mut scale = Spring::new(start.0, scalar_cfg);
        scale.set_target(target.0);
        let mut alpha = Spring::new(start.1, scalar_cfg);
        alpha.set_target(target.1);
        let mut dx = Spring::new(start.2, offset_cfg);
        dx.set_target(target.2);
        let mut dy = Spring::new(start.3, offset_cfg);
        dy.set_target(target.3);
        Self {
            scale,
            alpha,
            dx,
            dy,
            output_rect,
            entry_id,
            last_revision: revision,
            hidden: false,
        }
    }

    fn set_targets(&mut self, target: (f64, f64, f64, f64)) {
        self.scale.set_target(target.0);
        self.alpha.set_target(target.1);
        self.dx.set_target(target.2);
        self.dy.set_target(target.3);
    }

    fn snap_to_targets(&mut self) {
        self.scale.snap_to(self.scale.target);
        self.alpha.snap_to(self.alpha.target);
        self.dx.snap_to(self.dx.target);
        self.dy.snap_to(self.dy.target);
    }

    fn step(&mut self, dt_secs: f64) -> bool {
        let a = self.scale.step(dt_secs);
        let b = self.alpha.step(dt_secs);
        let c = self.dx.step(dt_secs);
        let d = self.dy.step(dt_secs);
        a || b || c || d
    }

    fn is_settled(&self) -> bool {
        self.scale.is_settled()
            && self.alpha.is_settled()
            && self.dx.is_settled()
            && self.dy.is_settled()
    }

    fn is_effectively_identity(&self) -> bool {
        self.is_settled()
            && (self.scale.value - 1.0).abs() <= 0.002
            && (self.alpha.value - 1.0).abs() <= 0.002
            && self.dx.value.abs() <= 0.5
            && self.dy.value.abs() <= 0.5
    }
}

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
    /// `1 - (1 - e)^2` on grow, linear on mixed-sign scaled crossfade).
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
        let eased = 1.0 - (1.0 - t).powi(3);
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
    from_rect: Rect,
    to_rect: Rect,
    started_ms: u64,
    duration_ms: f32,
    snapshot: ResizeSnapshot,
    /// `true` when driven by incremental keyboard `resize grow|shrink` (`Alt+Super+Arrows`),
    /// running all affected siblings in lockstep on a snappy ~0.35× spring.
    snappy_spring: bool,
}

impl ResizeCrossfadeAnim {
    fn progress(&self, current_rect: Rect, now_ms: u64) -> f32 {
        let total = ((self.to_rect.w - self.from_rect.w).abs())
            .max((self.to_rect.h - self.from_rect.h).abs());
        let time_p = ((now_ms.saturating_sub(self.started_ms) as f32) / self.duration_ms.max(1.0))
            .clamp(0.0, 1.0);
        if total > 1.0 {
            let rem = ((self.to_rect.w - current_rect.w).abs())
                .max((self.to_rect.h - current_rect.h).abs());
            let geom_p = (1.0 - rem / total).clamp(0.0, 1.0);
            // If `reconcile` runs before springs step on frame 0, avoid jumping ahead;
            // otherwise follow geometric spring travel smoothly.
            geom_p.max(time_p * 0.25).min(1.0)
        } else {
            time_p
        }
    }

    /// Edge-color overhang fill opacity for grow animations (SwayFX PR #54):
    /// - Only active on pure `Grow` (not `Shrink` or `Mixed`).
    /// - Drops immediately once the client has committed 2 new frames since resize started.
    /// - If the client doesn't redraw, fades out smoothly over the last 30% of the animation.
    fn edge_fill_alpha(&self, progress: f32, current_commit_count: u64) -> f32 {
        if self.kind != ResizeKind::Grow {
            return 0.0;
        }
        let post_commits = current_commit_count.saturating_sub(self.snapshot.commit_count);
        if post_commits >= 2 {
            return 0.0;
        }
        let p = progress.clamp(0.0, 1.0);
        if p < 0.7 {
            1.0
        } else {
            ((1.0 - p) / 0.3).clamp(0.0, 1.0)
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
}

fn is_in_tabbed_or_stacked(wm: &WmState, node_id: NodeId) -> bool {
    wm.containers
        .get(&node_id)
        .and_then(|c| c.parent)
        .and_then(|p| wm.containers.get(&p))
        .is_some_and(|p| {
            matches!(
                p.layout_mode(),
                Some(LayoutMode::Tabbed | LayoutMode::Stacked)
            )
        })
}

/// Diffs `poise-wm` logical state into `poise-scene` spring-animated presentation nodes,
/// living Oklch agent presence halos, frosted Liquid Glass status pills, visual provenance pulses,
/// spotlight focus dimming scrims, spatial callouts, and guided walkthrough HUD overlays.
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
    interactive_resize_window: Option<WindowId>,
    last_resize_command_seq: u64,
    provenance_pulses: BTreeMap<WindowId, ProvenancePulse>,
    workspace_transforms: BTreeMap<WorkspaceId, WorkspaceTransformAnim>,
    last_reconcile_ms: Option<u64>,
    overlays: OverlayState,
    spotlight_nodes: Vec<SceneNodeId>,
    callout_nodes: BTreeMap<String, Vec<SceneNodeId>>,
    walkthrough_nodes: Vec<SceneNodeId>,
    tab_bar_nodes: Vec<SceneNodeId>,
    hovered_tab: Option<(NodeId, NodeId)>,
    last_tab_bars: Vec<TabBarLayout>,
    last_tab_heights: Vec<i32>,
    last_tab_extras: Vec<(f32, f32, Option<Rect>)>,
    last_tab_hover: Option<(NodeId, NodeId)>,
    last_tab_style: Option<(Oklch, Oklch, f32)>,
    last_tab_glass: Option<poise_wm::LayerEffects>,
}

impl SceneReconciler {
    #[must_use]
    pub fn new(config: ReconcilerConfig) -> Self {
        Self {
            config,
            background_node: None,
            window_nodes: BTreeMap::new(),
            window_surfaces: BTreeMap::new(),
            window_visuals: BTreeMap::new(),
            open_anims: BTreeMap::new(),
            resize_crossfades: BTreeMap::new(),
            closing_windows: Vec::new(),
            interactive_resize_window: None,
            last_resize_command_seq: 0,
            provenance_pulses: BTreeMap::new(),
            workspace_transforms: BTreeMap::new(),
            last_reconcile_ms: None,
            overlays: OverlayState::default(),
            spotlight_nodes: Vec::new(),
            callout_nodes: BTreeMap::new(),
            walkthrough_nodes: Vec::new(),
            tab_bar_nodes: Vec::new(),
            hovered_tab: None,
            last_tab_bars: Vec::new(),
            last_tab_heights: Vec::new(),
            last_tab_extras: Vec::new(),
            last_tab_hover: None,
            last_tab_style: None,
            last_tab_glass: None,
        }
    }

    /// Mark the window currently being resized by a direct pointer drag (`Mod4+RightClick`) so
    /// it tracks 1:1 with zero animation lag (SwayFX PR #48).
    pub fn set_interactive_resize(&mut self, window: Option<WindowId>) {
        self.interactive_resize_window = window;
        if let Some(win) = window {
            self.resize_crossfades.remove(&win);
            self.open_anims.remove(&win);
        }
    }

    /// Buffer IDs still referenced by active resize crossfade snapshots or closing/hiding ghosts
    /// so backend texture GC keeps their GPU textures alive until transitions settle.
    #[must_use]
    pub fn retained_buffer_ids(&self) -> Vec<u64> {
        let mut ids = Vec::with_capacity(self.resize_crossfades.len() + self.closing_windows.len());
        for anim in self.resize_crossfades.values() {
            ids.push(anim.snapshot.buffer.id);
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

    /// Set the currently pointer-hovered `(container_id, child_id)` tab slot for subtle highlight.
    /// Returns `true` if the hovered tab changed.
    pub fn set_hovered_tab(&mut self, hovered: Option<(NodeId, NodeId)>) -> bool {
        if self.hovered_tab == hovered {
            return false;
        }
        self.hovered_tab = hovered;
        true
    }

    /// Return the currently pointer-hovered `(container_id, child_id)` tab slot, if any.
    #[must_use]
    pub const fn hovered_tab(&self) -> Option<(NodeId, NodeId)> {
        self.hovered_tab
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
        &mut self.overlays
    }

    /// Return all scene node IDs currently projected for Spotlight Focus Dimming.
    #[must_use]
    pub fn spotlight_node_ids(&self) -> &[SceneNodeId] {
        &self.spotlight_nodes
    }

    /// Return scene node IDs currently projected for a specific [`SpatialCallout`] `id`.
    #[must_use]
    pub fn callout_node_ids(&self, id: &str) -> Option<&[SceneNodeId]> {
        self.callout_nodes.get(id).map(Vec::as_slice)
    }

    /// Return all scene node IDs currently projected for the active walkthrough HUD bar.
    #[must_use]
    pub fn walkthrough_node_ids(&self) -> &[SceneNodeId] {
        &self.walkthrough_nodes
    }

    /// Total number of projected overlay scene nodes (spotlight + callouts + walkthrough HUD).
    #[must_use]
    pub fn projected_overlay_node_count(&self) -> usize {
        self.spotlight_nodes.len()
            + self.callout_nodes.values().map(Vec::len).sum::<usize>()
            + self.walkthrough_nodes.len()
    }

    /// Border width in logical pixels drawn around `window` (`0.0` while fullscreen or borderless).
    #[must_use]
    pub fn window_border_width(&self, wm: &WmState, window: WindowId) -> f32 {
        let Some(&node_id) = wm.window_to_node.get(&window) else {
            return self.config.border_width;
        };
        let Some(container) = wm.containers.get(&node_id) else {
            return self.config.border_width;
        };
        if container.fullscreen.is_fullscreen() {
            return 0.0;
        }
        let has_agent_status = container
            .as_leaf()
            .and_then(|meta| AgentStatus::from_annotation(&meta.annotation))
            .is_some();
        if container.as_leaf().is_some_and(|meta| meta.border_none) && !has_agent_status {
            return 0.0;
        }
        let is_floating = wm.is_floating(node_id);
        let base = if is_floating {
            self.config
                .floating_border_width
                .unwrap_or(self.config.border_width)
        } else {
            let tiled_count = wm.tiled_window_count(container.workspace);
            let suppress_smart = tiled_count <= 1 && {
                let (inner, outer) = wm.effective_workspace_gaps(container.workspace);
                let gaps_zero = inner <= 0.0 && outer <= 0.0;
                matches!(wm.smart_borders, poise_wm::SmartBorders::On)
                    || (matches!(wm.smart_borders, poise_wm::SmartBorders::NoGaps) && gaps_zero)
                    || matches!(wm.hide_edge_borders, poise_wm::HideEdgeBorders::Smart)
                    || (matches!(wm.hide_edge_borders, poise_wm::HideEdgeBorders::SmartNoGaps)
                        && gaps_zero)
            };
            if suppress_smart {
                0.0
            } else {
                self.config.border_width
            }
        };
        if has_agent_status {
            base.max(3.0)
        } else {
            base
        }
    }

    /// Inner surface rect of `window` inside `outer_rect` (inset by the active border).
    #[must_use]
    pub fn window_content_rect(&self, wm: &WmState, window: WindowId, outer_rect: Rect) -> Rect {
        let border_w = self.window_border_width(wm, window);
        if border_w > 0.0 {
            outer_rect.inset(border_w)
        } else {
            outer_rect
        }
    }

    pub fn bind_surface(&mut self, window: WindowId, surface: SurfaceId) {
        self.window_surfaces.insert(window, surface);
    }

    pub fn unbind_surface(&mut self, window: WindowId) {
        self.window_surfaces.remove(&window);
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
    pub fn provenance_node_for_window(&self, window: WindowId) -> Option<SceneNodeId> {
        self.window_nodes
            .get(&window)
            .and_then(|n| n.provenance_node)
    }

    /// Trigger a deterministic visual provenance pulse on `window` using the configured duration.
    pub fn trigger_provenance_pulse(
        &mut self,
        window: WindowId,
        kind: ProvenanceKind,
        now_ms: u64,
    ) {
        let duration = self.config.provenance_duration_ms.max(1);
        self.trigger_provenance_pulse_with_duration(window, kind, now_ms, duration);
    }

    /// Trigger a deterministic visual provenance pulse on `window` with an explicit decay window.
    pub fn trigger_provenance_pulse_with_duration(
        &mut self,
        window: WindowId,
        kind: ProvenanceKind,
        now_ms: u64,
        duration_ms: u64,
    ) {
        self.provenance_pulses.insert(
            window,
            ProvenancePulse {
                window,
                kind,
                started_ms: now_ms,
                duration_ms,
            },
        );
    }

    /// Return the active provenance pulse and its current `[0.0, 1.0]` intensity for `window`.
    #[must_use]
    pub fn active_provenance_pulse(
        &self,
        window: WindowId,
        now_ms: u64,
    ) -> Option<(ProvenancePulse, f32)> {
        let pulse = self.provenance_pulses.get(&window).copied()?;
        let intensity = pulse.intensity_at(now_ms);
        if intensity > 0.005 {
            Some((pulse, intensity))
        } else {
            None
        }
    }

    /// List all windows with an active provenance pulse at `now_ms`.
    #[must_use]
    pub fn active_provenance_windows(&self, now_ms: u64) -> Vec<WindowId> {
        self.provenance_pulses
            .values()
            .filter(|p| p.is_active_at(now_ms))
            .map(|p| p.window)
            .collect()
    }

    /// Active animated transform for `ws_id`, or `None` when the workspace is drawn normally
    /// (untransformed, settled back at identity on its active output, or hidden).
    #[must_use]
    pub fn active_workspace_transform(
        &self,
        wm: &WmState,
        ws_id: WorkspaceId,
    ) -> Option<ActiveWorkspaceTransform> {
        let anim = self.workspace_transforms.get(&ws_id)?;
        if anim.hidden {
            return None;
        }
        let shown = wm.is_workspace_shown(ws_id);
        if shown && anim.is_effectively_identity() {
            return None;
        }
        Some(ActiveWorkspaceTransform {
            scale: anim.scale.value_f32().max(0.01),
            alpha: anim.alpha.value_f32().clamp(0.0, 1.0),
            dx: anim.dx.value_f32(),
            dy: anim.dy.value_f32(),
            output_rect: anim.output_rect,
            peeking: !shown,
        })
    }

    /// Active workspace transform affecting `win`, if any (used by `poise-backend` so subsurfaces
    /// and popups scale, fade, and clip to output alongside their parent window).
    #[must_use]
    pub fn active_window_transform(
        &self,
        wm: &WmState,
        win: WindowId,
    ) -> Option<ActiveWorkspaceTransform> {
        let ws_id = wm.window_workspace(win)?;
        self.active_workspace_transform(wm, ws_id)
    }

    fn update_workspace_transforms(&mut self, wm: &WmState, _scene: &mut SceneGraph, now_ms: u64) {
        let dt_secs = self.last_reconcile_ms.map_or(0.0, |prev| {
            (now_ms.saturating_sub(prev) as f64 / 1000.0).min(0.05)
        });
        self.last_reconcile_ms = Some(now_ms);

        // Drop animations for workspaces that were removed or reverted to inactive/staged-only.
        self.workspace_transforms.retain(|ws_id, _anim| {
            wm.workspaces.contains_key(ws_id)
                && wm
                    .workspace_transforms
                    .get(ws_id)
                    .is_some_and(|wt| wt.active)
        });

        let scalar_cfg = self.config.spring.with_unit(SpringUnit::Normalized);
        let offset_cfg = SpringConfig {
            stiffness: self.config.spring.stiffness,
            damping: self.config.spring.damping,
            epsilon: self.config.spring.epsilon.max(0.25),
        };

        for (&ws_id, &wt) in &wm.workspace_transforms {
            if !wt.active {
                continue;
            }
            let Some(out_rect) = wm.workspace_output_rect(ws_id) else {
                continue;
            };
            let shown = wm.is_workspace_shown(ws_id);
            let target = (
                f64::from(wt.scale),
                f64::from(wt.alpha),
                f64::from(wt.dx),
                f64::from(wt.dy),
            );

            let needs_init = match self.workspace_transforms.get(&ws_id) {
                None => true,
                Some(existing) if existing.hidden => {
                    shown || existing.entry_id != wt.entry_id || wt.alpha > 0.0
                }
                Some(_) => false,
            };

            if needs_init {
                if !shown && wt.alpha <= 0.0 {
                    // Already hidden and targeting alpha 0: stay hidden without flashing.
                    let mut hidden_anim = WorkspaceTransformAnim::new(
                        (f64::from(wt.scale), 0.0, f64::from(wt.dx), f64::from(wt.dy)),
                        target,
                        scalar_cfg,
                        offset_cfg,
                        out_rect,
                        wt.entry_id,
                        wt.revision,
                    );
                    hidden_anim.snap_to_targets();
                    hidden_anim.hidden = true;
                    self.workspace_transforms.insert(ws_id, hidden_anim);
                    continue;
                }
                let start = if shown {
                    (1.0, 1.0, 0.0, 0.0)
                } else {
                    let (s, dx, dy) = wt.entry_origin.unwrap_or((wt.scale, wt.dx, wt.dy));
                    (f64::from(s), 0.0, f64::from(dx), f64::from(dy))
                };
                let anim = WorkspaceTransformAnim::new(
                    start,
                    target,
                    scalar_cfg,
                    offset_cfg,
                    out_rect,
                    wt.entry_id,
                    wt.revision,
                );
                self.workspace_transforms.insert(ws_id, anim);
            }

            let Some(anim) = self.workspace_transforms.get_mut(&ws_id) else {
                continue;
            };
            if anim.hidden {
                continue;
            }

            anim.output_rect = out_rect;
            anim.entry_id = wt.entry_id;
            anim.last_revision = wt.revision;
            anim.set_targets(target);

            let still_animating = if !self.config.animate_layout {
                anim.snap_to_targets();
                false
            } else {
                anim.step(dt_secs)
            };

            if !still_animating && !shown && (wt.alpha <= 0.001 || wt.is_identity_target()) {
                anim.hidden = true;
            }
        }
    }

    /// Returns `true` if any visible window has an animated agent halo, decaying provenance pulse,
    /// animated pointer beacon, timed callout pending expiration, open/close/resize animation, or
    /// active workspace transform.
    #[must_use]
    pub fn has_active_visual_effects(&self, wm: &WmState, now_ms: u64) -> bool {
        if !self.open_anims.is_empty()
            || !self.closing_windows.is_empty()
            || !self.resize_crossfades.is_empty()
        {
            return true;
        }
        if self
            .workspace_transforms
            .values()
            .any(|anim| !anim.hidden && !anim.is_settled())
        {
            return true;
        }
        if self
            .provenance_pulses
            .values()
            .any(|p| p.is_active_at(now_ms) && wm.is_window_visible(p.window))
        {
            return true;
        }
        if self.overlays.callouts.iter().any(|c| {
            !c.is_expired(now_ms)
                && (c.kind.is_animated() || c.expires_at_ms.is_some())
                && wm.is_window_visible(c.window_id)
        }) {
            return true;
        }
        wm.window_to_node.iter().any(|(&win, &nid)| {
            wm.is_window_visible(win)
                && wm
                    .containers
                    .get(&nid)
                    .and_then(|c| c.as_leaf())
                    .and_then(|m| AgentStatus::from_annotation(&m.annotation))
                    .is_some_and(AgentStatus::is_animated)
        })
    }

    /// Reconcile `wm` into `scene`, updating spring targets, z-order, Oklch borders/halos,
    /// frosted Liquid Glass status pills, visual provenance pulses, spotlight focus dimming,
    /// spatial visual callouts, walkthrough HUD, and snapshot flags.
    pub fn reconcile(&mut self, wm: &WmState, scene: &mut SceneGraph, now_ms: u64) {
        scene.set_layer_effects(wm.layer_effects.clone());
        self.update_workspace_transforms(wm, scene, now_ms);
        // Prune expired provenance pulses and spatial callouts deterministically.
        self.provenance_pulses
            .retain(|_, pulse| pulse.is_active_at(now_ms));
        self.overlays.prune_expired(now_ms);
        let spotlight_active = self.overlays.spotlight.is_active();

        // Compute output bounds (active output or union of all outputs).
        let output_rect = wm
            .focused_output
            .and_then(|oid| wm.outputs.get(&oid))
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

        let live_windows: BTreeSet<WindowId> = wm.window_to_node.keys().copied().collect();

        // Advance and prune active closing/hiding window ghost animations.
        self.step_closing_windows(scene, now_ms);

        // Remove stale window nodes and pulses, spawning a closing animation when appropriate.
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
            let sid = self.window_surfaces.remove(&win);
            self.provenance_pulses.remove(&win);
            if let Some(nodes) = self.window_nodes.remove(&win) {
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

        let keyboard_resize_fired = wm.resize_command_seq != self.last_resize_command_seq;
        if keyboard_resize_fired {
            self.last_resize_command_seq = wm.resize_command_seq;
        }
        let snappy_resize_spring = SpringConfig::critically_damped(
            (self.config.spring.stiffness * 3.2).max(self.config.spring.stiffness),
        );
        let open_duration_ms = self.config.animation_duration_ms.max(1.0);
        let close_duration_ms = (self.config.animation_duration_ms * 0.85).max(1.0);
        let open_scale_cfg = self.config.open_scale.clamp(0.5, 1.0);

        let focused_color = self.config.focused_border.to_linear_rgba();
        let unfocused_color = self.config.unfocused_border.to_linear_rgba();

        for (&win, &node_id) in &wm.window_to_node {
            let Some(container) = wm.containers.get(&node_id) else {
                continue;
            };
            let Some(meta) = container.as_leaf() else {
                continue;
            };
            let ws_tx = self.active_workspace_transform(wm, container.workspace);
            let visible = if let Some(tx) = ws_tx {
                wm.is_window_visible_on_workspace(win) && tx.alpha > 0.001
            } else {
                wm.is_window_visible(win)
            };
            let ws_shown = wm.is_workspace_shown(container.workspace);
            let in_tabbed = is_in_tabbed_or_stacked(wm, node_id);
            let is_floating = wm.is_floating(node_id);
            let ws_alpha = ws_tx.map_or(1.0, |tx| tx.alpha);
            let only_output = ws_tx.map(|tx| tx.output_rect);
            let is_interactive_resize = self.interactive_resize_window == Some(win);
            let animate_node =
                self.config.animate_layout && ws_tx.is_none() && !is_interactive_resize;
            // All child geometry stays in unscaled layout space; `workspace_transform` and
            // open/show/hide scaling are applied cleanly through the unified `WindowGroup` `Mat4`.
            let target_rect = container.rect;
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
                .is_some_and(crate::surface::SurfaceSource::has_subsurfaces);
            let use_frozen = wm.configures.should_hold_snapshot(win, now_ms);
            let is_focused = wm
                .focused_node
                .is_some_and(|f| f == node_id || wm.has_ancestor(node_id, f));
            // Covers its output alone, and is drawn without any decoration.
            let is_fullscreen = container.fullscreen.is_fullscreen();
            let spotlight_boost = if spotlight_active && self.overlays.spotlight.touches_window(win)
            {
                260
            } else {
                0
            };
            let base_z = container_z_for_transform(wm, node_id, spotlight_boost, ws_tx);

            let agent_status = AgentStatus::from_annotation(&meta.annotation);
            let active_pulse = self.active_provenance_pulse(win, now_ms);

            let border_w = self.window_border_width(wm, win);
            let content_rect = self.window_content_rect(wm, win, target_rect);
            let corner_radius = self.config.corner_radius;
            let outer_clip = if corner_radius > 0.0 && !is_fullscreen {
                Some(self.config.window_corner(corner_radius))
            } else {
                None
            };
            let inner_radius = (corner_radius - border_w).max(0.0);
            let inner_clip = if inner_radius > 0.0 && !is_fullscreen {
                Some(self.config.window_corner(inner_radius))
            } else {
                None
            };

            let border_color = if let Some(status) = agent_status {
                let mut oklch = status.border_oklch(now_ms);
                if is_focused {
                    oklch.l = (oklch.l + 0.04).min(0.92);
                }
                oklch.to_linear_rgba()
            } else if is_focused {
                focused_color
            } else {
                unfocused_color
            };

            // A ring, not a filled rectangle: nothing may sit behind a translucent window but
            // the desktop.
            let border_kind = SceneNodeKind::HaloOutline {
                color: border_color,
                thickness: border_w,
                rim_highlight: if outer_clip.is_some() { 0.06 } else { 0.0 },
            };

            let mut blur = self.config.blur;
            if let Some(override_blur) = meta.blur {
                blur.enabled = override_blur;
            }
            let blur_kind = SceneNodeKind::BackdropBlur {
                surface: surface_id,
                blur,
                // Tiled windows have nothing but the desktop behind them.
                xray: blur.xray || !is_floating,
            };
            let mut shadow = self.config.shadow;
            if let Some(override_shadows) = meta.shadows {
                shadow.enabled = override_shadows;
            }
            let shadow_color = shadow.color_for(is_focused);
            let shadow_blur_radius = shadow.blur_radius;
            let shadow_offset = shadow.offset;
            let shadow_kind = SceneNodeKind::WindowShadow {
                color: shadow_color,
                blur_radius: shadow_blur_radius,
                offset: shadow_offset,
            };
            // As in SwayFX: no gaps, no shadows between the tiles.
            let has_shadow = shadow.enabled
                && shadow_color.a > 0.0
                && (is_floating || wm.inner_gap > 0.0 || wm.outer_gap > 0.0);
            // Tabs and their window cast one shadow.
            let shadow_base = container
                .parent
                .and_then(|p| wm.containers.get(&p))
                .filter(|p| {
                    matches!(
                        p.layout_mode(),
                        Some(LayoutMode::Tabbed | LayoutMode::Stacked)
                    )
                })
                .map_or(target_rect, |p| p.rect);
            let shadow_rect = shadow_base.expand(shadow_blur_radius);
            let shadow_rect = Rect::new(
                shadow_rect.x + shadow_offset[0],
                shadow_rect.y + shadow_offset[1],
                shadow_rect.w,
                shadow_rect.h,
            );

            let group_kind = SceneNodeKind::Group {
                offscreen_required: outer_clip.is_some_and(|c| !c.is_sharp()) && has_subsurfaces,
            };

            let is_new_window = !self.window_nodes.contains_key(&win);
            let prev_vis = self.window_visuals.get(&win).copied();

            let mut entry = *self.window_nodes.entry(win).or_insert_with(|| {
                let group_node = scene.add_node(scene.root, group_kind.clone(), target_rect);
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
                    provenance_node: None,
                }
            });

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

            if is_new_window {
                if animate_node && self.config.animation_duration_ms > 0.0 && !is_fullscreen {
                    if visible && has_buffer {
                        self.open_anims.insert(
                            win,
                            OpenAnim {
                                started_ms: now_ms,
                                duration_ms: open_duration_ms,
                                fade_only: in_tabbed,
                                scale_start: if in_tabbed { 1.0 } else { open_scale_cfg },
                            },
                        );
                        next_open_pending = false;
                    } else {
                        next_open_pending = true;
                    }
                }
            } else if next_open_pending {
                if !animate_node || is_fullscreen || rect_size_changed {
                    // Already resized before first observed buffer or animations disabled.
                    next_open_pending = false;
                } else if visible && has_buffer {
                    self.open_anims.insert(
                        win,
                        OpenAnim {
                            started_ms: now_ms,
                            duration_ms: open_duration_ms,
                            fade_only: in_tabbed,
                            scale_start: if in_tabbed { 1.0 } else { open_scale_cfg },
                        },
                    );
                    next_open_pending = false;
                }
            } else if let Some(pv) = prev_vis {
                // Show / Hide on an already-mapped window (tab switch or scratchpad toggle).
                if !pv.last_visible && visible && animate_node && has_buffer && !is_fullscreen {
                    if in_tabbed || is_floating {
                        self.open_anims.insert(
                            win,
                            OpenAnim {
                                started_ms: now_ms,
                                duration_ms: open_duration_ms,
                                fade_only: in_tabbed,
                                scale_start: if in_tabbed { 1.0 } else { open_scale_cfg },
                            },
                        );
                    }
                } else if pv.last_visible
                    && !visible
                    && ws_shown
                    && animate_node
                    && pv.had_buffer
                    && !is_fullscreen
                    && (pv.last_in_tabbed || pv.last_floating)
                {
                    let prev_open = self.open_anims.remove(&win);
                    self.try_spawn_hiding_ghost(
                        scene,
                        win,
                        surface_id,
                        pv,
                        prev_open,
                        now_ms,
                        close_duration_ms,
                    );
                }
            }

            if !animate_node || !visible || is_fullscreen {
                self.open_anims.remove(&win);
                if self.resize_crossfades.remove(&win).is_some() {
                    scene.surfaces.clear_resize_snapshot(surface_id);
                }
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

            // 2. 1:1 Crisp Crossfade on Resize + Edge-Color Overhang Fill on Grow
            //    (SwayFX PR #48 + PR #54).
            let current_anim_rect = scene
                .get(entry.surface_node)
                .map_or(content_rect, |n| n.local_rect);
            let is_keyboard_resize_win =
                keyboard_resize_fired && wm.last_resized_windows.contains(&win);

            if animate_node && visible && !is_fullscreen && rect_size_changed && has_buffer {
                if let Some(kind) = ResizeKind::classify(current_anim_rect, content_rect) {
                    // Adopt the pre-resize snapshot (reuse existing valid snapshot on rapid
                    // mid-flight interruptions if the client hasn't committed a fresh frame yet).
                    let existing_snap = self.resize_crossfades.get(&win).map(|rc| rc.snapshot);
                    let cur_commits = scene.surfaces.get(surface_id).map_or(0, |s| s.commit_count);
                    let snapshot = match existing_snap {
                        Some(snap) if cur_commits == snap.commit_count => Some(snap),
                        _ => scene.surfaces.capture_resize_snapshot(surface_id),
                    };
                    if let Some(snapshot) = snapshot {
                        let duration_ms = if is_keyboard_resize_win {
                            (self.config.animation_duration_ms * 0.35).max(50.0)
                        } else {
                            self.config.animation_duration_ms.max(80.0)
                        };
                        self.resize_crossfades.insert(
                            win,
                            ResizeCrossfadeAnim {
                                kind,
                                from_rect: current_anim_rect,
                                to_rect: content_rect,
                                started_ms: now_ms,
                                duration_ms,
                                snapshot,
                                snappy_spring: is_keyboard_resize_win,
                            },
                        );
                    }
                }
            }

            // Pick spring speed: snappy 0.35× spring in lockstep for keyboard `resize grow|shrink`.
            let active_spring = if is_keyboard_resize_win
                || self
                    .resize_crossfades
                    .get(&win)
                    .is_some_and(|rc| rc.snappy_spring)
            {
                snappy_resize_spring
            } else {
                self.config.spring
            };

            let effective_alpha = (ws_alpha * open_alpha).clamp(0.0, 1.0);
            let ws_mat = ws_tx.map_or(Mat4::IDENTITY, |tx| tx.to_mat4());
            let open_mat = if open_scaling {
                Mat4::scale_around(open_scale, open_scale, target_rect.center())
            } else {
                Mat4::IDENTITY
            };
            let group_transform = ws_mat * open_mat;

            // Determine whether this window renders via single-pass `CrossfadeSurface` or standard
            // `SurfaceInstance` this frame.
            let mut surface_kind = SceneNodeKind::SurfaceInstance {
                surface: surface_id,
                window: Some(win),
                use_frozen_snapshot: use_frozen,
            };
            if let Some(rc) = self.resize_crossfades.get(&win).copied() {
                let anim_settled = scene
                    .get(entry.surface_node)
                    .and_then(|n| n.anim_rect.as_ref())
                    .is_none_or(|s| s.is_settled());
                let cur_rect = scene
                    .get(entry.surface_node)
                    .map_or(content_rect, |n| n.local_rect);
                let progress = rc.progress(cur_rect, now_ms);
                let timed_out =
                    (now_ms.saturating_sub(rc.started_ms) as f32) >= rc.duration_ms * 2.5;
                let reached_target = cur_rect.approx_eq(rc.to_rect, 0.5) && anim_settled;
                if (reached_target && !rect_size_changed) || timed_out {
                    self.resize_crossfades.remove(&win);
                    scene.surfaces.clear_resize_snapshot(surface_id);
                } else {
                    let cur_commits = scene.surfaces.get(surface_id).map_or(0, |s| s.commit_count);
                    let blend = rc.kind.blend(progress);
                    let edge_fill_alpha = rc.edge_fill_alpha(progress, cur_commits);
                    surface_kind = SceneNodeKind::CrossfadeSurface {
                        surface: surface_id,
                        window: Some(win),
                        params: Box::new(CrossfadeParams {
                            old_buffer: rc.snapshot.buffer,
                            old_src_rect: rc.snapshot.src_rect,
                            old_logical_size: rc.snapshot.logical_size,
                            blend,
                            scale_both: rc.kind == ResizeKind::Mixed,
                            edge_fill_color: rc.snapshot.edge_color,
                            edge_fill_alpha,
                        }),
                    };
                }
            }

            // Update unified WindowGroup (transform, shared opacity, z_index, output clip, squircle clip).
            update_node_if_changed(
                scene,
                entry.group_node,
                visible,
                base_z,
                effective_alpha,
                only_output,
                outer_clip,
                group_transform,
                group_kind,
            );

            let want_blur_visible = visible && !is_fullscreen && blur.is_active();
            update_node_if_changed(
                scene,
                entry.blur_node,
                want_blur_visible,
                0,
                1.0,
                None,
                inner_clip,
                Mat4::IDENTITY,
                blur_kind,
            );
            let want_shadow_visible = visible && !is_fullscreen && has_shadow;
            update_node_if_changed(
                scene,
                entry.shadow_node,
                want_shadow_visible,
                0,
                1.0,
                None,
                outer_clip,
                Mat4::IDENTITY,
                shadow_kind,
            );
            update_node_if_changed(
                scene,
                entry.border_node,
                visible && border_w > 0.0,
                0,
                1.0,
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
                },
            );

            // Reconcile Living Oklch Agent Presence Halo & Liquid Glass Corner Badge Pill
            // inside this window's unified `WindowGroup`.
            if let Some(status) = agent_status
                && !is_fullscreen
            {
                let phase = status.breath_phase(now_ms);
                let (halo_expand, halo_opacity) = match status {
                    AgentStatus::Working => (2.5 + 1.5 * phase, 0.30 + 0.24 * phase),
                    AgentStatus::NeedsApproval => (3.5, 0.52),
                    AgentStatus::Done => (2.5, 0.38),
                    AgentStatus::Error => (3.2, 0.50),
                    AgentStatus::Observing => (2.0 + 0.8 * phase, 0.26 + 0.12 * phase),
                };
                let halo_rect = target_rect.expand(halo_expand);
                let halo_clip = Some(Squircle::smooth(
                    (self.config.corner_radius + halo_expand).max(6.0),
                ));
                let halo_id = ensure_aux_node(
                    scene,
                    entry.group_node,
                    &mut entry.halo_node,
                    SceneNodeKind::SolidRect {
                        color: border_color,
                    },
                    halo_rect,
                );
                update_node_if_changed(
                    scene,
                    halo_id,
                    visible,
                    -1,
                    halo_opacity,
                    None,
                    halo_clip,
                    Mat4::IDENTITY,
                    SceneNodeKind::SolidRect {
                        color: border_color,
                    },
                );
                set_node_rect(scene, halo_id, halo_rect, animate_node, self.config.spring);

                // Higher-contrast luminous rim overlay (`NeedsApproval` & `Error`).
                if let Some((rim_oklch, rim_thickness, rim_hl)) = status.contrast_rim() {
                    let rim_kind = SceneNodeKind::HaloOutline {
                        color: rim_oklch.to_linear_rgba(),
                        thickness: rim_thickness,
                        rim_highlight: rim_hl,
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
                        1.0,
                        None,
                        outer_clip.or(Some(Squircle::smooth(4.0))),
                        Mat4::IDENTITY,
                        rim_kind,
                    );
                    set_node_rect(scene, rim_id, target_rect, animate_node, self.config.spring);
                } else {
                    remove_aux_node(scene, &mut entry.rim_node);
                }

                // Frosted Liquid Glass corner status pill in top-right of content_rect.
                let show_pill = visible && content_rect.w >= 72.0 && content_rect.h >= 40.0;
                let pill_h = 20.0_f32;
                let label_chars = meta
                    .annotation
                    .badge
                    .as_deref()
                    .or(meta.annotation.status.as_deref())
                    .map_or(4, str::len);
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
                let pill_material = status.badge_glass_material();

                let glass_kind = SceneNodeKind::LiquidGlassRect {
                    material: Box::new(pill_material),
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
                    0.96,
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
                    0.90,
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

                // Luminous Oklch status indicator dot inside left side of the pill.
                let dot_sz = 7.0_f32;
                let dot_rect = Rect::new(
                    pill_rect.x + 7.0,
                    pill_rect.y + (pill_h - dot_sz) * 0.5,
                    dot_sz,
                    dot_sz,
                );
                let dot_color = status.dot_oklch(now_ms).to_linear_rgba();
                let dot_kind = SceneNodeKind::SolidRect { color: dot_color };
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
                    1.0,
                    None,
                    Some(Squircle::new(dot_sz * 0.5, 2.0)),
                    Mat4::IDENTITY,
                    dot_kind,
                );
                set_node_rect(scene, dot_id, dot_rect, animate_node, self.config.spring);

                // Crisp status micro-label capsule inside right side of the pill.
                let bar_w = (pill_w - 26.0).max(12.0);
                let bar_h = 4.5_f32;
                let bar_rect = Rect::new(
                    dot_rect.right() + 5.0,
                    pill_rect.y + (pill_h - bar_h) * 0.5,
                    bar_w,
                    bar_h,
                );
                let bar_color =
                    Oklch::new(0.92, 0.03, status.border_oklch(now_ms).h, 0.88).to_linear_rgba();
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
                    0.92,
                    None,
                    Some(Squircle::new(bar_h * 0.5, 2.0)),
                    Mat4::IDENTITY,
                    bar_kind,
                );
                set_node_rect(scene, bar_id, bar_rect, animate_node, self.config.spring);
            } else {
                remove_aux_node(scene, &mut entry.halo_node);
                remove_aux_node(scene, &mut entry.rim_node);
                remove_aux_node(scene, &mut entry.badge_glass_node);
                remove_aux_node(scene, &mut entry.badge_rim_node);
                remove_aux_node(scene, &mut entry.badge_dot_node);
                remove_aux_node(scene, &mut entry.badge_bar_node);
            }

            // Reconcile Visual Provenance Pulse (luminous decaying rim on AI capture/arrange).
            if let Some((pulse, intensity)) = active_pulse {
                let pulse_expand = 1.5_f32;
                let pulse_rect = target_rect.expand(pulse_expand);
                let pulse_color = pulse.kind.pulse_oklch().to_linear_rgba();
                let pulse_clip = outer_clip
                    .map(|c| Squircle::new(c.radius + pulse_expand, c.exponent))
                    .or(Some(Squircle::smooth(4.0)));
                let pulse_kind = SceneNodeKind::HaloOutline {
                    color: pulse_color,
                    thickness: 3.0,
                    rim_highlight: 0.36,
                };
                let pulse_id = ensure_aux_node(
                    scene,
                    entry.group_node,
                    &mut entry.provenance_node,
                    pulse_kind.clone(),
                    pulse_rect,
                );
                update_node_if_changed(
                    scene,
                    pulse_id,
                    visible,
                    7,
                    intensity,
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
                remove_aux_node(scene, &mut entry.provenance_node);
            }

            self.window_nodes.insert(win, entry);
        }

        // Reconcile Tabbed / Stacked container header bars (each above its own windows).
        self.reconcile_tab_bars(wm, scene, now_ms);

        // Reconcile Spotlight Focus Dimming, Spatial Callouts, and Walkthrough Progress HUD.
        self.reconcile_overlays(wm, scene, output_rect, now_ms);

        // Diff per-node world-space AABBs and visual fingerprints to emit exact tight damage.
        let _ = scene.commit_damage_diff();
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
            let eased = 1.0 - (1.0 - t).powi(3);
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
            nodes.provenance_node,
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
        let duration_ms = (self.config.animation_duration_ms * 0.85).max(1.0);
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
        });
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn try_spawn_hiding_ghost(
        &mut self,
        scene: &mut SceneGraph,
        win: WindowId,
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
        });
    }

    fn clear_tab_bar_nodes(&mut self, scene: &mut SceneGraph) {
        for id in self.tab_bar_nodes.drain(..) {
            scene.remove_node(id);
        }
    }

    fn reconcile_tab_bars(&mut self, wm: &WmState, scene: &mut SceneGraph, now_ms: u64) {
        let mut bars = wm.visible_tab_bars();
        // Also collect tab bars of any peeking (transformed, non-active) workspaces.
        let peeking_ws: Vec<WorkspaceId> = self
            .workspace_transforms
            .keys()
            .copied()
            .filter(|&ws_id| {
                self.active_workspace_transform(wm, ws_id)
                    .is_some_and(|tx| tx.peeking && tx.alpha > 0.001)
            })
            .collect();
        for ws_id in peeking_ws {
            bars.extend(wm.tab_bars_for_workspace(ws_id));
        }

        let mut extras: Vec<(f32, f32, Option<Rect>)> = Vec::with_capacity(bars.len());
        let mut heights: Vec<i32> = Vec::with_capacity(bars.len());
        for bar in &mut bars {
            let ws_tx = wm
                .containers
                .get(&bar.container_id)
                .and_then(|c| self.active_workspace_transform(wm, c.workspace));
            let base = container_z_for_transform(wm, bar.container_id, 0, ws_tx);
            let z = match base {
                b @ 100..500 | b @ -70..-10 => b + 4,
                b => b + 8,
            };
            heights.push(z);
            if let Some(tx) = ws_tx {
                bar.bar_rect = tx.transform_rect(bar.bar_rect);
                for tab in &mut bar.tabs {
                    tab.rect = tx.transform_rect(tab.rect);
                }
                extras.push((tx.scale, tx.alpha, Some(tx.output_rect)));
            } else {
                extras.push((1.0, 1.0, None));
            }
        }
        let tab_glass = wm
            .layer_effects
            .get("tab-strip")
            .filter(|fx| fx.has_backdrop_effect())
            .cloned();
        let style_key = (
            self.config.focused_border,
            self.config.unfocused_border,
            self.config.corner_radius,
        );

        // Check whether any tab carries an animated agent status (rare; forces refresh for breathing dot).
        let has_animated_tab_badge = bars.iter().any(|bar| {
            bar.tabs.iter().any(|tab| {
                tab.target_window
                    .and_then(|w| wm.window_to_node.get(&w))
                    .and_then(|nid| wm.containers.get(nid))
                    .and_then(|c| c.as_leaf())
                    .and_then(|m| AgentStatus::from_annotation(&m.annotation))
                    .is_some_and(AgentStatus::is_animated)
            })
        });

        let unchanged = !has_animated_tab_badge
            && bars == self.last_tab_bars
            && heights == self.last_tab_heights
            && extras == self.last_tab_extras
            && self.hovered_tab == self.last_tab_hover
            && self.last_tab_style == Some(style_key)
            && self.last_tab_glass == tab_glass
            && self.tab_bar_nodes.iter().all(|id| scene.get(*id).is_some());
        if unchanged {
            return;
        }

        self.clear_tab_bar_nodes(scene);
        self.last_tab_bars = bars.clone();
        self.last_tab_heights.clone_from(&heights);
        self.last_tab_extras.clone_from(&extras);
        self.last_tab_hover = self.hovered_tab;
        self.last_tab_style = Some(style_key);
        self.last_tab_glass.clone_from(&tab_glass);

        if bars.is_empty() {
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

        for ((bar, &z), &(bar_scale, bar_alpha, only_output)) in
            bars.iter().zip(&heights).zip(&extras)
        {
            if bar_alpha <= 0.001 {
                continue;
            }
            let track_radius = self.config.corner_radius.min(6.0) * bar_scale;
            let tab_radius = if is_glass_strip {
                self.config.corner_radius.clamp(6.0, 10.0) * bar_scale
            } else {
                self.config.corner_radius.clamp(3.0, 5.0) * bar_scale
            };
            // Recessed track behind all tabs in this container (`z`): frosted `LiquidGlassRect`
            // when `layer_effects "tab-strip"` is configured, or crisp solid track otherwise.
            let track_id = if let Some(glass_fx) = &tab_glass {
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
                    mat.corner_radius * bar_scale
                } else {
                    self.config.corner_radius * bar_scale
                };
                let max_r = (bar.bar_rect.h * 0.5).min(bar.bar_rect.w * 0.5);
                let top_r = strip_r.min(max_r);
                let bottom_r = (top_r * 0.25).min(3.0 * bar_scale);
                let id = scene.add_node(
                    scene.root,
                    SceneNodeKind::LiquidGlassRect {
                        material: Box::new(mat),
                        radii: [top_r, top_r, bottom_r, bottom_r],
                        feather: 0.75,
                    },
                    bar.bar_rect,
                );
                if let Some(tn) = scene.get_mut(id) {
                    tn.z_index = z;
                    tn.opacity = bar_alpha;
                    tn.only_output = only_output;
                }
                id
            } else {
                let id = scene.add_node(
                    scene.root,
                    SceneNodeKind::SolidRect { color: track_color },
                    bar.bar_rect,
                );
                if let Some(tn) = scene.get_mut(id) {
                    tn.z_index = z;
                    tn.opacity = bar_alpha;
                    tn.only_output = only_output;
                    tn.clip = (track_radius > 0.5).then(|| Squircle::smooth(track_radius));
                }
                id
            };
            self.tab_bar_nodes.push(track_id);

            for tab in &bar.tabs {
                let pad_x = if is_glass_strip { 4.0_f32 } else { 2.0_f32 } * bar_scale;
                let pad_y = if is_glass_strip { 4.0_f32 } else { 2.0_f32 } * bar_scale;
                let slot_rect = Rect::new(
                    tab.rect.x + pad_x,
                    tab.rect.y + pad_y,
                    (tab.rect.w - pad_x * 2.0).max(4.0),
                    (tab.rect.h - pad_y * 2.0).max(4.0),
                );
                let is_hovered = self.hovered_tab == Some((tab.container_id, tab.child_id));
                let fill_color = if tab.is_focused {
                    focused_fill
                } else if tab.is_active {
                    active_unfocused_fill
                } else if is_hovered {
                    hovered_fill
                } else {
                    inactive_fill
                };

                // Interactive TabSlot node (`z + 1`): rendered AND hit-tested by `poise-input`.
                let slot_id = scene.add_node(
                    scene.root,
                    SceneNodeKind::TabSlot {
                        container: tab.container_id.raw(),
                        child: tab.child_id.raw(),
                        window: tab.target_window,
                        is_leaf: tab.is_leaf,
                        active: tab.is_active,
                        focused: tab.is_focused,
                        color: fill_color,
                    },
                    slot_rect,
                );
                if let Some(sn) = scene.get_mut(slot_id) {
                    sn.z_index = z + 1;
                    sn.opacity = bar_alpha;
                    sn.only_output = only_output;
                    sn.clip = Some(Squircle::smooth(tab_radius));
                }
                self.tab_bar_nodes.push(slot_id);

                // Crisp bottom accent indicator + subtle outline on active/focused tabs (`z + 2`).
                if tab.is_active || tab.is_focused {
                    let ind_color = if tab.is_focused {
                        focused_indicator
                    } else {
                        unfocused_indicator
                    };
                    let ind_h = (2.5_f32 * bar_scale).min((slot_rect.h * 0.25).max(1.0));
                    let ind_inset_x = (slot_rect.w * 0.08).clamp(4.0, 12.0).min(slot_rect.w * 0.3);
                    let ind_rect = Rect::new(
                        slot_rect.x + ind_inset_x,
                        slot_rect.bottom() - ind_h,
                        (slot_rect.w - ind_inset_x * 2.0).max(2.0),
                        ind_h,
                    );
                    let ind_id = scene.add_node(
                        scene.root,
                        SceneNodeKind::SolidRect { color: ind_color },
                        ind_rect,
                    );
                    if let Some(in_node) = scene.get_mut(ind_id) {
                        in_node.z_index = z + 2;
                        in_node.opacity = bar_alpha;
                        in_node.only_output = only_output;
                        in_node.clip = Some(Squircle::new(ind_h * 0.5, 2.0));
                    }
                    self.tab_bar_nodes.push(ind_id);

                    if tab.is_focused {
                        let rim_id = scene.add_node(
                            scene.root,
                            SceneNodeKind::HaloOutline {
                                color: focused_indicator,
                                thickness: (1.0 * bar_scale).max(0.5),
                                rim_highlight: 0.20,
                            },
                            slot_rect,
                        );
                        if let Some(rn) = scene.get_mut(rim_id) {
                            rn.z_index = z + 2;
                            rn.opacity = 0.65 * bar_alpha;
                            rn.only_output = only_output;
                            rn.clip = Some(Squircle::smooth(tab_radius));
                        }
                        self.tab_bar_nodes.push(rim_id);
                    }
                }

                // Optional AI agent status dot inside left edge of tab slot (`z + 3`).
                let mut text_left_pad = 10.0_f32 * bar_scale;
                let agent_status = tab
                    .target_window
                    .and_then(|w| wm.window_to_node.get(&w))
                    .and_then(|nid| wm.containers.get(nid))
                    .and_then(|c| c.as_leaf())
                    .and_then(|m| AgentStatus::from_annotation(&m.annotation));
                if let Some(status) = agent_status
                    && slot_rect.w >= 36.0 * bar_scale
                {
                    let dot_sz = 6.0_f32 * bar_scale;
                    let dot_rect = Rect::new(
                        slot_rect.x + 8.0 * bar_scale,
                        slot_rect.y + (slot_rect.h - dot_sz) * 0.5,
                        dot_sz,
                        dot_sz,
                    );
                    let dot_id = scene.add_node(
                        scene.root,
                        SceneNodeKind::SolidRect {
                            color: status.dot_oklch(now_ms).to_linear_rgba(),
                        },
                        dot_rect,
                    );
                    if let Some(dn) = scene.get_mut(dot_id) {
                        dn.z_index = z + 3;
                        dn.opacity = bar_alpha;
                        dn.only_output = only_output;
                        dn.clip = Some(Squircle::new(dot_sz * 0.5, 2.0));
                    }
                    self.tab_bar_nodes.push(dot_id);
                    text_left_pad = 20.0 * bar_scale;
                }

                // Crisp single-line tab title (`z + 3`).
                let text_w = (slot_rect.w - text_left_pad - 8.0 * bar_scale).max(0.0);
                if text_w >= 8.0 && slot_rect.h >= 8.0 {
                    let text_rect = Rect::new(
                        slot_rect.x + text_left_pad,
                        slot_rect.y,
                        text_w,
                        (slot_rect.h - 2.0 * bar_scale).max(6.0),
                    );
                    let text_color = if tab.is_focused || tab.is_active {
                        active_text_color
                    } else if is_hovered {
                        hovered_text_color
                    } else {
                        inactive_text_color
                    };
                    let font_size = (slot_rect.h * 0.58).clamp(8.0, 14.0);
                    let label_id = scene.add_node(
                        scene.root,
                        SceneNodeKind::TextLabel {
                            text: tab.title.clone(),
                            color: text_color,
                            font_size,
                        },
                        text_rect,
                    );
                    if let Some(ln) = scene.get_mut(label_id) {
                        ln.z_index = z + 3;
                        ln.opacity = bar_alpha;
                        ln.only_output = only_output;
                    }
                    self.tab_bar_nodes.push(label_id);
                }
            }
        }
    }

    fn clear_overlay_nodes(&mut self, scene: &mut SceneGraph) {
        for id in self.spotlight_nodes.drain(..) {
            scene.remove_node(id);
        }
        for ids in std::mem::take(&mut self.callout_nodes).into_values() {
            for id in ids {
                scene.remove_node(id);
            }
        }
        for id in self.walkthrough_nodes.drain(..) {
            scene.remove_node(id);
        }
    }

    fn reconcile_overlays(
        &mut self,
        wm: &WmState,
        scene: &mut SceneGraph,
        output_rect: Rect,
        now_ms: u64,
    ) {
        let had_nodes = !self.spotlight_nodes.is_empty()
            || !self.callout_nodes.is_empty()
            || !self.walkthrough_nodes.is_empty();
        if !had_nodes && !self.overlays.has_active_overlays(now_ms) {
            return;
        }
        self.clear_overlay_nodes(scene);

        let scrim_color = LinearRgba::new(0.0008, 0.0012, 0.0024, 1.0);

        // 1. Spotlight Focus Dimming scrims + focus rims.
        if self.overlays.spotlight.is_active() {
            let dim_opacity = self.overlays.spotlight.clamped_opacity();
            // Full-output dimming scrim behind elevated spotlight-focused windows (`z = 250`).
            let scrim_id = scene.add_node(
                scene.root,
                SceneNodeKind::SolidRect { color: scrim_color },
                output_rect,
            );
            if let Some(n) = scene.get_mut(scrim_id) {
                n.z_index = 250;
                n.opacity = dim_opacity;
            }
            self.spotlight_nodes.push(scrim_id);

            // Luminous cool-cyan Oklch focus rim around each whole-window spotlight target.
            let rim_color = Oklch::new(0.88, 0.11, 215.0, 0.94).to_linear_rgba();
            let focus_windows = self.overlays.spotlight.focus_windows.clone();
            for win in focus_windows {
                if !wm.is_window_visible(win) {
                    continue;
                }
                let Some(win_rect) = wm.window_rect(win) else {
                    continue;
                };
                let clip = if self.config.corner_radius > 0.0 {
                    Some(self.config.window_corner(self.config.corner_radius))
                } else {
                    Some(Squircle::smooth(6.0))
                };
                let rim_id = scene.add_node(
                    scene.root,
                    SceneNodeKind::HaloOutline {
                        color: rim_color,
                        thickness: 2.5,
                        rim_highlight: 0.38,
                    },
                    win_rect,
                );
                if let Some(n) = scene.get_mut(rim_id) {
                    n.z_index = 400;
                    n.opacity = 0.96;
                    n.clip = clip;
                }
                self.spotlight_nodes.push(rim_id);
            }

            // Region-level spotlight cutouts inside partially focused windows.
            let mut regions_by_win: BTreeMap<WindowId, Vec<Rect>> = BTreeMap::new();
            for &(win, local_region) in &self.overlays.spotlight.focus_regions {
                if self.overlays.spotlight.focuses_whole_window(win) || !wm.is_window_visible(win) {
                    continue;
                }
                let Some(win_rect) = wm.window_rect(win) else {
                    continue;
                };
                if let Some(out_rect) = project_local_rect(local_region, win_rect) {
                    regions_by_win.entry(win).or_default().push(out_rect);
                }
            }

            let region_rim_color = Oklch::new(0.86, 0.14, 210.0, 0.96).to_linear_rgba();
            for (win, rects) in regions_by_win {
                let Some(win_rect) = wm.window_rect(win) else {
                    continue;
                };
                let mut hole = rects[0];
                for r in &rects[1..] {
                    hole = hole.union(*r);
                }
                // 4-strip rectangular cutout dimming the non-focused portion of `win_rect`.
                let strips = [
                    // Top strip
                    Rect::new(
                        win_rect.x,
                        win_rect.y,
                        win_rect.w,
                        (hole.y - win_rect.y).max(0.0),
                    ),
                    // Bottom strip
                    Rect::new(
                        win_rect.x,
                        hole.bottom(),
                        win_rect.w,
                        (win_rect.bottom() - hole.bottom()).max(0.0),
                    ),
                    // Left strip
                    Rect::new(win_rect.x, hole.y, (hole.x - win_rect.x).max(0.0), hole.h),
                    // Right strip
                    Rect::new(
                        hole.right(),
                        hole.y,
                        (win_rect.right() - hole.right()).max(0.0),
                        hole.h,
                    ),
                ];
                for strip in strips {
                    if strip.w <= 0.5 || strip.h <= 0.5 {
                        continue;
                    }
                    let sid = scene.add_node(
                        scene.root,
                        SceneNodeKind::SolidRect { color: scrim_color },
                        strip,
                    );
                    if let Some(n) = scene.get_mut(sid) {
                        n.z_index = 390;
                        n.opacity = dim_opacity;
                    }
                    self.spotlight_nodes.push(sid);
                }

                for r in rects {
                    let rid = scene.add_node(
                        scene.root,
                        SceneNodeKind::HaloOutline {
                            color: region_rim_color,
                            thickness: 2.2,
                            rim_highlight: 0.40,
                        },
                        r,
                    );
                    if let Some(n) = scene.get_mut(rid) {
                        n.z_index = 400;
                        n.opacity = 0.96;
                        n.clip = Some(Squircle::smooth(6.0));
                    }
                    self.spotlight_nodes.push(rid);
                }
            }
        }

        // 2. Active Spatial Callouts (`Highlight`, `BoundingBox`, `PointerBeacon`, `CalloutCard`).
        let callouts = self.overlays.callouts.clone();
        for callout in &callouts {
            if callout.is_expired(now_ms) || !wm.is_window_visible(callout.window_id) {
                continue;
            }
            let Some(win_rect) = wm.window_rect(callout.window_id) else {
                continue;
            };
            let Some(projected) = callout.project_to_output(win_rect) else {
                continue;
            };
            let ids = project_callout_nodes(scene, callout, projected, output_rect, now_ms);
            if !ids.is_empty() {
                self.callout_nodes.insert(callout.id.clone(), ids);
            }
        }

        // 3. Guided Walkthrough Progress HUD Pill (bottom-center frosted Liquid Glass bar).
        if let Some(guide) = &self.overlays.walkthrough
            && !guide.steps.is_empty()
        {
            let hud_nodes = project_walkthrough_hud(
                scene,
                output_rect,
                guide.active_step,
                guide.steps.len(),
                guide.current_step().map_or(0, |s| s.caption.len()),
                now_ms,
            );
            self.walkthrough_nodes = hud_nodes;
        }
    }
}

fn project_callout_nodes(
    scene: &mut SceneGraph,
    callout: &SpatialCallout,
    projected: Rect,
    output_rect: Rect,
    now_ms: u64,
) -> Vec<SceneNodeId> {
    let mut ids = Vec::new();
    let accent = callout.accent;
    let primary_oklch = accent.primary_oklch(now_ms, callout.kind.is_animated());
    let primary_color = primary_oklch.to_linear_rgba();
    let core_color = accent.core_oklch(now_ms).to_linear_rgba();

    match callout.kind {
        CalloutKind::Highlight => {
            let radius = 6.0_f32.min(projected.w * 0.25).min(projected.h * 0.25);
            let clip = if radius > 1.0 {
                Some(Squircle::smooth(radius))
            } else {
                None
            };
            let fill_id = scene.add_node(
                scene.root,
                SceneNodeKind::SolidRect {
                    color: accent.highlight_fill(),
                },
                projected,
            );
            if let Some(n) = scene.get_mut(fill_id) {
                n.z_index = 420;
                n.opacity = 0.24;
                n.clip = clip;
            }
            ids.push(fill_id);

            let rim_id = scene.add_node(
                scene.root,
                SceneNodeKind::HaloOutline {
                    color: primary_color,
                    thickness: 2.2,
                    rim_highlight: 0.32,
                },
                projected,
            );
            if let Some(n) = scene.get_mut(rim_id) {
                n.z_index = 421;
                n.opacity = 0.94;
                n.clip = clip;
            }
            ids.push(rim_id);
        }
        CalloutKind::BoundingBox => {
            let radius = 6.0_f32.min(projected.w * 0.25).min(projected.h * 0.25);
            let clip = if radius > 1.0 {
                Some(Squircle::smooth(radius))
            } else {
                None
            };
            let glow_rect = projected.expand(2.0);
            let glow_id = scene.add_node(
                scene.root,
                SceneNodeKind::HaloOutline {
                    color: primary_color,
                    thickness: 2.8,
                    rim_highlight: 0.20,
                },
                glow_rect,
            );
            if let Some(n) = scene.get_mut(glow_id) {
                n.z_index = 422;
                n.opacity = 0.42;
                n.clip = Some(Squircle::smooth((radius + 2.0).max(4.0)));
            }
            ids.push(glow_id);

            let box_id = scene.add_node(
                scene.root,
                SceneNodeKind::HaloOutline {
                    color: primary_color,
                    thickness: 2.4,
                    rim_highlight: 0.44,
                },
                projected,
            );
            if let Some(n) = scene.get_mut(box_id) {
                n.z_index = 423;
                n.opacity = 0.98;
                n.clip = clip;
            }
            ids.push(box_id);

            // Optional frosted Liquid Glass micro-tag pill for labeled or step-indexed boxes.
            if (callout.label.is_some() || callout.step_index.is_some())
                && projected.w >= 44.0
                && projected.h >= 24.0
            {
                let label_chars = callout.label.as_deref().map_or(3, str::len);
                let tag_h = 18.0_f32;
                let tag_w = (34.0 + (label_chars.min(14) as f32) * 4.2)
                    .clamp(48.0, 108.0)
                    .min((output_rect.w - 16.0).max(44.0));
                let tag_x = projected.x.clamp(
                    output_rect.x + 4.0,
                    (output_rect.right() - tag_w - 4.0).max(output_rect.x),
                );
                let tag_y = if projected.y >= output_rect.y + tag_h + 6.0 {
                    projected.y - tag_h - 4.0
                } else {
                    projected.y + 4.0
                };
                let tag_rect = Rect::new(tag_x, tag_y, tag_w, tag_h);
                let tag_r = tag_h * 0.5;
                let glass_id = scene.add_node(
                    scene.root,
                    SceneNodeKind::LiquidGlassRect {
                        material: Box::new(accent.card_glass_material()),
                        radii: [tag_r; 4],
                        feather: 1.0,
                    },
                    tag_rect,
                );
                if let Some(n) = scene.get_mut(glass_id) {
                    n.z_index = 424;
                    n.opacity = 0.96;
                }
                ids.push(glass_id);

                let tag_rim_id = scene.add_node(
                    scene.root,
                    SceneNodeKind::HaloOutline {
                        color: primary_color,
                        thickness: 1.4,
                        rim_highlight: 0.30,
                    },
                    tag_rect,
                );
                if let Some(n) = scene.get_mut(tag_rim_id) {
                    n.z_index = 425;
                    n.opacity = 0.92;
                    n.clip = Some(Squircle::new(tag_r, 2.2));
                }
                ids.push(tag_rim_id);

                let dot_sz = 6.5_f32;
                let dot_rect = Rect::new(
                    tag_rect.x + 6.0,
                    tag_rect.y + (tag_h - dot_sz) * 0.5,
                    dot_sz,
                    dot_sz,
                );
                let dot_id = scene.add_node(
                    scene.root,
                    SceneNodeKind::SolidRect { color: core_color },
                    dot_rect,
                );
                if let Some(n) = scene.get_mut(dot_id) {
                    n.z_index = 426;
                    n.opacity = 1.0;
                    n.clip = Some(Squircle::new(dot_sz * 0.5, 2.0));
                }
                ids.push(dot_id);

                let bar_w = (tag_w - 24.0).max(12.0);
                let bar_h = 4.0_f32;
                let bar_rect = Rect::new(
                    dot_rect.right() + 5.0,
                    tag_rect.y + (tag_h - bar_h) * 0.5,
                    bar_w,
                    bar_h,
                );
                let bar_color = Oklch::new(0.93, 0.03, primary_oklch.h, 0.90).to_linear_rgba();
                let bar_id = scene.add_node(
                    scene.root,
                    SceneNodeKind::SolidRect { color: bar_color },
                    bar_rect,
                );
                if let Some(n) = scene.get_mut(bar_id) {
                    n.z_index = 426;
                    n.opacity = 0.92;
                    n.clip = Some(Squircle::new(bar_h * 0.5, 2.0));
                }
                ids.push(bar_id);
            }
        }
        CalloutKind::PointerBeacon => {
            let center = projected.center();
            let phase = CalloutAccent::pulse_phase(now_ms);
            let base_r = (projected.w.min(projected.h) * 0.5).clamp(10.0, 26.0);

            // Outer pulsing beacon ring.
            let outer_r = base_r * (1.0 + 0.20 * phase);
            let outer_rect = Rect::new(
                center.x - outer_r,
                center.y - outer_r,
                outer_r * 2.0,
                outer_r * 2.0,
            );
            let outer_id = scene.add_node(
                scene.root,
                SceneNodeKind::HaloOutline {
                    color: primary_color,
                    thickness: 2.2,
                    rim_highlight: 0.34,
                },
                outer_rect,
            );
            if let Some(n) = scene.get_mut(outer_id) {
                n.z_index = 430;
                n.opacity = (0.48 + 0.38 * (1.0 - phase)).clamp(0.25, 0.95);
                n.clip = Some(Squircle::new(outer_r, 2.0));
            }
            ids.push(outer_id);

            // Inner high-contrast focus ring.
            let inner_r = (base_r * 0.62).max(6.5);
            let inner_rect = Rect::new(
                center.x - inner_r,
                center.y - inner_r,
                inner_r * 2.0,
                inner_r * 2.0,
            );
            let inner_id = scene.add_node(
                scene.root,
                SceneNodeKind::HaloOutline {
                    color: core_color,
                    thickness: 2.2,
                    rim_highlight: 0.48,
                },
                inner_rect,
            );
            if let Some(n) = scene.get_mut(inner_id) {
                n.z_index = 431;
                n.opacity = 0.96;
                n.clip = Some(Squircle::new(inner_r, 2.0));
            }
            ids.push(inner_id);

            // Luminous center dot.
            let core_r = (base_r * 0.26).clamp(3.5, 6.0);
            let core_rect = Rect::new(
                center.x - core_r,
                center.y - core_r,
                core_r * 2.0,
                core_r * 2.0,
            );
            let core_id = scene.add_node(
                scene.root,
                SceneNodeKind::SolidRect { color: core_color },
                core_rect,
            );
            if let Some(n) = scene.get_mut(core_id) {
                n.z_index = 432;
                n.opacity = 1.0;
                n.clip = Some(Squircle::new(core_r, 2.0));
            }
            ids.push(core_id);

            scene.damage.add_rect(outer_rect);
        }
        CalloutKind::CalloutCard => {
            let card_r = 10.0_f32.min(projected.w * 0.35).min(projected.h * 0.35);
            let glass_id = scene.add_node(
                scene.root,
                SceneNodeKind::LiquidGlassRect {
                    material: Box::new(accent.card_glass_material()),
                    radii: [card_r; 4],
                    feather: 1.0,
                },
                projected,
            );
            if let Some(n) = scene.get_mut(glass_id) {
                n.z_index = 440;
                n.opacity = 0.96;
            }
            ids.push(glass_id);

            let rim_id = scene.add_node(
                scene.root,
                SceneNodeKind::HaloOutline {
                    color: primary_color,
                    thickness: 1.8,
                    rim_highlight: 0.38,
                },
                projected,
            );
            if let Some(n) = scene.get_mut(rim_id) {
                n.z_index = 441;
                n.opacity = 0.94;
                n.clip = Some(Squircle::smooth(card_r.max(2.0)));
            }
            ids.push(rim_id);

            // Inner accent dot + micro-typography header & caption lines when space permits.
            if projected.w >= 36.0 && projected.h >= 22.0 {
                let pad = if projected.h >= 40.0 { 10.0 } else { 6.0 };
                let dot_sz = 8.0_f32.min(projected.h * 0.35);
                let dot_rect = Rect::new(projected.x + pad, projected.y + pad, dot_sz, dot_sz);
                let dot_id = scene.add_node(
                    scene.root,
                    SceneNodeKind::SolidRect { color: core_color },
                    dot_rect,
                );
                if let Some(n) = scene.get_mut(dot_id) {
                    n.z_index = 442;
                    n.opacity = 1.0;
                    n.clip = Some(Squircle::new(dot_sz * 0.5, 2.0));
                }
                ids.push(dot_id);

                let avail_w = (projected.w - pad * 2.0 - dot_sz - 6.0).max(8.0);
                let label_chars = callout.label.as_deref().map_or(8, str::len);
                let title_w = (avail_w * (0.45 + (label_chars.min(20) as f32) * 0.025))
                    .min(avail_w)
                    .max(10.0);
                let title_h = 5.0_f32.min(dot_sz);
                let title_rect = Rect::new(
                    dot_rect.right() + 6.0,
                    dot_rect.y + (dot_sz - title_h) * 0.5,
                    title_w,
                    title_h,
                );
                let title_color = Oklch::new(0.94, 0.03, primary_oklch.h, 0.92).to_linear_rgba();
                let title_id = scene.add_node(
                    scene.root,
                    SceneNodeKind::SolidRect { color: title_color },
                    title_rect,
                );
                if let Some(n) = scene.get_mut(title_id) {
                    n.z_index = 443;
                    n.opacity = 0.94;
                    n.clip = Some(Squircle::new(title_h * 0.5, 2.0));
                }
                ids.push(title_id);

                if projected.h >= 40.0 {
                    let sub_w = ((projected.w - pad * 2.0) * 0.78).max(16.0);
                    let sub_h = 4.0_f32;
                    let sub_rect =
                        Rect::new(projected.x + pad, dot_rect.bottom() + 8.0, sub_w, sub_h);
                    let sub_color = Oklch::new(0.82, 0.04, primary_oklch.h, 0.68).to_linear_rgba();
                    let sub_id = scene.add_node(
                        scene.root,
                        SceneNodeKind::SolidRect { color: sub_color },
                        sub_rect,
                    );
                    if let Some(n) = scene.get_mut(sub_id) {
                        n.z_index = 443;
                        n.opacity = 0.80;
                        n.clip = Some(Squircle::new(sub_h * 0.5, 2.0));
                    }
                    ids.push(sub_id);
                }

                // Optional step progress micro-bar along bottom edge of card.
                if let Some(step_idx) = callout.step_index
                    && projected.h >= 54.0
                {
                    let pill_w = ((step_idx + 1).min(6) as f32 * 14.0)
                        .min((projected.w - pad * 2.0).max(12.0));
                    let pill_h = 4.0_f32;
                    let pill_rect = Rect::new(
                        projected.x + pad,
                        projected.bottom() - pad - pill_h,
                        pill_w,
                        pill_h,
                    );
                    let pill_id = scene.add_node(
                        scene.root,
                        SceneNodeKind::SolidRect {
                            color: primary_color,
                        },
                        pill_rect,
                    );
                    if let Some(n) = scene.get_mut(pill_id) {
                        n.z_index = 443;
                        n.opacity = 0.88;
                        n.clip = Some(Squircle::new(pill_h * 0.5, 2.0));
                    }
                    ids.push(pill_id);
                }
            }
        }
    }

    ids
}

fn project_walkthrough_hud(
    scene: &mut SceneGraph,
    output_rect: Rect,
    active_step: usize,
    total_steps: usize,
    caption_len: usize,
    now_ms: u64,
) -> Vec<SceneNodeId> {
    let mut ids = Vec::new();
    let hud_h = 30.0_f32;
    let pips = total_steps.min(10);
    let pip_span = (pips as f32) * 14.0;
    let caption_span = (48.0 + (caption_len.min(36) as f32) * 3.0).clamp(64.0, 168.0);
    let hud_w = (36.0 + pip_span + caption_span).min((output_rect.w - 32.0).max(120.0));
    let hud_rect = Rect::new(
        output_rect.x + (output_rect.w - hud_w) * 0.5,
        output_rect.bottom() - hud_h - 14.0,
        hud_w,
        hud_h,
    );
    let hud_r = hud_h * 0.5;
    let accent = CalloutAccent::Info;
    let rim_color = accent.primary_oklch(now_ms, false).to_linear_rgba();

    let glass_id = scene.add_node(
        scene.root,
        SceneNodeKind::LiquidGlassRect {
            material: Box::new(accent.card_glass_material()),
            radii: [hud_r; 4],
            feather: 1.0,
        },
        hud_rect,
    );
    if let Some(n) = scene.get_mut(glass_id) {
        n.z_index = 470;
        n.opacity = 0.96;
    }
    ids.push(glass_id);

    let rim_id = scene.add_node(
        scene.root,
        SceneNodeKind::HaloOutline {
            color: rim_color,
            thickness: 1.5,
            rim_highlight: 0.34,
        },
        hud_rect,
    );
    if let Some(n) = scene.get_mut(rim_id) {
        n.z_index = 471;
        n.opacity = 0.92;
        n.clip = Some(Squircle::new(hud_r, 2.2));
    }
    ids.push(rim_id);

    // Step indicator pips on the left.
    let mut cursor_x = hud_rect.x + 14.0;
    for i in 0..pips {
        let is_active = i == active_step;
        let pip_w = if is_active { 14.0 } else { 7.0 };
        let pip_h = 7.0_f32;
        let pip_rect = Rect::new(cursor_x, hud_rect.y + (hud_h - pip_h) * 0.5, pip_w, pip_h);
        let pip_color = if is_active {
            CalloutAccent::Info.core_oklch(now_ms).to_linear_rgba()
        } else if i < active_step {
            CalloutAccent::Success
                .primary_oklch(now_ms, false)
                .to_linear_rgba()
        } else {
            Oklch::new(0.68, 0.03, 225.0, 0.55).to_linear_rgba()
        };
        let pip_id = scene.add_node(
            scene.root,
            SceneNodeKind::SolidRect { color: pip_color },
            pip_rect,
        );
        if let Some(n) = scene.get_mut(pip_id) {
            n.z_index = 472;
            n.opacity = if is_active { 1.0 } else { 0.85 };
            n.clip = Some(Squircle::new(pip_h * 0.5, 2.0));
        }
        ids.push(pip_id);
        cursor_x += pip_w + 5.0;
    }

    // Caption bar on the right side of the walkthrough HUD pill.
    let bar_w = (hud_rect.right() - cursor_x - 14.0).max(16.0);
    let bar_h = 5.0_f32;
    let bar_rect = Rect::new(
        cursor_x + 4.0,
        hud_rect.y + (hud_h - bar_h) * 0.5,
        bar_w,
        bar_h,
    );
    let bar_color = Oklch::new(0.93, 0.03, 215.0, 0.88).to_linear_rgba();
    let bar_id = scene.add_node(
        scene.root,
        SceneNodeKind::SolidRect { color: bar_color },
        bar_rect,
    );
    if let Some(n) = scene.get_mut(bar_id) {
        n.z_index = 472;
        n.opacity = 0.90;
        n.clip = Some(Squircle::new(bar_h * 0.5, 2.0));
    }
    ids.push(bar_id);

    // Ensure clamp helper stays referenced even if unused elsewhere in this module.
    let _ = clamp_local_rect;
    ids
}

/// Height at which `id` is drawn, accounting for an active `workspace_transform`:
/// - A transformed fullscreen workspace drops into the tiling band so it renders among the other
///   workspaces in the switcher row and below Top/Overlay layers (`swaypplet-bar`, `swaypplet-jump`).
/// - A peeking (non-active) workspace renders in `-80..-10` (above Background/Bottom layers and
///   strictly below the active workspace's tiled `10` and floating `100..240` bands).
fn container_z_for_transform(
    wm: &WmState,
    id: NodeId,
    boost: i32,
    ws_tx: Option<ActiveWorkspaceTransform>,
) -> i32 {
    if let Some(tx) = ws_tx {
        if tx.peeking {
            if wm.fullscreen_ancestor(id).is_some() {
                return -80;
            }
            return match floating_z_index(wm, id) {
                Some((index, len)) => {
                    let step = (55 / len.max(1)).clamp(1, 5);
                    -70 + i32::try_from((index * step).min(55)).unwrap_or(55)
                }
                None => -80,
            };
        }
        if wm.fullscreen_ancestor(id).is_some() {
            return 10;
        }
    }
    container_z(wm, id, boost)
}

/// Height at which the container `id` is drawn. `boost` lifts it unless it covers its output.
fn container_z(wm: &WmState, id: NodeId, boost: i32) -> i32 {
    if wm.fullscreen_ancestor(id).is_some() {
        return 500;
    }
    match floating_z(wm, id) {
        // A dialog of a fullscreen window goes above it.
        Some(z) if wm.is_above_fullscreen(id) => z + 410,
        Some(z) => z + boost,
        None => 10 + boost,
    }
}

fn floating_z_index(wm: &WmState, id: NodeId) -> Option<(usize, usize)> {
    let top = wm.toplevel(id);
    let container = wm.containers.get(&top).filter(|c| c.floating)?;
    let order = &wm.workspaces.get(&container.workspace)?.floating;
    let index = order.iter().position(|n| *n == top)?;
    Some((index, order.len()))
}

/// Height of what floats, by the place of its container in the workspace's list. The band from
/// 100 to 240 is shared by all of them.
fn floating_z(wm: &WmState, id: NodeId) -> Option<i32> {
    let (index, len) = floating_z_index(wm, id)?;
    let step = (140 / len).clamp(1, 10);
    i32::try_from(100 + (index * step).min(140)).ok()
}

fn ensure_aux_node(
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

fn remove_aux_node(scene: &mut SceneGraph, slot: &mut Option<SceneNodeId>) {
    if let Some(id) = slot.take() {
        scene.remove_node(id);
    }
}

#[allow(clippy::too_many_arguments)]
fn update_node_if_changed(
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

fn set_node_rect(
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
    use poise_wm::{SplitOrientation, WmCommand};

    use super::*;

    #[test]
    fn reconciler_drives_springs_smoothly_across_split() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (w1, _) = wm.open_window("one", "app");

        let mut scene = SceneGraph::new();
        let mut reconciler = SceneReconciler::new(ReconcilerConfig {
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
        let mut reconciler = SceneReconciler::new(ReconcilerConfig {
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
        let mut reconciler = SceneReconciler::new(ReconcilerConfig {
            animate_layout: false,
            provenance_duration_ms: 1_000,
            ..ReconcilerConfig::default()
        });

        reconciler.trigger_provenance_pulse(w1, ProvenanceKind::Capture, 100);
        reconciler.reconcile(&wm, &mut scene, 100);
        let p_node = reconciler
            .provenance_node_for_window(w1)
            .expect("provenance pulse node should exist at trigger time");
        let op_start = scene.get(p_node).unwrap().opacity;
        assert!((op_start - 1.0).abs() < 1e-3);

        // Halfway through decay window: still visible, attenuated intensity.
        reconciler.reconcile(&wm, &mut scene, 600);
        let op_mid = scene
            .get(reconciler.provenance_node_for_window(w1).unwrap())
            .unwrap()
            .opacity;
        assert!(op_mid > 0.1 && op_mid < op_start);

        // Past duration window: pruned cleanly.
        reconciler.reconcile(&wm, &mut scene, 1_150);
        assert!(reconciler.provenance_node_for_window(w1).is_none());
        assert!(reconciler.active_provenance_pulse(w1, 1_150).is_none());
    }

    #[test]
    fn spatial_callouts_spotlight_and_expiration_reconcile_cleanly() {
        use crate::overlay::{SpotlightConfig, WalkthroughGuide, WalkthroughStep};

        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (w1, _) = wm.open_window("editor", "helix");
        let (w2, _) = wm.open_window("terminal", "foot");

        let mut scene = SceneGraph::new();
        let mut reconciler = SceneReconciler::new(ReconcilerConfig {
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
        let mut reconciler = SceneReconciler::new(ReconcilerConfig {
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
        assert!(reconciler.set_hovered_tab(Some((bars[0].container_id, bars[0].tabs[0].child_id))));
        reconciler.reconcile(&wm, &mut scene, 32);
        assert_ne!(reconciler.tab_bar_node_ids(), initial_ids.as_slice());
        assert!(scene.damage.is_dirty());
    }

    #[test]
    fn only_the_desktop_is_behind_a_window() {
        let mut wm = WmState::new();
        wm.add_output("eDP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (unfocused, _) = wm.open_window("a", "A");
        wm.open_window("b", "B");
        let mut scene = SceneGraph::new();
        let mut reconciler = SceneReconciler::new(ReconcilerConfig {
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
        let mut reconciler = SceneReconciler::new(ReconcilerConfig {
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
        reconciler.reconcile(&wm, &mut scene, 32);
        reconciler.reconcile(&wm, &mut scene, 48);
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
        for step in 4..80 {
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
        // Active workspace WindowGroup renders above peeking workspace WindowGroup.
        let g1 = scene
            .get(reconciler.group_node_for_window(w1).unwrap())
            .unwrap();
        let g2 = scene
            .get(reconciler.group_node_for_window(w2).unwrap())
            .unwrap();
        assert!(g1.z_index > g2.z_index);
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

    #[test]
    fn workspace_transform_fullscreen_drops_below_top_and_restores() {
        let mut wm = WmState::new();
        let out_rect = Rect::new(0.0, 0.0, 1280.0, 720.0);
        wm.add_output("eDP-1", out_rect, 1.0);
        let (fs_win, _) = wm.open_window("game", "Game");
        let (_, res) = wm.run_commands("fullscreen enable");
        assert!(res.iter().all(Result::is_ok), "fullscreen");

        let mut scene = SceneGraph::new();
        let mut reconciler = SceneReconciler::new(ReconcilerConfig {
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
        assert!(
            g_tx.z_index < 100,
            "transformed fullscreen must drop below Top/Overlay layers, got z={}",
            g_tx.z_index
        );
        let paint_tx = scene.collect_paint_order();
        let surf_id = reconciler.node_for_window(fs_win).unwrap();
        let r_tx = paint_tx.iter().find(|n| n.id == surf_id).unwrap();
        assert!((r_tx.world_bounds.w - 1280.0 * 0.8).abs() < 1.0);
        assert!((r_tx.opacity - 0.85).abs() < 0.01);

        let (_, res) = wm.run_commands(r#"workspace_transform "1" 1 1 0 0"#);
        assert!(res.iter().all(Result::is_ok), "restore fullscreen ws");
        reconciler.reconcile(&wm, &mut scene, 32);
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
    fn per_window_blur_and_shadow_overrides_respect_fullscreen_bypass() {
        let mut wm = WmState::new();
        wm.set_gaps(4.0, 0.0);
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (w1, _) = wm.open_window("Term", "foot");
        let (w2, _) = wm.open_window("Browser", "firefox");

        let mut scene = SceneGraph::new();
        // Global blur & shadow start disabled; override only w1 on.
        let mut reconciler = SceneReconciler::new(ReconcilerConfig {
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
        let mut reconciler = SceneReconciler::new(ReconcilerConfig {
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
        let mut reconciler = SceneReconciler::new(ReconcilerConfig {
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
        let mut reconciler = SceneReconciler::new(ReconcilerConfig {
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

        // 1. Pure Shrink (1 -> 2 split): adopts pre-resize snapshot, 1:1 crisp crossfade (`scale_both == false`),
        //    and `edge_fill_alpha == 0.0` (shrink does not use grow fill).
        let (w2, _) = wm.open_window("term", "alacritty");
        reconciler.reconcile(&wm, &mut scene, 416);
        assert!(reconciler.has_active_resize_crossfade(w1));
        assert!(reconciler.retained_buffer_ids().contains(&buf_full.id));
        let n1_id = reconciler.node_for_window(w1).unwrap();
        match &scene.get(n1_id).unwrap().kind {
            SceneNodeKind::CrossfadeSurface { params, .. } => {
                assert_eq!(params.old_buffer, buf_full);
                assert!(
                    !params.scale_both,
                    "pure shrink must use 1:1 crisp crossfade"
                );
                assert_eq!(
                    params.edge_fill_alpha, 0.0,
                    "shrink must not paint grow fill"
                );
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

        // 2. Pure Grow (close w2 -> w1 grows 640 -> 1280): activates grow crossfade WITH edge fill
        //    (`edge_fill_alpha == 1.0`), then drops edge fill once 2 new frames commit!
        wm.close_window(w2);
        reconciler.reconcile(&wm, &mut scene, 1500);
        assert!(reconciler.has_active_resize_crossfade(w1));
        match &scene.get(n1_id).unwrap().kind {
            SceneNodeKind::CrossfadeSurface { params, .. } => {
                assert_eq!(params.old_buffer, buf_half);
                assert!(!params.scale_both, "pure grow must use 1:1 crisp crossfade");
                assert_eq!(params.edge_fill_color, Some(edge_dark));
                assert!((params.edge_fill_alpha - 1.0).abs() < 1e-4);
            }
            other => panic!("expected CrossfadeSurface on grow, got {other:?}"),
        }

        // Commit 1st post-resize frame: edge fill STILL covers unpainted strip.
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
        reconciler.reconcile(&wm, &mut scene, 1516);
        if let SceneNodeKind::CrossfadeSurface { params, .. } = &scene.get(n1_id).unwrap().kind {
            assert!(
                params.edge_fill_alpha > 0.5,
                "edge fill must stay active after only 1 commit"
            );
        }

        // Commit 2nd post-resize frame: edge fill drops immediately to 0.0!
        scene.tick(1.0 / 60.0);
        scene.surfaces.commit_buffer(
            sid1,
            Some(BufferHandle {
                id: 204,
                width: 1280,
                height: 720,
                opaque: true,
                generation: 4,
            }),
            vec![],
        );
        reconciler.reconcile(&wm, &mut scene, 1532);
        if let SceneNodeKind::CrossfadeSurface { params, .. } = &scene.get(n1_id).unwrap().kind {
            assert_eq!(
                params.edge_fill_alpha, 0.0,
                "edge fill must drop after 2nd post-resize commit"
            );
        }

        // Settle grow.
        for step in 1..=60 {
            scene.tick(1.0 / 60.0);
            reconciler.reconcile(&wm, &mut scene, 1532 + step * 16);
        }

        // 3. Mixed-sign resize (`layout toggle split`: 640x720 -> 1280x360): must set `scale_both = true`!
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
                assert!(
                    params.scale_both,
                    "mixed-sign resize must use scaled crossfade"
                );
                assert_eq!(params.edge_fill_alpha, 0.0);
            }
            other => panic!("expected CrossfadeSurface on mixed-sign resize, got {other:?}"),
        }

        // 4. Direct interactive drag resize bypasses animation & crossfade with zero lag.
        reconciler.set_interactive_resize(Some(w1));
        assert!(!reconciler.has_active_resize_crossfade(w1));
        reconciler.reconcile(&wm, &mut scene, 3616);
        assert!(
            scene
                .get(n1_id)
                .unwrap()
                .local_rect
                .approx_eq(wm.window_rect(w1).unwrap(), 0.5),
            "interactive drag resize must snap 1:1 with zero animation lag"
        );
        reconciler.set_interactive_resize(None);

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
        let mut reconciler = SceneReconciler::new(ReconcilerConfig {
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
}
