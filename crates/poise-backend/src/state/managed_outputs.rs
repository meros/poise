//! Outputs as the engine knows them: size, scale, transform, power and colours.

use poise_math::{ColorDescription, Point, Rect};
use poise_types::OutputId;
use smithay::delegate_output;
use smithay::output::{
    Mode as OutputMode, Output as SmithayOutput, PhysicalProperties, Scale as OutputScale, Subpixel,
};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::backend::GlobalId;
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::output::OutputHandler;

use super::PoiseState;
use crate::delegate_color_management;
use crate::protocols::color_management::{ColorManagementHandler, ColorManagementState};

/// Managed Wayland output paired with its `OutputId` and fractional scale state.
pub struct ManagedOutput {
    pub id: OutputId,
    pub name: String,
    pub smithay_output: SmithayOutput,
    pub global_id: GlobalId,
    pub physical_size: (u32, u32),
    pub refresh_mhz: i32,
    pub scale: f32,
    pub transform: poise_types::OutputTransform,
    /// Active colorimetric & HDR description advertised via `wp-color-management-v1`.
    pub color_description: ColorDescription,
}

impl PoiseState {
    /// Register a virtual (headless / nested / offscreen) head for an already-added output.
    pub fn register_virtual_head(&mut self, output_id: OutputId, caps: crate::outputs::HeadCaps) {
        let Some(out) = self.outputs.get(&output_id) else {
            return;
        };
        let mode = poise_types::OutputModeInfo {
            width: out.physical_size.0,
            height: out.physical_size.1,
            refresh_mhz: out.refresh_mhz.max(1_000) as u32,
            preferred: true,
        };
        let position = self.world.output(output_id).map_or((0, 0), |o| {
            (o.rect.x.round() as i32, o.rect.y.round() as i32)
        });
        let head = crate::outputs::HeadInfo {
            name: out.name.clone(),
            make: "Poise".to_string(),
            model: "Virtual".to_string(),
            serial: String::new(),
            physical_mm: (0, 0),
            modes: vec![mode],
            current_mode: Some(mode),
            enabled: true,
            position,
            transform: out.transform,
            scale: f64::from(out.scale),
            adaptive_sync: poise_types::AdaptiveSync::Off,
            vrr_active: false,
            auto_scale: 1.0,
            output_id: Some(output_id),
            caps,
            order: 0,
            refused: Vec::new(),
            choose_mode: false,
        };
        self.output_mgmt.heads.remove(&head.name);
        self.register_head(head);
    }

    /// Caps for virtual heads: any mode and transform, a 256-entry software gamma ramp.
    #[must_use]
    pub fn virtual_head_caps() -> crate::outputs::HeadCaps {
        crate::outputs::HeadCaps {
            custom_modes: true,
            mode_changes: true,
            transforms: crate::outputs::HeadCaps::ALL_TRANSFORMS,
            adaptive_sync: false,
            gamma_size: 256,
            kms_hdr: false,
        }
    }

    /// Power state that IPC reports for an output.
    #[must_use]
    pub fn output_power(&self, output_id: OutputId) -> bool {
        !self.output_off(output_id)
    }

    /// The hardware refused a power change, or took it after all: correct what IPC reports.
    pub fn report_output_power(&mut self, output: OutputId, power: bool) {
        if self.output_off(output) == power {
            self.deliver(&poise_shell::Event::OutputPowered { output, power });
        }
    }

    /// The output under `pos`.
    #[must_use]
    pub fn output_at(&self, pos: Point) -> Option<OutputId> {
        self.world
            .outputs()
            .find(|(_, o)| o.rect.contains(pos))
            .map(|(id, _)| id)
    }

    /// The box around every output, in the global space.
    #[must_use]
    pub fn total_output_bounds(&self) -> Option<Rect> {
        let mut rects = self.world.outputs().map(|(_, o)| o.rect);
        let first = rects.next()?;
        Some(rects.fold(first, |a, r| {
            let (x, y) = (a.x.min(r.x), a.y.min(r.y));
            Rect::new(
                x,
                y,
                (a.right().max(r.right()) - x).max(0.0),
                (a.bottom().max(r.bottom()) - y).max(0.0),
            )
        }))
    }

    /// The output that the shell's plan focuses.
    #[must_use]
    pub fn focused_output(&self) -> Option<OutputId> {
        self.plan.focused_output
    }

    /// Register a new physical or virtual output with fractional scale and Wayland `wl_output` global.
    #[allow(clippy::too_many_arguments)]
    pub fn add_managed_output(
        &mut self,
        name: &str,
        physical_w: u32,
        physical_h: u32,
        refresh_mhz: i32,
        physical_mm: (i32, i32),
        [make, model, serial]: [&str; 3],
        logical_pos: (i32, i32),
        scale: f32,
    ) -> OutputId {
        let scale = scale.clamp(0.25, 8.0);
        let smithay_output = SmithayOutput::new(
            name.to_string(),
            PhysicalProperties {
                size: physical_mm.into(),
                subpixel: Subpixel::Unknown,
                make: make.to_string(),
                model: model.to_string(),
            },
        );
        let mode = OutputMode {
            size: (physical_w.max(1) as i32, physical_h.max(1) as i32).into(),
            refresh: refresh_mhz.max(1_000),
        };
        smithay_output.change_current_state(
            Some(mode),
            None,
            Some(OutputScale::Fractional(f64::from(scale))),
            Some(logical_pos.into()),
        );
        smithay_output.set_preferred(mode);
        let global_id = smithay_output.create_global::<Self>(&self.display_handle);

        let logical_w = (physical_w.max(1) as f32) / scale;
        let logical_h = (physical_h.max(1) as f32) / scale;
        let output_rect = Rect::new(
            logical_pos.0 as f32,
            logical_pos.1 as f32,
            logical_w,
            logical_h,
        );
        let output_id = self.world_output_added(poise_shell::OutputInfo {
            name: name.to_string(),
            make: make.to_string(),
            model: model.to_string(),
            serial: serial.to_string(),
            rect: output_rect,
            usable: output_rect,
            scale,
            refresh_mhz: refresh_mhz.max(1_000),
        });
        if self.primary_output_id.is_none() {
            self.primary_output_id = Some(output_id);
        }
        self.keep_pointer_on_screens();

        self.outputs.insert(
            output_id,
            ManagedOutput {
                id: output_id,
                name: name.to_string(),
                smithay_output,
                global_id,
                physical_size: (physical_w.max(1), physical_h.max(1)),
                refresh_mhz: refresh_mhz.max(1_000),
                scale,
                transform: poise_types::OutputTransform::Normal,
                color_description: ColorDescription::srgb(),
            },
        );
        self.deliver(&poise_shell::Event::OutputAdded { output: output_id });
        self.arrange_layer_surfaces();
        output_id
    }

    /// Update an existing output's mode, position, and fractional scale atomically.
    pub fn update_managed_output(
        &mut self,
        output_id: OutputId,
        physical_w: u32,
        physical_h: u32,
        refresh_mhz: i32,
        logical_pos: (i32, i32),
        scale: f32,
    ) {
        let scale = scale.clamp(0.25, 8.0);
        let mode = OutputMode {
            size: (physical_w.max(1) as i32, physical_h.max(1) as i32).into(),
            refresh: refresh_mhz.max(1_000),
        };
        let transform = self
            .outputs
            .get(&output_id)
            .map_or(poise_types::OutputTransform::Normal, |o| o.transform);
        if let Some(out) = self.outputs.get_mut(&output_id) {
            out.physical_size = (physical_w.max(1), physical_h.max(1));
            out.refresh_mhz = refresh_mhz.max(1_000);
            out.scale = scale;
            out.smithay_output.change_current_state(
                Some(mode),
                None,
                Some(OutputScale::Fractional(f64::from(scale))),
                Some(logical_pos.into()),
            );
        }
        let (tw, th) = transform.transformed_size(physical_w.max(1), physical_h.max(1));
        let logical_w = (tw as f32) / scale;
        let logical_h = (th as f32) / scale;
        let new_rect = Rect::new(
            logical_pos.0 as f32,
            logical_pos.1 as f32,
            logical_w,
            logical_h,
        );
        let under_pointer = self
            .output_rect_for(output_id)
            .filter(|_| self.screen_with_pointer() == Some(output_id));
        self.world_output_changed(output_id, new_rect, scale, mode.refresh);
        match under_pointer {
            Some(was) => self.carry_pointer(output_id, was, new_rect),
            None => self.keep_pointer_on_screens(),
        }
        self.deliver(&poise_shell::Event::OutputChanged { output: output_id });
        self.arrange_layer_surfaces();
        self.reconfigure_lock_surface(output_id, new_rect);
    }

    /// Set an output's `wl_output.transform` (logical size follows on the next
    /// `update_managed_output`).
    pub fn set_output_transform(
        &mut self,
        output_id: OutputId,
        transform: poise_types::OutputTransform,
    ) {
        if let Some(out) = self.outputs.get_mut(&output_id) {
            if out.transform == transform {
                return;
            }
            out.transform = transform;
            out.smithay_output.change_current_state(
                None,
                Some(crate::outputs::to_smithay_transform(transform)),
                None,
                None,
            );
            let (pw, ph) = out.physical_size;
            let refresh = out.refresh_mhz;
            let scale = out.scale;
            let pos = self.world.output(output_id).map_or((0, 0), |o| {
                (o.rect.x.round() as i32, o.rect.y.round() as i32)
            });
            self.update_managed_output(output_id, pw, ph, refresh, pos, scale);
        }
    }

    /// Remove a hot-unplugged output, migrating its workspaces cleanly and destroying its Wayland global.
    pub fn remove_managed_output(&mut self, output_id: OutputId) {
        if let Some(managed) = self.outputs.remove(&output_id) {
            self.color_management_state.remove_output(&managed.name);
            self.display_handle.remove_global::<Self>(managed.global_id);
            for surface in self.surface_id_to_wl.values().filter(|s| s.is_alive()) {
                managed.smithay_output.leave(surface);
            }
        }
        if let Some(surfaces) = self.session_lock.surfaces_mut()
            && let Some(removed) = surfaces.remove(&output_id)
        {
            self.scene.surfaces.remove(removed.surface_id);
        }
        let removed = self.world_output_removed(output_id);
        self.keep_pointer_on_screens();
        if self.primary_output_id == Some(output_id) {
            // The plan is applied after the events below; until then, the output the WM falls
            // back to: the focused one if it stays, else the first.
            self.primary_output_id = self
                .focused_output()
                .filter(|o| *o != output_id && self.outputs.contains_key(o))
                .or_else(|| self.world.outputs().next().map(|(id, _)| id))
                .or_else(|| self.outputs.keys().next().copied());
        }
        for layer in self.layer_surfaces.values_mut() {
            if layer.output_id == Some(output_id) {
                layer.output_id = self.primary_output_id;
            }
        }
        if let Some(event) = removed {
            self.deliver(&event);
        }
        self.arrange_layer_surfaces();
    }

    /// The drawn size in pixels of every output, which the wallpaper is sized for.
    pub fn wallpaper_output_sizes(&self) -> impl Iterator<Item = (u32, u32)> + Clone + '_ {
        self.outputs.values().map(|out| {
            let (w, h) = out.physical_size;
            if out.transform.swaps_axes() {
                (h, w)
            } else {
                (w, h)
            }
        })
    }

    #[must_use]
    pub fn output_rect(&self) -> Rect {
        self.focused_output()
            .or(self.primary_output_id)
            .and_then(|id| self.world.output(id))
            .map_or(Rect::new(0.0, 0.0, 1280.0, 720.0), |o| o.rect)
    }

    #[must_use]
    pub fn output_rect_for(&self, output_id: OutputId) -> Option<Rect> {
        self.world.output(output_id).map(|o| o.rect)
    }

    #[must_use]
    pub fn output_scale(&self, output_id: OutputId) -> f32 {
        self.outputs
            .get(&output_id)
            .map_or(1.0, |o| o.scale.clamp(0.25, 8.0))
    }

    #[must_use]
    pub fn output_color_description_for(&self, output_id: OutputId) -> ColorDescription {
        self.outputs
            .get(&output_id)
            .map_or_else(ColorDescription::srgb, |o| o.color_description.clone())
    }

    /// Update an output's active `ColorDescription` (e.g. SDR <-> HDR10) and notify
    /// `wp-color-management-v1` output & surface-feedback clients.
    pub fn set_output_color_description(
        &mut self,
        output_id: OutputId,
        description: ColorDescription,
    ) {
        let output_name = if let Some(out) = self.outputs.get_mut(&output_id) {
            if out.color_description == description {
                return;
            }
            out.color_description = description;
            out.name.clone()
        } else {
            return;
        };
        let _ = self
            .color_management_state
            .notify_output_color_changed(&output_name);
    }

    #[must_use]
    pub fn focused_output_scale(&self) -> f32 {
        self.focused_output()
            .or(self.primary_output_id)
            .map_or(1.0, |id| self.output_scale(id))
    }

    pub fn resize_primary_output(&mut self, width: u32, height: u32) {
        if let Some(id) = self.primary_output_id {
            let scale = self.output_scale(id);
            let refresh = self.outputs.get(&id).map_or(60_000, |o| o.refresh_mhz);
            self.update_managed_output(id, width, height, refresh, (0, 0), scale);
            self.sync_head_from_output(id, true);
        }
    }

    /// Mirror a directly changed output (nested window resize, `poise_set_scale`) into its head.
    pub fn sync_head_from_output(&mut self, id: OutputId, replace_modes: bool) {
        let Some(out) = self.outputs.get(&id) else {
            return;
        };
        let mode = poise_types::OutputModeInfo {
            width: out.physical_size.0,
            height: out.physical_size.1,
            refresh_mhz: out.refresh_mhz.max(1_000) as u32,
            preferred: true,
        };
        let scale = f64::from(out.scale);
        let pos = self.world.output(id).map_or((0, 0), |o| {
            (o.rect.x.round() as i32, o.rect.y.round() as i32)
        });
        if let Some(h) = self
            .output_mgmt
            .heads
            .values_mut()
            .find(|h| h.output_id == Some(id))
        {
            if replace_modes {
                h.modes = vec![mode];
            }
            h.current_mode = Some(mode);
            h.scale = scale;
            h.position = pos;
        }
        self.output_heads_changed();
        self.flush_output_heads();
    }

    /// Resolve the `OutputId` corresponding to a client-provided `WlOutput` resource.
    #[must_use]
    pub fn output_id_for_wl_output(&self, wl_output: &WlOutput) -> Option<OutputId> {
        let target = SmithayOutput::from_resource(wl_output)?;
        self.outputs
            .values()
            .find(|o| o.smithay_output == target)
            .map(|o| o.id)
    }
}

impl OutputHandler for PoiseState {}

delegate_output!(PoiseState);
impl ColorManagementHandler for PoiseState {
    fn color_management_state(&mut self) -> &mut ColorManagementState {
        &mut self.color_management_state
    }

    fn output_color_description(&self, output_name: &str) -> Option<ColorDescription> {
        self.outputs
            .values()
            .find(|o| o.name == output_name)
            .map(|o| o.color_description.clone())
    }

    fn preferred_surface_color_description(&self, surface: &WlSurface) -> ColorDescription {
        // Prefer the color description of the output currently hosting this window or layer surface,
        // falling back to the focused/primary output and finally standard SDR sRGB.
        if let Some(&win_id) = self.surface_to_window.get(&surface.id())
            && let Some(out_id) = self
                .window_plan(win_id)
                .map(|p| p.frame)
                .and_then(|r| self.output_at(Point::new(r.x + 1.0, r.y + 1.0)))
            && let Some(out) = self.outputs.get(&out_id)
        {
            return out.color_description.clone();
        }
        if let Some(out_id) = self
            .layer_surfaces
            .get(&surface.id())
            .and_then(|l| l.output_id)
            && let Some(out) = self.outputs.get(&out_id)
        {
            return out.color_description.clone();
        }
        self.focused_output()
            .or(self.primary_output_id)
            .and_then(|id| self.outputs.get(&id))
            .map_or_else(ColorDescription::srgb, |o| o.color_description.clone())
    }
}

delegate_color_management!(PoiseState);
