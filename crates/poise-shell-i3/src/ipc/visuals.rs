//! `poise_inspect_visuals`: what the FX look draws for agent status, provenance and the modes.

use std::collections::HashSet;

use poise_ai::presence::Presence;
use poise_scene::{SceneGraph, SceneNodeKind};
use poise_wm::{AgentStatus, WmState};
use serde_json::{Value, json};

use crate::ShellI3;

/// What the modes show, which are still in the backend (step 6d).
#[derive(Debug, Clone, Default)]
pub struct ModeFacts {
    pub name: String,
    pub preview_active: bool,
    pub preview_label: Option<String>,
}

impl ShellI3 {
    /// The reply to `poise_inspect_visuals`, from the scene as the look last drew it.
    #[must_use]
    pub fn inspect_visuals(
        &self,
        wm: &WmState,
        scene: &SceneGraph,
        presence: &Presence,
        modes: &ModeFacts,
        now: u64,
    ) -> Value {
        let fx = self.fx();
        let paint = scene.collect_paint_order();
        let visible = |id| scene.get(id).is_some_and(|n| n.visible);
        let mut windows = Vec::new();
        for (&win, &nid) in &wm.window_to_node {
            let status = wm
                .containers
                .get(&nid)
                .and_then(|c| c.as_leaf())
                .and_then(|m| AgentStatus::from_annotation(&m.annotation));
            let border_color = fx
                .and_then(|fx| fx.border_node_for_window(win))
                .and_then(|id| scene.get(id))
                .and_then(|n| match n.kind {
                    SceneNodeKind::HaloOutline { color, .. } => Some(color),
                    _ => None,
                });
            let halo_visible = fx
                .and_then(|fx| fx.halo_node_for_window(win))
                .is_some_and(visible);
            let badge_visible = fx
                .and_then(|fx| fx.badge_node_for_window(win))
                .is_some_and(visible);
            let provenance_node_visible = fx
                .and_then(|fx| fx.pulse_node_for_window(win))
                .is_some_and(visible);
            let pulse = presence.active_pulse(win, now);
            windows.push(json!({
                "window_id": win.raw(),
                "status": status.map(AgentStatus::as_str),
                "border_color": border_color,
                "halo_visible": halo_visible,
                "badge_visible": badge_visible,
                "provenance_visible": provenance_node_visible,
                "provenance_kind": pulse.map(|(p, _)| p.kind.as_str()),
                "provenance_intensity": pulse.map(|(_, i)| i),
            }));
        }
        let clone_count = paint.iter().filter(|n| n.is_clone()).count();
        let window_borders: HashSet<_> = wm
            .window_to_node
            .keys()
            .filter_map(|&win| fx.and_then(|fx| fx.border_node_for_window(win)))
            .collect();
        let outline_count = paint
            .iter()
            .filter(|n| matches!(n.kind, SceneNodeKind::HaloOutline { .. }))
            .filter(|n| !window_borders.contains(&n.id))
            .count();
        let glass_count = paint.iter().filter(|n| n.glass.is_some()).count();
        json!({
            "mode": modes.name,
            "preview_active": modes.preview_active,
            "preview_label": modes.preview_label,
            "windows": windows,
            "clone_count": clone_count,
            "outline_count": outline_count,
            "glass_count": glass_count,
            "paint_node_count": paint.len(),
        })
    }
}
