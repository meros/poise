//! The monitors on the ports: found, described, and driven as the output plan says.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Instant;

use calloop::LoopHandle;
use poise_types::{AdaptiveSync, OutputModeInfo, OutputTransform};
use smithay::backend::drm::DrmDevice;
use smithay::reexports::drm::control::{
    Device as ControlDevice, Mode, ResourceHandles, connector, crtc, property,
};
use tracing::{info, warn};

use super::{DrmRuntime, backlight, edid, link, scanout};
use crate::drm::backlight::NitsBacklight;
use crate::drm::hdr::{ConnectorHdrState, DEFAULT_SDR_WHITE_NITS, DisplayHdr, PretendHdr};
use crate::drm::link::LinkFix;
use crate::drm::output::{
    ModeCandidate, connector_name, mode_refresh_mhz, resolve_output_scale, select_mode_index,
};
use crate::drm::scanout::KmsOutputPresenter;
use crate::outputs::{HeadCaps, HeadInfo, HeadPlan, Reread, TestRefusal};
use crate::state::PoiseState;

pub(super) struct ConnectorMeta {
    pub(super) name: String,
    modes: Vec<Mode>,
    /// The EDID says that the screen takes HDR10.
    pub(super) hdr: Option<DisplayHdr>,
    pub(super) backlight: Option<NitsBacklight>,
}

impl DrmRuntime {
    /// Scan all connectors on `dev_id` for hotplug additions and removals, register them as
    /// heads, and reconcile which ones are lit (config, runtime overrides, lid state).
    pub(super) fn scan_gpu_connectors(&mut self, state: &mut PoiseState, dev_id: libc::dev_t) {
        if self.primary_gpu_id.is_some_and(|p| p != dev_id) {
            if self.ignored_secondary_gpus.insert(dev_id) {
                warn!(
                    ?dev_id,
                    "ignoring connectors on secondary GPU: multi-GPU output is not supported yet"
                );
            }
            return;
        }
        let Some(gpu) = self.gpus.get_mut(&dev_id) else {
            return;
        };
        let Ok(res_handles) = gpu.drm.resource_handles() else {
            warn!(
                ?dev_id,
                "failed to read DRM resource handles during hotplug scan"
            );
            return;
        };

        // What refused a mode may be gone now: another screen that took the bandwidth, a dock that
        // was not ready.
        state.try_refused_modes_again();
        let mut connected_now = HashSet::new();
        let mut new_heads = Vec::new();
        let mut found = Vec::new();
        let mut bad_links = Vec::new();
        let pretend_bad = std::mem::take(&mut self.test_bad_links);
        for &conn_handle in res_handles.connectors() {
            let Ok(info) = gpu.drm.get_connector(conn_handle, true) else {
                continue;
            };
            if info.state() != connector::State::Connected {
                continue;
            }
            connected_now.insert(conn_handle);
            let name = connector_name(&info);
            if pretend_bad.contains(&name)
                || object_property(&gpu.drm, conn_handle, "link-status")
                    .is_some_and(|status| status != link::GOOD)
            {
                bad_links.push(conn_handle);
            }
            let pretend = self.test_monitors.get(&name);
            let modes: Vec<Mode> = info
                .modes()
                .iter()
                .filter(|m| pretend.is_none_or(|p| p.has_size(m.size())))
                .copied()
                .collect();
            if modes.is_empty() {
                // One that was read before keeps what it had: a dock may still be waking up.
                warn!(output = %name, "connected output reported no usable DRM modes");
                continue;
            }
            let edid = connector_edid(&gpu.drm, conn_handle);
            let mut head = describe_connector(
                &gpu.drm,
                &res_handles,
                conn_handle,
                &info,
                &name,
                &modes,
                edid.as_deref(),
            );
            if let Some(pretend) = pretend {
                head.make = "Poise".to_string();
                head.model = "Pretend".to_string();
                head.serial.clone_from(&pretend.serial);
            }
            // A connector can stay connected and still have another monitor: one that was swapped
            // while the computer slept, or behind a dock.
            if let Some(meta) = gpu.connectors.get_mut(&conn_handle)
                && let Some(old) = state.output_mgmt.heads.get(&name)
            {
                let reread = match old.reread(&head) {
                    Reread::Same if meta.modes != modes => Reread::NewModes,
                    other => other,
                };
                match reread {
                    Reread::Same => continue,
                    Reread::NewModes => {
                        info!(output = %name, modes = head.modes.len(), "the modes of the monitor changed");
                        meta.modes = modes;
                        if !head.is_identified() {
                            head.make.clone_from(&old.make);
                            head.model.clone_from(&old.model);
                            head.serial.clone_from(&old.serial);
                        }
                        new_heads.push(head);
                        continue;
                    }
                    Reread::OtherMonitor => {
                        info!(output = %name, "another monitor on a port that stayed connected");
                        connected_now.remove(&conn_handle);
                    }
                }
            }
            found.push((conn_handle, name, modes, edid, head));
        }

        // First what went away, also where another monitor took its place.
        let disconnected: Vec<connector::Handle> = gpu
            .connectors
            .keys()
            .copied()
            .filter(|c| !connected_now.contains(c))
            .collect();
        let mut gone = Vec::new();
        for conn in disconnected {
            let Some(meta) = gpu.connectors.remove(&conn) else {
                continue;
            };
            if let Some(crtc_handle) = gpu.connector_to_crtc.remove(&conn)
                && let Some(presenter) = gpu.outputs.remove(&crtc_handle)
            {
                // It comes back as it was asked to be, not as dark as a failed power-on left it.
                state.report_output_power(presenter.output_id, presenter.power.wanted());
                let _ = presenter.surface.clear();
                self.gamma_tables.remove(&presenter.output_id);
            }
            info!(output = %meta.name, "hot-unplugged DRM connector");
            gone.push(meta.name);
        }

        for (conn_handle, name, modes, edid, head) in found {
            info!(
                output = %name,
                make = %head.make,
                model = %head.model,
                serial = %head.serial,
                modes = head.modes.len(),
                "DRM connector connected"
            );
            let hdr = edid.and_then(|e| edid::parse_hdr(&e));
            let backlight = hdr
                .and_then(|h| h.kernel_max_nits)
                .zip(backlight::connector_dir(conn_handle, &name))
                .and_then(|(max, dir)| NitsBacklight::find(&dir, max));
            if let Some(bl) = &backlight {
                watch_backlight(&self.loop_handle, &name, &bl.watch_file());
            }
            gpu.connectors.insert(
                conn_handle,
                ConnectorMeta {
                    name,
                    modes,
                    hdr: hdr.as_ref().and_then(DisplayHdr::from_edid),
                    backlight,
                },
            );
            new_heads.push(head);
        }

        for name in gone {
            state.unregister_head(&name);
        }
        for head in new_heads {
            state.register_head(head);
        }
        for conn in bad_links {
            self.answer_bad_link(state, dev_id, conn);
        }
        state.request_output_reconcile();
        self.process_output_requests(state);
    }

    /// The kernel says that the link of a connector went bad: its screen gets no picture until a mode
    /// is set again. The next frame does that, on this screen alone.
    fn answer_bad_link(
        &mut self,
        state: &mut PoiseState,
        dev: libc::dev_t,
        conn: connector::Handle,
    ) {
        let Some(gpu) = self.gpus.get_mut(&dev) else {
            return;
        };
        let crtc = gpu.connector_to_crtc.get(&conn);
        // Not one that was plugged in just now: its first frame sets a mode anyway.
        let Some(presenter) = crtc.and_then(|c| gpu.outputs.get_mut(c)) else {
            return;
        };
        let mode = mode_info(&presenter.mode);
        match presenter.link.went_bad(Instant::now()) {
            None => return,
            Some(LinkFix::SetAgain) => {
                warn!(output = %presenter.name, "the link of the screen went bad; its mode is set again");
            }
            Some(LinkFix::LowerMode) => {
                if !state.link_mode_failed(&presenter.name, mode) {
                    // Each mode is tried once, so this ends.
                    warn!(
                        output = %presenter.name,
                        "the link of the screen went bad again, and no lower mode is left; plug it in again"
                    );
                    return;
                }
            }
        }
        presenter.link.set_mode();
        presenter.pending_damage.mark_full();
        presenter.needs_redraw = true;
    }

    /// Drain queued output requests (config, IPC, `wlr-output-management`) and gamma ramps.
    pub(super) fn process_output_requests(&mut self, state: &mut PoiseState) {
        while let Some(job) = state.next_output_job() {
            let result = match &job.plan {
                Ok(plan) => {
                    let plan = plan.clone();
                    self.apply_output_plan(state, &plan, job.test_only(), job.strict())
                }
                Err(_) => Ok(()),
            };
            state.finish_output_job(job, result);
        }
        if std::mem::take(&mut state.output_mgmt.backlight_changed) {
            self.update_sdr_white(state);
        }
        self.apply_pending_gamma(state);
    }

    fn locate_connector(&self, name: &str) -> Option<(libc::dev_t, connector::Handle)> {
        self.gpus.iter().find_map(|(&dev, gpu)| {
            gpu.connectors
                .iter()
                .find(|(_, m)| m.name == name)
                .map(|(&c, _)| (dev, c))
        })
    }

    fn find_drm_mode(
        &self,
        dev: libc::dev_t,
        conn: connector::Handle,
        want: &HeadPlan,
    ) -> Option<Mode> {
        let meta = self.gpus.get(&dev)?.connectors.get(&conn)?;
        find_kms_mode(&meta.modes, &want.mode)
    }

    /// Validate and (unless `test_only`) apply a resolved output plan to the hardware.
    fn apply_output_plan(
        &mut self,
        state: &mut PoiseState,
        plan: &[HeadPlan],
        test_only: bool,
        strict: bool,
    ) -> Result<(), String> {
        let mut needs_crtc: HashMap<libc::dev_t, usize> = HashMap::new();
        let mut modes = HashMap::new();
        for p in plan.iter().filter(|p| p.enabled) {
            let (dev, conn) = self
                .locate_connector(&p.name)
                .ok_or_else(|| format!("{}: not connected", p.name))?;
            let mode = self
                .find_drm_mode(dev, conn, p)
                .ok_or_else(|| format!("{}: mode not available", p.name))?;
            modes.insert(p.name.clone(), (dev, conn, mode));
            let gpu = &self.gpus[&dev];
            match gpu.connector_to_crtc.get(&conn) {
                Some(_) => {}
                None => *needs_crtc.entry(dev).or_default() += 1,
            }
        }
        for (dev, count) in &needs_crtc {
            let gpu = &self.gpus[dev];
            let freed = plan
                .iter()
                .filter(|p| !p.enabled)
                .filter_map(|p| self.locate_connector(&p.name))
                .filter(|(d, c)| d == dev && gpu.connector_to_crtc.contains_key(c))
                .count();
            let free = gpu.drm.crtcs().len() - gpu.outputs.len() + freed;
            if *count > free {
                return Err(format!("not enough CRTCs ({count} needed, {free} free)"));
            }
        }
        for p in plan.iter().filter(|p| p.enabled) {
            let (dev, conn, _) = modes[&p.name];
            if let Some(gpu) = self.gpus.get_mut(&dev)
                && let Some(crtc) = gpu.connector_to_crtc.get(&conn).copied()
                && let Some(presenter) = gpu.outputs.get_mut(&crtc)
                && presenter.transform != p.transform
            {
                presenter
                    .test_transform(p.transform)
                    .map_err(|e| format!("{}: {e}", p.name))?;
            }
        }
        if test_only {
            return Ok(());
        }

        let mut to_disable = Vec::new();
        for p in plan.iter().filter(|p| !p.enabled) {
            if let Some((dev, conn)) = self.locate_connector(&p.name)
                && let Some(gpu) = self.gpus.get_mut(&dev)
                && let Some(crtc) = gpu.connector_to_crtc.remove(&conn)
                && let Some(presenter) = gpu.outputs.remove(&crtc)
            {
                let _ = presenter.surface.clear();
                self.gamma_tables.remove(&presenter.output_id);
                to_disable.push(p.name.clone());
            }
        }

        let mut errors = Vec::new();
        for p in plan.iter().filter(|p| p.enabled) {
            let (dev, conn, _) = modes[&p.name];
            let lit = self
                .gpus
                .get(&dev)
                .and_then(|g| g.connector_to_crtc.get(&conn).copied());
            match lit {
                Some(crtc) => {
                    if let Err(e) = self.reconfigure_drm_output(state, dev, crtc, p, strict) {
                        errors.push(format!("{}: {e}", p.name));
                    }
                }
                None => {
                    if let Err(e) = self.enable_drm_output(state, dev, conn, p) {
                        errors.push(format!("{}: {e}", p.name));
                    }
                }
            }
        }

        for name in to_disable {
            state.disable_head(&name);
        }
        state.scene.damage.mark_full();
        self.mark_all_outputs_full_redraw();
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("; "))
        }
    }

    /// SDR white of every output, after the backlight setting changed.
    fn update_sdr_white(&mut self, state: &PoiseState) {
        let dimming = state.output_mgmt.hdr_dimming;
        for gpu in self.gpus.values_mut() {
            for p in gpu.outputs.values_mut() {
                let backlight = gpu
                    .connectors
                    .get(&p.connector)
                    .and_then(|m| m.backlight.as_ref());
                if p.sdr_brightness.is_none()
                    && let Some(bl) = backlight
                {
                    p.hdr.set_sdr_white(bl.sdr_white_nits(dimming));
                    p.needs_redraw |= p.hdr.is_dirty();
                }
            }
        }
    }

    fn reconfigure_drm_output(
        &mut self,
        state: &mut PoiseState,
        dev: libc::dev_t,
        crtc: crtc::Handle,
        p: &HeadPlan,
        strict: bool,
    ) -> Result<(), String> {
        let refusal = self.test_refusal(state, &p.name);
        let gpu = self.gpus.get_mut(&dev).ok_or("gpu gone")?;
        let presenter = gpu.outputs.get_mut(&crtc).ok_or("presenter gone")?;
        let backlight = gpu
            .connectors
            .get(&presenter.connector)
            .and_then(|m| m.backlight.as_ref());
        configure_hdr(presenter, state, p, backlight);
        configure_overlays(presenter, p);
        presenter.test_refusal = refusal;
        let meta = gpu.connectors.get(&presenter.connector);
        let modes = meta.map_or(&[][..], |m| &m.modes);
        let mut p = p.clone();
        // It keeps the mode it has when none of the others is taken.
        state.settle_mode(&mut p, strict, |p| {
            let mode = find_kms_mode(modes, &p.mode).ok_or("mode not available")?;
            if presenter.mode == mode {
                Ok(())
            } else {
                presenter.update_mode(mode, p.scale as f32)
            }
        })?;
        let p = &p;
        presenter.scale = p.scale as f32;
        presenter.set_transform(p.transform);
        // The next frame turns it on or off; a refusal there falls back to the fixed rate.
        presenter.vrr.configure(p.adaptive_sync);
        presenter.pending_damage.mark_full();
        presenter.needs_redraw = true;
        state.reconfigure_head(p);
        Ok(())
    }

    fn enable_drm_output(
        &mut self,
        state: &mut PoiseState,
        dev: libc::dev_t,
        conn: connector::Handle,
        p: &HeadPlan,
    ) -> Result<(), String> {
        let refusal = self.test_refusal(state, &p.name);
        let gpu = self.gpus.get_mut(&dev).ok_or("gpu gone")?;
        let res_handles = gpu
            .drm
            .resource_handles()
            .map_err(|e| format!("resource handles: {e}"))?;
        let info = gpu
            .drm
            .get_connector(conn, false)
            .map_err(|e| format!("connector: {e}"))?;
        let used: HashSet<crtc::Handle> = gpu.outputs.keys().copied().collect();
        // The CRTC that drives the connector now, if any: after a takeover it shows the last
        // Poise's frame, and moving the connector to another CRTC would need a modeset.
        let current = info
            .current_encoder()
            .and_then(|e| gpu.drm.get_encoder(e).ok())
            .and_then(|e| e.crtc())
            .filter(|c| !used.contains(c));
        let crtc_handle = current
            .or_else(|| {
                info.encoders().iter().find_map(|&enc_handle| {
                    let enc = gpu.drm.get_encoder(enc_handle).ok()?;
                    res_handles
                        .filter_crtcs(enc.possible_crtcs())
                        .into_iter()
                        .find(|c| !used.contains(c))
                })
            })
            .ok_or("no free compatible CRTC")?;
        let modes = gpu.connectors.get(&conn).map_or(&[][..], |m| &m.modes);
        let kms_mode = |p: &HeadPlan| {
            find_kms_mode(modes, &p.mode).ok_or_else(|| "mode not available".to_string())
        };
        let surface = gpu
            .drm
            .create_surface(crtc_handle, kms_mode(p)?, &[conn])
            .map_err(|e| format!("create surface: {e}"))?;
        let mut p = p.clone();
        let settled = state.settle_mode(&mut p, false, |p| {
            scanout::test_mode(&surface, kms_mode(p)?, refusal)
        });
        if let Err(err) = settled {
            // The first frame tries the last one again, now and then.
            warn!(output = %p.name, "{err}; the screen may stay dark");
        }
        let (p, mode) = (&p, kms_mode(&p)?);
        let gamma_size = gpu
            .drm
            .get_crtc(crtc_handle)
            .map_or(0, |c| c.gamma_length());
        let cursor_size = (gpu.drm.cursor_size().w, gpu.drm.cursor_size().h);
        let import_node = gpu.render_node.or(Some(gpu.node));
        let gbm = gpu.gbm.clone();
        let split = gpu.split;
        let renderer_formats = gpu.screen_formats();
        let cfg = state.output_mgmt.heads.get(&p.name).and_then(|h| {
            state
                .engine_config
                .output_config_for(&h.name, &h.identifier())
        });
        let direct_scanout = cfg.as_ref().is_none_or(|c| c.direct_scanout);
        let hw_cursor = cfg.as_ref().is_none_or(|c| c.hardware_cursor);

        let mut presenter = KmsOutputPresenter::new(
            surface,
            crtc_handle,
            conn,
            mode,
            poise_types::OutputId(0),
            p.name.clone(),
            p.scale as f32,
            direct_scanout,
            hw_cursor,
            gbm,
            split,
            import_node,
            &renderer_formats,
            cursor_size,
        );
        presenter.test_refusal = refusal;
        presenter.vrr.configure(p.adaptive_sync);
        if p.transform != OutputTransform::Normal {
            presenter.test_transform(p.transform)?;
            presenter.set_transform(p.transform);
        }
        let pretend = self.pretend_hdr;
        let meta = gpu.connectors.get(&conn);
        presenter.hdr = ConnectorHdrState::probe(
            &gpu.drm,
            conn,
            pretend
                .map(|_| PretendHdr::display())
                .or_else(|| meta.and_then(|m| m.hdr)),
            pretend,
            presenter.has_10bit_format(),
        );
        configure_hdr(
            &mut presenter,
            state,
            p,
            meta.and_then(|m| m.backlight.as_ref()),
        );
        configure_overlays(&mut presenter, p);
        if p.hdr == Some(true) && !presenter.hdr.supported() {
            info!(output = %p.name, "`hdr on`, but the screen does not take HDR10; it stays SDR");
        }
        if let Some(h) = state.output_mgmt.heads.get_mut(&p.name) {
            h.caps.gamma_size = gamma_size;
        }
        let output_id = state.enable_head(p).ok_or("head vanished while enabling")?;
        presenter.output_id = output_id;
        // Once only: the same output plugged in again later starts on as usual.
        let stays_off = self
            .takeover
            .as_mut()
            .is_some_and(|t| t.outputs_off.remove(&p.name));
        if stays_off {
            // Powered off in the last Poise: stay dark until `power on` or an idle wake-up.
            info!(output = %p.name, "taken over powered off; it stays off");
            state.report_output_power(output_id, false);
        }
        if !state.output_power(output_id) {
            presenter.power.set_wanted(false);
        }
        info!(
            output = %p.name,
            w = p.mode.width,
            h = p.mode.height,
            refresh_mhz = p.mode.refresh_mhz,
            scale = p.scale,
            transform = p.transform.sway_name(),
            x = p.position.0,
            y = p.position.1,
            "enabled DRM output"
        );
        if let Some(gpu) = self.gpus.get_mut(&dev) {
            gpu.connector_to_crtc.insert(conn, crtc_handle);
            gpu.outputs.insert(crtc_handle, presenter);
        }
        Ok(())
    }

    /// `poise_test_refuse_modes`, on a seat for tests only.
    fn test_refusal(&self, state: &PoiseState, name: &str) -> Option<TestRefusal> {
        let refusals = &state.output_mgmt.test_refusals;
        refusals
            .get(name)
            .filter(|_| self.test_session_switches)
            .copied()
    }

    /// `poise_test_bad_link`: look at the connectors as after a hotplug event.
    pub(super) fn take_test_bad_links(&mut self, state: &mut PoiseState) {
        let ports = std::mem::take(&mut state.output_mgmt.test_bad_links);
        if !self.test_session_switches {
            warn!("poise_test_bad_link needs LIBSEAT_BACKEND=noop; ignored");
            return;
        }
        self.test_bad_links = ports;
        if let Some(dev) = self.primary_gpu_id {
            self.scan_gpu_connectors(state, dev);
        }
    }

    /// `poise_test_monitor`: from now on this monitor seems to be on its port.
    pub(super) fn take_test_monitors(&mut self, state: &mut PoiseState) {
        for monitor in std::mem::take(&mut state.output_mgmt.test_monitors) {
            if !self.test_session_switches {
                warn!("poise_test_monitor needs LIBSEAT_BACKEND=noop; ignored");
                continue;
            }
            self.test_monitors.insert(monitor.port.clone(), monitor);
            if let Some(dev) = self.primary_gpu_id {
                self.scan_gpu_connectors(state, dev);
            }
        }
    }
}

/// Take the `hdr` and `sdr_brightness` settings over; the next frame acts on them.
fn configure_hdr(
    presenter: &mut KmsOutputPresenter,
    state: &PoiseState,
    p: &HeadPlan,
    backlight: Option<&NitsBacklight>,
) {
    presenter.sdr_brightness = p.sdr_brightness;
    presenter.hdr.set_setting(p.hdr);
    presenter
        .hdr
        .set_sdr_white(p.sdr_brightness.unwrap_or_else(|| {
            backlight.map_or(DEFAULT_SDR_WHITE_NITS, |b| {
                b.sdr_white_nits(state.output_mgmt.hdr_dimming)
            })
        }));
}

/// Take the `overlays` setting over; the next frame acts on it.
fn configure_overlays(presenter: &mut KmsOutputPresenter, p: &HeadPlan) {
    use smithay::reexports::drm::Device as _;
    let driver = presenter.surface.device_fd().get_driver().ok();
    let driver = driver.map(|d| d.name().to_string_lossy().into_owned());
    let on = overlays_wanted(p.overlays, driver.as_deref().unwrap_or_default());
    if std::mem::replace(&mut presenter.overlays_enabled, on) != on {
        info!(output = %p.name, on, driver, "hardware overlays");
    }
}

/// `overlays on|off`, else on. With NVIDIA's own driver flips that used overlays never came
/// ([QUIRKS.md](../../../../docs/internals/QUIRKS.md)), so there it has to be asked for.
fn overlays_wanted(setting: Option<bool>, driver: &str) -> bool {
    setting.unwrap_or(driver != "nvidia-drm")
}

/// Read a KMS object property's raw value by name.
pub(super) fn object_property<D: ControlDevice>(
    drm: &D,
    object: impl smithay::reexports::drm::control::ResourceHandle,
    name: &str,
) -> Option<u64> {
    object_property_handle(drm, object, name).map(|(_, value)| value)
}

/// The same with the property's handle, to write it.
pub(super) fn object_property_handle<D: ControlDevice>(
    drm: &D,
    object: impl smithay::reexports::drm::control::ResourceHandle,
    name: &str,
) -> Option<(property::Handle, u64)> {
    let props = drm.get_properties(object).ok()?;
    let (handles, values) = props.as_props_and_values();
    handles.iter().zip(values).find_map(|(h, v)| {
        let info = drm.get_property(*h).ok()?;
        (info.name().to_str().ok()? == name).then_some((*h, *v))
    })
}

fn connector_edid(drm: &DrmDevice, conn: connector::Handle) -> Option<Vec<u8>> {
    object_property(drm, conn, "EDID")
        .filter(|&blob| blob != 0)
        .and_then(|blob| drm.get_property_blob(blob).ok())
}

/// Tell the loop when the backlight setting changes. The source ends with the backlight.
fn watch_backlight(loop_handle: &LoopHandle<'static, PoiseState>, name: &str, path: &Path) {
    use calloop::generic::Generic;
    use calloop::{Interest, Mode as PollMode, PostAction};
    let added = std::fs::File::open(path)
        .map_err(|e| e.to_string())
        .and_then(|file| {
            // sysfs is always readable, so level triggering would never sleep; a change wakes an
            // edge-triggered poll once.
            let source = Generic::new(file, Interest::READ, PollMode::Edge);
            loop_handle
                .insert_source(source, |_, file, state| {
                    use std::io::{Read, Seek};
                    // SAFETY: the file is read, not dropped or replaced.
                    let file = unsafe { file.get_mut() };
                    let mut text = String::new();
                    if file.rewind().is_err() || file.read_to_string(&mut text).is_err() {
                        return Ok(PostAction::Remove);
                    }
                    state.output_mgmt.backlight_changed = true;
                    Ok(PostAction::Continue)
                })
                .map_err(|e| e.error.to_string())
        });
    if let Err(err) = added {
        warn!(output = %name, "cannot watch the backlight: {err}");
    }
}

/// The timing on the connector for a mode of the plan.
fn find_kms_mode(modes: &[Mode], want: &OutputModeInfo) -> Option<Mode> {
    modes
        .iter()
        .filter(|m| {
            let (w, h) = m.size();
            u32::from(w) == want.width && u32::from(h) == want.height
        })
        .min_by_key(|m| mode_refresh_mhz(m).abs_diff(want.refresh_mhz))
        .copied()
}

pub(super) fn mode_info(mode: &Mode) -> OutputModeInfo {
    let c = ModeCandidate::from_drm_mode(mode);
    OutputModeInfo {
        width: c.width,
        height: c.height,
        refresh_mhz: c.refresh_mhz,
        preferred: c.preferred,
    }
}

/// Build the head description of a connected connector (modes, EDID identity, caps).
fn describe_connector(
    drm: &DrmDevice,
    res: &ResourceHandles,
    conn: connector::Handle,
    info: &connector::Info,
    name: &str,
    kms_modes: &[Mode],
    edid: Option<&[u8]>,
) -> HeadInfo {
    let mut modes: Vec<OutputModeInfo> = Vec::new();
    for m in kms_modes {
        let mi = mode_info(m);
        if !modes.iter().any(|x| {
            x.width == mi.width && x.height == mi.height && x.refresh_mhz == mi.refresh_mhz
        }) {
            modes.push(mi);
        }
    }
    let candidates: Vec<ModeCandidate> =
        kms_modes.iter().map(ModeCandidate::from_drm_mode).collect();
    let preferred = select_mode_index(&candidates, None).map(|i| candidates[i]);
    let phys_mm = info.size().unwrap_or((0, 0));
    let auto_scale = preferred.map_or(1.0, |p| {
        f64::from(resolve_output_scale((p.width, p.height), phys_mm, None))
    });

    let edid = edid.and_then(edid::parse_edid).unwrap_or_default();

    let crtcs: Vec<crtc::Handle> = info
        .encoders()
        .iter()
        .filter_map(|&e| drm.get_encoder(e).ok())
        .flat_map(|enc| res.filter_crtcs(enc.possible_crtcs()))
        .collect();
    let rotation = crtcs.iter().any(|c| {
        drm.planes(c).is_ok_and(|planes| {
            planes.primary.iter().any(|p| {
                drm.get_properties(p.handle).is_ok_and(|props| {
                    props.as_props_and_values().0.iter().any(|h| {
                        drm.get_property(*h)
                            .is_ok_and(|i| i.name().to_str() == Ok("rotation"))
                    })
                })
            })
        })
    });
    let gamma_size = crtcs
        .first()
        .and_then(|c| drm.get_crtc(*c).ok())
        .map_or(0, |c| c.gamma_length());
    let vrr_capable = object_property(drm, conn, "vrr_capable") == Some(1);

    HeadInfo {
        name: name.to_string(),
        make: if edid.make.is_empty() {
            "Unknown".to_string()
        } else {
            edid.make
        },
        model: if edid.model.is_empty() {
            name.to_string()
        } else {
            edid.model
        },
        serial: edid.serial,
        physical_mm: (phys_mm.0 as i32, phys_mm.1 as i32),
        modes,
        current_mode: None,
        enabled: false,
        position: (0, 0),
        transform: OutputTransform::Normal,
        scale: auto_scale,
        adaptive_sync: AdaptiveSync::Off,
        vrr_active: false,
        auto_scale,
        output_id: None,
        caps: HeadCaps {
            custom_modes: false,
            mode_changes: true,
            transforms: if rotation {
                HeadCaps::ALL_TRANSFORMS
            } else {
                HeadCaps::NORMAL_ONLY
            },
            adaptive_sync: vrr_capable,
            gamma_size,
            kms_hdr: true,
        },
        order: 0,
        refused: Vec::new(),
        link_failed: false,
        choose_mode: false,
    }
}

#[cfg(test)]
mod tests {
    use super::overlays_wanted;

    #[test]
    fn overlays_follow_the_setting_and_then_the_driver() {
        assert!(overlays_wanted(None, "xe") && overlays_wanted(None, ""));
        assert!(!overlays_wanted(None, "nvidia-drm"));
        assert!(overlays_wanted(Some(true), "nvidia-drm"));
        assert!(!overlays_wanted(Some(false), "xe"));
    }
}
