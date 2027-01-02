//! Outputs as the engine knows them: size, scale, transform, power and colours.

use poise_math::{ColorDescription, Point, Rect};
use poise_types::{OutputId, OutputTransform, SurfaceId};
use poise_wayland::ScreenInfo;

use super::PoiseState;

/// A screen.
pub struct ManagedOutput {
    /// What the apps know of it. After a change: [`PoiseState::tell_screens`].
    pub info: ScreenInfo,
}

impl PoiseState {
    /// Register a virtual (headless / nested / offscreen) head for an already-added output.
    pub fn register_virtual_head(&mut self, output_id: OutputId, caps: crate::outputs::HeadCaps) {
        let Some(out) = self.outputs.get(&output_id) else {
            return;
        };
        let mode = poise_types::OutputModeInfo {
            width: out.info.size.0,
            height: out.info.size.1,
            refresh_mhz: out.info.refresh_mhz.max(1_000) as u32,
            preferred: true,
        };
        let position = self.world.output(output_id).map_or((0, 0), |o| {
            (o.rect.x.round() as i32, o.rect.y.round() as i32)
        });
        let head = crate::outputs::HeadInfo {
            name: out.info.name.clone(),
            make: "Poise".to_string(),
            model: "Virtual".to_string(),
            serial: String::new(),
            physical_mm: (0, 0),
            modes: vec![mode],
            current_mode: Some(mode),
            enabled: true,
            position,
            transform: out.info.transform,
            scale: f64::from(out.info.scale),
            adaptive_sync: poise_types::AdaptiveSync::Off,
            vrr_active: false,
            auto_scale: 1.0,
            output_id: Some(output_id),
            caps,
            order: 0,
            refused: Vec::new(),
            link_failed: false,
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
        transform: OutputTransform,
    ) -> OutputId {
        let scale = scale.clamp(0.25, 8.0);
        let (tw, th) = transform.transformed_size(physical_w.max(1), physical_h.max(1));
        let logical_w = (tw as f32) / scale;
        let logical_h = (th as f32) / scale;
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
                info: ScreenInfo {
                    id: output_id,
                    name: name.to_string(),
                    make: make.to_string(),
                    model: model.to_string(),
                    size_mm: physical_mm,
                    size: (physical_w.max(1), physical_h.max(1)),
                    refresh_mhz: refresh_mhz.max(1_000),
                    place: logical_pos,
                    scale,
                    transform,
                    colors: ColorDescription::srgb(),
                    gamma_size: 0,
                    lit: true,
                },
            },
        );
        self.tell_screens();
        self.deliver(&poise_shell::Event::OutputAdded { output: output_id });
        self.place_waiting_layer_surfaces(output_id);
        self.arrange_layer_surfaces();
        output_id
    }

    /// Change an output's mode, place, scale and how it is turned, all at once.
    #[allow(clippy::too_many_arguments)]
    pub fn update_managed_output(
        &mut self,
        output_id: OutputId,
        physical_w: u32,
        physical_h: u32,
        refresh_mhz: i32,
        logical_pos: (i32, i32),
        scale: f32,
        transform: OutputTransform,
    ) {
        let scale = scale.clamp(0.25, 8.0);
        let refresh_mhz = refresh_mhz.max(1_000);
        if let Some(out) = self.outputs.get_mut(&output_id) {
            let info = &mut out.info;
            info.size = (physical_w.max(1), physical_h.max(1));
            info.refresh_mhz = refresh_mhz;
            info.scale = scale;
            info.place = logical_pos;
            info.transform = transform;
        }
        self.tell_screens();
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
        self.world_output_changed(output_id, new_rect, scale, refresh_mhz);
        match under_pointer {
            Some(was) => self.carry_pointer(output_id, was, new_rect),
            None => self.keep_pointer_on_screens(),
        }
        self.deliver(&poise_shell::Event::OutputChanged { output: output_id });
        self.arrange_layer_surfaces();
        self.reconfigure_lock_surface(output_id, new_rect);
    }

    /// Remove a hot-unplugged output, migrating its workspaces cleanly and destroying its Wayland global.
    pub fn remove_managed_output(&mut self, output_id: OutputId) {
        if self.outputs.remove(&output_id).is_some() {
            self.tell_screens();
        }
        if let Some(surface) = self.lock_screens.surfaces.remove(&output_id) {
            self.scene.surfaces.remove(surface);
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
        if let Some(event) = removed {
            self.deliver(&event);
        }
        self.close_layer_surfaces_of(output_id);
        self.arrange_layer_surfaces();
        self.keep_keyboard_on_lock();
    }

    /// The drawn size in pixels of every output, which the wallpaper is sized for.
    pub fn wallpaper_output_sizes(&self) -> impl Iterator<Item = (u32, u32)> + Clone + '_ {
        self.outputs.values().map(|out| {
            let (w, h) = out.info.size;
            if out.info.transform.swaps_axes() {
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
            .map_or(1.0, |o| o.info.scale.clamp(0.25, 8.0))
    }

    #[must_use]
    pub fn output_color_description_for(&self, output_id: OutputId) -> ColorDescription {
        self.outputs
            .get(&output_id)
            .map_or_else(ColorDescription::srgb, |o| o.info.colors.clone())
    }

    /// The colours of an output are these now (SDR or HDR10), and the apps hear of it.
    pub fn set_output_color_description(
        &mut self,
        output_id: OutputId,
        description: ColorDescription,
    ) {
        if let Some(out) = self.outputs.get_mut(&output_id)
            && out.info.colors != description
        {
            out.info.colors = description;
            self.tell_screens();
        }
    }

    /// The colours that `surface` would best be drawn in: those of the screen that its window or
    /// panel is on, else of the focused one.
    pub(crate) fn best_colors_for(&self, surface: SurfaceId) -> ColorDescription {
        let window = || {
            let window = self.surface_to_window.get(&surface)?;
            self.output_at(self.window_plan(*window)?.frame.center())
        };
        let panel = || self.layer_surfaces.get(&surface)?.output_id;
        let there = |id: &OutputId| self.outputs.contains_key(id);
        let screen = (window().filter(there))
            .or_else(|| panel().filter(there))
            .or_else(|| self.focused_output())
            .or(self.primary_output_id);
        screen.map_or_else(ColorDescription::srgb, |id| {
            self.output_color_description_for(id)
        })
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
            let out = self.outputs.get(&id);
            let (refresh, turned) = out.map_or((60_000, OutputTransform::Normal), |o| {
                (o.info.refresh_mhz, o.info.transform)
            });
            self.update_managed_output(id, width, height, refresh, (0, 0), scale, turned);
            self.sync_head_from_output(id, true);
        }
    }

    /// Mirror a directly changed output (nested window resize, `poise_set_scale`) into its head.
    pub fn sync_head_from_output(&mut self, id: OutputId, replace_modes: bool) {
        let Some(out) = self.outputs.get(&id) else {
            return;
        };
        let mode = poise_types::OutputModeInfo {
            width: out.info.size.0,
            height: out.info.size.1,
            refresh_mhz: out.info.refresh_mhz.max(1_000) as u32,
            preferred: true,
        };
        let scale = f64::from(out.info.scale);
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

    /// The apps hear which screens there are now, and what each is like.
    pub(crate) fn tell_screens(&mut self) {
        for (id, out) in &mut self.outputs {
            out.info.lit = !self.plan.outputs_off.contains(id);
        }
        let now = self.outputs.values().map(|o| o.info.clone()).collect();
        self.clients.set_screens(now, self.now_ms());
    }
}
