//! Layer surfaces: bars, launchers, wallpapers and notifications.

use std::collections::HashMap;

use poise_math::Rect;
use poise_scene::{SceneNodeId, SceneNodeKind};
use poise_types::{
    LayerKeyboardInteractivity, LayerPlane, LayerSpec, OutputId, SurfaceId, arrange_layers,
};
use poise_wayland::{LayerEvent, LayerWish};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_popup::XdgPopup;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::backend::ObjectId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;

use super::PoiseState;

/// Layer-shell surface tracking for posture glass overlays, bars, and OSDs.
pub struct TrackedLayerSurface {
    pub id: u64,
    pub surface: WlSurface,
    pub surface_id: SurfaceId,
    pub scene_node: SceneNodeId,
    pub output_id: Option<OutputId>,
    pub namespace: String,
    pub layer: LayerPlane,
    pub rect: Rect,
    pub keyboard_interactivity: LayerKeyboardInteractivity,
    /// Its height in the scene, but below something fullscreen that comes or goes.
    pub z_index: i32,
    pub mapped: bool,
}

impl PoiseState {
    /// Recompute all `zwlr-layer-shell-v1` geometries, exclusive zones, and `WmState::usable_area`
    /// per output using the WM's deterministic `arrange_layers` solver.
    pub fn arrange_layer_surfaces(&mut self) {
        let mut output_ids: Vec<OutputId> = self.outputs.keys().copied().collect();
        output_ids.sort_by_key(|o| o.0);
        if output_ids.is_empty() {
            return;
        }
        let fallback_output = self.primary_output_id.unwrap_or(output_ids[0]);

        let mut usable_changed = Vec::new();
        for output_id in output_ids {
            let Some(out_rect) = self.output_rect_for(output_id) else {
                continue;
            };

            let mut entries: Vec<(ObjectId, u64)> = self
                .layer_surfaces
                .iter()
                .filter(|(_, v)| v.output_id.unwrap_or(fallback_output) == output_id)
                .map(|(k, v)| (k.clone(), v.id))
                .collect();
            entries.sort_by_key(|&(_, id)| id);

            let mut specs = Vec::with_capacity(entries.len());
            let mut key_by_id: HashMap<u64, ObjectId> = HashMap::new();
            let mut cfg_by_id: HashMap<u64, LayerWish> = HashMap::new();

            for (key, id) in &entries {
                let Some(tracked) = self.layer_surfaces.get(key) else {
                    continue;
                };
                let wish = self.clients.layer_wish(tracked.surface_id);
                let cfg = wish.unwrap_or_default();

                // Fallback desired size from surface viewport/buffer if client left desired size 0
                // on a non-stretched axis (common with GTK4 layer-shell widgets).
                let mut des_w = cfg.size.0 as f32;
                let mut des_h = cfg.size.1 as f32;
                if let Some(src) = self.scene.surfaces.get(tracked.surface_id) {
                    let fallback_size = src.viewport_dst.or_else(|| {
                        src.live_buffer.map(|b| {
                            let sc = src.buffer_scale.max(1) as f32;
                            (b.width as f32 / sc, b.height as f32 / sc)
                        })
                    });
                    if let Some((bw, bh)) = fallback_size {
                        if des_w <= 0.0 && !cfg.anchor.anchored_horizontally() {
                            des_w = bw;
                        }
                        if des_h <= 0.0 && !cfg.anchor.anchored_vertically() {
                            des_h = bh;
                        }
                    }
                }

                key_by_id.insert(*id, key.clone());
                cfg_by_id.insert(*id, cfg);
                specs.push(LayerSpec {
                    id: *id,
                    layer: cfg.layer,
                    anchor: cfg.anchor,
                    margins: cfg.margins,
                    desired_size: (des_w, des_h),
                    exclusive_zone: cfg.exclusive_zone,
                    keyboard_interactivity: cfg.keyboard_interactivity,
                });
            }

            let arranged = arrange_layers(out_rect, &specs);

            for (order_idx, (id, rect)) in arranged.rects.iter().enumerate() {
                let Some(key) = key_by_id.get(id) else {
                    continue;
                };
                let Some(cfg) = cfg_by_id.get(id).copied() else {
                    continue;
                };
                if let Some(tracked) = self.layer_surfaces.get_mut(key) {
                    tracked.rect = *rect;
                    tracked.layer = cfg.layer;
                    tracked.keyboard_interactivity = cfg.keyboard_interactivity;

                    tracked.z_index = cfg.layer.base_z_index() + (order_idx as i32);

                    let mut damage_pair = None;
                    if let Some(node) = self.scene.get_mut(tracked.scene_node) {
                        if !node.local_rect.approx_eq(*rect, 0.25) {
                            damage_pair = Some((node.local_rect, *rect));
                            node.local_rect = *rect;
                        }
                    }
                    if let Some((old_r, new_r)) = damage_pair {
                        self.scene.damage.add_rect(old_r);
                        self.scene.damage.add_rect(new_r);
                    }

                    let (_, _, w, h) = rect.to_i32_rounded();
                    let size = (w.max(1) as u32, h.max(1) as u32);
                    self.clients.resize_layer(tracked.surface_id, size);
                }
            }

            let usable = arranged.usable_area;
            if self
                .world
                .output(output_id)
                .is_some_and(|o| o.usable != usable)
            {
                self.world.update_output(output_id, |o| o.usable = usable);
                usable_changed.push(output_id);
            }
        }

        for output in usable_changed {
            self.deliver(&poise_shell::Event::OutputChanged { output });
        }

        self.refresh_keyboard_focus();
    }

    /// `output` is gone, and its layer surfaces with it, as in sway: their clients hear `closed`
    /// and make new ones where they want them. The caller arranges the layers again.
    pub(super) fn close_layer_surfaces_of(&mut self, output: OutputId) {
        let mut gone: Vec<(u64, ObjectId)> = self
            .layer_surfaces
            .iter()
            .filter(|(_, l)| l.output_id == Some(output))
            .map(|(key, l)| (l.id, key.clone()))
            .collect();
        gone.sort_by_key(|&(id, _)| id);
        for (_, key) in gone {
            self.dismiss_popups_of_layer(&key);
            if let Some(layer) = self.take_layer_surface(&key) {
                self.clients.close_layer(layer.surface_id);
            }
        }
    }

    /// Put the layer surfaces that were made while there was no screen on `output`, the first one.
    pub(super) fn place_waiting_layer_surfaces(&mut self, output: OutputId) {
        let Some(screen) = self.outputs.get(&output) else {
            return;
        };
        let scale = f64::from(screen.info.scale);
        for layer in self.layer_surfaces.values_mut() {
            if layer.output_id.is_none() {
                layer.output_id = Some(output);
                self.clients.show_on(layer.surface_id, &[output]);
                self.clients.set_scale(layer.surface_id, scale);
            }
        }
    }

    /// Forget a layer surface: its place in the scene, the keyboard focus, its content.
    fn take_layer_surface(&mut self, key: &ObjectId) -> Option<TrackedLayerSurface> {
        let entry = self.layer_surfaces.remove(key)?;
        if self.focused_layer_surface.as_ref() == Some(key) {
            self.focused_layer_surface = None;
        }
        self.scene.remove_node(entry.scene_node);
        self.deliver(&poise_shell::Event::LayerClosed {
            id: entry.id,
            namespace: entry.namespace.clone(),
        });
        self.forget_content(key);
        Some(entry)
    }

    /// The output where something fullscreen can take the place of `layer`, as a bar: it is
    /// hidden instead of covered, because it would show through translucent windows and the gaps
    /// of a fullscreen group. `None` for what asks for the keyboard (a launcher), which stays.
    fn output_of_panel(&self, layer: &TrackedLayerSurface) -> Option<OutputId> {
        if !matches!(layer.layer, LayerPlane::Bottom | LayerPlane::Top)
            || (layer.layer == LayerPlane::Top
                && layer.keyboard_interactivity == LayerKeyboardInteractivity::Exclusive)
        {
            return None;
        }
        layer.output_id.or(self.primary_output_id)
    }

    /// Whether something fullscreen takes the place of `layer`, or is on its way there: it takes
    /// no input. Everything stays while a workspace switcher shows the workspace smaller.
    pub(super) fn is_layer_under_fullscreen(&self, layer: &TrackedLayerSurface) -> bool {
        self.output_of_panel(layer).is_some_and(|output| {
            let under = self.plan.panels_under.get(&output);
            self.plan.hidden_panels.contains(&output) || under.is_some_and(|u| !u.live)
        })
    }

    /// Hide the panels that something fullscreen covers, and draw them below it while it comes
    /// and goes.
    pub(super) fn sync_panels(&mut self) {
        let wanted: Vec<(SceneNodeId, bool, i32, f32)> = self
            .layer_surfaces
            .values()
            .map(|l| {
                let output = self.output_of_panel(l);
                let hidden = output.is_some_and(|o| self.plan.hidden_panels.contains(&o));
                let under = output.and_then(|o| self.plan.panels_under.get(&o));
                let z = under.map_or(l.z_index, |u| l.z_index.min(u.z));
                let opacity = under.map_or(1.0, |u| u.opacity);
                (l.scene_node, !hidden, z, opacity)
            })
            .collect();
        for (id, visible, z, opacity) in wanted {
            let same = |n: &poise_scene::SceneNode| {
                n.visible == visible && n.z_index == z && n.opacity == opacity
            };
            if self.scene.get(id).is_some_and(|n| !same(n))
                && let Some(node) = self.scene.get_mut(id)
            {
                node.visible = visible;
                node.z_index = z;
                node.opacity = opacity;
            }
        }
    }

    /// Handle OnDemand layer surface keyboard focus on click (and release focus when clicking
    /// outside of any layer surface). A click on its popup is one on the layer surface.
    pub(super) fn layer_focus_on_press(&mut self) {
        let hit_layer_key = poise_input::hit_test(&self.scene, self.pointer_pos).and_then(|hit| {
            if let Some(root) = self.root_of_popup_drawn_as(hit.surface_id) {
                return Some(root.id()).filter(|key| self.layer_surfaces.contains_key(key));
            }
            self.layer_surfaces.iter().find_map(|(key, l)| {
                let is_direct = l.surface_id == hit.surface_id;
                let is_child = self
                    .subsurfaces
                    .get(&hit.surface_id)
                    .is_some_and(|sub| sub.parent_surface == l.surface_id);
                (is_direct || is_child).then(|| key.clone())
            })
        });
        if let Some(layer_key) = hit_layer_key {
            if let Some(layer) = self.layer_surfaces.get(&layer_key)
                && matches!(
                    layer.keyboard_interactivity,
                    LayerKeyboardInteractivity::OnDemand | LayerKeyboardInteractivity::Exclusive
                )
            {
                self.focused_layer_surface = Some(layer_key);
                self.refresh_keyboard_focus();
            }
        } else if self.focused_layer_surface.take().is_some() {
            self.refresh_keyboard_focus();
        }
    }
}

impl PoiseState {
    pub(crate) fn layer_event(&mut self, event: LayerEvent) {
        match event {
            LayerEvent::Opened {
                surface,
                screen,
                layer,
                namespace,
            } => self.layer_opened(surface, screen, layer, namespace),
            LayerEvent::Popup { parent, popup } => self.layer_popup(parent, &popup),
            LayerEvent::Closed { surface } => self.layer_closed(surface),
        }
    }

    /// An app made a panel on `screen`, or where it suits.
    fn layer_opened(
        &mut self,
        surface: SurfaceId,
        screen: Option<OutputId>,
        layer: LayerPlane,
        namespace: String,
    ) {
        let Some(wl_surface) = self.clients.surfaces.object(surface).cloned() else {
            return;
        };
        let output_id = screen.or(self.focused_output()).or(self.primary_output_id);
        self.show_on(&wl_surface, output_id);

        let sid = self.ensure_surface_id(&wl_surface);
        self.scene
            .surfaces
            .set_layer_namespace(sid, Some(namespace.clone()));

        let out_rect = output_id
            .and_then(|id| self.output_rect_for(id))
            .unwrap_or_else(|| self.output_rect());
        let scale =
            output_id.map_or_else(|| self.focused_output_scale(), |id| self.output_scale(id));
        self.set_surface_preferred_scale(&wl_surface, f64::from(scale));

        let scene_node = self.scene.add_node(
            self.scene.root,
            SceneNodeKind::LayerSurface {
                surface: sid,
                namespace: namespace.clone(),
            },
            out_rect,
        );
        if let Some(n) = self.scene.get_mut(scene_node) {
            n.z_index = layer.base_z_index();
        }

        let id = self.next_layer_id;
        self.next_layer_id += 1;

        let layer_ns = namespace.clone();
        self.layer_surfaces.insert(
            wl_surface.id(),
            TrackedLayerSurface {
                id,
                surface: wl_surface,
                surface_id: sid,
                scene_node,
                output_id,
                namespace,
                layer,
                rect: out_rect,
                keyboard_interactivity: LayerKeyboardInteractivity::None,
                z_index: layer.base_z_index(),
                mapped: false,
            },
        );
        self.deliver(&poise_shell::Event::LayerOpened {
            id,
            namespace: layer_ns,
            layer: format!("{layer:?}").to_ascii_lowercase(),
        });
        self.sync_scene(0.0);
    }

    /// The app gave a popup to one of its panels.
    fn layer_popup(&mut self, parent: SurfaceId, popup: &XdgPopup) {
        if let Some(parent) = self.clients.surfaces.object(parent).cloned()
            && let Some(popup) = self.xdg_shell_state.get_popup(popup)
        {
            self.adopt_layer_popup(parent, &popup);
        }
    }

    fn layer_closed(&mut self, surface: SurfaceId) {
        // The surface itself may be gone.
        let mut all = self.layer_surfaces.iter();
        let found = all.find(|(_, l)| l.surface_id == surface);
        let Some(key) = found.map(|(key, _)| key.clone()) else {
            // It went with its screen.
            return;
        };
        self.take_layer_surface(&key);
        self.arrange_layer_surfaces();
        self.sync_scene(0.0);
    }
}
