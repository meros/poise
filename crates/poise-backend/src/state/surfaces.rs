//! Surfaces and subsurfaces: commits, ids, attributes, and the scale of the output they are on.

mod subsurfaces;

use poise_math::Rect;
use poise_scene::{BufferHandle, InputRegion, InputRegionOp, SceneNodeKind};
use poise_types::{OutputId, SurfaceId, WindowId};
use smithay::backend::renderer::buffer_dimensions;
use smithay::backend::renderer::utils::on_commit_buffer_handler;
use smithay::input::pointer::CursorImageStatus;
use smithay::reexports::wayland_server::backend::ObjectId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::compositor::{
    BufferAssignment, CompositorClientState, CompositorHandler, CompositorState, RectangleKind,
    RegionAttributes, SurfaceAttributes, TraversalAction, add_pre_commit_hook, get_parent,
    get_role, with_states, with_surface_tree_downward,
};
use smithay::wayland::drm_syncobj::DrmSyncobjCachedState;
use smithay::wayland::shell::xdg::XDG_TOPLEVEL_ROLE;
use smithay::wayland::viewporter::ViewportCachedState;
use smithay::{delegate_compositor, delegate_viewporter};
use wayland_server::Resource;

use super::{PoiseClientState, PoiseState, TrackedLayerSurface};
use crate::desktop_compat::monotonic_now;
use crate::protocols::alpha_modifier::commit_surface_alpha;
use crate::protocols::background_effect::committed_blur_region;
use crate::protocols::color_management::commit_surface_color_description;
use crate::protocols::color_representation::check_pixel_format;
use crate::protocols::effect_shape::commit_surface_effect_shape;
use crate::protocols::window_view::committed_views;
use crate::{delegate_alpha_modifier, delegate_effect_shape};

pub(crate) use subsurfaces::SubsurfaceUpdate;
pub use subsurfaces::TrackedSubsurface;
pub(super) use subsurfaces::surface_origin;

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
        let scale = self.output_scale(output_id);
        let mut visible = poise_scene::SurfaceSet::default();
        let paint_list = self.scene.collect_paint_order();
        for (at, node) in paint_list.iter().enumerate() {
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
            // A wallpaper that windows cover need not move: its client draws on once it shows.
            if let SceneNodeKind::LayerSurface { surface, .. } = node.kind
                && self.lies_behind_windows(surface)
                && poise_render::shown_below(&paint_list, at, output_rect, scale)
                    .iter()
                    .all(|r| !r.intersects(node.world_bounds))
            {
                continue;
            }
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
            && let Some(csid) = self.clients.surfaces.id(cursor_wl)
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
            for (sid, surface) in self.clients.surfaces.iter() {
                let obj_id = &surface.id();
                let assigned = self.surface_to_window.contains_key(&sid)
                    || self.layer_surfaces.contains_key(&sid)
                    || self.subsurfaces.contains_key(&sid)
                    || self.popups.scene_node_for(sid).is_some()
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

    /// A `wl_surface` is gone, and all that there was of it.
    pub(crate) fn forget_surface(&mut self, key: &ObjectId) {
        self.forget_content(key);
        self.toplevel_drag.detach(key);
        self.clients.surfaces.forget(key);
    }

    /// A surface shows nothing any more: its content, what is drawn of it and what waits for that.
    /// It keeps its number, and with it what other protocols know of it, as it can come back: GTK
    /// opens a menu again on the surface that it had.
    pub(crate) fn forget_content(&mut self, key: &ObjectId) {
        let surface = self.clients.surfaces.id_of(key);
        if let Some(surface) = surface {
            self.pending_toplevels.remove(&surface);
            self.forget_ready_window(surface);
            self.toplevel_policy.forget_surface(surface);
        }
        self.forget_dnd_icon_surface(key);
        self.forget_hidden_cursor(key);
        self.forget_x11_pointer(key);
        // A client that quits can take the surface down before its toplevel.
        if let Some(&window) = surface.and_then(|s| self.surface_to_window.get(&s)) {
            self.keep_last_picture(window);
        }

        if let CursorImageStatus::Surface(cursor_wl) = &self.cursor_status
            && cursor_wl.id() == *key
        {
            self.cursor_status = CursorImageStatus::default_named();
            self.cursor_dirty = true;
        }

        if let Some(sid) = surface {
            self.keep_picture_of_part(sid);
            self.activation.forget_surface(sid);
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
        self.window_toplevels.get(&window).copied()
    }

    /// The same as an object of Wayland. `None` also when the app has destroyed it.
    pub(crate) fn window_object(&self, window: WindowId) -> Option<&WlSurface> {
        self.clients
            .surfaces
            .object(self.window_surface_id(window)?)
    }

    /// The window that `surface` is, without those that it belongs to.
    pub(crate) fn window_of(&self, surface: &WlSurface) -> Option<WindowId> {
        let surface = self.clients.surfaces.id(surface)?;
        self.surface_to_window.get(&surface).copied()
    }

    /// The panel that `surface` is.
    pub(crate) fn layer_of(&self, surface: &WlSurface) -> Option<&TrackedLayerSurface> {
        self.layer_surfaces.get(&self.clients.surfaces.id(surface)?)
    }

    pub(crate) fn set_surface_preferred_scale(&mut self, surface: &WlSurface, scale: f64) {
        let surface = self.clients.surfaces.name(surface);
        self.clients.set_scale(surface, scale);
    }

    /// A surface without a role is on no output, so it hears its scale when it gets one, as under
    /// wlroots and Mutter. A guess does harm: SDL makes the surface of a hidden window long before
    /// its toplevel, and a scale then can be a size event, which ffplay takes for its window being
    /// open. And GTK 4 crashes on any event for the cursor of a pen that a live switch removed.
    pub(crate) fn scale_asked(&mut self, surface: SurfaceId) {
        let object = self.clients.surfaces.object(surface);
        if let Some((_, scale)) = object.and_then(|s| self.surface_output(s)) {
            self.clients.set_scale(surface, f64::from(scale));
        }
    }

    /// The surface that `surface` hangs from: the parent of a subsurface or popup, and so on up.
    pub(crate) fn root_surface(&self, surface: &WlSurface) -> WlSurface {
        let mut root = surface.clone();
        // The bound is for clients that make popups each other's parent.
        for _ in 0..64 {
            let Some(parent) = get_parent(&root)
                .or_else(|| self.popup_parent(&root))
                .or_else(|| self.ime_popup_parent_of(&root.id()))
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
        self.window_of(&root).is_none() && get_role(&root) == Some(XDG_TOPLEVEL_ROLE)
    }

    /// The output that `surface` belongs to, also while it is hidden or on its way there:
    /// subsurfaces and popups are where their parent is. With the scale it should draw at there.
    /// `None` without a role or an output.
    fn surface_output(&self, surface: &WlSurface) -> Option<(OutputId, f32)> {
        let root = self.root_surface(surface);
        let id = self.clients.surfaces.id(&root);
        let mut shown = 1.0;
        let output = if let Some(window) = self.window_of(&root) {
            let plan = self.window_plan(window);
            // xwayland-satellite has one scale for all X11 apps.
            if let Some(p) = plan.filter(|p| {
                (p.shown_scale - 1.0).abs() > f32::EPSILON && !self.is_xwayland_surface(&root)
            }) {
                shown = p.shown_scale.min(MAX_SHOWN_SCALE);
            }
            plan.and_then(|p| p.output)
        } else if let Some(layer) = self.layer_of(&root) {
            layer.output_id.or(self.primary_output_id)
        } else if let Some(id) = id
            .and_then(|id| self.toplevel_policy.opens_on(id))
            .filter(|id| self.outputs.contains_key(id))
        {
            // Not mapped yet. (During its commit it is not in `pending_toplevels`.)
            Some(id)
        } else if id.is_some_and(|id| self.pending_toplevels.contains(&id)) {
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
    pub(crate) fn update_surface_output(&mut self, surface: &WlSurface) {
        let unmapped = self.in_unmapped_toplevel(surface);
        if unmapped {
            self.show_on(surface, None);
        }
        let Some((output, scale)) = self.surface_output(surface) else {
            return;
        };
        self.set_surface_preferred_scale(surface, f64::from(scale));
        if unmapped {
            return;
        }
        self.show_on(surface, Some(output));
    }

    /// Tell `surface` that it is on `output` and no other.
    pub(crate) fn show_on(&mut self, surface: &WlSurface, output: Option<OutputId>) {
        let surface = self.clients.surfaces.name(surface);
        self.clients.show_on(surface, output.as_slice());
    }

    pub(crate) fn update_all_surface_scales(&mut self) {
        let all: Vec<_> = self.clients.surfaces.objects().cloned().collect();
        for surface in all.iter().filter(|s| s.is_alive()) {
            self.update_surface_output(surface);
        }
    }

    /// The surfaces that make up the picture of `window` and where they lie in it, from the bottom
    /// up. Empty before the window has drawn.
    pub(crate) fn window_surfaces(&self, window: WindowId) -> Vec<(SurfaceId, Rect)> {
        self.window_picture(window).0
    }

    /// [`Self::window_surfaces`], and how large the window's own surface is.
    pub(crate) fn window_picture(&self, window: WindowId) -> (Vec<(SurfaceId, Rect)>, (f32, f32)) {
        let nothing = (Vec::new(), (0.0, 0.0));
        let Some(root) = self.window_surface_id(window) else {
            return nothing;
        };
        let shown = self.scene.surfaces.get(root).and_then(|s| s.shown(false));
        let Some((buffer, placement)) = shown else {
            return nothing;
        };
        let content = placement.content_bounds(buffer);
        let (mut surfaces, below) = self.subsurface_rects(root);
        for (_, r) in &mut surfaces {
            *r = Rect::new(r.x - content.x, r.y - content.y, r.w, r.h);
        }
        surfaces.insert(below, (root, Rect::new(0.0, 0.0, content.w, content.h)));
        (surfaces, (content.w, content.h))
    }

    /// The number of `surface`, which the scene then knows as well.
    pub(crate) fn ensure_surface_id(&mut self, surface: &WlSurface) -> SurfaceId {
        let sid = self.clients.surfaces.name(surface);
        self.scene.surfaces.insert_with_id(sid);
        sid
    }

    /// The picture that `surface` is about to commit, for [`crate::resize_times`].
    fn note_new_picture(&self, surface: &WlSurface) {
        let mut times = self.resize_times.borrow_mut();
        if !times.is_idle()
            && let Some(window) = self.window_of(surface)
            && with_states(surface, |states| {
                let mut attrs = states.cached_state.get::<SurfaceAttributes>();
                matches!(attrs.pending().buffer, Some(BufferAssignment::NewBuffer(_)))
            })
        {
            times.came(window, monotonic_now());
        }
    }

    /// A commit of `window` took effect, which had the size `before`.
    fn note_commit(&self, window: WindowId, before: (i32, i32), new_buffer: bool) {
        let mut times = self.resize_times.borrow_mut();
        if times.is_idle() {
            return;
        }
        let now = monotonic_now();
        let size = self.committed_size(window);
        if new_buffer || size != before {
            times.ready(window, size, now);
        }
        if self.window_waits_for_callback(window) {
            times.waits_for_callback(window, now);
        }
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

        let blur = with_states(surface, committed_blur_region);
        self.scene.surfaces.set_blur_region(sid, blur);
        if let Some(views) = with_states(surface, committed_views) {
            self.set_views(sid, views);
        }

        // Sync buffer scale, input/opaque regions, and wp_viewporter src/dst.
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
}

/// The steps of a client's `wl_region`, for the scene.
pub(crate) fn region_ops(region: &RegionAttributes) -> Vec<InputRegionOp> {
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
            let replayed = surface.client().is_some_and(|c| state.is_returning(&c));
            check_pixel_format(surface, replayed);
            state.note_new_picture(surface);
            state.wait_for_client_drawing(surface);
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
            let attrs = attrs.current();
            // Sizes are those of the picture as it shows, however it is stored.
            let turn = attrs.buffer_transform.into();
            let buffer = &attrs.buffer;
            let removed = matches!(buffer, Some(BufferAssignment::Removed));
            let new = match buffer {
                Some(BufferAssignment::NewBuffer(buffer)) => {
                    Some(buffer_dimensions(buffer).map(|size| size.to_logical(1, turn)))
                }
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
        if buffer_removed && let Some(window) = self.window_of(surface) {
            self.keep_last_picture(window);
        }
        let old_picture =
            (new_size.flatten()).and_then(|size| self.picture_before_resize(sid, (size.w, size.h)));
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
        } else {
            self.recode_shown_video(surface, sid);
            world_changed |= self.turn_shown_picture(surface, sid);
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
        if self.popups.scene_node_for(sid).is_some() {
            world_changed = true;
        }
        self.dnd_icon_committed(surface);

        self.update_surface_output(surface);

        self.x11_pointer_committed(surface);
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
        if self.pending_toplevels.remove(&sid) {
            let initial = !self.xdg.toplevel_started(sid);
            let returned = if initial {
                self.take_returning_window(surface)
            } else {
                None
            };
            let drawn = self.scene.surfaces.get(sid).and_then(|s| s.live_buffer);
            if returned.is_some() || (drawn.is_some() && !self.stays_ready(surface)) {
                self.open_toplevel(surface, sid, returned);
                world_changed = true;
                just_materialized = true;
            } else {
                if initial {
                    self.configure_unmapped_toplevel(surface, sid);
                }
                self.pending_toplevels.insert(sid);
            }
        } else if buffer_removed && let Some(&window_id) = self.surface_to_window.get(&sid) {
            // A null buffer unmaps the window: it leaves the layout, and starts over as a toplevel
            // that has not mapped, with the initial commit and configure again.
            self.unmap_toplevel(window_id);
            self.xdg.restart_toplevel(sid);
            self.pending_toplevels.insert(sid);
            world_changed = true;
        }

        // If this surface is a managed xdg_toplevel, handle initial configure, title/app_id rules,
        // visual-change dirty notifications, and foreign-toplevel-list updates.
        if let Some(&window_id) = self.surface_to_window.get(&sid) {
            let geometry_gen = self.scene.surfaces.generation();
            let geometry = self.xdg.window_geometry(sid).map(crate::popups::to_rect);
            self.scene.surfaces.set_window_geometry(sid, geometry);
            world_changed |= self.scene.surfaces.generation() != geometry_gen;
            let size_before = self.committed_size(window_id);
            if !just_materialized {
                world_changed |= self.toplevel_committed(window_id, sid);
            }
            self.note_commit(window_id, size_before, new_buffer);
            // A commit after an ack answers the transaction that waits for it; the
            // last answer lets the settle phase apply the layout after this dispatch.
            let lagged = self.transactions.lags(window_id);
            // What it answered before it was a window is nothing to wait for.
            let answered = self.xdg.take_answered(sid).filter(|_| !just_materialized);
            world_changed |= self.transactions.commit(window_id, answered);
            world_changed |= self.transactions.lags(window_id) != lagged;
            self.let_draw_its_size(window_id);
            if self
                .scene
                .surfaces
                .get(sid)
                .and_then(|s| s.live_buffer)
                .is_some()
            {
                // A window a transaction holds keeps showing the frame it froze until it applies.
                if !self.transactions.waits_for(window_id) {
                    // It may let go of an older frame, whose buffer the full pass gives back.
                    let held_gen = self.scene.surfaces.generation();
                    self.scene.surfaces.sync_snapshot_to_live(sid);
                    world_changed |= self.scene.surfaces.generation() != held_gen;
                }
                if !buffer_removed && !self.content_changed.contains(&window_id) {
                    self.content_changed.push(window_id);
                }
            }
        }

        if let Some(window) = old_picture {
            self.drop_picture_of_same_size(window, sid);
        }

        // A panel that only draws a new frame (a clock ticking) keeps its place: no arrange.
        let state_changed = self.clients.layer_committed(sid);
        if let Some(layer_entry) = self.layer_surfaces.get_mut(&sid) {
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

delegate_compositor!(PoiseState);
delegate_viewporter!(PoiseState);
delegate_effect_shape!(PoiseState);
delegate_alpha_modifier!(PoiseState);
