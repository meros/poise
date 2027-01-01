//! Input methods, and the popups they show at the text cursor.

use poise_math::{Point, Rect};
use poise_scene::{SceneNodeId, SceneNodeKind};
use poise_types::SurfaceId;
use smithay::reexports::wayland_server::backend::ObjectId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Rectangle};
use smithay::wayland::input_method::{InputMethodHandler, PopupSurface};
use tracing::debug;
use wayland_server::Resource;

use crate::state::PoiseState;

/// Stacking layer for `zwp_input_popup_surface_v2` IME candidate popups: above windows, `top`
/// layer surfaces (600), and `xdg_popup`s (700+), below `overlay` (800).
const IME_POPUP_Z: i32 = 750;

/// One tracked `zwp_input_popup_surface_v2` IME candidate popup with its scene node.
pub struct TrackedImePopup {
    pub surface: PopupSurface,
    pub surface_id: SurfaceId,
    pub scene_node: SceneNodeId,
}

/// Place an IME candidate popup of size `(pw, ph)` relative to `cursor` (in global logical
/// coordinates) within `output`.
///
/// Prefers directly below `cursor` left-aligned; flips above `cursor` if the bottom edge would
/// overflow `output` and above fits; clamps horizontally and vertically to stay inside `output`.
#[must_use]
pub fn place_ime_popup(cursor: Rect, popup_size: (f32, f32), output: Rect) -> Rect {
    let (pw, ph) = (popup_size.0.max(0.0), popup_size.1.max(0.0));
    let mut x = cursor.x;
    let mut y = cursor.bottom();

    if y + ph > output.bottom() {
        let above_y = cursor.y - ph;
        if above_y >= output.y {
            y = above_y;
        } else {
            y = (output.bottom() - ph).max(output.y);
        }
    }
    if y < output.y {
        y = output.y;
    }

    if x + pw > output.right() {
        x = (output.right() - pw).max(output.x);
    }
    if x < output.x {
        x = output.x;
    }

    Rect::new(x, y, pw, ph)
}

impl PoiseState {
    /// Scene node of a tracked IME popup surface (so its subsurfaces can attach to it).
    #[must_use]
    pub(crate) fn ime_popup_scene_node_for(&self, surface: &ObjectId) -> Option<SceneNodeId> {
        self.input_protocols
            .ime_popups
            .get(surface)
            .map(|p| p.scene_node)
    }

    /// The surface with the text cursor that a tracked IME popup belongs to.
    pub(crate) fn ime_popup_parent_of(&self, surface: &ObjectId) -> Option<WlSurface> {
        let popup = self.input_protocols.ime_popups.get(surface)?;
        popup.surface.get_parent().map(|p| p.surface.clone())
    }

    /// Drop any tracked IME popup whose underlying `wl_surface` was destroyed (client disconnect
    /// or explicit `wl_surface.destroy`).
    pub(crate) fn forget_ime_popup_surface(&mut self, surface: &WlSurface) {
        let key = surface.id();
        if let Some(tracked) = self.input_protocols.ime_popups.remove(&key) {
            if let Some(node) = self.scene.get(tracked.scene_node)
                && node.visible
            {
                self.scene.damage.add_rect(node.local_rect);
            }
            self.scene.remove_node(tracked.scene_node);
            self.forget_content(&key);
        }
    }

    /// Recompute every tracked `zwp_input_popup_surface_v2` node's rect and visibility from its
    /// parent surface and cursor rectangle, and prune any dead popups.
    pub(crate) fn sync_ime_popup_rects(&mut self) {
        if self.input_protocols.ime_popups.is_empty() {
            return;
        }
        let keys: Vec<ObjectId> = self.input_protocols.ime_popups.keys().cloned().collect();
        let mut dead: Vec<ObjectId> = Vec::new();

        for key in keys {
            let Some(tracked) = self.input_protocols.ime_popups.get(&key) else {
                continue;
            };
            if !tracked.surface.alive() {
                dead.push(key);
                continue;
            }
            let scene_node = tracked.scene_node;
            let sid = tracked.surface_id;
            let popup = tracked.surface.clone();

            let parent_info = popup.get_parent().map(|parent| {
                self.popup_parent_transform_info(&parent.surface)
                    .unwrap_or_else(|| {
                        let loc = parent.location;
                        (
                            Point::new(loc.loc.x as f32, loc.loc.y as f32),
                            true,
                            poise_math::Mat4::IDENTITY,
                            1.0,
                            None,
                        )
                    })
            });

            let size = self.scene.surfaces.get(sid).and_then(|s| {
                s.viewport_dst.or_else(|| {
                    s.live_buffer.map(|b| {
                        let sc = s.buffer_scale.max(1) as f32;
                        (b.width as f32 / sc, b.height as f32 / sc)
                    })
                })
            });

            let placement = match (parent_info, size) {
                (
                    Some((parent_origin, parent_visible, transform, alpha, only_output)),
                    Some((w, h)),
                ) if w > 0.0 && h > 0.0 => {
                    let cr = popup.text_input_rectangle();
                    let cursor = Rect::new(
                        parent_origin.x + cr.loc.x as f32,
                        parent_origin.y + cr.loc.y as f32,
                        cr.size.w.max(0) as f32,
                        cr.size.h.max(0) as f32,
                    );
                    let output = self
                        .output_at(cursor.origin())
                        .or_else(|| self.output_at(parent_origin))
                        .and_then(|id| self.output_rect_for(id))
                        .unwrap_or_else(|| self.output_rect());
                    let placed = place_ime_popup(cursor, (w, h), output);
                    popup.set_location(
                        (
                            (placed.x - parent_origin.x).round() as i32,
                            (placed.y - parent_origin.y).round() as i32,
                        )
                            .into(),
                    );
                    Some((
                        placed,
                        parent_visible && alpha > 0.001,
                        transform,
                        alpha,
                        only_output,
                    ))
                }
                _ => None,
            };

            let unchanged = self
                .scene
                .get(scene_node)
                .is_some_and(|node| match placement {
                    Some((placed, visible, transform, alpha, only_output)) => {
                        node.local_rect.approx_eq(placed, 1e-4)
                            && node.visible == visible
                            && node.transform.approx_eq(transform, 1e-5)
                            && (node.opacity - alpha).abs() <= 1e-5
                            && node.only_output == only_output
                    }
                    None => !node.visible,
                });
            if !unchanged && let Some(node) = self.scene.get_mut(scene_node) {
                if let Some((placed, visible, transform, alpha, only_output)) = placement {
                    node.local_rect = placed;
                    node.visible = visible;
                    node.transform = transform;
                    node.opacity = alpha;
                    node.only_output = only_output;
                } else {
                    node.visible = false;
                }
            }
        }

        for key in dead {
            if let Some(tracked) = self.input_protocols.ime_popups.remove(&key) {
                if let Some(node) = self.scene.get(tracked.scene_node)
                    && node.visible
                {
                    self.scene.damage.add_rect(node.local_rect);
                }
                self.scene.remove_node(tracked.scene_node);
                self.forget_content(&key);
            }
        }
    }
}

impl InputMethodHandler for PoiseState {
    fn new_popup(&mut self, surface: PopupSurface) {
        debug!("input-method popup created");
        let wl_surface = surface.wl_surface().clone();
        let key = wl_surface.id();

        // Remove any previous scene node if Smithay re-activates the same popup on a new parent.
        if let Some(prev) = self.input_protocols.ime_popups.remove(&key) {
            self.scene.remove_node(prev.scene_node);
        }

        let sid = self.ensure_surface_id(&wl_surface);
        let scene_node = self.scene.add_node(
            self.scene.root,
            SceneNodeKind::SurfaceInstance {
                surface: sid,
                window: None,
                use_frozen_snapshot: false,
            },
            Rect::ZERO,
        );
        if let Some(n) = self.scene.get_mut(scene_node) {
            n.z_index = IME_POPUP_Z;
            n.visible = false;
        }

        self.input_protocols.ime_popups.insert(
            key,
            TrackedImePopup {
                surface,
                surface_id: sid,
                scene_node,
            },
        );
        self.update_surface_output(&wl_surface);
        self.sync_ime_popup_rects();
    }

    fn dismiss_popup(&mut self, surface: PopupSurface) {
        let key = surface.wl_surface().id();
        if let Some(tracked) = self.input_protocols.ime_popups.remove(&key) {
            if let Some(node) = self.scene.get(tracked.scene_node)
                && node.visible
            {
                self.scene.damage.add_rect(node.local_rect);
            }
            self.scene.remove_node(tracked.scene_node);
            // Keep the uploaded surface buffer alive if the popup is merely being moved across
            // focused surfaces; free it when the surface is actually dead.
            if !surface.alive() {
                self.forget_surface(&key);
            }
        }
    }

    fn popup_repositioned(&mut self, surface: PopupSurface) {
        let key = surface.wl_surface().id();
        if let Some(tracked) = self.input_protocols.ime_popups.get_mut(&key) {
            tracked.surface = surface;
        }
        self.sync_ime_popup_rects();
    }

    fn parent_geometry(&self, parent: &WlSurface) -> Rectangle<i32, Logical> {
        let rect = if let Some((origin, ..)) = self.popup_parent_transform_info(parent) {
            let size = self
                .surface_to_window
                .get(&parent.id())
                .and_then(|w| self.window_plan(*w))
                .map(|p| (p.frame.w, p.frame.h))
                .or_else(|| {
                    self.layer_surfaces
                        .get(&parent.id())
                        .map(|l| (l.rect.w, l.rect.h))
                })
                .unwrap_or((0.0, 0.0));
            Rect::new(origin.x, origin.y, size.0, size.1)
        } else {
            self.surface_to_window
                .get(&parent.id())
                .and_then(|w| self.window_plan(*w))
                .map(|p| p.frame)
                .unwrap_or_default()
        };
        let (x, y, w, h) = rect.to_i32_rounded();
        Rectangle::new((x, y).into(), (w, h).into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ime_popup_places_below_flips_above_and_clamps_to_output() {
        let out = Rect::new(0.0, 0.0, 1280.0, 720.0);

        // Normal middle position: directly below cursor, left-aligned.
        let placed = place_ime_popup(Rect::new(100.0, 80.0, 2.0, 20.0), (200.0, 120.0), out);
        assert_eq!(placed, Rect::new(100.0, 100.0, 200.0, 120.0));

        // Near bottom-right edge: flips above cursor and clamps horizontally inside output.
        let flipped = place_ime_popup(Rect::new(1180.0, 660.0, 2.0, 20.0), (200.0, 120.0), out);
        assert_eq!(flipped, Rect::new(1080.0, 540.0, 200.0, 120.0));

        // Cursor near top-left with oversized popup clamps inside output origin.
        let clamped = place_ime_popup(Rect::new(-10.0, 10.0, 2.0, 20.0), (200.0, 800.0), out);
        assert_eq!(clamped, Rect::new(0.0, 0.0, 200.0, 800.0));
    }
}
