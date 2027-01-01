//! Subsurfaces: which there are below a surface, where, and in which order.

use poise_math::{Point, Rect};
use poise_scene::{SceneGraph, SceneNode, SceneNodeId, SceneNodeKind};
use poise_types::SurfaceId;
use smithay::backend::renderer::utils::RendererSurfaceStateUserData;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::compositor::{
    SubsurfaceCachedState, SurfaceData, TraversalAction, with_surface_tree_upward,
};
use wayland_server::Resource;

use crate::state::PoiseState;

/// Child `wl_subsurface` attached to a toplevel or layer surface.
pub struct TrackedSubsurface {
    pub parent_surface: SurfaceId,
    pub surface_id: SurfaceId,
    pub scene_node: SceneNodeId,
    pub offset: Point,
    /// How many surfaces it lies above the root surface, or below it when less than 0.
    pub z_order: i32,
    /// A subsurface that it is in has no picture, so this one does not show either.
    pub hidden: bool,
}

/// Where a subsurface's node goes, from its parent's node and its surface.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct SubsurfaceUpdate {
    node_id: SceneNodeId,
    rect: Rect,
    z_index: i32,
    below_parent: bool,
    visible: bool,
}

/// Where (0, 0) of the surface that `node` draws lies in the node's coordinates.
pub(in crate::state) fn surface_origin(scene: &SceneGraph, node: SceneNodeId) -> Option<Point> {
    let p = scene.get(node)?;
    let content_offset = match p.kind {
        SceneNodeKind::SurfaceInstance {
            surface,
            use_frozen_snapshot,
            ..
        } => scene
            .surfaces
            .get(surface)
            .and_then(|s| s.shown(use_frozen_snapshot))
            .map_or(Point::ZERO, |(_, placement)| placement.content_offset()),
        SceneNodeKind::CrossfadeSurface { surface, .. } => scene
            .surfaces
            .get(surface)
            .map_or(Point::ZERO, poise_scene::SurfaceSource::content_offset),
        _ => Point::ZERO,
    };
    Some(Point::new(
        p.local_rect.x - content_offset.x,
        p.local_rect.y - content_offset.y,
    ))
}

/// The part of the node `p` that its client's picture reaches.
fn shown_content(scene: &SceneGraph, p: &SceneNode) -> Option<Rect> {
    let (surface, frozen) = match p.kind {
        SceneNodeKind::SurfaceInstance {
            surface,
            use_frozen_snapshot,
            ..
        } => (surface, use_frozen_snapshot),
        SceneNodeKind::CrossfadeSurface { surface, .. } => (surface, false),
        _ => return None,
    };
    let (buffer, placement) = scene.surfaces.get(surface)?.shown(frozen)?;
    let content = placement.content_bounds(buffer);
    Some(Rect::new(
        p.local_rect.x,
        p.local_rect.y,
        content.w,
        content.h,
    ))
}

/// Where `sub`'s node goes now, `None` when it or its parent is not in the scene.
pub(super) fn subsurface_update(
    scene: &SceneGraph,
    sub: &TrackedSubsurface,
) -> Option<SubsurfaceUpdate> {
    let parent_node = scene.get(sub.scene_node)?.parent?;
    let p = scene.get(parent_node)?;
    // Subsurfaces are children of their parent surface inside its unified WindowGroup,
    // so they stay in unscaled layout space and inherit `Mat4` transform, opacity,
    // visibility, and `only_output` automatically.
    let origin = surface_origin(scene, parent_node)?;
    let src = scene.surfaces.get(sub.surface_id);
    let (w, h) = src
        .and_then(|s| {
            s.viewport_dst.or_else(|| {
                s.live_buffer.map(|b| {
                    let sc = s.buffer_scale.max(1) as f32;
                    (b.width as f32 / sc, b.height as f32 / sc)
                })
            })
        })
        .unwrap_or((0.0, 0.0));
    let mut rect = Rect::new(origin.x + sub.offset.x, origin.y + sub.offset.y, w, h);
    if src.is_some_and(|s| s.lags)
        && let Some(content) = shown_content(scene, p)
    {
        // Many clients draw all of their window in a subsurface. Where it ends with the window it
        // goes on to the end of the place with it, and repeats its own last pixels there.
        let place = p.local_rect;
        if (rect.right() - content.right()).abs() <= 1.0 && content.right() < place.right() - 0.5 {
            rect.w = place.right() - rect.x;
        }
        if (rect.bottom() - content.bottom()).abs() <= 1.0
            && content.bottom() < place.bottom() - 0.5
        {
            rect.h = place.bottom() - rect.y;
        }
    }
    let vis = p.visible && !sub.hidden && w > 0.0 && h > 0.0;
    Some(SubsurfaceUpdate {
        node_id: sub.scene_node,
        rect,
        z_index: p.z_index + sub.z_order,
        below_parent: sub.z_order < 0,
        visible: vis,
    })
}

/// Whether node `u.node_id` is already where `u` puts it.
pub(super) fn subsurface_unchanged(scene: &SceneGraph, u: &SubsurfaceUpdate) -> bool {
    scene.get(u.node_id).is_some_and(|node| {
        node.local_rect.approx_eq(u.rect, 1e-4)
            && node.z_index == u.z_index
            && node.below_parent == u.below_parent
            && node.visible == u.visible
            && (node.opacity - 1.0).abs() <= 1e-5
            && node.only_output.is_none()
    })
}

/// In `out`, the subsurfaces whose node is not where it goes, all read before any is written.
pub(super) fn subsurface_updates(
    scene: &SceneGraph,
    subsurfaces: &poise_scene::SurfaceMap<TrackedSubsurface>,
    out: &mut Vec<SubsurfaceUpdate>,
) {
    out.clear();
    out.extend(
        subsurfaces
            .values()
            .filter_map(|sub| subsurface_update(scene, sub))
            .filter(|u| !subsurface_unchanged(scene, u)),
    );
}

pub(super) fn apply_subsurface_updates(scene: &mut SceneGraph, updates: &[SubsurfaceUpdate]) {
    for u in updates {
        if let Some(node) = scene.get_mut(u.node_id) {
            node.local_rect = u.rect;
            node.z_index = u.z_index;
            node.below_parent = u.below_parent;
            node.visible = u.visible;
            node.opacity = 1.0;
            node.only_output = None;
        }
    }
}

impl PoiseState {
    /// The logical size of a subsurface; nothing without a buffer.
    fn subsurface_size(&self, sid: SurfaceId) -> (f32, f32) {
        (self.scene.surfaces.get(sid))
            .and_then(|s| {
                s.viewport_dst.or_else(|| {
                    s.live_buffer.map(|b| {
                        let sc = s.buffer_scale.max(1) as f32;
                        (b.width as f32 / sc, b.height as f32 / sc)
                    })
                })
            })
            .unwrap_or((0.0, 0.0))
    }

    /// The subsurfaces of `root` from the bottom up, each with its place in the root surface, and how
    /// many of them lie below that.
    pub(crate) fn subsurface_rects(&self, root: SurfaceId) -> (Vec<(SurfaceId, Rect)>, usize) {
        let mut subs: Vec<&TrackedSubsurface> = (self.subsurfaces.values())
            .filter(|s| s.parent_surface == root)
            .collect();
        subs.sort_by_key(|s| s.z_order);
        subs.retain(|s| {
            let (w, h) = self.subsurface_size(s.surface_id);
            !s.hidden && w > 0.0 && h > 0.0
        });
        let place = |s: &&TrackedSubsurface| {
            let (w, h) = self.subsurface_size(s.surface_id);
            (s.surface_id, Rect::new(s.offset.x, s.offset.y, w, h))
        };
        let below = subs.partition_point(|s| s.z_order < 0);
        (subs.iter().map(place).collect(), below)
    }

    /// Place each subsurface's node in its parent surface's node. Compared first: a frame in which
    /// no subsurface moved (a drag step: they move with their window's group) writes and allocates
    /// nothing.
    pub(in crate::state) fn sync_subsurface_rects(&mut self) {
        let mut updates = std::mem::take(&mut self.subsurface_updates);
        subsurface_updates(&self.scene, &self.subsurfaces, &mut updates);
        apply_subsurface_updates(&mut self.scene, &updates);
        updates.clear();
        self.subsurface_updates = updates;
    }

    pub(super) fn sync_subsurface_tree(&mut self, root_surface: &WlSurface) {
        let root_sid = self.ensure_surface_id(root_surface);
        let root_key = root_surface.id();
        let parent_scene_node = if let Some(&win) = self.surface_to_window.get(&root_key) {
            self.window_anchor(win)
        } else {
            self.layer_surfaces
                .get(&root_key)
                .map(|l| l.scene_node)
                .or_else(|| self.popups.scene_node_for(&root_key))
                .or_else(|| self.ime_popup_scene_node_for(&root_key))
        };
        let parent_window = self
            .surface_to_window
            .get(&root_key)
            .copied()
            .or_else(|| self.popups.window_for(&root_key));

        // Where a surface's (0, 0) lies in the root surface: its parent's offset plus its own
        // `wl_subsurface.set_position`. Smithay hands the filter and the processor the value the
        // parent passed down, so both add the surface's own location to it.
        // `None` until the parent's next commit puts a new subsurface there. Beside it, whether one
        // of those it is in has no picture.
        let place = |surf: &WlSurface, states: &SurfaceData, above: &(Point, bool)| {
            if surf == root_surface {
                return Some(*above);
            }
            let (parent_off, hidden) = above;
            let mut state = states.cached_state.get::<SubsurfaceCachedState>();
            let state = state.current();
            let (x, y) = (state.location.x as f32, state.location.y as f32);
            (state.added).then(|| (Point::new(parent_off.x + x, parent_off.y + y), *hidden))
        };
        let has_picture = |states: &SurfaceData| {
            let state = states.data_map.get::<RendererSurfaceStateUserData>();
            state.is_some_and(|s| s.lock().is_ok_and(|s| s.buffer().is_some()))
        };
        // From the bottom up.
        let mut collected: Vec<(WlSurface, (Point, bool))> = Vec::new();
        let mut below_root = 0;
        with_surface_tree_upward(
            root_surface,
            (Point::ZERO, false),
            |surf, states, above| match place(surf, states, above) {
                Some((offset, hidden)) => {
                    // A window without a picture is no window: its node says so for all in it.
                    let hides = surf != root_surface && !has_picture(states);
                    TraversalAction::DoChildren((offset, hidden || hides))
                }
                None => TraversalAction::SkipChildren,
            },
            |surf, states, above| {
                if surf == root_surface {
                    below_root = collected.len();
                } else if let Some(place) = place(surf, states, above) {
                    collected.push((surf.clone(), place));
                }
            },
            |_, _, _| true,
        );

        let mut active_child_sids = Vec::with_capacity(collected.len());
        for (idx, (child_wl, (offset, hidden))) in collected.into_iter().enumerate() {
            let child_sid = self.ensure_surface_id(&child_wl);
            self.sync_surface_attributes(&child_wl, child_sid);
            if self
                .scene
                .surfaces
                .get(child_sid)
                .and_then(|s| s.live_buffer)
                .is_none()
            {
                self.record_committed_buffer(&child_wl, child_sid, None);
            }
            active_child_sids.push(child_sid);

            if let Some(p_node) = parent_scene_node {
                let place = idx as i32 - below_root as i32;
                let z_order = if place < 0 { place } else { place + 1 };
                if let Some(existing) = self.subsurfaces.get_mut(&child_sid) {
                    // Its parent may have moved it without a new picture.
                    let was = (existing.offset, existing.z_order, existing.hidden);
                    if was != (offset, z_order, hidden) {
                        existing.offset = offset;
                        existing.z_order = z_order;
                        existing.hidden = hidden;
                        self.scene_sync_pending = true;
                    }
                } else {
                    let node_id = self.scene.add_node(
                        p_node,
                        SceneNodeKind::SurfaceInstance {
                            surface: child_sid,
                            window: parent_window,
                            use_frozen_snapshot: false,
                        },
                        Rect::ZERO,
                    );
                    self.subsurfaces.insert(
                        child_sid,
                        TrackedSubsurface {
                            parent_surface: root_sid,
                            surface_id: child_sid,
                            scene_node: node_id,
                            offset,
                            z_order,
                            hidden,
                        },
                    );
                }
            }
        }

        // Remove any subsurfaces that were detached from this root surface.
        let active_set: poise_scene::SurfaceSet = active_child_sids.iter().copied().collect();
        let stale: Vec<SurfaceId> = self
            .subsurfaces
            .iter()
            .filter(|(_, sub)| {
                sub.parent_surface == root_sid && !active_set.contains(&sub.surface_id)
            })
            .map(|(&sid, _)| sid)
            .collect();
        let mut detached_any = false;
        for sid in stale {
            if let Some(removed) = self.subsurfaces.remove(&sid) {
                self.scene.remove_node(removed.scene_node);
                self.scene.surfaces.clear_buffers(sid);
                self.surface_latest_buffer.remove(&sid);
                self.pending_shm_uploads.retain(|u| u.surface_id() != sid);
                self.pending_dmabuf_imports.retain(|u| u.surface_id != sid);
                detached_any = true;
                if let Some(wl) = self.clients.surfaces.object(sid).cloned()
                    && !wl.is_alive()
                {
                    self.forget_surface(&wl.id());
                }
            }
        }
        if detached_any {
            self.prune_unused_textures();
        }

        self.scene
            .surfaces
            .set_subsurfaces(root_sid, active_child_sids);
    }
}

#[cfg(test)]
mod tests;
