//! Screens off and on, and the colour ramps that a night light sets.

use std::sync::Arc;
use std::time::Instant;

use smithay::reexports::drm::control::{Device as ControlDevice, crtc};
use tracing::{error, info, warn};

use super::DrmRuntime;
use crate::drm::gpu_restore::GpuMemory;
use crate::state::PoiseState;

impl DrmRuntime {
    /// After a sleep, set up every screen again. Called before [`Self::apply_output_power`]: the lid
    /// or a key may light a screen in the same turn of the loop.
    pub(super) fn notice_sleep(&mut self, state: &mut PoiseState) {
        let pretended = std::mem::take(&mut state.test_sleep) && self.test_session_switches;
        let slept = self
            .sleep_watch
            .slept()
            .or(pretended.then_some(std::time::Duration::ZERO));
        // Away on another console, the return does more than this.
        if let Some(slept) = slept.filter(|_| self.session_active) {
            for p in self.presenters_mut() {
                let sdr_first = p.after_sleep();
                info!(
                    output = %p.name,
                    slept_ms = slept.as_millis() as u64,
                    lit = p.power.lit(),
                    sdr_first,
                    "the computer slept; setting up the screen again"
                );
            }
        }
        let now = Instant::now();
        for p in self.presenters_mut() {
            p.needs_redraw |= p.hdr.sdr_first_is_over(now);
        }
    }

    /// Take over `output <name> power on|off` requests and disable the CRTCs that are due.
    pub(super) fn apply_output_power(&mut self, state: &mut PoiseState) {
        if state.pending_output_power.iter().any(|(_, on)| *on)
            && !self.presenters().any(|p| p.power.lit())
        {
            // What the kernel pushed out meanwhile comes back in the first frame, which waits.
            let memory = self.primary_gpu_memory();
            info!(
                gpu_total_kib = memory.map(|m| m.total_kib),
                gpu_evicted_kib = memory.map(GpuMemory::evicted_kib),
                "lighting the screens"
            );
        }
        for (oid, on) in std::mem::take(&mut state.pending_output_power) {
            if !on {
                state.failed_to_light.remove(&oid);
            }
            for p in self.presenters_mut().filter(|p| p.output_id == oid) {
                p.power.set_wanted(on);
            }
        }
        let mut went_dark = false;
        let screens = self.gpus.values_mut().flat_map(|gpu| {
            let card = &mut gpu.card;
            gpu.outputs
                .values_mut()
                .map(move |p| (p.turn_off_if_due(card), p))
        });
        for (dark, p) in screens {
            match dark {
                Ok(false) => {}
                Ok(true) => {
                    info!(output = %p.name, "output powered off");
                    went_dark = true;
                }
                Err(err) => {
                    error!(output = %p.name, "power off failed, the screen stays on: {err}");
                    state.report_output_power(p.output_id, true);
                }
            }
        }
        if went_dark {
            // A pending lock may have waited for this screen only, and no vblank will follow.
            self.try_confirm_lock(state);
        }
    }

    /// An output that was dark got its first frame, or the commit failed.
    pub(super) fn after_power_on(
        &mut self,
        state: &mut PoiseState,
        dev_id: libc::dev_t,
        crtc: crtc::Handle,
    ) {
        let Some(p) = self
            .gpus
            .get_mut(&dev_id)
            .and_then(|g| g.outputs.get_mut(&crtc))
        else {
            return;
        };
        let (oid, lit) = (p.output_id, p.power.lit());
        if lit {
            state.failed_to_light.remove(&oid);
        } else {
            // Nobody switched it off: the next Poise must try it, not leave it dark.
            state.failed_to_light.insert(oid);
        }
        // IPC tells the truth, so whatever wakes the screens asks again for one that stayed dark.
        state.report_output_power(oid, lit);
        if !lit {
            let wait = p.power.power_on_failed(Instant::now());
            warn!(output = %p.name, retry_in_s = wait.as_secs(), "output did not light up");
            return;
        }
        info!(output = %p.name, "output lit");
        let stale = std::mem::take(&mut p.gamma_stale);
        if (stale || self.gamma_tables.contains_key(&oid))
            && let Err(err) = self.write_gamma(oid)
        {
            warn!(output = oid.0, "gamma after power on failed: {err}");
        }
    }

    /// Write queued `wlr-gamma-control` ramps to the CRTCs (KMS `GAMMA_LUT` via the gamma ioctl).
    pub(super) fn apply_pending_gamma(&mut self, state: &mut PoiseState) {
        for change in std::mem::take(&mut state.output_mgmt.pending_gamma) {
            match change.table {
                Some(t) => {
                    self.gamma_tables.insert(change.output, t);
                }
                None => {
                    self.gamma_tables.remove(&change.output);
                }
            }
            if self.defer_gamma_while_dark(change.output) {
                continue;
            }
            if let Err(err) = self.write_gamma(change.output) {
                warn!(output = change.output.0, "gamma update failed: {err}");
                if let Some(control) = state.output_mgmt.gamma_controls.remove(&change.output) {
                    control.failed();
                }
            }
        }
    }

    /// Remember a ramp change for an output that is off; [`Self::after_power_on`] writes it.
    fn defer_gamma_while_dark(&mut self, output: poise_types::OutputId) -> bool {
        self.presenters_mut()
            .find(|p| p.output_id == output && !p.power.lit())
            .is_some_and(|p| {
                p.gamma_stale = true;
                true
            })
    }

    /// Set the output's ramp: on the CRTC, or in Poise's own last pass while the output is HDR.
    pub(super) fn write_gamma(&mut self, output: poise_types::OutputId) -> Result<(), String> {
        let table = self.gamma_tables.get(&output);
        let mut hdr = false;
        if let Some(p) = self
            .gpus
            .values_mut()
            .flat_map(|g| g.outputs.values_mut())
            .find(|p| p.output_id == output)
        {
            hdr = p.hdr.on();
            let ramp = table.filter(|_| hdr).map(|t| Arc::from(t.as_slice()));
            p.set_hdr_ramp(ramp);
        }
        let (gpu, crtc) = self
            .gpus
            .values()
            .find_map(|g| {
                g.outputs
                    .iter()
                    .find(|(_, p)| p.output_id == output)
                    .map(|(c, _)| (g, *c))
            })
            .ok_or("output not lit")?;
        let size = gpu
            .file
            .get_crtc(crtc)
            .map_err(|e| e.to_string())?
            .gamma_length() as usize;
        if size == 0 {
            return Err("CRTC has no gamma LUT".to_string());
        }
        let table = match self.gamma_tables.get(&output).filter(|_| !hdr) {
            Some(t) if t.len() == size * 3 => t.clone(),
            Some(t) => {
                return Err(format!(
                    "ramp has {} entries, CRTC wants {}",
                    t.len(),
                    size * 3
                ));
            }
            None => identity_gamma(size),
        };
        let (r, rest) = table.split_at(size);
        let (g, b) = rest.split_at(size);
        gpu.file.set_gamma(crtc, r, g, b).map_err(|e| e.to_string())
    }

    /// Before a VT switch: whoever draws next gets an SDR screen.
    pub(super) fn leave_hdr(&mut self) {
        for p in self.presenters_mut() {
            p.hdr.leave(&p.file, p.screen.connector);
            p.needs_redraw |= p.hdr.is_dirty();
        }
    }
}

fn identity_gamma(size: usize) -> Vec<u16> {
    let ramp: Vec<u16> = (0..size)
        .map(|i| ((i * 0xffff) / (size.max(2) - 1)) as u16)
        .collect();
    let mut t = Vec::with_capacity(size * 3);
    for _ in 0..3 {
        t.extend_from_slice(&ramp);
    }
    t
}
