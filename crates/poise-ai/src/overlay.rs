//! Pure-Rust AI control-plane types for spatial visual callouts, spotlight focus dimming,
//! and guided agent walkthrough overlays.
//!
//! Strict dependency quarantine: ZERO Smithay, Wayland, DRM, or GPU dependencies.

use poise_math::Rect;
pub use poise_scene::{
    CalloutAccent, CalloutKind, DEFAULT_SPOTLIGHT_DIM_OPACITY, MAX_SPOTLIGHT_DIM_OPACITY,
    OverlayState, SpatialCallout, SpotlightConfig, WalkthroughGuide, WalkthroughStep,
    clamp_local_rect, project_local_rect,
};
use poise_wm::{WindowId, WmState};
use serde::{Deserialize, Serialize};

/// Step transition direction for `ai.step_walkthrough` / `poise_step_walkthrough`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WalkthroughDirection {
    Next,
    Prev,
    Goto,
}

impl WalkthroughDirection {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Next => "next",
            Self::Prev => "prev",
            Self::Goto => "goto",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "next" | "forward" | "advance" => Some(Self::Next),
            "prev" | "previous" | "back" | "rewind" => Some(Self::Prev),
            "goto" | "jump" | "set" => Some(Self::Goto),
            _ => None,
        }
    }
}

/// Request parameters for `ai.set_callouts` / `poise_set_callouts`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SetCalloutsParams {
    #[serde(default)]
    pub callouts: Vec<SpatialCallout>,
    /// When `true`, replaces all existing callouts; when `false` (default), upserts by `id`.
    #[serde(default)]
    pub replace: bool,
}

/// Request parameters for `ai.clear_callouts` / `poise_clear_callouts`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClearCalloutsParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<WindowId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ids: Option<Vec<String>>,
}

/// Request parameters for `ai.set_spotlight` / `poise_set_spotlight`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SetSpotlightParams {
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dim_opacity: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus_windows: Option<Vec<WindowId>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus_regions: Option<Vec<(WindowId, Rect)>>,
}

impl SetSpotlightParams {
    /// Convert into a normalized [`SpotlightConfig`], clamping `dim_opacity` safely.
    #[must_use]
    pub fn into_config(self) -> SpotlightConfig {
        let mut cfg = SpotlightConfig {
            enabled: self.enabled,
            dim_opacity: self.dim_opacity.unwrap_or(DEFAULT_SPOTLIGHT_DIM_OPACITY),
            focus_windows: self.focus_windows.unwrap_or_default(),
            focus_regions: self.focus_regions.unwrap_or_default(),
        };
        cfg.dim_opacity = cfg.clamped_opacity();
        cfg
    }
}

/// Request parameters for `ai.start_walkthrough` / `poise_start_walkthrough`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StartWalkthroughParams {
    pub id: String,
    pub title: String,
    pub steps: Vec<WalkthroughStep>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_step: Option<usize>,
}

/// Request parameters for `ai.step_walkthrough` / `poise_step_walkthrough`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepWalkthroughParams {
    pub direction: WalkthroughDirection,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<usize>,
}

/// Spatial callout augmented with its clamped window-local region and output-space projection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectedCallout {
    #[serde(flatten)]
    pub callout: SpatialCallout,
    /// Clamped window-local region inside `[0, win.w] × [0, win.h]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clamped_region: Option<Rect>,
    /// Output-space rectangle projected by `SceneReconciler` when the window is visible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_rect: Option<Rect>,
    /// Whether the target window is currently visible on an active output.
    pub visible: bool,
}

/// Spotlight focus region augmented with its clamped output-space rectangle.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectedFocusRegion {
    pub window_id: WindowId,
    pub region: Rect,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_rect: Option<Rect>,
}

/// Concise summary of the currently running [`WalkthroughGuide`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WalkthroughSummary {
    pub id: String,
    pub title: String,
    pub active_step: usize,
    pub total_steps: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_title: Option<String>,
    pub caption: String,
}

impl WalkthroughSummary {
    #[must_use]
    pub fn from_guide(guide: &WalkthroughGuide) -> Self {
        let step = guide.current_step();
        Self {
            id: guide.id.clone(),
            title: guide.title.clone(),
            active_step: guide.active_step,
            total_steps: guide.steps.len(),
            step_title: step.and_then(|s| s.title.clone()),
            caption: step.map_or_else(String::new, |s| s.caption.clone()),
        }
    }
}

/// Complete projected overlay state returned by `ai.list_overlays` and `poise://desktop/overlays`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OverlaySnapshot {
    pub callouts: Vec<ProjectedCallout>,
    pub spotlight: SpotlightConfig,
    #[serde(default)]
    pub projected_focus_regions: Vec<ProjectedFocusRegion>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub walkthrough: Option<WalkthroughSummary>,
    pub projected_scene_nodes: usize,
}

/// Structured result returned by `ai.set_callouts`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SetCalloutsResult {
    pub active_count: usize,
    pub callouts: Vec<ProjectedCallout>,
    pub projected_scene_nodes: usize,
}

/// Structured result returned by `ai.clear_callouts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClearCalloutsResult {
    pub removed: usize,
    pub remaining: usize,
    pub projected_scene_nodes: usize,
}

/// Structured result returned by `ai.set_spotlight`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SetSpotlightResult {
    pub spotlight: SpotlightConfig,
    #[serde(default)]
    pub projected_focus_regions: Vec<ProjectedFocusRegion>,
    pub projected_scene_nodes: usize,
}

/// Structured result returned by `ai.start_walkthrough`, `ai.step_walkthrough`, and `ai.stop_walkthrough`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WalkthroughResult {
    pub active: bool,
    pub changed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub walkthrough: Option<WalkthroughSummary>,
    pub overlay: OverlaySnapshot,
}

/// Build a deterministic [`OverlaySnapshot`] projecting window-local coordinates against `wm`.
#[must_use]
pub fn build_overlay_snapshot(
    overlays: &OverlayState,
    wm: &WmState,
    projected_scene_nodes: usize,
    now_ms: u64,
) -> OverlaySnapshot {
    let callouts = overlays
        .callouts
        .iter()
        .filter(|c| !c.is_expired(now_ms))
        .map(|c| {
            let visible = wm.is_window_visible(c.window_id);
            let win_rect = wm.window_rect(c.window_id);
            let clamped_region = win_rect.and_then(|r| c.clamp_region_to_window(r));
            let output_rect = if visible {
                win_rect.and_then(|r| c.project_to_output(r))
            } else {
                None
            };
            ProjectedCallout {
                callout: c.clone(),
                clamped_region,
                output_rect,
                visible,
            }
        })
        .collect();

    let projected_focus_regions = overlays
        .spotlight
        .focus_regions
        .iter()
        .map(|&(window_id, region)| {
            let output_rect = if wm.is_window_visible(window_id) {
                wm.window_rect(window_id)
                    .and_then(|r| project_local_rect(region, r))
            } else {
                None
            };
            ProjectedFocusRegion {
                window_id,
                region,
                output_rect,
            }
        })
        .collect();

    OverlaySnapshot {
        callouts,
        spotlight: overlays.spotlight.clone(),
        projected_focus_regions,
        walkthrough: overlays
            .walkthrough
            .as_ref()
            .map(WalkthroughSummary::from_guide),
        projected_scene_nodes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_overlay_snapshot_clamps_and_maps_regions() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (w1, _) = wm.open_window("editor", "helix");
        let (w2, _) = wm.open_window("terminal", "foot");
        let w2_rect = wm.window_rect(w2).unwrap();

        let mut overlays = OverlayState::default();
        overlays.set_spotlight(SpotlightConfig {
            enabled: true,
            dim_opacity: 0.7,
            focus_windows: vec![w1],
            focus_regions: vec![(w2, Rect::new(-10.0, 20.0, 200.0, 100.0))],
        });
        overlays.set_callouts(
            vec![SpatialCallout {
                id: "c1".into(),
                window_id: w2,
                region: Rect::new(-20.0, 30.0, 9999.0, 100.0),
                kind: CalloutKind::BoundingBox,
                accent: CalloutAccent::Info,
                label: Some("Check output".into()),
                step_index: None,
                expires_at_ms: Some(5_000),
            }],
            true,
        );

        let snap = build_overlay_snapshot(&overlays, &wm, 7, 1_000);
        assert_eq!(snap.callouts.len(), 1);
        assert!(snap.callouts[0].visible);
        let out_rect = snap.callouts[0].output_rect.unwrap();
        assert_eq!(out_rect.x, w2_rect.x);
        assert_eq!(out_rect.right(), w2_rect.right());
        assert_eq!(snap.projected_focus_regions.len(), 1);
        assert!(snap.projected_focus_regions[0].output_rect.is_some());

        // Past expiration -> excluded from snapshot deterministically.
        let snap_expired = build_overlay_snapshot(&overlays, &wm, 0, 5_000);
        assert!(snap_expired.callouts.is_empty());
    }
}
