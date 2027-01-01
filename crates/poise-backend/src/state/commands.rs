//! The engine's own commands (`poise_*` and what the shell passes on).

use std::collections::HashMap;
use std::path::PathBuf;

use poise_math::{ColorDescription, Point};
use poise_types::{OutputId, WindowId};
use serde_json::json;
use smithay::reexports::wayland_server::Resource;

use super::PoiseState;

impl PoiseState {
    /// The engine's own diagnostic and test commands that the shell's IPC hands over
    /// (`poise_click`, `poise_screenshot`, `poise_inspect_layers`, `poise_inspect_glass`,
    /// `poise_inspect_v2`, `poise_set_scale`, ...): the reply, or `None` for any other command.
    pub fn handle_engine_command(&mut self, cmd_str: &str) -> Option<String> {
        let trimmed = cmd_str.trim();
        if trimmed == "poise_xwayland" {
            return Some(self.xwayland_ipc_status());
        }
        if let Some(reply) = self.handle_input_ipc_command(trimmed) {
            return Some(reply);
        }
        if let Some(rest) = trimmed.strip_prefix("lock_fade") {
            return Some(self.lock_fade_command(rest));
        }
        if let Some(rest) = trimmed.strip_prefix("poise_click ") {
            let nums: Vec<f32> = rest
                .split_whitespace()
                .filter_map(|t| t.parse::<f32>().ok())
                .collect();
            if nums.len() == 2 {
                let pos = Point::new(nums[0], nums[1]);
                let t = self.now_ms() as u32;
                self.forward_pointer_motion(pos, t);
                self.forward_pointer_button(0x110, true, t);
                self.forward_pointer_button(0x110, false, t);
                let focused_layer_ns = self
                    .focused_layer_surface
                    .as_ref()
                    .and_then(|k| self.layer_surfaces.get(k))
                    .map(|l| l.namespace.clone());
                let reply = json!([{
                    "success": true,
                    "focused_window": self.focused_window().map(WindowId::raw),
                    "focused_layer": focused_layer_ns,
                }])
                .to_string();
                return Some(reply);
            }
        } else if let Some(path) = trimmed.strip_prefix("poise_screenshot ") {
            if let Err(err) = self.refuse_while_locked("screenshot") {
                let reply = json!([{ "success": false, "error": err.to_string() }]);
                return Some(reply.to_string());
            }
            let p = PathBuf::from(path.trim());
            self.pending_screenshot_path = Some(p.clone());
            self.scene.damage.mark_full();
            let reply = json!([{
                "success": true,
                "path": p.display().to_string(),
            }])
            .to_string();
            return Some(reply);
        } else if trimmed == "poise_inspect_layers" {
            self.sync_scene(0.0);
            let usable = self
                .primary_output_id
                .and_then(|id| self.world.output(id))
                .map(|o| o.usable)
                .unwrap_or_else(|| self.output_rect());
            let kb_focus_surface_id = self
                .seat
                .get_keyboard()
                .and_then(|kb| kb.current_focus())
                .and_then(|s| self.clients.surfaces.id(&s))
                .map(|sid| sid.0);
            let kb_focus_layer_ns = self
                .seat
                .get_keyboard()
                .and_then(|kb| kb.current_focus())
                .and_then(|s| self.layer_surfaces.get(&s.id()))
                .map(|l| l.namespace.clone());
            let mut layers: Vec<_> = self
                .layer_surfaces
                .values()
                .map(|l| {
                    json!({
                        "id": l.id,
                        "surface_id": l.surface_id.0,
                        "namespace": l.namespace,
                        "rect": {
                            "x": l.rect.x,
                            "y": l.rect.y,
                            "w": l.rect.w,
                            "h": l.rect.h,
                        },
                        "mapped": l.mapped,
                        "visible": self.scene.get(l.scene_node).is_some_and(|n| n.visible),
                        "keyboard_interactivity": format!("{:?}", l.keyboard_interactivity),
                    })
                })
                .collect();
            layers.sort_by_key(|v| v["id"].as_u64().unwrap_or(0));
            let reply = json!({
                "usable_area": {
                    "x": usable.x,
                    "y": usable.y,
                    "w": usable.w,
                    "h": usable.h,
                },
                "keyboard_focus_surface_id": kb_focus_surface_id,
                "keyboard_focus_layer": kb_focus_layer_ns,
                "layers": layers,
            })
            .to_string();
            return Some(reply);
        } else if trimmed == "poise_inspect_glass" {
            self.sync_scene(0.0);
            let paint = self.scene.collect_paint_order();
            let surfaces: Vec<_> = self
                .clients
                .surfaces
                .ids()
                .filter_map(|sid| self.scene.surfaces.get(sid))
                .map(|src| {
                    json!({
                        "surface_id": src.id.0,
                        "alpha_multiplier": src.alpha_multiplier,
                        "layer_namespace": src.layer_namespace,
                        "effect_shape": src.effect_shape,
                        "blur_region": src.blur_region.as_deref(),
                        "translucent": src.is_translucent(),
                        "subsurface_count": src.subsurfaces.len(),
                        "viewport_src": src.viewport_src,
                        "viewport_dst": src.viewport_dst,
                    })
                })
                .collect();
            let resolved_glass: Vec<_> = paint
                .iter()
                .filter_map(|n| {
                    n.glass.as_ref().map(|g| {
                        json!({
                            "node_id": n.id.0,
                            "shape_count": g.shapes.len(),
                            "effective_alpha": g.effective_alpha,
                            "frost_radius": g.material.frost_radius,
                            "refraction": g.material.refraction,
                            "surface_kind": g.material.surface.as_str(),
                            "shapes": g.shapes,
                        })
                    })
                })
                .collect();
            // The shell adds its mode and layer effects.
            let reply = json!({
                "locked": self.is_session_locked(),
                "surfaces": surfaces,
                "resolved_glass": resolved_glass,
            })
            .to_string();
            return Some(reply);
        } else if trimmed == "poise_inspect_v2" {
            let outputs: Vec<_> = self
                .outputs
                .values()
                .map(|o| {
                    let rect = self.world.output(o.info.id).map(|w| w.rect);
                    json!({
                        "id": o.info.id.0,
                        "name": o.info.name,
                        "physical_width": o.info.size.0,
                        "physical_height": o.info.size.1,
                        "refresh_mhz": o.info.refresh_mhz,
                        "scale": o.info.scale,
                        "logical_rect": rect,
                    })
                })
                .collect();
            let lock_surface_count = self.session_lock.surfaces().map_or(0, HashMap::len);
            let reply = json!({
                "session_locked": self.is_session_locked(),
                "lock_surface_count": lock_surface_count,
                "drag_icon": self.dnd_icon_json(),
                "dmabuf_enabled": self.dmabuf_global.is_some(),
                "drm_syncobj_enabled": self.drm_syncobj_state.is_some(),
                "fractional_scale_enabled": true,
                "outputs": outputs,
                "heads": self.output_mgmt.heads.values().map(|h| json!({
                    "name": h.name,
                    "enabled": h.enabled,
                    "position": [h.position.0, h.position.1],
                    "scale": h.scale,
                    "transform": h.transform.sway_name(),
                    "mode": h.current_mode.map(|m| [m.width, m.height, m.refresh_mhz]),
                    "gamma_size": h.caps.gamma_size,
                    "gamma_control": h.output_id.is_some_and(|id| self.clients.has_gamma_control(id)),
                    "gamma_ramp_len": h.output_id.and_then(|id| self.output_mgmt.virtual_gamma.get(&id)).map(Vec::len),
                    "gamma_ramp_red_last": h.output_id.and_then(|id| self.output_mgmt.virtual_gamma.get(&id)).and_then(|t| t.get(t.len() / 3 - 1)).copied(),
                })).collect::<Vec<_>>(),
                "output_manager_serial": self.clients.heads_serial(),
                "lid_closed": self.output_mgmt.lid_closed,
                "overrides": self.output_mgmt.overrides,
            })
            .to_string();
            return Some(reply);
        } else if trimmed == "poise_inspect_color" {
            let outputs: Vec<_> = self
                .outputs
                .values()
                .map(|o| {
                    json!({
                        "id": o.info.id.0,
                        "name": o.info.name,
                        "is_hdr": o.color_description.is_hdr(),
                        "is_wide_gamut": o.color_description.is_wide_gamut(),
                        "color_description": o.color_description,
                    })
                })
                .collect();
            let surfaces: Vec<_> = self
                .clients
                .surfaces
                .ids()
                .filter_map(|sid| {
                    let src = self.scene.surfaces.get(sid)?;
                    let window_id = self
                        .clients
                        .surfaces
                        .object(sid)
                        .and_then(|wl| self.surface_to_window.get(&wl.id()))
                        .map(|w| w.0);
                    Some(json!({
                        "surface_id": sid.0,
                        "window_id": window_id,
                        "has_explicit_description": src.color_description.is_some(),
                        "color_description": src.effective_color_description(),
                        "rendering_intent": src.rendering_intent,
                        "video_coding": self.video_coding_of(sid),
                    }))
                })
                .collect();
            let reply = json!({
                "outputs": outputs,
                "surfaces": surfaces,
            })
            .to_string();
            return Some(reply);
        } else if let Some(who) = trimmed.strip_prefix("poise_hdr_dimming ") {
            // Whether a panel in HDR scales the picture by its backlight setting is not
            // documented; `panel` is for one that does.
            use crate::outputs::HdrDimming;
            let dimming = match who.trim() {
                "panel" => Some(HdrDimming::Panel),
                "poise" => Some(HdrDimming::Poise),
                _ => None,
            };
            if let Some(d) = dimming {
                self.output_mgmt.hdr_dimming = d;
                self.output_mgmt.backlight_changed = true;
            }
            return Some(json!([{ "success": dimming.is_some() }]).to_string());
        } else if let Some(how) = trimmed.strip_prefix("poise_hdr_switch ") {
            // Whether a panel needs the dark moment is known only by trying it there.
            use crate::outputs::HdrSwitch;
            let switch = match how.trim() {
                "dark" => Some(HdrSwitch::Dark),
                "direct" => Some(HdrSwitch::Direct),
                _ => None,
            };
            if let Some(switch) = switch {
                self.output_mgmt.hdr_switch = switch;
            }
            return Some(json!([{ "success": switch.is_some() }]).to_string());
        } else if let Some(rest) = trimmed.strip_prefix("poise_set_output_hdr ") {
            let parts: Vec<&str> = rest.split_whitespace().collect();
            let ok = if let [target, toggle, rest_args @ ..] = parts.as_slice() {
                let enable = matches!(*toggle, "on" | "enable" | "true" | "1" | "hdr10");
                let peak = rest_args
                    .first()
                    .and_then(|s| s.parse::<f32>().ok())
                    .unwrap_or(1000.0);
                let ids: Vec<OutputId> = self
                    .outputs
                    .values()
                    .filter(|o| *target == "*" || o.info.name == *target)
                    .map(|o| o.info.id)
                    .collect();
                let desc = if enable {
                    ColorDescription::hdr10_bt2020_pq(peak, 203.0)
                } else {
                    ColorDescription::srgb()
                };
                for oid in &ids {
                    let kms = self
                        .output_mgmt
                        .heads
                        .values()
                        .find(|h| h.output_id == Some(*oid) && h.caps.kms_hdr)
                        .map(|h| h.name.clone());
                    // On a real connector the colours alone would not match what it sends.
                    if let Some(name) = kms {
                        self.request_output_directives(
                            &name,
                            &[poise_types::OutputDirective::Hdr(enable)],
                        );
                    } else {
                        self.set_output_color_description(*oid, desc.clone());
                    }
                }
                !ids.is_empty()
            } else {
                false
            };
            let reply = json!([{ "success": ok }]).to_string();
            return Some(reply);
        } else if let Some(trigger) = trimmed.strip_prefix("poise_switch ") {
            // Simulate a hardware switch (`poise_switch lid:on`) for tests and debugging.
            self.handle_switch_trigger(trigger.trim());
            let reply = json!([{ "success": true }]).to_string();
            return Some(reply);
        } else if let Some(rest) = trimmed.strip_prefix("poise_add_virtual_output ") {
            // Simulated hotplug for virtual backends:
            // `poise_add_virtual_output NAME W H [SERIAL]`.
            let parts: Vec<&str> = rest.split_whitespace().collect();
            if let [name, w, h, ..] = parts.as_slice()
                && let (Ok(w), Ok(h)) = (w.parse::<u32>(), h.parse::<u32>())
                && !self.output_mgmt.heads.contains_key(*name)
            {
                let mode = poise_types::OutputModeInfo {
                    width: w.max(1),
                    height: h.max(1),
                    refresh_mhz: 60_000,
                    preferred: true,
                };
                self.register_head(crate::outputs::HeadInfo {
                    name: (*name).to_string(),
                    make: "Poise".to_string(),
                    model: "Virtual".to_string(),
                    serial: parts.get(3).copied().unwrap_or_default().to_string(),
                    physical_mm: (0, 0),
                    modes: vec![mode],
                    current_mode: None,
                    enabled: false,
                    position: (0, 0),
                    transform: poise_types::OutputTransform::Normal,
                    scale: 1.0,
                    adaptive_sync: poise_types::AdaptiveSync::Off,
                    vrr_active: false,
                    auto_scale: 1.0,
                    output_id: None,
                    caps: Self::virtual_head_caps(),
                    order: 0,
                    refused: Vec::new(),
                    link_failed: false,
                    choose_mode: false,
                });
                self.request_output_reconcile();
                self.process_virtual_output_requests();
                let reply = json!([{ "success": true }]).to_string();
                return Some(reply);
            }
            let reply = json!([{ "success": false, "error": "bad or duplicate output" }]);
            return Some(reply.to_string());
        } else if let Some(port) = trimmed.strip_prefix("poise_test_bad_link ") {
            // As if the kernel said that the link of this port went bad.
            let port = port.trim().to_string();
            let ok = self.output_mgmt.heads.contains_key(&port);
            if ok {
                self.output_mgmt.test_bad_links.push(port);
            }
            return Some(json!([{ "success": ok }]).to_string());
        } else if let Some(rest) = trimmed.strip_prefix("poise_test_monitor ") {
            // Another monitor, or the same one with other modes, on a port that stays connected:
            // `poise_test_monitor PORT SERIAL WxH[@HZ]...`.
            let mut parts = rest.split_whitespace();
            let port = parts
                .next()
                .filter(|p| self.output_mgmt.heads.contains_key(*p));
            let serial = parts.next();
            let modes: Option<Vec<_>> = parts.map(test_mode).collect();
            let ok = if let (Some(port), Some(serial), Some(mut modes)) = (port, serial, modes)
                && let Some(first) = modes.first_mut()
            {
                first.preferred = true;
                let monitor = crate::outputs::TestMonitor {
                    port: port.to_string(),
                    serial: serial.to_string(),
                    modes,
                };
                self.output_mgmt.test_monitors.push(monitor);
                true
            } else {
                false
            };
            return Some(json!([{ "success": ok }]).to_string());
        } else if let Some(rest) = trimmed.strip_prefix("poise_test_refuse_modes ") {
            // Hardware that takes no mode larger than this:
            // `poise_test_refuse_modes PORT WxH [late|layouts] | PORT off`.
            let parts: Vec<&str> = rest.split_whitespace().collect();
            let ok = if let [port, "off"] = parts.as_slice() {
                self.output_mgmt.test_refusals.remove(*port).is_some()
            } else if let [port, size, how @ ..] = parts.as_slice()
                && let Some(mode) = test_mode(size)
            {
                let refusal = crate::outputs::TestRefusal {
                    width: mode.width,
                    height: mode.height,
                    late: matches!(how, ["late" | "layouts"]),
                    takes_plain: how == ["layouts"],
                };
                let refusals = &mut self.output_mgmt.test_refusals;
                refusals.insert((*port).to_string(), refusal);
                true
            } else {
                false
            };
            return Some(json!([{ "success": ok }]).to_string());
        } else if let Some(name) = trimmed.strip_prefix("poise_remove_virtual_output ") {
            let name = name.trim().to_string();
            let ok = self.output_mgmt.heads.contains_key(&name);
            if ok {
                self.unregister_head(&name);
                self.request_output_reconcile();
                self.process_virtual_output_requests();
            }
            let reply = json!([{ "success": ok }]).to_string();
            return Some(reply);
        } else if let Some(rest) = trimmed.strip_prefix("poise_set_scale ") {
            if let Ok(scale) = rest.trim().parse::<f32>()
                && let Some(id) = self.primary_output_id
                && let Some(out) = self.outputs.get(&id)
            {
                let (pw, ph) = out.info.size;
                let refresh = out.info.refresh_mhz;
                let turned = out.info.transform;
                self.update_managed_output(id, pw, ph, refresh, (0, 0), scale, turned);
                self.sync_head_from_output(id, false);
                let reply = json!([{ "success": true, "scale": scale }]).to_string();
                return Some(reply);
            }
        }
        None
    }
}

/// `WxH` or `WxH@HZ`.
fn test_mode(text: &str) -> Option<poise_types::OutputModeInfo> {
    let (size, hz) = text.split_once('@').unwrap_or((text, "60"));
    let (w, h) = size.split_once('x')?;
    Some(poise_types::OutputModeInfo {
        width: w.parse().ok()?,
        height: h.parse().ok()?,
        refresh_mhz: hz.parse::<u32>().ok()?.checked_mul(1_000)?,
        preferred: false,
    })
}
