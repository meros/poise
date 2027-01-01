//! Screens off and on, and the colour ramps that a night light sets.

use std::time::Instant;

use smithay::reexports::drm::control::crtc;
use tracing::{error, info, warn};

use super::DrmRuntime;
use super::scanout::NightRamp;
use crate::drm::gpu_restore::GpuMemory;
use crate::outputs::HdrSwitch;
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
        if let Some(slept) = slept.filter(|_| self.devices.is_here()) {
            let direct = state.output_mgmt.hdr_switch == HdrSwitch::Direct;
            for gpu in self.gpus.values_mut() {
                // Firmware and drivers may have changed anything.
                if let Err(err) = gpu.card.forget() {
                    warn!("the card does not say what it shows: {err}");
                }
            }
            for p in self.presenters_mut() {
                let sdr_first = p.after_sleep(direct);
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
    }

    /// Hands queued `wlr-gamma-control` ramps to the screens. The next commit of each brings them.
    pub(super) fn apply_pending_gamma(&mut self, state: &mut PoiseState) {
        for change in std::mem::take(&mut state.output_mgmt.pending_gamma) {
            let ramp = match change.table {
                Some(table) => NightRamp::Set(table.into()),
                None => NightRamp::None,
            };
            for gpu in self.gpus.values_mut() {
                let mut outputs = gpu.outputs.values_mut();
                if let Some(p) = outputs.find(|p| p.output_id == change.output) {
                    p.set_ramp(&gpu.card, ramp.clone());
                }
            }
        }
    }

    /// Before a VT switch: whoever draws next gets an SDR screen.
    pub(super) fn leave_hdr(&mut self) {
        for gpu in self.gpus.values_mut() {
            for p in gpu.outputs.values_mut() {
                p.leave_hdr(&mut gpu.card);
            }
        }
    }
}
