//! What the seat and its input devices say, for the state. Keys may also end the session or switch
//! the VT, and a device that came gets its settings.

use std::os::fd::AsFd;
use std::time::Instant;

use poise_devices::News;
use poise_types::input::{DeviceId, Input, InputEvent};
use tracing::{debug, error, info, warn};

use super::DrmRuntime;
use crate::keys::PhysicalKey;
use crate::safety;
use crate::state::PoiseState;

impl DrmRuntime {
    /// Takes all that happened to the session and its devices, in order.
    pub(super) fn take_device_news(&mut self, state: &mut PoiseState) {
        loop {
            let gpus = &self.gpus;
            let cards = gpus.values().map(|gpu| gpu.file.as_fd());
            match self.devices.next(Instant::now(), cards) {
                Some(News::Input(event)) => self.take_input(state, &event),
                Some(News::Away) => self.on_pause_session(state),
                Some(News::Back) => self.on_activate_session(state),
                None => return,
            }
        }
    }

    /// Write down what a device did, before anything is made of it.
    fn record_input(&mut self, event: &InputEvent) {
        if let Some(recorder) = &mut self.input_recorder
            && let Err(err) = recorder.write(event)
        {
            warn!("the input is no longer recorded: {err}");
            self.input_recorder = None;
        }
    }

    fn take_input(&mut self, state: &mut PoiseState, event: &InputEvent) {
        self.record_input(event);
        match &event.input {
            Input::Key { code, pressed } => {
                let (keyboard, time) = (event.device, event.time_ms());
                self.key(state, keyboard, *code, *pressed, time);
                return;
            }
            Input::Added(device) => {
                debug!(device = %device.name, "an input device came");
                state.take_input(event);
                self.set_input_device(state, event.device);
                return;
            }
            Input::Removed => {
                state.take_input(event);
                return;
            }
            Input::Switch { switch, on } => info!(trigger = switch.trigger(*on), "switch moved"),
            // While nothing is drawn, only keys (VT switch, emergency exit) and buttons (to drop
            // their releases too) are looked at; motion, scrolling and gestures would go blind.
            Input::Button { .. } => {}
            _ if state.input_held => return,
            _ => {}
        }
        let before = state.pointer_pos;
        state.take_input(event);
        // A locked pointer does not move. When it does, only the cursor of its outputs is drawn
        // again and not the screens.
        if state.pointer_pos != before {
            self.mark_cursor_dirty_for_motion(state, before, state.pointer_pos);
        }
    }

    fn key(
        &mut self,
        state: &mut PoiseState,
        keyboard: DeviceId,
        code: u32,
        pressed: bool,
        time: u32,
    ) {
        match state.physical_key(&mut self.emergency, keyboard, code, pressed, time) {
            PhysicalKey::Done => {}
            PhysicalKey::EmergencyExit => {
                error!("emergency exit chord (Ctrl+Alt+Shift+Escape) pressed; exiting");
                safety::request_shutdown();
                state.running = false;
            }
            PhysicalKey::SwitchVt(vt) => {
                self.leave_hdr();
                if let Err(err) = self.session.borrow_mut().switch_vt(vt) {
                    warn!(vt, "the console does not change: {err}");
                }
            }
        }
    }

    /// Gives a device its settings, and tells the state what it has then.
    pub(super) fn set_input_device(&mut self, state: &mut PoiseState, id: DeviceId) {
        if let Some(in_force) = self.devices.set(id, &state.input_settings(id)) {
            state.input_device_set(id, in_force);
        }
    }
}
