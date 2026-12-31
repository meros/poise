//! Pictures of windows that close or hide, for as long as they fade out.

use std::collections::BTreeSet;

use poise_desktop::{Desktop, Surroundings};
use poise_math::{Point, Rect};
use poise_scene::{BufferHandle, SceneGraph, SceneNodeId, SceneNodeKind, Transition};
use poise_types::{SurfaceId, WindowId};

use super::nodes::{WindowNodes, write_part};
use super::spaces::Z_FULLSCREEN;
use super::window::CONTENT;
use super::{Flight, OpenAnim, Pop, SceneReconciler, WindowVisualState, part_of, started};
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
    /// How far from its place it was when it started to close.
    by: Point,
    /// It goes to its mark in a panel.
    flight: Option<Flight>,
    /// It was fullscreen, and still is above the panels.
    was_fullscreen: bool,
}

impl ClosingWindowAnim {
    /// How it is drawn at `now_ms`. `None` once it is over.
    fn at(&self, now_ms: u64) -> Option<Pop> {
        let t = part_of(now_ms, self.started_ms, self.duration_ms);
        if let Some(flight) = self.flight {
            let mut pop = flight.at(t);
            pop.scale *= self.scale_start;
            pop.alpha *= self.alpha_start;
            return (t < 1.0).then_some(pop);
        }
        let eased = edge::leaving(t);
        let scale = if self.fade_only {
            1.0
        } else {
            self.scale_start + (self.scale_end - self.scale_start) * eased
        };
        let alpha = (self.alpha_start * (1.0 - eased)).clamp(0.0, 1.0);
        let by = self.by;
        (t < 1.0).then_some(Pop { scale, by, alpha })
    }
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
            if let Some(nodes) = self.window_nodes.remove(&win) {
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
                    scene.remove_node(nodes.group_node);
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

    /// `win` shows at `place`. If it was hiding there until now, end that, and say how much of
    /// that time had passed. What still goes in another place goes on.
    pub(super) fn end_hiding(
        &mut self,
        scene: &mut SceneGraph,
        win: WindowId,
        place: Rect,
        now_ms: u64,
    ) -> Option<f32> {
        let here = |c: &ClosingWindowAnim| {
            c.source_window == Some(win) && c.center_rect.approx_eq(place, 0.5)
        };
        let ghost = self.closing_windows.iter().position(here)?;
        let ghost = self.closing_windows.swap_remove(ghost);
        scene.remove_node(ghost.group_node);
        Some(part_of(now_ms, ghost.started_ms, ghost.duration_ms))
    }

    /// Where the panel of the output that `place` is on shows `win` while it is put away. None
    /// while an overview is open there: the windows are in that.
    pub(super) fn put_away_mark(
        &self,
        desktop: &Desktop,
        around: &Surroundings<'_>,
        win: WindowId,
        place: Rect,
    ) -> Option<Flight> {
        let middle = place.center();
        let on = |(_, rect): &&(_, Rect)| rect.contains(middle);
        let &(output, rect) = self.output_rects.iter().find(on)?;
        if desktop.overviews.iter().any(|o| o.output == output) {
            return None;
        }
        let mark = around.put_away.get(&output)?.of(win);
        let mark = Rect::new(rect.x + mark.x, rect.y + mark.y, mark.w, mark.h);
        Some(Flight::new(place, mark))
    }

    pub(super) fn step_closing_windows(&mut self, scene: &mut SceneGraph, now_ms: u64) {
        let mut idx = 0;
        let closes = self.config.close_ms() > 0.0;
        while idx < self.closing_windows.len() {
            let anim = &self.closing_windows[idx];
            let Some(pop) = anim.at(now_ms).filter(|_| closes) else {
                let done = self.closing_windows.swap_remove(idx);
                scene.remove_node(done.group_node);
                continue;
            };
            scene.fly_frame(anim.group_node, pop.scale, pop.by);
            if let Some(group) = scene.get_mut(anim.group_node) {
                group.opacity = pop.alpha;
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
        let last = Pop {
            scale: prev_vis.last_open_scale,
            by: Point::ZERO,
            alpha: prev_vis.last_open_alpha,
        };
        let pop = prev_open.map_or(last, |coming| coming.eval(now_ms).0);
        let (scale_start, alpha_start) = (pop.scale, pop.alpha);
        let scale_start = if fade_only { 1.0 } else { scale_start };
        let scale_end = if fade_only {
            1.0
        } else {
            // One that is small on its way out of its mark does not grow.
            self.config.open_scale.clamp(0.5, 1.0).min(scale_start)
        };
        let duration_ms = self.config.close_ms();
        let center_rect = prev_vis.goal.rect();

        scene.fly_frame(nodes.group_node, scale_start, pop.by);
        if let Some(group) = scene.get_mut(nodes.group_node) {
            group.z_index = group.z_index.saturating_sub(2);
            group.opacity = alpha_start;
        }
        if let Some(node) = scene.get_mut(nodes.surface_node) {
            node.kind = SceneNodeKind::SurfaceInstance {
                surface: surface_id,
                window: None,
                use_frozen_snapshot: true,
            };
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
            by: pop.by,
            flight: None,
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
        flight: Option<Flight>,
    ) {
        let Some(buffer) = scene
            .surfaces
            .get(surface_id)
            .and_then(|s| s.effective_buffer(true))
        else {
            return;
        };
        scene.surfaces.freeze_current_frame(surface_id);
        let opacity = scene.get(nodes.surface_node).map_or(1.0, |n| n.opacity);

        let fade_only = prev_vis.last_in_tabbed;
        // One that was still coming turns round where it is. One that opens has another way than
        // the one to its mark, and leaves for that as it is.
        let opening = prev_open.filter(|coming| flight.is_some() && coming.flight.is_none());
        let start = opening.map_or(Pop::REST, |coming| coming.eval(now_ms).0);
        let gone = match opening {
            Some(_) => 0.0,
            None => prev_open.map_or(0.0, |coming| coming.hidden_part(now_ms)),
        };
        let center_rect = prev_vis.goal.rect();
        let ghost_group = scene.add_node(
            scene.root,
            SceneNodeKind::Group {
                offscreen_required: false,
            },
            center_rect,
        );
        let ghost = ClosingWindowAnim {
            source_window: Some(win),
            buffer,
            group_node: ghost_group,
            center_rect,
            started_ms: started(now_ms, gone, duration_ms),
            duration_ms,
            fade_only,
            scale_start: start.scale,
            scale_end: self.config.open_scale.clamp(0.5, 1.0),
            alpha_start: start.alpha,
            by: Point::ZERO,
            flight,
            was_fullscreen: false,
        };
        let pop = ghost.at(now_ms).unwrap_or(Pop {
            alpha: 0.0,
            ..Pop::REST
        });
        if let Some(gn) = scene.get_mut(ghost_group) {
            gn.z_index = prev_vis.last_base_z.saturating_sub(2);
            gn.opacity = pop.alpha;
        }
        let corner = self.config.corner_exponent;
        scene.move_frame(ghost_group, prev_vis.goal, None, corner, Transition::Jump);
        scene.fly_frame(ghost_group, pop.scale, pop.by);
        // Its shadow and ring go with it, as they were last drawn.
        let dimmer = self.edge.dim_node(win);
        for id in [nodes.shadow_node, nodes.border_node]
            .into_iter()
            .chain(dimmer)
        {
            let Some(n) = scene.get(id).filter(|n| n.visible) else {
                continue;
            };
            let kind = n.kind.clone();
            // The dimming lies over the content, as strong as it was.
            let over = (Some(id) == dimmer).then_some((n.opacity, 2));
            let (opacity, z) = over.unwrap_or((opacity, 0));
            let Some(part) = scene.part_of(nodes.group_node, id) else {
                continue;
            };
            let copy = scene.add_node(ghost_group, kind.clone(), center_rect);
            write_part(
                scene,
                (ghost_group, copy),
                part,
                true,
                z,
                opacity,
                None,
                kind,
            );
        }
        for id in self.edge.frame_nodes(win) {
            copy_part(scene, (nodes.group_node, id), (ghost_group, ghost_group));
        }
        let kind = SceneNodeKind::SurfaceInstance {
            surface: surface_id,
            window: None,
            use_frozen_snapshot: true,
        };
        let ghost_surface = scene.add_node(ghost_group, kind.clone(), center_rect);
        let at = (ghost_group, ghost_surface);
        write_part(scene, at, CONTENT, true, 1, opacity, None, kind);
        self.closing_windows.push(ghost);
    }
}

/// Put a copy of the part `id` of `window`, and of what is in it, in `parent`: a part of the picture
/// `ghost`.
fn copy_part(
    scene: &mut SceneGraph,
    (window, id): (SceneNodeId, SceneNodeId),
    (ghost, parent): (SceneNodeId, SceneNodeId),
) {
    let Some(part) = scene.part_of(window, id) else {
        return;
    };
    let Some(n) = scene.get(id).filter(|n| n.visible) else {
        return;
    };
    let n = n.clone();
    let copy = scene.add_node(parent, n.kind.clone(), n.local_rect);
    let at = (ghost, copy);
    write_part(scene, at, part, true, n.z_index, n.opacity, n.clip, n.kind);
    if n.clip_rect.is_some()
        && let Some(copy) = scene.get_mut(copy)
    {
        copy.clip_rect = n.clip_rect;
    }
    for child in n.children {
        copy_part(scene, (window, child), (ghost, copy));
    }
}
