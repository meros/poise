//! The icon of a client drag (`wl_data_device.start_drag`): a file, a tab, a text selection.
//!
//! The icon belongs to the engine, like the cursor and popups, not to the window manager or the
//! look, so it is one scene node outside the reconciler. It sits under the pointer, above every
//! window, layer and popup, and below the cursor (which is drawn after the scene, or on its own
//! plane). Being an ordinary `SurfaceInstance` in the scene gives the rest for free: direct
//! scanout turns off while it covers a fullscreen window, screencopy shows it (as in sway, where
//! drag icons are part of the scene), and it gets frame callbacks while it is visible.
//!
//! As in wlroots, the icon's top-left corner is the pointer plus the sum of the offsets the client
//! gave since the drag began (`wl_surface.attach` x/y or `wl_surface.offset`). Its input region is
//! empty, so the surface under the pointer is the drop target and never the icon itself.

use poise_math::{Point, Rect};
use poise_scene::{InputRegion, SceneNodeId, SceneNodeKind};
use poise_types::SurfaceId;
use serde_json::{Value, json};
use smithay::reexports::wayland_server::backend::ObjectId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, Resource};
use smithay::wayland::compositor::{SurfaceAttributes, with_states};
use tracing::debug;

use crate::state::PoiseState;

/// Above windows (< 500), Top and Overlay layers (600, 800 and up) and popups (700, 750); below
/// lock surfaces (10 000).
const DND_ICON_Z: i32 = 5_000;

/// The icon of the drag in progress.
#[derive(Debug)]
pub struct DndIcon {
    surface: WlSurface,
    surface_id: SurfaceId,
    scene_node: SceneNodeId,
    /// Sum of the client's buffer offsets since the drag began, in logical pixels.
    offset: Point,
}

impl DndIcon {
    /// Its surface, and the client that drags.
    pub(crate) fn owner(&self) -> Option<(SurfaceId, Client)> {
        Some((self.surface_id, self.surface.client()?))
    }
}

impl PoiseState {
    /// A client started a drag with `icon`: show it under the pointer.
    pub(crate) fn start_dnd_icon(&mut self, icon: WlSurface) {
        self.end_dnd_icon();
        if !icon.is_alive() {
            return;
        }
        if let Some(out) = self
            .focused_output()
            .or(self.primary_output_id)
            .and_then(|id| self.outputs.get(&id))
        {
            let scale = f64::from(self.output_scale(out.id));
            out.smithay_output.enter(&icon);
            self.set_surface_preferred_scale(&icon, scale);
        }
        // Offsets given before the drag began do not count.
        with_states(&icon, |states| {
            states
                .cached_state
                .get::<SurfaceAttributes>()
                .current()
                .buffer_delta
                .take();
        });
        let surface_id = self.ensure_surface_id(&icon);
        self.scene
            .surfaces
            .set_input_region(surface_id, InputRegion::Ops(Vec::new()));
        let scene_node = self.scene.add_node(
            self.scene.root,
            SceneNodeKind::SurfaceInstance {
                surface: surface_id,
                window: None,
                use_frozen_snapshot: false,
            },
            Rect::ZERO,
        );
        if let Some(n) = self.scene.get_mut(scene_node) {
            n.z_index = DND_ICON_Z;
            n.visible = false;
        }
        debug!(surface = ?icon.id(), "drag icon shown");
        self.dnd_icon = Some(DndIcon {
            surface: icon,
            surface_id,
            scene_node,
            offset: Point::ZERO,
        });
        self.sync_dnd_icon();
    }

    /// The drag ended (dropped or cancelled), or its icon surface is gone: remove the icon.
    pub(crate) fn end_dnd_icon(&mut self) {
        let Some(icon) = self.dnd_icon.take() else {
            return;
        };
        if let Some(node) = self.scene.get(icon.scene_node)
            && node.visible
        {
            self.scene.damage.add_rect(node.local_rect);
        }
        self.scene.remove_node(icon.scene_node);
        debug!(surface = ?icon.surface.id(), "drag icon removed");
    }

    /// Hook for `wl_surface.destroy` and client death.
    pub(crate) fn forget_dnd_icon_surface(&mut self, key: &ObjectId) {
        if self.is_dnd_icon(key) {
            self.end_dnd_icon();
        }
    }

    /// Whether `key` is the icon of the drag in progress.
    pub(crate) fn is_dnd_icon(&self, key: &ObjectId) -> bool {
        self.dnd_icon
            .as_ref()
            .is_some_and(|i| i.surface.id() == *key)
    }

    /// Whether `key` is the drag icon and drawn: its frame callbacks then follow the scene. An
    /// icon without a buffer yet is left to the callbacks for bare surfaces.
    pub(crate) fn is_drawn_dnd_icon(&self, key: &ObjectId) -> bool {
        self.dnd_icon.as_ref().is_some_and(|i| {
            i.surface.id() == *key && self.scene.get(i.scene_node).is_some_and(|n| n.visible)
        })
    }

    /// Hook for `wl_surface.commit`, after the surface's attributes reached the scene: add the
    /// commit's buffer offset and place the icon again.
    pub(crate) fn dnd_icon_committed(&mut self, surface: &WlSurface) {
        let Some(icon) = self.dnd_icon.as_mut() else {
            return;
        };
        if icon.surface != *surface {
            return;
        }
        let delta = with_states(surface, |states| {
            states
                .cached_state
                .get::<SurfaceAttributes>()
                .current()
                .buffer_delta
                .take()
        });
        if let Some(d) = delta {
            icon.offset = Point::new(icon.offset.x + d.x as f32, icon.offset.y + d.y as f32);
        }
        let sid = icon.surface_id;
        // A commit sets the input region from the client's state: keep the icon out of hit tests.
        self.scene
            .surfaces
            .set_input_region(sid, InputRegion::Ops(Vec::new()));
        self.sync_dnd_icon();
    }

    /// Where something `offset` from the pointer at `pointer` is drawn: the same whole number of
    /// output pixels from the drawn cursor wherever the pointer goes (as `WmState::held_at` with
    /// no scale kept).
    fn held_at_whole_pixels(&self, pointer: Point, offset: Point) -> Point {
        use poise_math::whole_pixel;
        let Some((_, o)) = self.world.outputs().find(|(_, o)| o.rect.contains(pointer)) else {
            return Point::new(pointer.x + offset.x, pointer.y + offset.y);
        };
        let scale = o.scale;
        Point::new(
            o.rect.x
                + whole_pixel((pointer.x - o.rect.x) * scale) / scale
                + whole_pixel(offset.x * scale) / scale,
            o.rect.y
                + whole_pixel((pointer.y - o.rect.y) * scale) / scale
                + whole_pixel(offset.y * scale) / scale,
        )
    }

    /// Place the icon at the pointer. Call after the pointer moved or the icon committed.
    pub(crate) fn sync_dnd_icon(&mut self) {
        let Some(icon) = self.dnd_icon.as_ref() else {
            return;
        };
        if !icon.surface.is_alive() {
            self.end_dnd_icon();
            return;
        }
        let scene_node = icon.scene_node;
        let origin = self.held_at_whole_pixels(self.pointer_pos, icon.offset);
        let size = self.scene.surfaces.get(icon.surface_id).and_then(|s| {
            s.viewport_dst.or_else(|| {
                s.live_buffer.map(|b| {
                    let sc = s.buffer_scale.max(1) as f32;
                    (b.width as f32 / sc, b.height as f32 / sc)
                })
            })
        });
        let placed = size
            .filter(|&(w, h)| w > 0.0 && h > 0.0)
            .map(|(w, h)| Rect::new(origin.x, origin.y, w, h));
        let Some(node) = self.scene.get_mut(scene_node) else {
            return;
        };
        let before = node.visible.then_some(node.local_rect);
        match placed {
            Some(rect) => {
                if before.is_some_and(|b| b.approx_eq(rect, 1e-4)) {
                    return;
                }
                node.local_rect = rect;
                node.visible = true;
            }
            None => {
                if before.is_none() {
                    return;
                }
                node.visible = false;
            }
        }
        // The node moved without a scene sync: say where the screen changed, so the outputs
        // under the old and the new place redraw.
        if let Some(b) = before {
            self.scene.damage.add_rect(b);
        }
        if let Some(r) = placed {
            self.scene.damage.add_rect(r);
        }
    }

    /// The icon for `poise_inspect_v2`: its surface and where it is drawn, or `null`.
    pub(crate) fn dnd_icon_json(&self) -> Value {
        let Some(icon) = self.dnd_icon.as_ref() else {
            return Value::Null;
        };
        let node = self.scene.get(icon.scene_node);
        json!({
            "surface_id": icon.surface_id.0,
            "visible": node.is_some_and(|n| n.visible),
            "rect": node.filter(|n| n.visible).map(|n| json!({
                "x": n.local_rect.x,
                "y": n.local_rect.y,
                "width": n.local_rect.w,
                "height": n.local_rect.h,
            })),
            "offset": [icon.offset.x, icon.offset.y],
        })
    }
}
