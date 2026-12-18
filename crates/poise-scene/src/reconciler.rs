use std::collections::{BTreeMap, BTreeSet};

use poise_math::{LinearRgba, Oklch, Rect, SpringConfig, Squircle};
use poise_wm::{AgentAnnotation, GlassSurfaceKind, LayerEffects, WindowId, WmState};
use serde::{Deserialize, Serialize};

use crate::graph::{SceneGraph, SceneNodeId, SceneNodeKind};
use crate::surface::SurfaceId;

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
            dispersion: 0.016,
            reflection: 0.36,
            lensing: 1.05,
            frost_radius: 10.0,
            frost: 0.56,
            absorb: 0.16,
            photochromic: 0.12,
            specular: 0.52,
            shine: 0.72,
            bezel: 8.0,
            thickness: 8.0,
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
    pub corner_radius: f32,
    pub focused_border: Oklch,
    pub unfocused_border: Oklch,
    pub background_color: LinearRgba,
    pub animate_layout: bool,
    pub provenance_duration_ms: u64,
}

impl Default for ReconcilerConfig {
    fn default() -> Self {
        Self {
            spring: SpringConfig::snappy(),
            border_width: 2.0,
            corner_radius: 0.0,
            focused_border: Oklch::new(0.74, 0.14, 235.0, 1.0),
            unfocused_border: Oklch::new(0.36, 0.02, 240.0, 1.0),
            background_color: LinearRgba::new(0.025, 0.03, 0.045, 1.0),
            animate_layout: true,
            provenance_duration_ms: DEFAULT_PROVENANCE_PULSE_MS,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct WindowNodes {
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
        scene.remove_node(self.border_node);
        scene.remove_node(self.surface_node);
        for id in [
            self.halo_node,
            self.rim_node,
            self.badge_glass_node,
            self.badge_rim_node,
            self.badge_dot_node,
            self.badge_bar_node,
            self.provenance_node,
        ]
        .into_iter()
        .flatten()
        {
            scene.remove_node(id);
        }
    }
}

/// Diffs `poise-wm` logical state into `poise-scene` spring-animated presentation nodes,
/// living Oklch agent presence halos, frosted Liquid Glass status pills, and visual provenance pulses.
#[derive(Debug, Clone)]
pub struct SceneReconciler {
    pub config: ReconcilerConfig,
    background_node: Option<SceneNodeId>,
    window_nodes: BTreeMap<WindowId, WindowNodes>,
    window_surfaces: BTreeMap<WindowId, SurfaceId>,
    provenance_pulses: BTreeMap<WindowId, ProvenancePulse>,
}

impl SceneReconciler {
    #[must_use]
    pub fn new(config: ReconcilerConfig) -> Self {
        Self {
            config,
            background_node: None,
            window_nodes: BTreeMap::new(),
            window_surfaces: BTreeMap::new(),
            provenance_pulses: BTreeMap::new(),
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

    /// Returns `true` if any visible window has an animated agent halo or decaying provenance pulse.
    #[must_use]
    pub fn has_active_visual_effects(&self, wm: &WmState, now_ms: u64) -> bool {
        if self
            .provenance_pulses
            .values()
            .any(|p| p.is_active_at(now_ms) && wm.is_window_visible(p.window))
        {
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
    /// frosted Liquid Glass status pills, visual provenance pulses, and snapshot flags.
    pub fn reconcile(&mut self, wm: &WmState, scene: &mut SceneGraph, now_ms: u64) {
        if scene.layer_effects != wm.layer_effects {
            scene.layer_effects = wm.layer_effects.clone();
            scene.damage.mark_full();
        }
        // Prune expired provenance pulses deterministically.
        self.provenance_pulses
            .retain(|_, pulse| pulse.is_active_at(now_ms));

        // Compute output bounds (active output or union of all outputs).
        let output_rect = wm
            .focused_output
            .and_then(|oid| wm.outputs.get(&oid))
            .map(|o| o.rect)
            .unwrap_or_else(|| Rect::new(0.0, 0.0, 1280.0, 720.0));

        if let Some(root) = scene.get_mut(scene.root) {
            root.local_rect = output_rect;
        }

        // Ensure background node exists at bottom z_index.
        let bg_id = match self.background_node {
            Some(id) if scene.get(id).is_some() => id,
            _ => {
                let id = scene.add_node(
                    scene.root,
                    SceneNodeKind::SolidRect {
                        color: self.config.background_color,
                    },
                    output_rect,
                );
                if let Some(n) = scene.get_mut(id) {
                    n.z_index = -1000;
                }
                self.background_node = Some(id);
                id
            }
        };
        if let Some(bg) = scene.get_mut(bg_id) {
            bg.local_rect = output_rect;
            bg.kind = SceneNodeKind::SolidRect {
                color: self.config.background_color,
            };
        }

        let live_windows: BTreeSet<WindowId> = wm.window_to_node.keys().copied().collect();

        // Remove stale window nodes and pulses.
        let stale: Vec<WindowId> = self
            .window_nodes
            .keys()
            .copied()
            .filter(|w| !live_windows.contains(w))
            .collect();
        for win in stale {
            if let Some(nodes) = self.window_nodes.remove(&win) {
                nodes.remove_all(scene);
            }
            self.window_surfaces.remove(&win);
            self.provenance_pulses.remove(&win);
        }

        let focused_win = wm.focused_window();
        let focused_color = self.config.focused_border.to_linear_rgba();
        let unfocused_color = self.config.unfocused_border.to_linear_rgba();

        for (&win, &node_id) in &wm.window_to_node {
            let Some(container) = wm.containers.get(&node_id) else {
                continue;
            };
            let Some(meta) = container.as_leaf() else {
                continue;
            };
            let visible = wm.is_window_visible(win);
            let target_rect = container.rect;
            let surface_id = *self
                .window_surfaces
                .entry(win)
                .or_insert_with(|| scene.surfaces.create_surface());

            let use_frozen = wm.configures.should_hold_snapshot(win, now_ms);
            let is_focused = focused_win == Some(win);
            let base_z = if meta.fullscreen {
                500
            } else if meta.floating {
                100 + if is_focused { 10 } else { 0 }
            } else {
                10
            };

            let agent_status = AgentStatus::from_annotation(&meta.annotation);
            let active_pulse = self.active_provenance_pulse(win, now_ms);

            let border_w = if meta.fullscreen {
                0.0
            } else if agent_status.is_some() {
                self.config.border_width.max(3.0)
            } else {
                self.config.border_width
            };
            let content_rect = if border_w > 0.0 {
                target_rect.inset(border_w)
            } else {
                target_rect
            };
            let outer_clip = if self.config.corner_radius > 0.0 && !meta.fullscreen {
                Some(Squircle::smooth(self.config.corner_radius))
            } else {
                None
            };
            let inner_radius = (self.config.corner_radius - border_w).max(0.0);
            let inner_clip = if inner_radius > 0.0 && !meta.fullscreen {
                Some(Squircle::smooth(inner_radius))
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

            let mut entry = *self.window_nodes.entry(win).or_insert_with(|| {
                let border_node = scene.add_node(
                    scene.root,
                    SceneNodeKind::SolidRect {
                        color: border_color,
                    },
                    target_rect,
                );
                let surface_node = scene.add_node(
                    scene.root,
                    SceneNodeKind::SurfaceInstance {
                        surface: surface_id,
                        window: Some(win),
                        use_frozen_snapshot: use_frozen,
                    },
                    content_rect,
                );
                WindowNodes {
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

            if let Some(bn) = scene.get_mut(entry.border_node) {
                bn.visible = visible && border_w > 0.0;
                bn.z_index = base_z;
                bn.clip = outer_clip;
                bn.kind = SceneNodeKind::SolidRect {
                    color: border_color,
                };
            }
            if let Some(sn) = scene.get_mut(entry.surface_node) {
                sn.visible = visible;
                sn.z_index = base_z + 1;
                sn.clip = inner_clip;
                sn.kind = SceneNodeKind::SurfaceInstance {
                    surface: surface_id,
                    window: Some(win),
                    use_frozen_snapshot: use_frozen,
                };
            }

            // Animate or snap primary border + surface nodes.
            if self.config.animate_layout {
                scene.animate_rect_to(entry.border_node, target_rect, self.config.spring);
                scene.animate_rect_to(entry.surface_node, content_rect, self.config.spring);
            } else {
                if let Some(bn) = scene.get_mut(entry.border_node) {
                    bn.local_rect = target_rect;
                    bn.anim_rect = None;
                }
                if let Some(sn) = scene.get_mut(entry.surface_node) {
                    sn.local_rect = content_rect;
                    sn.anim_rect = None;
                }
            }

            // Reconcile Living Oklch Agent Presence Halo & Liquid Glass Corner Badge Pill.
            if let Some(status) = agent_status
                && !meta.fullscreen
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
                    &mut entry.halo_node,
                    SceneNodeKind::SolidRect {
                        color: border_color,
                    },
                    halo_rect,
                );
                if let Some(hn) = scene.get_mut(halo_id) {
                    hn.visible = visible;
                    hn.z_index = base_z - 1;
                    hn.clip = halo_clip;
                    hn.opacity = halo_opacity;
                    hn.kind = SceneNodeKind::SolidRect {
                        color: border_color,
                    };
                }
                set_node_rect(
                    scene,
                    halo_id,
                    halo_rect,
                    self.config.animate_layout,
                    self.config.spring,
                );

                // Higher-contrast luminous rim overlay (`NeedsApproval` & `Error`).
                if let Some((rim_oklch, rim_thickness, rim_hl)) = status.contrast_rim() {
                    let rim_id = ensure_aux_node(
                        scene,
                        &mut entry.rim_node,
                        SceneNodeKind::HaloOutline {
                            color: rim_oklch.to_linear_rgba(),
                            thickness: rim_thickness,
                            rim_highlight: rim_hl,
                        },
                        target_rect,
                    );
                    if let Some(rn) = scene.get_mut(rim_id) {
                        rn.visible = visible;
                        rn.z_index = base_z + 2;
                        rn.clip = outer_clip.or(Some(Squircle::smooth(4.0)));
                        rn.opacity = 1.0;
                        rn.kind = SceneNodeKind::HaloOutline {
                            color: rim_oklch.to_linear_rgba(),
                            thickness: rim_thickness,
                            rim_highlight: rim_hl,
                        };
                    }
                    set_node_rect(
                        scene,
                        rim_id,
                        target_rect,
                        self.config.animate_layout,
                        self.config.spring,
                    );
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

                let glass_id = ensure_aux_node(
                    scene,
                    &mut entry.badge_glass_node,
                    SceneNodeKind::LiquidGlassRect {
                        material: Box::new(pill_material.clone()),
                        radii: [pill_r; 4],
                        feather: 1.0,
                    },
                    pill_rect,
                );
                if let Some(gn) = scene.get_mut(glass_id) {
                    gn.visible = show_pill;
                    gn.z_index = base_z + 4;
                    gn.opacity = 0.96;
                    gn.clip = None;
                    gn.kind = SceneNodeKind::LiquidGlassRect {
                        material: Box::new(pill_material),
                        radii: [pill_r; 4],
                        feather: 1.0,
                    };
                }
                set_node_rect(
                    scene,
                    glass_id,
                    pill_rect,
                    self.config.animate_layout,
                    self.config.spring,
                );

                // Oklch specular rim around the Liquid Glass pill.
                let pill_rim_id = ensure_aux_node(
                    scene,
                    &mut entry.badge_rim_node,
                    SceneNodeKind::HaloOutline {
                        color: border_color,
                        thickness: 1.3,
                        rim_highlight: 0.25,
                    },
                    pill_rect,
                );
                if let Some(pr) = scene.get_mut(pill_rim_id) {
                    pr.visible = show_pill;
                    pr.z_index = base_z + 5;
                    pr.opacity = 0.90;
                    pr.clip = Some(Squircle::new(pill_r, 2.2));
                    pr.kind = SceneNodeKind::HaloOutline {
                        color: border_color,
                        thickness: 1.3,
                        rim_highlight: 0.25,
                    };
                }
                set_node_rect(
                    scene,
                    pill_rim_id,
                    pill_rect,
                    self.config.animate_layout,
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
                let dot_id = ensure_aux_node(
                    scene,
                    &mut entry.badge_dot_node,
                    SceneNodeKind::SolidRect { color: dot_color },
                    dot_rect,
                );
                if let Some(dn) = scene.get_mut(dot_id) {
                    dn.visible = show_pill;
                    dn.z_index = base_z + 6;
                    dn.opacity = 1.0;
                    dn.clip = Some(Squircle::new(dot_sz * 0.5, 2.0));
                    dn.kind = SceneNodeKind::SolidRect { color: dot_color };
                }
                set_node_rect(
                    scene,
                    dot_id,
                    dot_rect,
                    self.config.animate_layout,
                    self.config.spring,
                );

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
                let bar_id = ensure_aux_node(
                    scene,
                    &mut entry.badge_bar_node,
                    SceneNodeKind::SolidRect { color: bar_color },
                    bar_rect,
                );
                if let Some(br) = scene.get_mut(bar_id) {
                    br.visible = show_pill;
                    br.z_index = base_z + 6;
                    br.opacity = 0.92;
                    br.clip = Some(Squircle::new(bar_h * 0.5, 2.0));
                    br.kind = SceneNodeKind::SolidRect { color: bar_color };
                }
                set_node_rect(
                    scene,
                    bar_id,
                    bar_rect,
                    self.config.animate_layout,
                    self.config.spring,
                );

                if visible && status.is_animated() {
                    scene.damage.add_rect(halo_rect);
                }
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
                let pulse_id = ensure_aux_node(
                    scene,
                    &mut entry.provenance_node,
                    SceneNodeKind::HaloOutline {
                        color: pulse_color,
                        thickness: 3.0,
                        rim_highlight: 0.36,
                    },
                    pulse_rect,
                );
                if let Some(pn) = scene.get_mut(pulse_id) {
                    pn.visible = visible;
                    pn.z_index = base_z + 7;
                    pn.opacity = intensity;
                    pn.clip = pulse_clip;
                    pn.kind = SceneNodeKind::HaloOutline {
                        color: pulse_color,
                        thickness: 3.0,
                        rim_highlight: 0.36,
                    };
                }
                set_node_rect(
                    scene,
                    pulse_id,
                    pulse_rect,
                    self.config.animate_layout,
                    self.config.spring,
                );
                if visible {
                    scene.damage.add_rect(pulse_rect);
                }
            } else {
                remove_aux_node(scene, &mut entry.provenance_node);
            }

            self.window_nodes.insert(win, entry);
        }
    }
}

fn ensure_aux_node(
    scene: &mut SceneGraph,
    slot: &mut Option<SceneNodeId>,
    kind: SceneNodeKind,
    rect: Rect,
) -> SceneNodeId {
    match *slot {
        Some(id) if scene.get(id).is_some() => id,
        _ => {
            let id = scene.add_node(scene.root, kind, rect);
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

fn set_node_rect(
    scene: &mut SceneGraph,
    id: SceneNodeId,
    rect: Rect,
    animate: bool,
    spring: SpringConfig,
) {
    if animate {
        scene.animate_rect_to(id, rect, spring);
    } else if let Some(n) = scene.get_mut(id) {
        n.local_rect = rect;
        n.anim_rect = None;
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
            SceneNodeKind::SolidRect { color } => color,
            _ => panic!("expected SolidRect border"),
        };
        reconciler.reconcile(&wm, &mut scene, 600);
        let border_t600 = match scene
            .get(reconciler.border_node_for_window(w1).unwrap())
            .unwrap()
            .kind
        {
            SceneNodeKind::SolidRect { color } => color,
            _ => panic!("expected SolidRect border"),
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
}
