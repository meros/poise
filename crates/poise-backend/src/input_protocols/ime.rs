//! Input methods, and the popups they show at the text cursor.

use poise_math::Rect;
use poise_scene::{SceneNodeId, SceneNodeKind};
use poise_types::SurfaceId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;

use crate::state::PoiseState;

/// Stacking layer for what an input method shows to choose from: above windows, `top`
/// layer surfaces (600), and `xdg_popup`s (700+), below `overlay` (800).
const CHOOSER_Z: i32 = 750;

/// A surface that shows what an input method has to choose from.
pub struct Chooser {
    pub scene_node: SceneNodeId,
    /// The surface with the text cursor that it was placed at last.
    on: Option<SurfaceId>,
}

impl Chooser {
    /// Without a text cursor it does not show.
    pub(crate) const fn is_at_a_cursor(&self) -> bool {
        self.on.is_some()
    }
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
    /// The node of a chooser, so that its subsurfaces can hang from it.
    #[must_use]
    pub(crate) fn chooser_scene_node_for(&self, surface: SurfaceId) -> Option<SceneNodeId> {
        Some(self.input_protocols.choosers.get(&surface)?.scene_node)
    }

    /// The surface with the text cursor that a chooser belongs to.
    pub(crate) fn chooser_parent(&self, surface: &WlSurface) -> Option<WlSurface> {
        let id = self.clients.surfaces.id(surface)?;
        let parent = self.input_protocols.choosers.get(&id)?.on?;
        self.clients.surfaces.object(parent).cloned()
    }

    pub(crate) fn chooser_opened(&mut self, surface: SurfaceId) {
        let Some(object) = self.clients.surfaces.object(surface).cloned() else {
            return;
        };
        self.ensure_surface_id(&object);
        let scene_node = self.scene.add_node(
            self.scene.root,
            SceneNodeKind::SurfaceInstance {
                surface,
                window: None,
                use_frozen_snapshot: false,
            },
            Rect::ZERO,
        );
        if let Some(node) = self.scene.get_mut(scene_node) {
            node.z_index = CHOOSER_Z;
            node.visible = false;
        }
        let new = Chooser {
            scene_node,
            on: None,
        };
        if let Some(old) = self.input_protocols.choosers.insert(surface, new) {
            self.scene.remove_node(old.scene_node);
        }
        self.place_choosers();
    }

    /// It shows nothing to choose from any more, or its surface is gone.
    pub(crate) fn chooser_closed(&mut self, surface: SurfaceId) {
        if let Some(chooser) = self.input_protocols.choosers.remove(&surface) {
            self.scene.remove_node(chooser.scene_node);
        }
    }

    /// Put each chooser at the text cursor. Without one they do not show.
    pub(crate) fn place_choosers(&mut self) {
        if self.input_protocols.choosers.is_empty() {
            return;
        }
        let cursor = self.clients.text_cursor();
        let on = cursor.map(|c| c.surface);
        let mut moved = Vec::new();
        for (surface, chooser) in &mut self.input_protocols.choosers {
            if std::mem::replace(&mut chooser.on, on) != on {
                moved.push(*surface);
            }
        }
        for surface in moved {
            // It may be on another screen now.
            if let Some(surface) = self.clients.surfaces.object(surface).cloned() {
                self.update_surface_output(&surface);
            }
        }
        let parent = cursor.and_then(|cursor| {
            let info = self.popup_parent_transform_info(cursor.surface)?;
            Some((cursor.place.unwrap_or(Rect::ZERO), info))
        });
        let all = self.input_protocols.choosers.iter();
        let all: Vec<_> = all.map(|(s, c)| (*s, c.scene_node)).collect();
        for (surface, node) in all {
            let placed = parent.and_then(|(cursor, info)| {
                let size = self.chooser_size(surface)?;
                let (origin, shows, transform, alpha, only_output) = info;
                let at = Rect::new(origin.x + cursor.x, origin.y + cursor.y, cursor.w, cursor.h);
                let output = self
                    .output_at(at.origin())
                    .or_else(|| self.output_at(origin))
                    .and_then(|id| self.output_rect_for(id))
                    .unwrap_or_else(|| self.output_rect());
                let shows = shows && alpha > 0.001;
                let place = place_ime_popup(at, size, output);
                Some((place, shows, transform, alpha, only_output))
            });
            let unchanged = self.scene.get(node).is_some_and(|node| match placed {
                Some((place, visible, transform, alpha, only_output)) => {
                    node.local_rect.approx_eq(place, 1e-4)
                        && node.visible == visible
                        && node.transform.approx_eq(transform, 1e-5)
                        && (node.opacity - alpha).abs() <= 1e-5
                        && node.only_output == only_output
                }
                None => !node.visible,
            });
            if !unchanged && let Some(node) = self.scene.get_mut(node) {
                if let Some((place, visible, transform, alpha, only_output)) = placed {
                    node.local_rect = place;
                    node.visible = visible;
                    node.transform = transform;
                    node.opacity = alpha;
                    node.only_output = only_output;
                } else {
                    node.visible = false;
                }
            }
        }
    }

    /// `None`: it has drawn nothing.
    fn chooser_size(&self, surface: SurfaceId) -> Option<(f32, f32)> {
        let surface = self.scene.surfaces.get(surface)?;
        let drawn = surface.live_buffer.map(|b| {
            let scale = surface.buffer_scale.max(1) as f32;
            (b.width as f32 / scale, b.height as f32 / scale)
        });
        let size = surface.viewport_dst.or(drawn);
        size.filter(|(w, h)| *w > 0.0 && *h > 0.0)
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
