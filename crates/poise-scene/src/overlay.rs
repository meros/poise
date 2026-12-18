//! Pure-Rust spatial visual callouts, spotlight focus dimming, and guided walkthrough overlays.
//!
//! Strict dependency quarantine: ZERO Smithay, Wayland, DRM, or GPU dependencies.

use std::collections::BTreeSet;

use poise_math::{LinearRgba, Oklch, Rect};
use poise_wm::{GlassSurfaceKind, LayerEffects, WindowId};
use serde::{Deserialize, Serialize};

/// Default opacity for Spotlight Focus Dimming scrims over non-target areas.
pub const DEFAULT_SPOTLIGHT_DIM_OPACITY: f32 = 0.62;

/// Maximum permitted dimming scrim opacity so desktop structure remains dimly legible.
pub const MAX_SPOTLIGHT_DIM_OPACITY: f32 = 0.95;

/// Visual presentation kind for a window-anchored [`SpatialCallout`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CalloutKind {
    /// Translucent Oklch highlight wash with a crisp inner border rim over the target region.
    Highlight,
    /// High-contrast glowing Oklch bounding box outline with optional micro-tag pill.
    BoundingBox,
    /// Concentric animated Oklch pointer/focus beacon anchored inside the target region.
    PointerBeacon,
    /// Self-contained frosted Liquid Glass callout card with Oklch specular rim and indicator chrome.
    CalloutCard,
}

impl CalloutKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Highlight => "highlight",
            Self::BoundingBox => "bounding_box",
            Self::PointerBeacon => "pointer_beacon",
            Self::CalloutCard => "callout_card",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "highlight" | "wash" | "tint" => Some(Self::Highlight),
            "bounding_box" | "bounding-box" | "bbox" | "box" | "outline" => Some(Self::BoundingBox),
            "pointer_beacon" | "pointer-beacon" | "beacon" | "pointer" | "pin" => {
                Some(Self::PointerBeacon)
            }
            "callout_card" | "callout-card" | "card" | "pill" | "note" => Some(Self::CalloutCard),
            _ => None,
        }
    }

    #[must_use]
    pub const fn is_animated(self) -> bool {
        matches!(self, Self::PointerBeacon)
    }
}

/// Perceptually uniform Oklch semantic accent for [`SpatialCallout`] primitives.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CalloutAccent {
    #[default]
    Info,
    Warning,
    Success,
    Urgent,
}

impl CalloutAccent {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Success => "success",
            Self::Urgent => "urgent",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "info" | "cyan" | "blue" | "note" => Some(Self::Info),
            "warning" | "warn" | "amber" | "gold" | "yellow" => Some(Self::Warning),
            "success" | "ok" | "done" | "emerald" | "green" => Some(Self::Success),
            "urgent" | "error" | "critical" | "alert" | "red" | "coral" => Some(Self::Urgent),
            _ => None,
        }
    }

    /// Deterministic breathing/pulse phase in `[0.0, 1.0]` driven by `now_ms`.
    #[must_use]
    pub fn pulse_phase(now_ms: u64) -> f32 {
        let t = (now_ms as f32) / 1000.0;
        ((t * std::f32::consts::TAU / 1.8).sin() * 0.5 + 0.5).clamp(0.0, 1.0)
    }

    /// Primary perceptually uniform Oklch stroke/halo color.
    #[must_use]
    pub fn primary_oklch(self, now_ms: u64, pulse: bool) -> Oklch {
        let p = if pulse {
            Self::pulse_phase(now_ms)
        } else {
            0.5
        };
        match self {
            Self::Info => Oklch::new(0.75 + 0.08 * p, 0.15 + 0.02 * p, 215.0, 1.0),
            Self::Warning => Oklch::new(0.81 + 0.07 * p, 0.17 + 0.02 * p, 74.0, 1.0),
            Self::Success => Oklch::new(0.75 + 0.07 * p, 0.16 + 0.02 * p, 152.0, 1.0),
            Self::Urgent => Oklch::new(0.66 + 0.09 * p, 0.21 + 0.02 * p, 24.0, 1.0),
        }
    }

    /// Bright luminous core Oklch color for indicator dots and pointer beacons.
    #[must_use]
    pub fn core_oklch(self, now_ms: u64) -> Oklch {
        let base = self.primary_oklch(now_ms, false);
        Oklch::new(
            (base.l + 0.11).min(0.95),
            (base.c + 0.02).min(0.24),
            base.h,
            1.0,
        )
    }

    /// Translucent linear-light highlight fill color.
    #[must_use]
    pub fn highlight_fill(self) -> LinearRgba {
        let base = self.primary_oklch(0, false);
        Oklch::new((base.l - 0.10).max(0.40), base.c * 0.85, base.h, 1.0).to_linear_rgba()
    }

    /// Dark tinted glass base hex for `LiquidGlassRect` callout cards & micro-tags.
    #[must_use]
    pub const fn glass_fill_hex(self) -> &'static str {
        match self {
            Self::Info => "#0d2230",
            Self::Warning => "#2e200b",
            Self::Success => "#0d261a",
            Self::Urgent => "#2e1017",
        }
    }

    /// Build a frosted Liquid Glass material preset for [`CalloutKind::CalloutCard`] and tags.
    #[must_use]
    pub fn card_glass_material(self) -> LayerEffects {
        LayerEffects {
            blur: true,
            liquid_glass: true,
            surface: GlassSurfaceKind::ConvexSquircle,
            refraction: 1.48,
            dispersion: 0.018,
            reflection: 0.38,
            lensing: 1.06,
            frost_radius: 12.0,
            frost: 0.58,
            absorb: 0.18,
            photochromic: 0.12,
            specular: 0.56,
            shine: 0.74,
            bezel: 9.0,
            thickness: 9.0,
            fill_color: self.glass_fill_hex().to_string(),
            fill_alpha: 0.50,
            ..LayerEffects::default()
        }
    }
}

/// Window-anchored spatial visual callout projected into output space by `SceneReconciler`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpatialCallout {
    pub id: String,
    pub window_id: WindowId,
    /// Window-local rectangle in logical pixels (clamped to the window's bounds on projection).
    pub region: Rect,
    pub kind: CalloutKind,
    #[serde(default)]
    pub accent: CalloutAccent,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_index: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<u64>,
}

impl SpatialCallout {
    /// Returns `true` when this callout has expired at deterministic timestamp `now_ms`.
    #[must_use]
    pub const fn is_expired(&self, now_ms: u64) -> bool {
        match self.expires_at_ms {
            Some(exp) => now_ms >= exp,
            None => false,
        }
    }

    /// Clamp this callout's window-local `region` strictly inside `[0, window_rect.w] × [0, window_rect.h]`.
    #[must_use]
    pub fn clamp_region_to_window(&self, window_rect: Rect) -> Option<Rect> {
        if window_rect.w <= 0.0 || window_rect.h <= 0.0 {
            return None;
        }
        if self.kind == CalloutKind::PointerBeacon && (self.region.w <= 0.0 || self.region.h <= 0.0)
        {
            let diameter = 28.0_f32.min(window_rect.w).min(window_rect.h);
            let half = diameter * 0.5;
            let cx = self.region.x.clamp(half, (window_rect.w - half).max(half));
            let cy = self.region.y.clamp(half, (window_rect.h - half).max(half));
            return Some(Rect::new(
                (cx - half).clamp(0.0, (window_rect.w - diameter).max(0.0)),
                (cy - half).clamp(0.0, (window_rect.h - diameter).max(0.0)),
                diameter,
                diameter,
            ));
        }
        clamp_local_rect(self.region, window_rect)
    }

    /// Clamp `region` into the window bounds and map it into output-space coordinates.
    #[must_use]
    pub fn project_to_output(&self, window_rect: Rect) -> Option<Rect> {
        let local = self.clamp_region_to_window(window_rect)?;
        Some(Rect::new(
            window_rect.x + local.x,
            window_rect.y + local.y,
            local.w,
            local.h,
        ))
    }
}

/// Clamp a window-local rectangle strictly within `[0, window_rect.w] × [0, window_rect.h]`.
#[must_use]
pub fn clamp_local_rect(local: Rect, window_rect: Rect) -> Option<Rect> {
    if window_rect.w <= 0.0 || window_rect.h <= 0.0 {
        return None;
    }
    let rx0 = local.x;
    let ry0 = local.y;
    let rx1 = local.x + local.w.max(0.0);
    let ry1 = local.y + local.h.max(0.0);
    if !rx0.is_finite() || !ry0.is_finite() || !rx1.is_finite() || !ry1.is_finite() {
        return None;
    }
    let x0 = rx0.clamp(0.0, window_rect.w);
    let y0 = ry0.clamp(0.0, window_rect.h);
    let x1 = rx1.clamp(0.0, window_rect.w);
    let y1 = ry1.clamp(0.0, window_rect.h);
    let w = (x1 - x0).max(0.0);
    let h = (y1 - y0).max(0.0);
    if w <= 0.0 || h <= 0.0 {
        None
    } else {
        Some(Rect::new(x0, y0, w, h))
    }
}

/// Clamp a window-local region to `window_rect` and translate into output-space coordinates.
#[must_use]
pub fn project_local_rect(local: Rect, window_rect: Rect) -> Option<Rect> {
    let clamped = clamp_local_rect(local, window_rect)?;
    Some(Rect::new(
        window_rect.x + clamped.x,
        window_rect.y + clamped.y,
        clamped.w,
        clamped.h,
    ))
}

const fn default_dim_opacity() -> f32 {
    DEFAULT_SPOTLIGHT_DIM_OPACITY
}

/// Spotlight Focus Dimming configuration attenuating non-target windows and regions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpotlightConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_dim_opacity")]
    pub dim_opacity: f32,
    #[serde(default)]
    pub focus_windows: Vec<WindowId>,
    #[serde(default)]
    pub focus_regions: Vec<(WindowId, Rect)>,
}

impl Default for SpotlightConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            dim_opacity: DEFAULT_SPOTLIGHT_DIM_OPACITY,
            focus_windows: Vec::new(),
            focus_regions: Vec::new(),
        }
    }
}

impl SpotlightConfig {
    /// Returns `true` when spotlight dimming should project scrims onto the scene.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.enabled && self.clamped_opacity() > 0.005
    }

    /// Opacity clamped into `[0.0, MAX_SPOTLIGHT_DIM_OPACITY]`.
    #[must_use]
    pub fn clamped_opacity(&self) -> f32 {
        if !self.dim_opacity.is_finite() {
            return DEFAULT_SPOTLIGHT_DIM_OPACITY;
        }
        self.dim_opacity.clamp(0.0, MAX_SPOTLIGHT_DIM_OPACITY)
    }

    /// Returns `true` if `window` is a whole-window spotlight target.
    #[must_use]
    pub fn focuses_whole_window(&self, window: WindowId) -> bool {
        self.focus_windows.contains(&window)
    }

    /// Returns `true` if `window` is either a whole-window target or owns at least one focus region.
    #[must_use]
    pub fn touches_window(&self, window: WindowId) -> bool {
        self.focuses_whole_window(window) || self.focus_regions.iter().any(|(w, _)| *w == window)
    }

    /// Collect all window IDs referenced by this spotlight configuration.
    #[must_use]
    pub fn referenced_windows(&self) -> BTreeSet<WindowId> {
        let mut set: BTreeSet<WindowId> = self.focus_windows.iter().copied().collect();
        for (w, _) in &self.focus_regions {
            set.insert(*w);
        }
        set
    }
}

/// One step inside a [`WalkthroughGuide`], atomically setting spotlight targets and callouts.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WalkthroughStep {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default)]
    pub caption: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spotlight: Option<SpotlightConfig>,
    #[serde(default)]
    pub callouts: Vec<SpatialCallout>,
}

/// Multi-step guided agent walkthrough controlling spotlight dimming and spatial callouts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WalkthroughGuide {
    pub id: String,
    pub title: String,
    pub steps: Vec<WalkthroughStep>,
    #[serde(default)]
    pub active_step: usize,
}

impl WalkthroughGuide {
    /// Return the currently active step, if any.
    #[must_use]
    pub fn current_step(&self) -> Option<&WalkthroughStep> {
        self.steps.get(self.active_step)
    }

    /// Advance to the next step (clamped to the last step). Returns `true` if the step changed.
    pub fn step_next(&mut self) -> bool {
        if self.steps.is_empty() || self.active_step + 1 >= self.steps.len() {
            return false;
        }
        self.active_step += 1;
        true
    }

    /// Rewind to the previous step (clamped to 0). Returns `true` if the step changed.
    pub fn step_prev(&mut self) -> bool {
        if self.active_step == 0 {
            return false;
        }
        self.active_step -= 1;
        true
    }

    /// Jump to an explicit 0-based step index.
    pub fn step_goto(&mut self, index: usize) -> Result<bool, String> {
        if index >= self.steps.len() {
            return Err(format!(
                "walkthrough step index {index} out of range (steps: {})",
                self.steps.len()
            ));
        }
        let changed = self.active_step != index;
        self.active_step = index;
        Ok(changed)
    }

    /// Materialize the active step's callouts, populating `step_index` when omitted.
    #[must_use]
    pub fn active_callouts(&self) -> Vec<SpatialCallout> {
        let Some(step) = self.current_step() else {
            return Vec::new();
        };
        step.callouts
            .iter()
            .cloned()
            .map(|mut c| {
                if c.step_index.is_none() {
                    c.step_index = Some(self.active_step);
                }
                c
            })
            .collect()
    }

    /// Materialize the active step's spotlight configuration (disabled if step omits spotlight).
    #[must_use]
    pub fn active_spotlight(&self) -> SpotlightConfig {
        self.current_step()
            .and_then(|s| s.spotlight.clone())
            .unwrap_or_default()
    }

    /// Collect every window ID referenced across all steps of this walkthrough.
    #[must_use]
    pub fn referenced_windows(&self) -> BTreeSet<WindowId> {
        let mut set = BTreeSet::new();
        for step in &self.steps {
            for callout in &step.callouts {
                set.insert(callout.window_id);
            }
            if let Some(spot) = &step.spotlight {
                set.extend(spot.referenced_windows());
            }
        }
        set
    }
}

/// Authoritative pure-Rust overlay state held by `SceneReconciler`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OverlayState {
    pub callouts: Vec<SpatialCallout>,
    pub spotlight: SpotlightConfig,
    pub walkthrough: Option<WalkthroughGuide>,
}

impl OverlayState {
    /// Insert or replace spatial callouts. When `replace` is `false`, callouts are upserted by `id`.
    pub fn set_callouts(&mut self, callouts: Vec<SpatialCallout>, replace: bool) {
        if replace {
            self.callouts = callouts;
            return;
        }
        for incoming in callouts {
            if let Some(existing) = self.callouts.iter_mut().find(|c| c.id == incoming.id) {
                *existing = incoming;
            } else {
                self.callouts.push(incoming);
            }
        }
    }

    /// Remove callouts filtered by optional `window_id` and/or `ids`. When both are `None`, clears all.
    pub fn clear_callouts(&mut self, window_id: Option<WindowId>, ids: Option<&[String]>) -> usize {
        let before = self.callouts.len();
        self.callouts.retain(|c| {
            let match_win = window_id.is_none_or(|w| c.window_id == w);
            let match_id = ids.is_none_or(|list| list.iter().any(|id| id == &c.id));
            !(match_win && match_id)
        });
        before - self.callouts.len()
    }

    /// Replace the active [`SpotlightConfig`].
    pub fn set_spotlight(&mut self, mut spotlight: SpotlightConfig) {
        spotlight.dim_opacity = spotlight.clamped_opacity();
        self.spotlight = spotlight;
    }

    /// Start a guided walkthrough and atomically apply its active step's overlays.
    pub fn start_walkthrough(&mut self, mut guide: WalkthroughGuide) -> Result<(), String> {
        if guide.id.trim().is_empty() {
            return Err("walkthrough `id` must not be empty".into());
        }
        if guide.steps.is_empty() {
            return Err("walkthrough `steps` must contain at least one step".into());
        }
        if guide.active_step >= guide.steps.len() {
            return Err(format!(
                "walkthrough `active_step` {} out of range (steps: {})",
                guide.active_step,
                guide.steps.len()
            ));
        }
        // Clamp spotlight opacities across all steps.
        for step in &mut guide.steps {
            if let Some(spot) = &mut step.spotlight {
                spot.dim_opacity = spot.clamped_opacity();
            }
        }
        self.spotlight = guide.active_spotlight();
        self.callouts = guide.active_callouts();
        self.walkthrough = Some(guide);
        Ok(())
    }

    /// Step the active walkthrough and atomically swap active spotlight & callout overlays.
    pub fn step_walkthrough_next(&mut self) -> Result<bool, String> {
        let Some(guide) = &mut self.walkthrough else {
            return Err("no active walkthrough".into());
        };
        let changed = guide.step_next();
        self.spotlight = guide.active_spotlight();
        self.callouts = guide.active_callouts();
        Ok(changed)
    }

    /// Rewind the active walkthrough by one step and atomically swap overlays.
    pub fn step_walkthrough_prev(&mut self) -> Result<bool, String> {
        let Some(guide) = &mut self.walkthrough else {
            return Err("no active walkthrough".into());
        };
        let changed = guide.step_prev();
        self.spotlight = guide.active_spotlight();
        self.callouts = guide.active_callouts();
        Ok(changed)
    }

    /// Jump the active walkthrough to an explicit step index and atomically swap overlays.
    pub fn step_walkthrough_goto(&mut self, index: usize) -> Result<bool, String> {
        let Some(guide) = &mut self.walkthrough else {
            return Err("no active walkthrough".into());
        };
        let changed = guide.step_goto(index)?;
        self.spotlight = guide.active_spotlight();
        self.callouts = guide.active_callouts();
        Ok(changed)
    }

    /// Stop the active walkthrough and clear its active spotlight & callouts atomically.
    pub fn stop_walkthrough(&mut self) -> Option<WalkthroughGuide> {
        let stopped = self.walkthrough.take();
        if stopped.is_some() {
            self.callouts.clear();
            self.spotlight = SpotlightConfig::default();
        }
        stopped
    }

    /// Deterministically remove all expired callouts at `now_ms`. Returns count removed.
    pub fn prune_expired(&mut self, now_ms: u64) -> usize {
        let before = self.callouts.len();
        self.callouts.retain(|c| !c.is_expired(now_ms));
        before - self.callouts.len()
    }

    /// Returns `true` when any spotlight scrim, callout, or walkthrough HUD is active.
    #[must_use]
    pub fn has_active_overlays(&self, now_ms: u64) -> bool {
        self.spotlight.is_active()
            || self.walkthrough.is_some()
            || self.callouts.iter().any(|c| !c.is_expired(now_ms))
    }

    /// Returns `true` when any non-expired callout requires ongoing animation or timed expiration.
    #[must_use]
    pub fn has_animated_or_expiring_callouts(&self, now_ms: u64) -> bool {
        self.callouts
            .iter()
            .any(|c| !c.is_expired(now_ms) && (c.kind.is_animated() || c.expires_at_ms.is_some()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callout_clamps_window_local_region_and_maps_to_output_space() {
        let win_rect = Rect::new(100.0, 50.0, 400.0, 300.0);
        let callout = SpatialCallout {
            id: "c1".into(),
            window_id: WindowId(1),
            region: Rect::new(-25.0, 200.0, 500.0, 200.0),
            kind: CalloutKind::BoundingBox,
            accent: CalloutAccent::Warning,
            label: Some("Overflow region".into()),
            step_index: Some(0),
            expires_at_ms: None,
        };
        let clamped = callout.clamp_region_to_window(win_rect).unwrap();
        assert_eq!(clamped, Rect::new(0.0, 200.0, 400.0, 100.0));
        let projected = callout.project_to_output(win_rect).unwrap();
        assert_eq!(projected, Rect::new(100.0, 250.0, 400.0, 100.0));
    }

    #[test]
    fn pointer_beacon_clamps_point_inside_window_bounds() {
        let win_rect = Rect::new(20.0, 40.0, 200.0, 120.0);
        let beacon = SpatialCallout {
            id: "b1".into(),
            window_id: WindowId(2),
            region: Rect::new(260.0, 150.0, 0.0, 0.0),
            kind: CalloutKind::PointerBeacon,
            accent: CalloutAccent::Urgent,
            label: None,
            step_index: None,
            expires_at_ms: None,
        };
        let out = beacon.project_to_output(win_rect).unwrap();
        assert!(out.x >= win_rect.x && out.right() <= win_rect.right());
        assert!(out.y >= win_rect.y && out.bottom() <= win_rect.bottom());
        assert!((out.w - 28.0).abs() < 1e-3);
    }

    #[test]
    fn deterministic_expiration_and_walkthrough_stepping() {
        let mut state = OverlayState::default();
        let guide = WalkthroughGuide {
            id: "tour".into(),
            title: "Onboarding".into(),
            active_step: 0,
            steps: vec![
                WalkthroughStep {
                    title: Some("Step 1".into()),
                    caption: "Inspect terminal".into(),
                    spotlight: Some(SpotlightConfig {
                        enabled: true,
                        dim_opacity: 0.65,
                        focus_windows: vec![WindowId(1)],
                        focus_regions: vec![],
                    }),
                    callouts: vec![SpatialCallout {
                        id: "s1".into(),
                        window_id: WindowId(1),
                        region: Rect::new(10.0, 10.0, 100.0, 60.0),
                        kind: CalloutKind::BoundingBox,
                        accent: CalloutAccent::Info,
                        label: Some("Logs".into()),
                        step_index: None,
                        expires_at_ms: Some(5_000),
                    }],
                },
                WalkthroughStep {
                    title: Some("Step 2".into()),
                    caption: "Inspect editor".into(),
                    spotlight: Some(SpotlightConfig {
                        enabled: true,
                        dim_opacity: 0.55,
                        focus_windows: vec![WindowId(2)],
                        focus_regions: vec![],
                    }),
                    callouts: vec![SpatialCallout {
                        id: "s2".into(),
                        window_id: WindowId(2),
                        region: Rect::new(20.0, 30.0, 120.0, 80.0),
                        kind: CalloutKind::CalloutCard,
                        accent: CalloutAccent::Success,
                        label: Some("Apply patch".into()),
                        step_index: None,
                        expires_at_ms: None,
                    }],
                },
            ],
        };

        state.start_walkthrough(guide).expect("start");
        assert_eq!(state.callouts.len(), 1);
        assert_eq!(state.callouts[0].id, "s1");
        assert_eq!(state.callouts[0].step_index, Some(0));
        assert_eq!(state.spotlight.focus_windows, vec![WindowId(1)]);

        // Prune before expiration keeps s1; at/after expiration removes it.
        assert_eq!(state.prune_expired(4_999), 0);
        assert_eq!(state.prune_expired(5_000), 1);
        assert!(state.callouts.is_empty());

        // Step next atomically swaps to step 2 overlays.
        assert!(state.step_walkthrough_next().unwrap());
        assert_eq!(state.callouts.len(), 1);
        assert_eq!(state.callouts[0].id, "s2");
        assert_eq!(state.callouts[0].step_index, Some(1));
        assert_eq!(state.spotlight.focus_windows, vec![WindowId(2)]);

        // Rewind returns to step 1 overlays.
        assert!(state.step_walkthrough_prev().unwrap());
        assert_eq!(state.callouts[0].id, "s1");

        // Stop clears walkthrough + overlays atomically.
        assert!(state.stop_walkthrough().is_some());
        assert!(state.walkthrough.is_none());
        assert!(state.callouts.is_empty());
        assert!(!state.spotlight.enabled);
    }
}
