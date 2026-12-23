//! Which clients wait for a frame callback, and answering them.

use poise_types::OutputId;
use smithay::reexports::wayland_server::Resource;
use smithay::wayland::compositor::{SurfaceAttributes, with_states};
use smithay::wayland::presentation::PresentationFeedbackCachedState;

use super::PoiseState;

impl PoiseState {
    /// Fire `wl_surface.frame` callbacks ONLY for surfaces visible on `output_id`, stamped with
    /// `time_ms` (real kernel VBlank millisecond timestamp on DRM/KMS).
    pub fn send_frame_callbacks_for_output(&self, output_id: OutputId, time_ms: u32) {
        self.callbacks_may_have_changed();
        let visible = self.visible_surfaces_on_output(output_id);
        for sid in visible {
            let Some(wl_surf) = self.surface_id_to_wl.get(&sid) else {
                continue;
            };
            if !wl_surf.is_alive() {
                continue;
            }
            with_states(wl_surf, |states| {
                let mut attrs = states.cached_state.get::<SurfaceAttributes>();
                for cb in attrs.current().frame_callbacks.drain(..) {
                    cb.done(time_ms);
                }
            });
        }
    }

    /// Whether a surface visible on `output_id` waits for a `wl_surface.frame` callback.
    #[must_use]
    pub fn has_frame_callbacks_waiting(&self, output_id: OutputId) -> bool {
        self.visible_surfaces_on_output(output_id)
            .into_iter()
            .filter_map(|sid| self.surface_id_to_wl.get(&sid))
            .filter(|wl_surf| wl_surf.is_alive())
            .any(|wl_surf| {
                with_states(wl_surf, |states| {
                    let mut attrs = states.cached_state.get::<SurfaceAttributes>();
                    !attrs.current().frame_callbacks.is_empty()
                })
            })
    }

    /// Fire `wl_surface.frame` callbacks across outputs (used by headless/nested/offscreen loops).
    pub fn send_frame_callbacks(&self) {
        let time_ms = self.now_ms() as u32;
        for &output_id in self.outputs.keys() {
            self.send_frame_callbacks_for_output(output_id, time_ms);
        }
    }

    /// Returns `true` if any alive surface currently has a pending `wl_surface.frame` callback or
    /// `wp_presentation_feedback` waiting for a frame completion.
    #[must_use]
    pub fn has_pending_frame_callbacks(&self) -> bool {
        if let Some(kept) = self.pending_callbacks_kept.get() {
            return kept;
        }
        let pending = self.scan_pending_frame_callbacks();
        self.pending_callbacks_kept.set(Some(pending));
        pending
    }

    /// Something that can add or answer frame callbacks or presentation feedback happened.
    pub(crate) fn callbacks_may_have_changed(&self) {
        self.pending_callbacks_kept.set(None);
    }

    fn scan_pending_frame_callbacks(&self) -> bool {
        self.surface_id_to_wl.values().any(|wl_surf| {
            if !wl_surf.is_alive() {
                return false;
            }
            with_states(wl_surf, |states| {
                let has_frame = !states
                    .cached_state
                    .get::<SurfaceAttributes>()
                    .current()
                    .frame_callbacks
                    .is_empty();
                let has_pres = !states
                    .cached_state
                    .get::<PresentationFeedbackCachedState>()
                    .current()
                    .callbacks
                    .is_empty();
                has_frame || has_pres
            })
        })
    }
}
