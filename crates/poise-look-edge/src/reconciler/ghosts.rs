//! Pictures of windows that close or hide, for as long as they fade out.

use std::collections::BTreeSet;

use poise_desktop::Desktop;
use poise_math::{Mat4, Rect};
use poise_scene::{BufferHandle, SceneGraph, SceneNodeId, SceneNodeKind, SurfaceId};
use poise_types::WindowId;

use super::nodes::WindowNodes;
use super::spaces::Z_FULLSCREEN;
use super::{OpenAnim, SceneReconciler, WindowVisualState};
use crate::edge;

#[derive(Debug, Clone)]
pub(super) struct ClosingWindowAnim {
    pub(super) source_window: Option<WindowId>,
    pub(super) buffer: BufferHandle,
    pub(super) group_node: SceneNodeId,
    center_rect: Rect,
    started_ms: u64,
    duration_ms: f32,
    /// `true` when closing/hiding inside a `Tabbed` / `Stacked` container (fade only, no scale).
    pub(super) fade_only: bool,
    scale_start: f32,
    scale_end: f32,
    alpha_start: f32,
    /// It was fullscreen, and still is above the panels.
    was_fullscreen: bool,
}

impl SceneReconciler {
    /// Remove the nodes of windows that are gone, spawning a closing animation when appropriate.
    pub(super) fn drop_gone_windows(
        &mut self,
        desktop: &Desktop,
        scene: &mut SceneGraph,
        now_ms: u64,
    ) {
        let live_windows: BTreeSet<WindowId> = desktop.placements().map(|p| p.window).collect();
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
    }

    #[must_use]
    pub fn closing_animation_count(&self) -> usize {
        self.closing_windows.len()
    }

    /// Where windows close that were fullscreen.
    pub(crate) fn fullscreen_ghosts(&self) -> impl Iterator<Item = Rect> + '_ {
        let ghosts = self.closing_windows.iter().filter(|c| c.was_fullscreen);
        ghosts.map(|c| c.center_rect)
    }

    pub(super) fn cancel_hiding_ghost(&mut self, scene: &mut SceneGraph, win: WindowId) {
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

    pub(super) fn step_closing_windows(&mut self, scene: &mut SceneGraph, now_ms: u64) {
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

    pub(super) fn try_spawn_closing_from_nodes(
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
    pub(super) fn try_spawn_hiding_ghost(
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
}
