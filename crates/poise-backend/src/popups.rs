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
use poise_wayland::{Place, PopupEvent, Positioner};
use smithay::backend::renderer::utils::with_renderer_surface_state;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;

use crate::state::PoiseState;

/// Above windows and `top` layer surfaces (600), below `overlay` (800).
const POPUP_BASE_Z: i32 = 700;
/// Popups of a layer surface stack this far above its layer, so a dropdown of an `overlay`
/// panel (800) is drawn, and hit, above that panel.
const LAYER_POPUP_Z_OFFSET: i32 = 100;

/// One tracked `xdg_popup`.
pub struct TrackedPopup {
    /// The window, menu or panel that it hangs from.
    pub parent: Option<SurfaceId>,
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

/// All live popups by their surface.
#[derive(Default)]
pub struct PopupTracker {
    pub popups: HashMap<SurfaceId, TrackedPopup>,
    /// How many grabs there have been.
    grabs: u64,
}

impl PopupTracker {
    /// Scene node of a popup surface, so its own subsurfaces can attach to it.
    #[must_use]
    pub fn scene_node_for(&self, surface: SurfaceId) -> Option<SceneNodeId> {
        self.popups.get(&surface).map(|p| p.scene_node)
    }

    #[must_use]
    pub fn window_for(&self, surface: SurfaceId) -> Option<WindowId> {
        self.popups.get(&surface).and_then(|p| p.window)
    }

    #[must_use]
    pub fn parent_of(&self, surface: SurfaceId) -> Option<SurfaceId> {
        self.popups.get(&surface)?.parent
    }

    /// The surface that is not a popup at the root of the chain of `popup`.
    fn root_of(&self, popup: SurfaceId) -> Option<SurfaceId> {
        let mut parent = self.parent_of(popup)?;
        // Bounded: a client can name parents in a circle.
        for _ in 0..self.popups.len() {
            let Some(next) = self.popups.get(&parent) else {
                break;
            };
            parent = next.parent?;
        }
        Some(parent)
    }
}

pub(crate) const fn to_rect(p: Place) -> Rect {
    Rect::new(p.x as f32, p.y as f32, p.w as f32, p.h as f32)
}

impl PoiseState {
    /// Unscaled surface-local origin, visibility, accumulated `Mat4` world transform, accumulated
    /// opacity, and `only_output` constraint of a popup's parent (a managed toplevel window, layer
    /// surface, or another popup). `None` when the parent is unknown.
    pub(crate) fn popup_parent_transform_info(
        &self,
        parent: SurfaceId,
    ) -> Option<(Point, bool, Mat4, f32, Option<Rect>)> {
        let node_id = if let Some(&win) = self.surface_to_window.get(&parent) {
            self.window_anchor(win)?
        } else if let Some(p) = self.popups.popups.get(&parent) {
            p.scene_node
        } else {
            self.layer_surfaces.get(&parent).map(|l| l.scene_node)?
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
    fn popup_parent_origin(&self, parent: SurfaceId) -> Option<(Point, bool)> {
        let (origin, visible, ..) = self.popup_parent_transform_info(parent)?;
        Some((origin, visible))
    }

    /// The window that `parent`, a window or a popup, belongs to.
    fn popup_window(&self, parent: SurfaceId) -> Option<WindowId> {
        let window = self.surface_to_window.get(&parent).copied();
        window.or_else(|| self.popups.window_for(parent))
    }

    /// The part of `surface` that its app says is the window or the menu. `None`: all of it, also if
    /// there is nothing of the surface in what the app says.
    pub(crate) fn window_geometry(&self, surface: SurfaceId) -> Option<Rect> {
        let geometry = to_rect(self.clients.window_geometry(surface)?);
        let object = self.clients.surfaces.object(surface)?;
        let size = with_renderer_surface_state(object, |state| state.surface_size()).flatten();
        let Some(size) = size else {
            return Some(geometry);
        };
        let all = Rect::new(0.0, 0.0, size.w as f32, size.h as f32);
        all.intersection(geometry).map(|_| geometry)
    }

    /// Where the window geometry of `surface` begins in it.
    fn window_geometry_offset(&self, surface: SurfaceId) -> Point {
        let geometry = self.window_geometry(surface);
        geometry.map_or(Point::ZERO, |g| g.origin())
    }

    /// What the popup `surface` hangs from.
    pub(crate) fn popup_parent(&self, surface: &WlSurface) -> Option<WlSurface> {
        let parent = self.popups.parent_of(self.clients.surfaces.id(surface)?)?;
        self.clients.surfaces.object(parent).cloned()
    }

    /// Where `rules` put a popup of `parent` on the output under it. `None` when the parent
    /// is unknown.
    fn popup_place(&self, parent: SurfaceId, rules: &Positioner) -> Option<Place> {
        let (origin, _) = self.popup_parent_origin(parent)?;
        let parent_geo = self.window_geometry_offset(parent);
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
        Some(rules.place_in(bounds))
    }

    /// Put a popup on the output under its parent, as its rules say. Its app is told by the caller.
    fn place_popup(&mut self, surface: SurfaceId, rules: &Positioner) {
        let parent = self.popups.parent_of(surface);
        let place = parent
            .and_then(|parent| self.popup_place(parent, rules))
            .unwrap_or_else(|| rules.place());
        self.clients.place_popup(surface, place);
    }

    /// Place a popup in sight anew when it asked for that (`xdg_positioner.set_reactive`) and has
    /// to fit in something else than before: its window moved, say, or the screen changed.
    fn replace_reactive_popup(&mut self, surface: SurfaceId) {
        let popup = self.popups.popups.get(&surface);
        // Before its first buffer the client may not have seen the configure that it opens with.
        let Some(parent) = popup.filter(|p| p.shown).and_then(|p| p.parent) else {
            return;
        };
        let rules = self.clients.popup_rules(surface);
        let Some(rules) = rules.filter(|rules| rules.reactive) else {
            return;
        };
        if !self
            .popup_parent_origin(parent)
            .is_some_and(|(_, visible)| visible)
        {
            return;
        }
        let (Some(old), Some(new)) = (
            self.clients.popup_place(surface),
            self.popup_place(parent, &rules),
        ) else {
            return;
        };
        if new == old {
            return;
        }
        self.clients.place_popup(surface, new);
        if !self.clients.configure_popup(surface) {
            // The client has yet to take the positioner that asks for this. Next time, then.
            self.clients.place_popup(surface, old);
        }
    }

    pub(crate) fn popup_event(&mut self, event: PopupEvent) {
        match event {
            PopupEvent::Opened {
                surface,
                parent,
                rules,
            } => self.popup_opened(surface, parent, &rules),
            PopupEvent::Grabbed { surface } => self.popup_grabbed(surface),
            PopupEvent::Moved {
                surface,
                rules,
                token,
            } => {
                self.place_popup(surface, &rules);
                self.clients.answer_moved_popup(surface, token);
                self.sync_popup_rects();
            }
            PopupEvent::Closed { surface } => self.popup_closed(surface),
        }
    }

    /// Place a new popup, tell its app, and add a scene node.
    fn popup_opened(&mut self, surface: SurfaceId, parent: Option<SurfaceId>, rules: &Positioner) {
        let Some(object) = self.clients.surfaces.object(surface).cloned() else {
            return;
        };
        let place = parent.and_then(|parent| self.popup_place(parent, rules));
        let place = place.unwrap_or_else(|| rules.place());
        self.clients.place_popup(surface, place);
        self.clients.configure_popup(surface);

        let (window, depth, base_z) = self.popup_stacking(parent);
        let sid = self.ensure_surface_id(&object);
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
            surface,
            TrackedPopup {
                parent,
                scene_node,
                window,
                depth,
                base_z,
                grab: None,
                shown: false,
            },
        );
        self.update_surface_output(&object);
    }

    /// Root window, nesting depth and base z of a popup whose parent is `parent`.
    fn popup_stacking(&self, parent: Option<SurfaceId>) -> (Option<WindowId>, i32, i32) {
        let Some(key) = parent else {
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

    /// `zwlr_layer_surface_v1.get_popup`: the popup `surface`, made with a null parent, has the
    /// panel `parent` as its parent. Place, stack and configure it again against that.
    pub(crate) fn adopt_layer_popup(&mut self, parent: SurfaceId, surface: SurfaceId) {
        let (window, depth, base_z) = self.popup_stacking(Some(parent));
        let Some(p) = self.popups.popups.get_mut(&surface) else {
            return;
        };
        p.parent = Some(parent);
        p.window = window;
        p.depth = depth;
        p.base_z = base_z;
        let scene_node = p.scene_node;
        let grabbed = p.grab.is_some();
        if let Some(n) = self.scene.get_mut(scene_node) {
            n.z_index = base_z + depth;
        }
        if let Some(rules) = self.clients.popup_rules(surface) {
            self.place_popup(surface, &rules);
        }
        self.clients.configure_popup(surface);
        if let Some(object) = self.clients.surfaces.object(surface).cloned() {
            self.update_surface_output(&object);
        }
        self.sync_popup_rects();
        if grabbed {
            self.refresh_keyboard_focus();
        }
    }

    fn popup_closed(&mut self, surface: SurfaceId) {
        if let Some(p) = self.popups.popups.remove(&surface) {
            self.scene.remove_node(p.scene_node);
            if let Some(object) = self.clients.surfaces.object(surface).map(Resource::id) {
                self.forget_content(&object);
            }
            if p.grab.is_some() {
                self.refresh_keyboard_focus();
            }
        }
    }

    /// An outside click dismisses the chain, and the popup gets the keyboard.
    fn popup_grabbed(&mut self, surface: SurfaceId) {
        if let Some(p) = self.popups.popups.get_mut(&surface) {
            self.popups.grabs += 1;
            p.grab = Some(self.popups.grabs);
            self.refresh_keyboard_focus();
        }
    }

    /// The surface that gets the keys when `root`, a window or a layer surface, has the keyboard:
    /// the popup of it that took a grab last, as in xdg-shell ("the top most grabbing popup will
    /// always have keyboard focus"), or itself.
    pub(crate) fn keys_go_to(&self, root: WlSurface) -> WlSurface {
        let id = self.clients.surfaces.id(&root);
        let grabs = self.popups.popups.iter().filter_map(|(surface, p)| {
            let ours = id.is_some() && self.popups.root_of(*surface) == id;
            let object = self.clients.surfaces.object(*surface);
            Some((p.grab.filter(|_| ours)?, object?))
        });
        let newest = grabs.max_by_key(|(grab, _)| *grab);
        newest.map(|(_, popup)| popup.clone()).unwrap_or(root)
    }

    /// What has the keyboard when the keys go to `surface`: for a popup what it hangs from.
    pub(crate) fn keys_owner(&self, surface: &WlSurface) -> WlSurface {
        let id = self.clients.surfaces.id(surface);
        let root = id.and_then(|id| self.popups.root_of(id));
        root.and_then(|root| self.clients.surfaces.object(root))
            .unwrap_or(surface)
            .clone()
    }

    /// Dismiss every popup that holds a grab, innermost first: an overlay of the shell (the
    /// overview) took the screen.
    pub(crate) fn dismiss_grabbed_popups(&mut self) {
        let mut grabbed: Vec<(i32, SurfaceId)> = self
            .popups
            .popups
            .iter_mut()
            .filter_map(|(surface, p)| p.grab.take().map(|_| (p.depth, *surface)))
            .collect();
        if grabbed.is_empty() {
            return;
        }
        grabbed.sort_by_key(|(d, _)| std::cmp::Reverse(*d));
        for (_, popup) in grabbed {
            self.clients.dismiss_popup(popup);
        }
        // Not when the client has destroyed them: it may take its time.
        self.refresh_keyboard_focus();
    }

    /// Dismiss every popup of the layer surface `layer`, innermost first: it is closed.
    pub(crate) fn dismiss_popups_of_layer(&mut self, layer: SurfaceId) {
        let mut chain: Vec<(i32, SurfaceId)> = self
            .popups
            .popups
            .iter()
            .filter(|(surface, _)| self.popups.root_of(**surface) == Some(layer))
            .map(|(surface, p)| (p.depth, *surface))
            .collect();
        chain.sort_by_key(|(d, _)| std::cmp::Reverse(*d));
        for (_, popup) in chain {
            self.clients.dismiss_popup(popup);
        }
    }

    /// The layer surface or window that the popup `surface` belongs to.
    pub(crate) fn root_of_popup(&self, surface: SurfaceId) -> Option<SurfaceId> {
        self.popups.root_of(surface)
    }

    /// Called on every press: one outside every popup dismisses those that hold a grab.
    pub(crate) fn dismiss_popups_on_outside_press(&mut self) {
        if !self.popups.popups.values().any(|p| p.grab.is_some()) {
            return;
        }
        let hit = poise_input::hit_test(&self.scene, self.pointer_pos);
        if hit.is_none_or(|h| !self.popups.popups.contains_key(&h.surface_id)) {
            self.dismiss_grabbed_popups();
        }
    }

    /// Recompute every popup node's rect and visibility from its parent (parents first), and the
    /// place of those that asked for it.
    pub(crate) fn sync_popup_rects(&mut self) {
        if self.popups.popups.is_empty() {
            return;
        }
        let mut order: Vec<(i32, SurfaceId)> = self
            .popups
            .popups
            .iter()
            .map(|(surface, p)| (p.depth, *surface))
            .collect();
        order.sort_by_key(|(d, _)| *d);
        let mut keys_free = false;

        for (_, surface) in order {
            if self.clients.surfaces.object(surface).is_none() {
                continue;
            }
            self.replace_reactive_popup(surface);
            let Some(p) = self.popups.popups.get(&surface) else {
                continue;
            };
            let scene_node = p.scene_node;
            let placed = p.parent.and_then(|parent| {
                let (origin, visible, world_transform, world_opacity, only_output) =
                    self.popup_parent_transform_info(parent)?;
                let parent_geo = self.window_geometry_offset(parent);
                let own_geo = self.window_geometry_offset(surface);
                let g = to_rect(self.clients.popup_place(surface)?);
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
            let size = self.scene.surfaces.get(surface).and_then(|s| {
                s.viewport_dst.or_else(|| {
                    s.live_buffer.map(|b| {
                        let sc = s.buffer_scale.max(1) as f32;
                        (b.width as f32 / sc, b.height as f32 / sc)
                    })
                })
            });
            if let Some(p) = self.popups.popups.get_mut(&surface) {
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
