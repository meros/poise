//! `xdg_popup` placement and rendering: context menus, tooltips, dropdowns, and every X11
//! override-redirect window or menu, which xwayland-satellite turns into `xdg_popup`s.
//!
//! Popups are not part of the i3 tree. Each one gets its own scene node
//! at the scene root, above windows and the `top` layer but below `overlay`, positioned every
//! frame from its parent's node (a toplevel window or another popup) plus the positioner
//! geometry, which is unconstrained against the parent's output when the popup is created or
//! repositioned. Hit-testing comes for free: the node is a `SurfaceInstance` tagged with the
//! parent's `WindowId`, so pointer input reaches the popup without moving tree focus.
//!
//! The keyboard is different: a popup with a grab has it while its window or panel would
//! ([`PoiseState::keys_go_to`]).

use std::collections::HashMap;

use poise_math::{Mat4, Point, Rect};
use poise_scene::{SceneNodeId, SceneNodeKind};
use poise_types::{SurfaceId, WindowId};
use poise_wayland::{Adjust, Place, Positioner, Side};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_positioner::{
    Anchor, ConstraintAdjustment, Gravity,
};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::backend::ObjectId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Rectangle};
use smithay::wayland::compositor::with_states;
use smithay::wayland::shell::xdg::{
    PopupSurface, PositionerState, SurfaceCachedState, XdgPopupSurfaceData,
};

use crate::state::PoiseState;

/// Above windows and `top` layer surfaces (600), below `overlay` (800).
const POPUP_BASE_Z: i32 = 700;
/// Popups of a layer surface stack this far above its layer, so a dropdown of an `overlay`
/// panel (800) is drawn, and hit, above that panel.
const LAYER_POPUP_Z_OFFSET: i32 = 100;

/// One tracked `xdg_popup`.
pub struct TrackedPopup {
    pub surface: PopupSurface,
    pub surface_id: SurfaceId,
    pub scene_node: SceneNodeId,
    /// Root toplevel window the popup chain belongs to (for hit-test attribution).
    pub window: Option<WindowId>,
    /// Nesting depth (1 for a popup of a toplevel), used for stacking.
    pub depth: i32,
    /// Z index of the chain's first popup less one: above its root's layer.
    pub base_z: i32,
    /// The client asked for an explicit grab (`xdg_popup.grab`): a press outside dismisses the
    /// popup, and it has the keyboard. The number says which of several grabs is the newest.
    pub grab: Option<u64>,
    /// It has had a buffer. Without one after that, the client has hidden it.
    pub shown: bool,
}

/// All live popups keyed by their `wl_surface`.
#[derive(Default)]
pub struct PopupTracker {
    pub popups: HashMap<ObjectId, TrackedPopup>,
    /// How many grabs there have been.
    grabs: u64,
}

impl PopupTracker {
    /// Scene node of a popup surface, so its own subsurfaces can attach to it.
    #[must_use]
    pub fn scene_node_for(&self, surface: &ObjectId) -> Option<SceneNodeId> {
        self.popups.get(surface).map(|p| p.scene_node)
    }

    #[must_use]
    pub fn window_for(&self, surface: &ObjectId) -> Option<WindowId> {
        self.popups.get(surface).and_then(|p| p.window)
    }

    #[must_use]
    pub fn parent_of(&self, surface: &ObjectId) -> Option<WlSurface> {
        self.popups.get(surface)?.surface.get_parent_surface()
    }
}

fn to_rect(r: Rectangle<i32, Logical>) -> Rect {
    Rect::new(
        r.loc.x as f32,
        r.loc.y as f32,
        r.size.w as f32,
        r.size.h as f32,
    )
}

/// The rules of a popup in `poise-wayland`'s words, until the protocol is there too (#285).
fn rules_of(p: &PositionerState) -> Positioner {
    let anchor = match p.anchor_edges {
        Anchor::Top => (Side::Middle, Side::Start),
        Anchor::Bottom => (Side::Middle, Side::End),
        Anchor::Left => (Side::Start, Side::Middle),
        Anchor::Right => (Side::End, Side::Middle),
        Anchor::TopLeft => (Side::Start, Side::Start),
        Anchor::BottomLeft => (Side::Start, Side::End),
        Anchor::TopRight => (Side::End, Side::Start),
        Anchor::BottomRight => (Side::End, Side::End),
        _ => (Side::Middle, Side::Middle),
    };
    let gravity = match p.gravity {
        Gravity::Top => (Side::Middle, Side::Start),
        Gravity::Bottom => (Side::Middle, Side::End),
        Gravity::Left => (Side::Start, Side::Middle),
        Gravity::Right => (Side::End, Side::Middle),
        Gravity::TopLeft => (Side::Start, Side::Start),
        Gravity::BottomLeft => (Side::Start, Side::End),
        Gravity::TopRight => (Side::End, Side::Start),
        Gravity::BottomRight => (Side::End, Side::End),
        _ => (Side::Middle, Side::Middle),
    };
    let may = |flip, slide, resize| Adjust {
        flip: p.constraint_adjustment.contains(flip),
        slide: p.constraint_adjustment.contains(slide),
        resize: p.constraint_adjustment.contains(resize),
    };
    Positioner {
        size: (p.rect_size.w, p.rect_size.h),
        anchor_rect: place_of(p.anchor_rect),
        anchor,
        gravity,
        offset: (p.offset.x, p.offset.y),
        adjust: (
            may(
                ConstraintAdjustment::FlipX,
                ConstraintAdjustment::SlideX,
                ConstraintAdjustment::ResizeX,
            ),
            may(
                ConstraintAdjustment::FlipY,
                ConstraintAdjustment::SlideY,
                ConstraintAdjustment::ResizeY,
            ),
        ),
        reactive: p.reactive,
    }
}

fn place_of(r: Rectangle<i32, Logical>) -> Place {
    Place {
        x: r.loc.x,
        y: r.loc.y,
        w: r.size.w,
        h: r.size.h,
    }
}

fn rectangle_of(p: Place) -> Rectangle<i32, Logical> {
    Rectangle::new((p.x, p.y).into(), (p.w, p.h).into())
}

/// Committed `xdg_surface.set_window_geometry` of a surface (`None` when unset).
pub(crate) fn window_geometry(surface: &WlSurface) -> Option<Rect> {
    with_states(surface, |states| {
        states
            .cached_state
            .get::<SurfaceCachedState>()
            .current()
            .geometry
            .map(to_rect)
    })
}

/// Window geometry offset of a surface (0,0 when unset).
fn window_geometry_offset(surface: &WlSurface) -> Point {
    window_geometry(surface).map_or(Point::ZERO, |g| g.origin())
}

impl PoiseState {
    /// Unscaled surface-local origin, visibility, accumulated `Mat4` world transform, accumulated
    /// opacity, and `only_output` constraint of a popup's parent (a managed toplevel window, layer
    /// surface, or another popup). `None` when the parent is unknown.
    pub(crate) fn popup_parent_transform_info(
        &self,
        parent: &WlSurface,
    ) -> Option<(Point, bool, Mat4, f32, Option<Rect>)> {
        let key = parent.id();
        let node_id = if let Some(&win) = self.surface_to_window.get(&key) {
            self.window_anchor(win)?
        } else if let Some(p) = self.popups.popups.get(&key) {
            p.scene_node
        } else {
            self.layer_surfaces.get(&key).map(|l| l.scene_node)?
        };
        let node = self.scene.get(node_id)?;
        let offset = match node.kind {
            SceneNodeKind::SurfaceInstance { surface, .. }
            | SceneNodeKind::CrossfadeSurface { surface, .. } => self
                .scene
                .surfaces
                .get(surface)
                .map_or(Point::ZERO, poise_scene::SurfaceSource::content_offset),
            _ => Point::ZERO,
        };
        let origin = Point::new(node.local_rect.x - offset.x, node.local_rect.y - offset.y);
        let visible = self.scene.is_effectively_visible(node_id);
        let world_transform = self
            .scene
            .world_transform(node_id)
            .unwrap_or(Mat4::IDENTITY);
        let world_opacity = self.scene.world_opacity(node_id).unwrap_or(1.0);
        let only_output = self.scene.effective_only_output(node_id);
        Some((origin, visible, world_transform, world_opacity, only_output))
    }

    /// Top-left corner, in unscaled layout coordinates, of the buffer of a popup's parent
    /// (a managed toplevel window or another popup). `None` when the parent is unknown.
    fn popup_parent_origin(&self, parent: &WlSurface) -> Option<(Point, bool)> {
        let (origin, visible, ..) = self.popup_parent_transform_info(parent)?;
        Some((origin, visible))
    }

    /// The window that `parent`, a window or a popup, belongs to.
    fn popup_window(&self, parent: &WlSurface) -> Option<WindowId> {
        let key = parent.id();
        let window = self.surface_to_window.get(&key).copied();
        window.or_else(|| self.popups.popups.get(&key)?.window)
    }

    /// Where `positioner` puts a popup of `parent` on the output under it. `None` when the parent
    /// is unknown.
    fn popup_place(
        &self,
        parent: &WlSurface,
        positioner: &PositionerState,
    ) -> Option<Rectangle<i32, Logical>> {
        let (origin, _) = self.popup_parent_origin(parent)?;
        let parent_geo = window_geometry_offset(parent);
        // Positioner coordinates are relative to the parent's window geometry.
        let anchor_origin = Point::new(origin.x + parent_geo.x, origin.y + parent_geo.y);
        // A window shown at another scale is drawn around its center, its popups with it.
        let plan = self.popup_window(parent).and_then(|w| self.window_plan(w));
        let (center, scale) =
            plan.map_or((Point::ZERO, 1.0), |p| (p.frame.center(), p.shown_scale));
        let around = |p: Point, by: f32| {
            Point::new(
                center.x + (p.x - center.x) * by,
                center.y + (p.y - center.y) * by,
            )
        };
        let output = self
            .output_at(around(anchor_origin, scale))
            // That corner of the window is off the screen.
            .or_else(|| plan?.output)
            .and_then(|id| self.output_rect_for(id))
            .unwrap_or_else(|| self.output_rect());
        let at = around(output.origin(), 1.0 / scale);
        let output = Rect::new(at.x, at.y, output.w / scale, output.h / scale);
        let bounds = Place {
            x: (output.x - anchor_origin.x).round() as i32,
            y: (output.y - anchor_origin.y).round() as i32,
            w: output.w.round() as i32,
            h: output.h.round() as i32,
        };
        Some(rectangle_of(rules_of(positioner).place_in(bounds)))
    }

    /// Unconstrain a popup against the output under its parent and store the result as the
    /// popup's pending geometry.
    fn place_popup(&self, surface: &PopupSurface, positioner: PositionerState) {
        let geometry = surface
            .get_parent_surface()
            .and_then(|parent| self.popup_place(&parent, &positioner))
            .unwrap_or_else(|| rectangle_of(rules_of(&positioner).place()));
        surface.with_pending_state(|state| {
            state.geometry = geometry;
            state.positioner = positioner;
        });
    }

    /// Place a popup in sight anew when it asked for that (`xdg_positioner.set_reactive`) and has
    /// to fit in something else than before: its window moved, say, or the screen changed.
    fn replace_reactive_popup(&self, popup: &TrackedPopup) {
        let surface = &popup.surface;
        let (positioner, old) = surface.with_pending_state(|s| (s.positioner, s.geometry));
        // Before its first buffer the client may not have seen the configure that it opens with.
        if !positioner.reactive || !popup.shown {
            return;
        }
        let Some(parent) = surface.get_parent_surface() else {
            return;
        };
        if !self
            .popup_parent_origin(&parent)
            .is_some_and(|(_, visible)| visible)
        {
            return;
        }
        let Some(new) = self.popup_place(&parent, &positioner) else {
            return;
        };
        if new == old {
            return;
        }
        surface.with_pending_state(|s| s.geometry = new);
        if surface.send_configure().is_err() {
            // The client has yet to take the positioner that asks for this. Next time, then.
            surface.with_pending_state(|s| s.geometry = old);
        }
    }

    /// `XdgShellHandler::new_popup`: place, configure, and add a scene node.
    pub(crate) fn track_new_popup(&mut self, surface: PopupSurface, positioner: PositionerState) {
        self.place_popup(&surface, positioner);
        let _ = surface.send_configure();

        let wl_surface = surface.wl_surface().clone();
        let (window, depth, base_z) = self.popup_stacking(surface.get_parent_surface().as_ref());
        let sid = self.ensure_surface_id(&wl_surface);
        let scene_node = self.scene.add_node(
            self.scene.root,
            SceneNodeKind::SurfaceInstance {
                surface: sid,
                window,
                use_frozen_snapshot: false,
            },
            Rect::ZERO,
        );
        if let Some(n) = self.scene.get_mut(scene_node) {
            n.z_index = base_z + depth;
            n.visible = false;
        }
        self.popups.popups.insert(
            wl_surface.id(),
            TrackedPopup {
                surface,
                surface_id: sid,
                scene_node,
                window,
                depth,
                base_z,
                grab: None,
                shown: false,
            },
        );
        self.update_surface_output(&wl_surface);
    }

    /// Root window, nesting depth and base z of a popup whose parent is `parent`.
    fn popup_stacking(&self, parent: Option<&WlSurface>) -> (Option<WindowId>, i32, i32) {
        let Some(key) = parent.map(Resource::id) else {
            return (None, 1, POPUP_BASE_Z);
        };
        if let Some(&w) = self.surface_to_window.get(&key) {
            (Some(w), 1, POPUP_BASE_Z)
        } else if let Some(pp) = self.popups.popups.get(&key) {
            (pp.window, pp.depth + 1, pp.base_z)
        } else if let Some(layer) = self.layer_surfaces.get(&key) {
            let layer_z = self
                .scene
                .get(layer.scene_node)
                .map_or(layer.layer.base_z_index(), |n| n.z_index);
            (None, 1, POPUP_BASE_Z.max(layer_z + LAYER_POPUP_Z_OFFSET))
        } else {
            (None, 1, POPUP_BASE_Z)
        }
    }

    /// `zwlr_layer_surface_v1.get_popup`: give a popup made with a null parent its layer
    /// surface as parent, then place, stack and configure it again against that parent.
    pub(crate) fn adopt_layer_popup(&mut self, parent: WlSurface, surface: &PopupSurface) {
        if surface.get_parent_surface().is_some() {
            // The protocol requires a null parent; keep the one the client gave.
            return;
        }
        with_states(surface.wl_surface(), |states| {
            if let Some(data) = states.data_map.get::<XdgPopupSurfaceData>() {
                data.lock().expect("popup data lock").parent = Some(parent.clone());
            }
        });
        let (window, depth, base_z) = self.popup_stacking(Some(&parent));
        let key = surface.wl_surface().id();
        let Some(p) = self.popups.popups.get_mut(&key) else {
            return;
        };
        p.window = window;
        p.depth = depth;
        p.base_z = base_z;
        let scene_node = p.scene_node;
        let grabbed = p.grab.is_some();
        if let Some(n) = self.scene.get_mut(scene_node) {
            n.z_index = base_z + depth;
        }
        let positioner = surface.with_pending_state(|s| s.positioner);
        self.place_popup(surface, positioner);
        let _ = surface.send_configure();
        self.update_surface_output(surface.wl_surface());
        self.sync_popup_rects();
        if grabbed {
            self.refresh_keyboard_focus();
        }
    }

    /// `XdgShellHandler::reposition_request`.
    pub(crate) fn reposition_popup(
        &mut self,
        surface: &PopupSurface,
        positioner: PositionerState,
        token: u32,
    ) {
        self.place_popup(surface, positioner);
        // With the configure of the new place.
        surface.send_repositioned(token);
        self.sync_popup_rects();
    }

    /// `XdgShellHandler::popup_destroyed`.
    pub(crate) fn untrack_popup(&mut self, surface: &PopupSurface) {
        let key = surface.wl_surface().id();
        if let Some(p) = self.popups.popups.remove(&key) {
            self.scene.remove_node(p.scene_node);
            self.forget_surface(&key);
            if p.grab.is_some() {
                self.refresh_keyboard_focus();
            }
        }
    }

    /// `XdgShellHandler::grab`: an outside click dismisses the chain, and the popup gets the
    /// keyboard.
    pub(crate) fn grab_popup(&mut self, surface: &PopupSurface) {
        if let Some(p) = self.popups.popups.get_mut(&surface.wl_surface().id()) {
            self.popups.grabs += 1;
            p.grab = Some(self.popups.grabs);
            self.refresh_keyboard_focus();
        }
    }

    /// The surface that gets the keys when `root`, a window or a layer surface, has the keyboard:
    /// the popup of it that took a grab last, as in xdg-shell ("the top most grabbing popup will
    /// always have keyboard focus"), or itself.
    pub(crate) fn keys_go_to(&self, root: WlSurface) -> WlSurface {
        let grabs = self.popups.popups.values().filter_map(|p| {
            let ours = p.surface.alive() && self.popup_root(&p.surface).as_ref() == Some(&root);
            Some((p.grab.filter(|_| ours)?, p))
        });
        grabs
            .max_by_key(|(grab, _)| *grab)
            .map_or(root, |(_, p)| p.surface.wl_surface().clone())
    }

    /// What has the keyboard when the keys go to `surface`: for a popup what it hangs from.
    pub(crate) fn keys_owner(&self, surface: &WlSurface) -> WlSurface {
        let popup = self.popups.popups.get(&surface.id());
        popup
            .and_then(|p| self.popup_root(&p.surface))
            .unwrap_or_else(|| surface.clone())
    }

    /// Dismiss every popup that holds a grab, innermost first: an overlay of the shell (the
    /// overview) took the screen.
    pub(crate) fn dismiss_grabbed_popups(&mut self) {
        let mut grabbed: Vec<(i32, PopupSurface)> = self
            .popups
            .popups
            .values_mut()
            .filter_map(|p| p.grab.take().map(|_| (p.depth, p.surface.clone())))
            .collect();
        if grabbed.is_empty() {
            return;
        }
        grabbed.sort_by_key(|(d, _)| std::cmp::Reverse(*d));
        for (_, popup) in grabbed {
            popup.send_popup_done();
        }
        // Not when the client has destroyed them: it may take its time.
        self.refresh_keyboard_focus();
    }

    /// Dismiss every popup of the layer surface `layer`, innermost first: it is closed.
    pub(crate) fn dismiss_popups_of_layer(&mut self, layer: &ObjectId) {
        let mut chain: Vec<(i32, PopupSurface)> = self
            .popups
            .popups
            .values()
            .filter(|p| {
                self.popup_root(&p.surface)
                    .is_some_and(|r| r.id() == *layer)
            })
            .map(|p| (p.depth, p.surface.clone()))
            .collect();
        chain.sort_by_key(|(d, _)| std::cmp::Reverse(*d));
        for (_, popup) in chain {
            popup.send_popup_done();
        }
    }

    /// The surface that is not a popup at the root of `popup`'s chain.
    fn popup_root(&self, popup: &PopupSurface) -> Option<WlSurface> {
        let mut parent = popup.get_parent_surface()?;
        // Bounded: a client can name parents in a circle.
        for _ in 0..self.popups.popups.len() {
            let Some(next) = self.popups.popups.get(&parent.id()) else {
                break;
            };
            parent = next.surface.get_parent_surface()?;
        }
        Some(parent)
    }

    /// The popup that is drawn as `surface`.
    fn popup_drawn_as(&self, surface: SurfaceId) -> Option<&TrackedPopup> {
        let mut popups = self.popups.popups.values();
        popups.find(|p| p.surface_id == surface)
    }

    /// The layer surface or window whose popup is drawn as `surface`.
    pub(crate) fn root_of_popup_drawn_as(&self, surface: SurfaceId) -> Option<WlSurface> {
        self.popup_root(&self.popup_drawn_as(surface)?.surface)
    }

    /// Called on every press: one outside every popup dismisses those that hold a grab.
    pub(crate) fn dismiss_popups_on_outside_press(&mut self) {
        if !self.popups.popups.values().any(|p| p.grab.is_some()) {
            return;
        }
        let hit = poise_input::hit_test(&self.scene, self.pointer_pos);
        if hit.is_none_or(|h| self.popup_drawn_as(h.surface_id).is_none()) {
            self.dismiss_grabbed_popups();
        }
    }

    /// Recompute every popup node's rect and visibility from its parent (parents first), and the
    /// place of those that asked for it.
    pub(crate) fn sync_popup_rects(&mut self) {
        if self.popups.popups.is_empty() {
            return;
        }
        let mut order: Vec<(i32, ObjectId)> = self
            .popups
            .popups
            .iter()
            .map(|(k, p)| (p.depth, k.clone()))
            .collect();
        order.sort_by_key(|(d, _)| *d);
        let mut keys_free = false;

        for (_, key) in order {
            let Some(p) = self.popups.popups.get(&key) else {
                continue;
            };
            if !p.surface.alive() {
                continue;
            }
            self.replace_reactive_popup(p);
            let wl = p.surface.wl_surface().clone();
            let scene_node = p.scene_node;
            let sid = p.surface_id;
            let geometry = p.surface.with_pending_state(|s| s.geometry);
            let placed = p.surface.get_parent_surface().and_then(|parent| {
                let (origin, visible, world_transform, world_opacity, only_output) =
                    self.popup_parent_transform_info(&parent)?;
                let parent_geo = window_geometry_offset(&parent);
                let own_geo = window_geometry_offset(&wl);
                let g = to_rect(geometry);
                Some((
                    Point::new(
                        origin.x + parent_geo.x + g.x - own_geo.x,
                        origin.y + parent_geo.y + g.y - own_geo.y,
                    ),
                    visible,
                    world_transform,
                    world_opacity,
                    only_output,
                ))
            });
            let size = self.scene.surfaces.get(sid).and_then(|s| {
                s.viewport_dst.or_else(|| {
                    s.live_buffer.map(|b| {
                        let sc = s.buffer_scale.max(1) as f32;
                        (b.width as f32 / sc, b.height as f32 / sc)
                    })
                })
            });
            if let Some(p) = self.popups.popups.get_mut(&key) {
                // Hidden by its client, which ends the grab as destroying it does.
                keys_free |= p.shown && size.is_none() && p.grab.take().is_some();
                p.shown = size.is_some();
            }
            let next_state = match (placed, size) {
                (Some((pos, parent_visible, transform, opacity, only_output)), Some((w, h)))
                    if w > 0.0 && h > 0.0 =>
                {
                    Some((
                        Rect::new(pos.x, pos.y, w, h),
                        parent_visible && opacity > 0.001,
                        transform,
                        opacity,
                        only_output,
                    ))
                }
                _ => None,
            };
            let unchanged = self
                .scene
                .get(scene_node)
                .is_some_and(|node| match next_state {
                    Some((rect, visible, transform, opacity, only_output)) => {
                        node.local_rect.approx_eq(rect, 1e-4)
                            && node.visible == visible
                            && node.transform.approx_eq(transform, 1e-5)
                            && (node.opacity - opacity).abs() <= 1e-5
                            && node.only_output == only_output
                    }
                    None => !node.visible,
                });
            if !unchanged && let Some(node) = self.scene.get_mut(scene_node) {
                if let Some((rect, visible, transform, opacity, only_output)) = next_state {
                    node.local_rect = rect;
                    node.visible = visible;
                    node.transform = transform;
                    node.opacity = opacity;
                    node.only_output = only_output;
                } else {
                    node.visible = false;
                }
            }
        }
        if keys_free {
            self.refresh_keyboard_focus();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A popup goes where the copy of Smithay put it, for all rules there are. Until it leaves (#285).
    #[test]
    fn a_popup_goes_where_it_went() {
        let anchors = [
            Anchor::None,
            Anchor::Top,
            Anchor::Bottom,
            Anchor::Left,
            Anchor::Right,
            Anchor::TopLeft,
            Anchor::BottomLeft,
            Anchor::TopRight,
            Anchor::BottomRight,
        ];
        let gravities = [
            Gravity::None,
            Gravity::Top,
            Gravity::Bottom,
            Gravity::Left,
            Gravity::Right,
            Gravity::TopLeft,
            Gravity::BottomLeft,
            Gravity::TopRight,
            Gravity::BottomRight,
        ];
        let bounds = Rectangle::new((-3, 5).into(), (101, 83).into());
        let mut outside = 0;
        for anchor_edges in anchors {
            for gravity in gravities {
                for adjust in 0..64 {
                    for at in [-200, -40, -3, 7, 40, 90, 300] {
                        for size in [1, 33, 90, 150] {
                            let p = PositionerState {
                                rect_size: (size, size + 2).into(),
                                anchor_rect: Rectangle::new(
                                    (at, 60 - at).into(),
                                    (15, size / 2).into(),
                                ),
                                anchor_edges,
                                gravity,
                                constraint_adjustment: ConstraintAdjustment::from_bits_truncate(
                                    adjust,
                                ),
                                offset: (at / 9, -3).into(),
                                ..PositionerState::default()
                            };
                            let rules = rules_of(&p);
                            assert_eq!(rules.place(), place_of(p.get_geometry()));
                            let was = p.get_unconstrained_geometry(bounds);
                            outside += usize::from(was != p.get_geometry());
                            let now = rules.place_in(place_of(bounds));
                            assert_eq!(now, place_of(was), "{p:?}");
                        }
                    }
                }
            }
        }
        assert!(outside > 10_000, "it has to matter: {outside}");
    }
}
