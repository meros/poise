//! Surfaces and subsurfaces: commits, ids, attributes, and the scale of the output they are on.

use poise_math::{Point, Rect};
use poise_scene::{
    BufferHandle, InputRegion, InputRegionOp, SceneGraph, SceneNodeId, SceneNodeKind, SurfaceId,
};
use poise_types::{OutputId, WindowId};
use smithay::backend::renderer::buffer_dimensions;
use smithay::backend::renderer::utils::on_commit_buffer_handler;
use smithay::input::pointer::CursorImageStatus;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::backend::ObjectId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::compositor::{
    BufferAssignment, CompositorClientState, CompositorHandler, CompositorState, RectangleKind,
    RegionAttributes, SubsurfaceCachedState, SurfaceAttributes, SurfaceData, TraversalAction,
    add_pre_commit_hook, get_parent, get_role, with_states, with_surface_tree_downward,
};
use smithay::wayland::drm_syncobj::DrmSyncobjCachedState;
use smithay::wayland::fractional_scale::{self, FractionalScaleHandler};
use smithay::wayland::shell::xdg::XDG_TOPLEVEL_ROLE;
use smithay::wayland::viewporter::ViewportCachedState;
use smithay::{delegate_compositor, delegate_fractional_scale, delegate_viewporter};

use super::{PoiseClientState, PoiseState};
use crate::protocols::alpha_modifier::commit_surface_alpha;
use crate::protocols::color_management::commit_surface_color_description;
use crate::protocols::effect_shape::commit_surface_effect_shape;
use crate::protocols::layer_shell::commit_layer_surface_state;
use crate::protocols::window_view::committed_views;
use crate::{delegate_alpha_modifier, delegate_effect_shape};

/// Child `wl_subsurface` attached to a toplevel or layer surface.
pub struct TrackedSubsurface {
    pub parent_surface: SurfaceId,
    pub surface_id: SurfaceId,
    pub scene_node: SceneNodeId,
    pub offset: Point,
    pub z_order: i32,
}

/// The most a window shown larger (`WindowPlan::shown_scale`) has its client draw: four times the
/// pixels. Above that it is enlarged.
const MAX_SHOWN_SCALE: f32 = 2.0;

impl PoiseState {
    /// Collect the set of `SurfaceId`s currently visible on `output_id` (windows on that output's
    /// active workspace, layer surfaces, popups, subsurfaces, lock surfaces, active cursor surface,
    /// and unassigned bare test surfaces on the primary output).
    #[must_use]
    pub fn visible_surfaces_on_output(&self, output_id: OutputId) -> poise_scene::SurfaceSet {
        let Some(output_rect) = self.output_rect_for(output_id) else {
            return poise_scene::SurfaceSet::default();
        };
        let mut visible = poise_scene::SurfaceSet::default();
        let paint_list = self.scene.collect_paint_order();
        for node in paint_list.iter() {
            let matches_output = node
                .only_output
                .is_none_or(|o| o.approx_eq(output_rect, 1.0));
            if !matches_output || !node.world_bounds.intersects(output_rect) {
                continue;
            }
            let sid = match node.kind {
                SceneNodeKind::SurfaceInstance { surface, .. }
                | SceneNodeKind::CrossfadeSurface { surface, .. }
                | SceneNodeKind::LayerSurface { surface, .. } => Some(surface),
                SceneNodeKind::CloneNode { source, .. } => Some(source),
                _ => None,
            };
            if let Some(sid) = sid {
                self.collect_surface_with_subsurfaces(sid, &mut visible);
            }
        }

        // A surface its client made fully transparent is not painted, but it is still on screen
        // as far as the client can tell: it may be fading in from zero.
        for (sid, bounds, only_output) in self.scene.surfaces_hidden_by_own_alpha() {
            if only_output.is_none_or(|o| o.approx_eq(output_rect, 1.0))
                && bounds.intersects(output_rect)
            {
                self.collect_surface_with_subsurfaces(sid, &mut visible);
            }
        }

        // Active client cursor surface is visible on any output intersecting the cursor.
        if let CursorImageStatus::Surface(cursor_wl) = &self.cursor_status
            && let Some(&csid) = self.surface_to_id.get(&cursor_wl.id())
        {
            let cursor_rect = Rect::new(
                self.pointer_pos.x - 64.0,
                self.pointer_pos.y - 64.0,
                192.0,
                192.0,
            );
            if cursor_rect.intersects(output_rect) {
                visible.insert(csid);
            }
        }

        // Unassigned bare `wl_surface`s (not bound to a window, layer, subsurface, popup, lock,
        // or cursor role — e.g. explicit-sync protocol clients) receive callbacks on primary output.
        if self.primary_output_id == Some(output_id) || self.outputs.len() <= 1 {
            let lock_sids: poise_scene::SurfaceSet = self
                .session_lock
                .surfaces()
                .map(|m| m.values().map(|e| e.surface_id).collect())
                .unwrap_or_default();
            let cursor_key = match &self.cursor_status {
                CursorImageStatus::Surface(s) => Some(s.id()),
                _ => None,
            };
            for (obj_id, &sid) in &self.surface_to_id {
                let assigned = self.surface_to_window.contains_key(obj_id)
                    || self.layer_surfaces.contains_key(obj_id)
                    || self.subsurfaces.contains_key(&sid)
                    || self.popups.scene_node_for(obj_id).is_some()
                    || self.ime_popup_scene_node_for(obj_id).is_some()
                    || lock_sids.contains(&sid)
                    || cursor_key.as_ref() == Some(obj_id)
                    || self.is_drawn_dnd_icon(obj_id);
                if !assigned {
                    visible.insert(sid);
                }
            }
        }

        visible
    }

    pub(crate) fn collect_surface_with_subsurfaces(
        &self,
        sid: SurfaceId,
        out: &mut poise_scene::SurfaceSet,
    ) {
        if !out.insert(sid) {
            return;
        }
        if let Some(src) = self.scene.surfaces.get(sid) {
            for &child in &src.subsurfaces {
                self.collect_surface_with_subsurfaces(child, out);
            }
        }
    }

    /// Clean up all compositor state, scene nodes, surface entries, pending uploads, and GPU/RAM
    /// resources owned by a destroyed `wl_surface` (subsurfaces, cursors, popups, bare surfaces).
    pub(crate) fn forget_surface(&mut self, key: &ObjectId) {
        self.pending_toplevels.remove(key);
        self.toplevel_policy.forget_surface(key);
        self.activation.forget_surface(key);
        self.forget_dnd_icon_surface(key);
        self.forget_hidden_cursor(key);
        // A client that quits can take the surface down before its toplevel.
        if let Some(&window) = self.surface_to_window.get(key) {
            self.keep_last_picture(window);
        }

        if let CursorImageStatus::Surface(cursor_wl) = &self.cursor_status
            && cursor_wl.id() == *key
        {
            self.cursor_status = CursorImageStatus::default_named();
            self.cursor_dirty = true;
        }

        if let Some(&sid) = self.surface_to_id.get(key) {
            self.keep_picture_of_part(sid);
        }
        if let Some(sid) = self.surface_to_id.remove(key) {
            self.surface_id_to_wl.remove(&sid);
            self.surface_latest_buffer.remove(&sid);
            self.surface_damage_commits.remove(&sid);
            self.forget_views(sid);
            if let Some(sub) = self.subsurfaces.remove(&sid) {
                self.scene.remove_node(sub.scene_node);
            }
            // Detach any child subsurfaces whose parent just disappeared.
            let children: Vec<SurfaceId> = self
                .subsurfaces
                .iter()
                .filter(|(_, s)| s.parent_surface == sid)
                .map(|(&child_sid, _)| child_sid)
                .collect();
            for child_sid in children {
                if let Some(removed) = self.subsurfaces.remove(&child_sid) {
                    self.scene.remove_node(removed.scene_node);
                }
            }
            self.pending_shm_uploads.retain(|u| u.surface_id() != sid);
            self.pending_dmabuf_imports.retain(|u| u.surface_id != sid);
            self.scene.surfaces.remove(sid);
            self.prune_unused_textures();
        }
    }

    /// Resolve the `SurfaceId` backing a managed `WindowId`, even if the window is currently
    /// occluded, minimized, or on an inactive workspace.
    #[must_use]
    pub fn window_surface_id(&self, window: WindowId) -> Option<SurfaceId> {
        let toplevel = self.window_toplevels.get(&window)?;
        self.surface_to_id.get(&toplevel.wl_surface().id()).copied()
    }

    pub(crate) fn set_surface_preferred_scale(surface: &WlSurface, scale: f64) {
        with_states(surface, |states| {
            fractional_scale::with_fractional_scale(states, |fs| {
                fs.set_preferred_scale(scale);
            });
        });
    }

    /// The surface that `surface` hangs from: the parent of a subsurface or popup, and so on up.
    fn root_surface(&self, surface: &WlSurface) -> WlSurface {
        let mut root = surface.clone();
        // The bound is for clients that make popups each other's parent.
        for _ in 0..64 {
            let key = root.id();
            let Some(parent) = get_parent(&root)
                .or_else(|| self.popups.parent_of(&key))
                .or_else(|| self.ime_popup_parent_of(&key))
            else {
                break;
            };
            root = parent;
        }
        root
    }

    /// Whether `surface` is, or hangs from, a toplevel that is no window: not mapped yet, or
    /// unmapped again.
    fn in_unmapped_toplevel(&self, surface: &WlSurface) -> bool {
        let root = self.root_surface(surface);
        !self.surface_to_window.contains_key(&root.id())
            && get_role(&root) == Some(XDG_TOPLEVEL_ROLE)
    }

    /// The output that `surface` belongs to, also while it is hidden or on its way there:
    /// subsurfaces and popups are where their parent is. With the scale it should draw at there.
    /// `None` without a role or an output.
    fn surface_output(&self, surface: &WlSurface) -> Option<(OutputId, f32)> {
        let root = self.root_surface(surface);
        let key = root.id();
        let mut shown = 1.0;
        let output = if let Some(&window) = self.surface_to_window.get(&key) {
            let plan = self.window_plan(window);
            // xwayland-satellite has one scale for all X11 apps.
            if let Some(p) = plan.filter(|p| {
                (p.shown_scale - 1.0).abs() > f32::EPSILON && !self.is_xwayland_surface(&root)
            }) {
                shown = p.shown_scale.min(MAX_SHOWN_SCALE);
            }
            plan.and_then(|p| p.output)
        } else if let Some(layer) = self.layer_surfaces.get(&key) {
            layer.output_id.or(self.primary_output_id)
        } else if let Some(id) = self
            .toplevel_policy
            .opens_on(&key)
            .filter(|id| self.outputs.contains_key(id))
        {
            // Not mapped yet. (During its commit it is not in `pending_toplevels`.)
            Some(id)
        } else if self.pending_toplevels.contains_key(&key) {
            self.focused_output().or(self.primary_output_id)
        } else if [
            Some(&self.cursor_status),
            self.screen_input.hidden_cursor.as_ref(),
        ]
        .into_iter()
        .flatten()
        .any(|c| matches!(c, CursorImageStatus::Surface(c) if *c == root))
        {
            self.output_at(self.pointer_pos)
        } else {
            self.session_lock
                .surfaces()
                .and_then(|all| all.values().find(|l| *l.lock_surface.wl_surface() == root))
                .map(|l| l.output_id)
        };
        output
            .filter(|id| self.outputs.contains_key(id))
            .map(|id| (id, self.output_scale(id) * shown))
    }

    /// Tell `surface` which output it is on and its scale, if that is not what it was told last.
    /// Without an output it keeps what it has.
    ///
    /// A toplevel that has not mapped is told the scale, so that its first buffer is right, but it
    /// is on no output yet: `enter` comes when it maps. mpv 0.42 counts on that. It ignores a first
    /// `preferred_scale` of 1 on an entered surface, then divides by a scale of zero and sends
    /// `wp_viewport.set_destination(0, 0)`, a protocol error.
    pub(crate) fn update_surface_output(&self, surface: &WlSurface) {
        let unmapped = self.in_unmapped_toplevel(surface);
        if unmapped {
            for out in self.outputs.values() {
                out.smithay_output.leave(surface);
            }
        }
        let Some((output, scale)) = self.surface_output(surface) else {
            return;
        };
        Self::set_surface_preferred_scale(surface, f64::from(scale));
        if unmapped {
            return;
        }
        // Enter first, so that the surface is never on no output.
        if let Some(out) = self.outputs.get(&output) {
            out.smithay_output.enter(surface);
        }
        for out in self.outputs.values().filter(|o| o.id != output) {
            out.smithay_output.leave(surface);
        }
    }

    pub(crate) fn update_all_surface_scales(&self) {
        for surface in self.surface_id_to_wl.values().filter(|s| s.is_alive()) {
            self.update_surface_output(surface);
        }
    }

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

    /// The subsurfaces of `root` from the bottom up, each with its place in the root surface.
    pub(crate) fn subsurface_rects(&self, root: SurfaceId) -> Vec<(SurfaceId, Rect)> {
        let mut subs: Vec<&TrackedSubsurface> = (self.subsurfaces.values())
            .filter(|s| s.parent_surface == root)
            .collect();
        subs.sort_by_key(|s| s.z_order);
        subs.iter()
            .map(|s| {
                let (w, h) = self.subsurface_size(s.surface_id);
                (s.surface_id, Rect::new(s.offset.x, s.offset.y, w, h))
            })
            .filter(|(_, r)| !r.is_empty())
            .collect()
    }

    /// The surfaces that make up the picture of `window` and where they lie in it, from the bottom
    /// up. Empty before the window has drawn.
    pub(crate) fn window_surfaces(&self, window: WindowId) -> Vec<(SurfaceId, Rect)> {
        let Some(root) = self.window_surface_id(window) else {
            return Vec::new();
        };
        let shown = self.scene.surfaces.get(root).and_then(|s| s.shown(false));
        let Some((buffer, placement)) = shown else {
            return Vec::new();
        };
        let content = placement.content_bounds(buffer);
        let mut surfaces = vec![(root, Rect::new(0.0, 0.0, content.w, content.h))];
        surfaces.extend(
            (self.subsurface_rects(root).into_iter())
                .map(|(sid, r)| (sid, Rect::new(r.x - content.x, r.y - content.y, r.w, r.h))),
        );
        surfaces
    }

    /// Place each subsurface's node in its parent surface's node. Compared first: a frame in which
    /// no subsurface moved (a drag step: they move with their window's group) writes and allocates
    /// nothing.
    pub(super) fn sync_subsurface_rects(&mut self) {
        let mut updates = std::mem::take(&mut self.subsurface_updates);
        subsurface_updates(&self.scene, &self.subsurfaces, &mut updates);
        apply_subsurface_updates(&mut self.scene, &updates);
        updates.clear();
        self.subsurface_updates = updates;
    }

    /// Ensure `wl_surface` has an assigned `SurfaceId` in `SceneGraph::surfaces`.
    pub(crate) fn ensure_surface_id(&mut self, surface: &WlSurface) -> SurfaceId {
        let key = surface.id();
        if let Some(&sid) = self.surface_to_id.get(&key) {
            self.surface_id_to_wl.insert(sid, surface.clone());
            return sid;
        }
        let sid = self.scene.surfaces.create_surface();
        self.surface_to_id.insert(key, sid);
        self.surface_id_to_wl.insert(sid, surface.clone());
        sid
    }

    fn sync_surface_attributes(&mut self, surface: &WlSurface, sid: SurfaceId) {
        // Apply double-buffered posture glass surface extensions atomically on commit.
        if let Some(alpha) = commit_surface_alpha(surface) {
            self.scene.surfaces.set_alpha_multiplier(sid, alpha);
        }
        if let Some(effect_shape) = commit_surface_effect_shape(surface) {
            self.scene.surfaces.set_effect_shape(sid, effect_shape);
        }
        if let Some((color_desc, intent)) = commit_surface_color_description(surface) {
            self.scene
                .surfaces
                .set_color_description(sid, color_desc, intent);
        }

        if let Some(views) = with_states(surface, committed_views) {
            self.set_views(sid, views);
        }

        // Sync buffer scale, input/opaque regions, and wp_viewporter src/dst.
        let region_ops = |region: &RegionAttributes| -> Vec<InputRegionOp> {
            region
                .rects
                .iter()
                .map(|(kind, r)| {
                    let rect = Rect::new(
                        r.loc.x as f32,
                        r.loc.y as f32,
                        r.size.w as f32,
                        r.size.h as f32,
                    );
                    match kind {
                        RectangleKind::Add => InputRegionOp::Add(rect),
                        RectangleKind::Subtract => InputRegionOp::Subtract(rect),
                    }
                })
                .collect()
        };
        let (buffer_scale, input_region, opaque_region, viewport_src, viewport_dst) =
            with_states(surface, |states| {
                let mut attr_guard = states.cached_state.get::<SurfaceAttributes>();
                let attrs = attr_guard.current();
                let scale = attrs.buffer_scale.max(1);
                let input = attrs
                    .input_region
                    .as_ref()
                    .map_or(InputRegion::Infinite, |r| InputRegion::Ops(region_ops(r)));
                let opaque = attrs.opaque_region.as_ref().map_or(Vec::new(), region_ops);
                drop(attr_guard);

                let mut vp_guard = states.cached_state.get::<ViewportCachedState>();
                let vp = vp_guard.current();
                let src = vp.src.map(|r| {
                    Rect::new(
                        r.loc.x as f32,
                        r.loc.y as f32,
                        r.size.w as f32,
                        r.size.h as f32,
                    )
                });
                let dst = vp.dst.map(|s| (s.w as f32, s.h as f32));
                (scale, input, opaque, src, dst)
            });

        self.scene.surfaces.set_buffer_scale(sid, buffer_scale);
        self.scene.surfaces.set_input_region(sid, input_region);
        self.scene.surfaces.set_opaque_region(sid, opaque_region);
        self.scene
            .surfaces
            .set_viewport(sid, viewport_src, viewport_dst);
    }

    fn sync_subsurface_tree(&mut self, root_surface: &WlSurface) {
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
        let own_offset = |surf: &WlSurface, states: &SurfaceData, parent_off: &Point| {
            if surf == root_surface {
                return *parent_off;
            }
            let loc = states
                .cached_state
                .get::<SubsurfaceCachedState>()
                .current()
                .location;
            Point::new(parent_off.x + loc.x as f32, parent_off.y + loc.y as f32)
        };
        let mut collected: Vec<(WlSurface, Point)> = Vec::new();
        with_surface_tree_downward(
            root_surface,
            Point::ZERO,
            |surf, states, parent_off| {
                TraversalAction::DoChildren(own_offset(surf, states, parent_off))
            },
            |surf, states, parent_off| {
                if surf != root_surface {
                    collected.push((surf.clone(), own_offset(surf, states, parent_off)));
                }
            },
            |_, _, _| true,
        );

        let mut active_child_sids = Vec::with_capacity(collected.len());
        for (idx, (child_wl, offset)) in collected.into_iter().enumerate() {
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
                let z_order = (idx as i32) + 1;
                if let Some(existing) = self.subsurfaces.get_mut(&child_sid) {
                    existing.offset = offset;
                    existing.z_order = z_order;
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
                if let Some(wl) = self.surface_id_to_wl.get(&sid).cloned()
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

// ── Smithay & Poise Protocol Handlers ────────────────────────────────────

impl CompositorHandler for PoiseState {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn client_compositor_state<'a>(
        &self,
        client: &'a wayland_server::Client,
    ) -> &'a CompositorClientState {
        &client
            .get_data::<PoiseClientState>()
            .expect("PoiseClientState attached")
            .compositor_state
    }

    fn new_surface(&mut self, surface: &WlSurface) {
        add_pre_commit_hook::<Self, _>(surface, |state, _dh, surface| {
            // First: what is not taken is not waited for.
            state.skip_outgrown_replay(surface);
            state.wait_for_acquire_point(surface);
        });
    }

    fn destroyed(&mut self, surface: &WlSurface) {
        self.callbacks_may_have_changed();
        self.forget_lock_surface(surface);
        self.forget_ime_popup_surface(surface);
        self.forget_surface(&surface.id());
    }

    fn commit(&mut self, surface: &WlSurface) {
        // Capture `linux-drm-syncobj-v1` acquire point and explicit `BufferAssignment::Removed`
        // BEFORE `on_commit_buffer_handler` consumes them.
        let (acquire_point, buffer_removed, new_size) = with_states(surface, |states| {
            let acquire = {
                let mut cached = states.cached_state.get::<DrmSyncobjCachedState>();
                cached.current().acquire_point.clone()
            };
            let mut attrs = states.cached_state.get::<SurfaceAttributes>();
            let buffer = &attrs.current().buffer;
            let removed = matches!(buffer, Some(BufferAssignment::Removed));
            let new = match buffer {
                Some(BufferAssignment::NewBuffer(buffer)) => Some(buffer_dimensions(buffer)),
                _ => None,
            };
            (acquire, removed, new)
        });

        let new_buffer = new_size.is_some();

        on_commit_buffer_handler::<Self>(surface);
        Self::commit_desktop_compat(surface);
        self.callbacks_may_have_changed();
        // The DRM idle timer answers frame callbacks only while this is set. A synchronized
        // subsurface's callback becomes current with its parent's commit, so look at the tree.
        if !self.frame_callbacks_waiting {
            let any = std::cell::Cell::new(false);
            with_surface_tree_downward(
                surface,
                (),
                |_, _, ()| TraversalAction::DoChildren(()),
                |_, states, ()| {
                    let mut attrs = states.cached_state.get::<SurfaceAttributes>();
                    if !attrs.current().frame_callbacks.is_empty() {
                        any.set(true);
                    }
                },
                |_, _, ()| !any.get(),
            );
            self.frame_callbacks_waiting = any.get();
        }
        let sid = self.ensure_surface_id(surface);
        // Step 7a: a commit that changes nothing in the world goes to the surface store and
        // damage only. Whatever else it changes asks for the full pass at the end.
        let scene_gen = self.scene.generation();
        let surfaces_gen = self.scene.surfaces.generation();
        // Before the attributes: a client that unmaps its window may reset its viewport with it.
        if buffer_removed && let Some(&window) = self.surface_to_window.get(&surface.id()) {
            self.keep_last_picture(window);
        }
        let old_picture = (new_size.flatten())
            .and_then(|size| self.picture_before_resize(surface, sid, (size.w, size.h)));
        self.sync_surface_attributes(surface, sid);
        let mut world_changed = self.scene.surfaces.generation() != surfaces_gen || buffer_removed;
        let had_buffer = self.scene.surfaces.get(sid).and_then(|s| s.live_buffer);

        if buffer_removed {
            let damaged: Vec<Rect> = self
                .scene
                .collect_paint_order()
                .iter()
                .filter(|n| n.surface_id() == Some(sid))
                .map(|n| n.world_bounds)
                .collect();
            self.surface_latest_buffer.remove(&sid);
            self.scene.surfaces.clear_buffers(sid);
            self.prune_unused_textures();
            if damaged.is_empty() {
                if !self.hidden_by_lock(sid) {
                    self.scene.damage.mark_full();
                }
            } else {
                self.scene.damage.add_rects(damaged);
            }
        } else if new_buffer {
            // A commit without a new buffer (only a frame callback, say) leaves the content as
            // it is: no upload and no damage.
            self.record_committed_buffer(surface, sid, acquire_point);
            let now_buffer = self.scene.surfaces.get(sid).and_then(|s| s.live_buffer);
            let same_shape = |a: BufferHandle, b: BufferHandle| {
                a.width == b.width && a.height == b.height && a.opaque == b.opaque
            };
            if !matches!((had_buffer, now_buffer), (Some(a), Some(b)) if same_shape(a, b)) {
                world_changed = true;
            }
        }

        // Resolve root surface if this commit came from a subsurface and sync subsurface tree.
        let mut root_surface = surface.clone();
        while let Some(parent) = get_parent(&root_surface) {
            root_surface = parent;
        }
        self.sync_subsurface_tree(&root_surface);
        if self.input_protocols.ime_popups.contains_key(&surface.id()) {
            self.sync_ime_popup_rects();
            world_changed = true;
        }
        if self.popups.scene_node_for(&surface.id()).is_some() {
            world_changed = true;
        }
        self.dnd_icon_committed(surface);

        self.update_surface_output(surface);

        // Mark hardware cursor dirty if this commit updated the active client cursor surface.
        if let CursorImageStatus::Surface(cursor_surface) = &self.cursor_status
            && cursor_surface == surface
        {
            self.cursor_dirty = true;
        }

        // Only a mapped toplevel is a window (as in sway). Its initial commit, without a buffer,
        // gets the initial configure with the rect it will map at; the windows already there are
        // left alone. Its first commit with a buffer maps it: then it becomes a window, and the
        // semantic rules route it atomically with zero focus theft. A toplevel destroyed before
        // that never moved anything. After a live switch a window the last Poise had comes back
        // on its initial commit: its place is in the layout already.
        let mut just_materialized = false;
        if let Some(toplevel) = self.pending_toplevels.remove(&surface.id()) {
            let initial = !toplevel.is_initial_configure_sent();
            let returned = if initial {
                self.take_returning_window(surface)
            } else {
                None
            };
            if returned.is_some()
                || self
                    .scene
                    .surfaces
                    .get(sid)
                    .and_then(|s| s.live_buffer)
                    .is_some()
            {
                self.open_toplevel(surface, toplevel, sid, returned);
                world_changed = true;
                just_materialized = true;
            } else {
                if initial {
                    self.configure_unmapped_toplevel(surface, &toplevel, sid);
                }
                self.pending_toplevels.insert(surface.id(), toplevel);
            }
        } else if buffer_removed && let Some(&window_id) = self.surface_to_window.get(&surface.id())
        {
            // A null buffer unmaps the window: it leaves the layout, and starts over as a toplevel
            // that has not mapped, with the initial commit and configure again.
            if let Some(toplevel) = self.unmap_toplevel(window_id, surface) {
                toplevel.reset_initial_configure_sent();
                self.pending_toplevels.insert(surface.id(), toplevel);
            }
            world_changed = true;
        }

        // If this surface is a managed xdg_toplevel, handle initial configure, title/app_id rules,
        // visual-change dirty notifications, and foreign-toplevel-list updates.
        if let Some(&window_id) = self.surface_to_window.get(&surface.id()) {
            let geometry_gen = self.scene.surfaces.generation();
            self.scene
                .surfaces
                .set_window_geometry(sid, crate::popups::window_geometry(surface));
            world_changed |= self.scene.surfaces.generation() != geometry_gen;
            if !just_materialized {
                world_changed |= self.toplevel_committed(window_id, surface, sid);
            }
            // A commit after an ack answers the transaction that waits for it; the
            // last answer lets the settle phase apply the layout after this dispatch.
            world_changed |= self.transactions.commit(window_id);
            if self
                .scene
                .surfaces
                .get(sid)
                .and_then(|s| s.live_buffer)
                .is_some()
            {
                // A window a transaction holds keeps showing the frame it froze until it applies.
                if !self.transactions.waits_for(window_id) {
                    self.scene.surfaces.sync_snapshot_to_live(sid);
                }
                if !buffer_removed && !self.content_changed.contains(&window_id) {
                    self.content_changed.push(window_id);
                }
            }
        }

        if let Some(window) = old_picture {
            self.drop_picture_of_same_size(window, sid);
        }

        // If this surface is a custom zwlr-layer-shell surface, commit double-buffered layer state
        // and re-run the exclusive-zone solver.
        // A panel that only draws a new frame (a clock ticking) keeps its place: no arrange.
        if let Some(state_changed) = commit_layer_surface_state(surface)
            && let Some(layer_entry) = self.layer_surfaces.get_mut(&surface.id())
        {
            let has_buf = self
                .scene
                .surfaces
                .get(sid)
                .and_then(|s| s.live_buffer)
                .is_some();
            if state_changed || layer_entry.mapped != has_buf {
                layer_entry.mapped = has_buf;
                self.arrange_layer_surfaces();
                world_changed = true;
            }
        }

        // A new buffer of the same size, or no buffer at all, is damage only: the scene, the
        // look and the WM have nothing to do. Anything that moved a scene node, a role
        // or a window's state takes the full pass, once after this dispatch.
        if world_changed || self.scene.generation() != scene_gen {
            self.scene_sync_pending = true;
        }
    }
}

impl FractionalScaleHandler for PoiseState {
    /// A surface without a role is on no output, so it hears its scale when it gets one, as under
    /// wlroots and Mutter. A guess does harm: SDL makes the surface of a hidden window long before
    /// its toplevel, and a scale then can be a size event, which ffplay takes for its window being
    /// open. And GTK 4 crashes on any event for the cursor of a pen that a live switch removed.
    fn new_fractional_scale(&mut self, surface: WlSurface) {
        if let Some((_, scale)) = self.surface_output(&surface) {
            Self::set_surface_preferred_scale(&surface, f64::from(scale));
        }
    }
}

delegate_compositor!(PoiseState);
delegate_fractional_scale!(PoiseState);
delegate_viewporter!(PoiseState);
delegate_effect_shape!(PoiseState);
delegate_alpha_modifier!(PoiseState);

/// Where a subsurface's node goes, from its parent's node and its surface.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct SubsurfaceUpdate {
    node_id: SceneNodeId,
    rect: Rect,
    z_index: i32,
    visible: bool,
}

/// Where (0, 0) of the surface that `node` draws lies in the node's coordinates.
pub(super) fn surface_origin(scene: &SceneGraph, node: SceneNodeId) -> Option<Point> {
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

/// Where `sub`'s node goes now, `None` when it or its parent is not in the scene.
fn subsurface_update(scene: &SceneGraph, sub: &TrackedSubsurface) -> Option<SubsurfaceUpdate> {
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
    let rect = Rect::new(origin.x + sub.offset.x, origin.y + sub.offset.y, w, h);
    let vis = p.visible && w > 0.0 && h > 0.0;
    Some(SubsurfaceUpdate {
        node_id: sub.scene_node,
        rect,
        z_index: p.z_index + sub.z_order,
        visible: vis,
    })
}

/// Whether node `u.node_id` is already where `u` puts it.
fn subsurface_unchanged(scene: &SceneGraph, u: &SubsurfaceUpdate) -> bool {
    scene.get(u.node_id).is_some_and(|node| {
        node.local_rect.approx_eq(u.rect, 1e-4)
            && node.z_index == u.z_index
            && node.visible == u.visible
            && (node.opacity - 1.0).abs() <= 1e-5
            && node.only_output.is_none()
    })
}

/// In `out`, the subsurfaces whose node is not where it goes, all read before any is written.
fn subsurface_updates(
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

fn apply_subsurface_updates(scene: &mut SceneGraph, updates: &[SubsurfaceUpdate]) {
    for u in updates {
        if let Some(node) = scene.get_mut(u.node_id) {
            node.local_rect = u.rect;
            node.z_index = u.z_index;
            node.visible = u.visible;
            node.opacity = 1.0;
            node.only_output = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the sync did before it compared first: every update made, then each written unless
    /// its node already is there.
    fn reference(scene: &mut SceneGraph, subsurfaces: &poise_scene::SurfaceMap<TrackedSubsurface>) {
        let all: Vec<SubsurfaceUpdate> = subsurfaces
            .values()
            .filter_map(|sub| subsurface_update(scene, sub))
            .collect();
        for u in all {
            if !subsurface_unchanged(scene, &u)
                && let Some(node) = scene.get_mut(u.node_id)
            {
                node.local_rect = u.rect;
                node.z_index = u.z_index;
                node.visible = u.visible;
                node.opacity = 1.0;
                node.only_output = None;
            }
        }
    }

    fn placed(scene: &SceneGraph) -> Vec<(SceneNodeId, [f32; 4], i32, bool, f32, bool)> {
        scene
            .nodes
            .values()
            .map(|n| {
                let r = n.local_rect;
                (
                    n.id,
                    [r.x, r.y, r.w, r.h],
                    n.z_index,
                    n.visible,
                    n.opacity,
                    n.only_output.is_some(),
                )
            })
            .collect()
    }

    /// Over random windows with subsurfaces, nested ones too, and random changes, the sync that
    /// compares first places every node as the one before it did, frame after frame.
    #[test]
    fn comparing_first_places_subsurfaces_as_before() {
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = move |n: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % n.max(1)
        };
        let mut writes_saved = 0;
        for _ in 0..40 {
            let mut scene = SceneGraph::new();
            let mut subsurfaces = poise_scene::SurfaceMap::default();
            let mut surface_nodes = Vec::new();
            let mut buffer = 0;
            let mut commit = |scene: &mut SceneGraph, sid: SurfaceId, w: u32, h: u32| {
                buffer += 1;
                scene.surfaces.commit_buffer(
                    sid,
                    Some(BufferHandle {
                        id: buffer,
                        width: w,
                        height: h,
                        opaque: true,
                        generation: 1,
                    }),
                    vec![],
                );
            };
            for _ in 0..1 + next(5) {
                let group = scene.add_node(
                    scene.root,
                    SceneNodeKind::Group {
                        offscreen_required: false,
                    },
                    Rect::new(0.0, 0.0, 400.0, 300.0),
                );
                let sid = scene.surfaces.create_surface();
                commit(&mut scene, sid, 400, 300);
                let node = scene.add_node(
                    group,
                    SceneNodeKind::SurfaceInstance {
                        surface: sid,
                        window: None,
                        use_frozen_snapshot: false,
                    },
                    Rect::new(next(50) as f32, next(50) as f32, 400.0, 300.0),
                );
                surface_nodes.push((node, sid));
            }
            for _ in 0..next(8) {
                let (parent_node, parent_sid) =
                    surface_nodes[next(surface_nodes.len() as u64) as usize];
                let sid = scene.surfaces.create_surface();
                commit(&mut scene, sid, 1 + next(200) as u32, 1 + next(100) as u32);
                let node = scene.add_node(
                    parent_node,
                    SceneNodeKind::SurfaceInstance {
                        surface: sid,
                        window: None,
                        use_frozen_snapshot: false,
                    },
                    Rect::ZERO,
                );
                subsurfaces.insert(
                    sid,
                    TrackedSubsurface {
                        parent_surface: parent_sid,
                        surface_id: sid,
                        scene_node: node,
                        offset: Point::new(next(100) as f32, next(100) as f32),
                        z_order: next(3) as i32 - 1,
                    },
                );
                // A subsurface may have subsurfaces of its own.
                surface_nodes.push((node, sid));
            }
            let mut updates = Vec::new();
            for _frame in 0..30 {
                // Changes between frames.
                for _ in 0..next(4) {
                    let (node, sid) = surface_nodes[next(surface_nodes.len() as u64) as usize];
                    match next(6) {
                        0 => {
                            let n = scene.get_mut(node).expect("in");
                            n.local_rect.x += next(20) as f32 - 10.0;
                        }
                        1 => commit(&mut scene, sid, 1 + next(300) as u32, 1 + next(200) as u32),
                        2 => scene.surfaces.set_viewport(
                            sid,
                            None,
                            (next(2) == 0)
                                .then(|| (10.0 + next(90) as f32, 10.0 + next(90) as f32)),
                        ),
                        3 => {
                            let n = scene.get_mut(node).expect("in");
                            n.visible = !n.visible;
                        }
                        4 => scene.get_mut(node).expect("in").z_index = next(4) as i32,
                        _ => {
                            if let Some(sub) = subsurfaces.get_mut(&sid) {
                                sub.offset.y += 3.0;
                            }
                        }
                    }
                }
                let mut old = scene.clone();
                reference(&mut old, &subsurfaces);
                subsurface_updates(&scene, &subsurfaces, &mut updates);
                if updates.is_empty() {
                    writes_saved += 1;
                }
                apply_subsurface_updates(&mut scene, &updates);
                assert_eq!(placed(&scene), placed(&old));
            }
        }
        assert!(
            writes_saved > 100,
            "{writes_saved} frames had nothing to place"
        );
    }
}
