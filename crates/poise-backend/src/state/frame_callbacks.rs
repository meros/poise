//! Which clients wait for a frame callback, and answering them.

use poise_types::{OutputId, WindowId};
use smithay::reexports::wayland_server::Resource;
use smithay::wayland::compositor::{
    SurfaceAttributes, TraversalAction, with_states, with_surface_tree_downward,
};
use smithay::wayland::presentation::PresentationFeedbackCachedState;

use super::PoiseState;

impl PoiseState {
    /// The surfaces whose clients draw at the pace of `output_id`: those visible on it, and its
    /// windows out of sight that a client waits for a new picture of (a pinned workspace). Such a
    /// window draws as often as its pictures are asked for, and not at all under a lock.
    fn drawing_surfaces_on_output(&self, output_id: OutputId) -> poise_scene::SurfaceSet {
        let mut surfaces = self.visible_surfaces_on_output(output_id);
        if !self.is_session_locked() {
            for window in self.screencopy.awaited_windows() {
                let output = (self.window_plan(window).and_then(|p| p.output))
                    .filter(|o| self.outputs.contains_key(o))
                    .or(self.primary_output_id);
                if output == Some(output_id)
                    && let Some(sid) = self.window_surface_id(window)
                {
                    self.collect_surface_with_subsurfaces(sid, &mut surfaces);
                }
            }
        }
        surfaces
    }

    /// Fire `wl_surface.frame` callbacks ONLY for surfaces that draw at the pace of `output_id`
    /// (visible on it, or captured out of sight), stamped with `time_ms` (real kernel VBlank millisecond timestamp on DRM/KMS).
    pub fn send_frame_callbacks_for_output(&self, output_id: OutputId, time_ms: u32) {
        self.callbacks_may_have_changed();
        for sid in self.drawing_surfaces_on_output(output_id) {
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

    /// Answer the frame callbacks of `window` now, without a frame: it is out of sight and has
    /// another size, or it comes into sight, and many apps draw only after this. One in sight is
    /// answered by its output's next frame; an answer here as well would let an app that draws on
    /// every callback run faster than the screen.
    ///
    /// Never sooner than one refresh after the last answer here, for the same reason. It then has
    /// its answer when it shows.
    pub(crate) fn let_draw_now(&mut self, window: WindowId) {
        let Some(root) = self.window_toplevels.get(&window) else {
            return;
        };
        let root = root.wl_surface().clone();
        let output = self.window_plan(window).and_then(|p| p.output);
        let refresh_mhz = output
            .and_then(|id| self.world.output(id))
            .map_or(60_000, |o| o.refresh_mhz.max(1));
        let refresh_ms = 1_000_000_u64.div_ceil(u64::from(refresh_mhz.unsigned_abs()));
        let now = self.now_ms();
        let last = self.let_draw_at.get(&window);
        if last.is_some_and(|at| now.saturating_sub(*at) < refresh_ms) {
            return;
        }
        let time_ms = now as u32;
        let answered = std::cell::Cell::new(false);
        with_surface_tree_downward(
            &root,
            (),
            |_, _, ()| TraversalAction::DoChildren(()),
            |_, states, ()| {
                let mut attrs = states.cached_state.get::<SurfaceAttributes>();
                for cb in attrs.current().frame_callbacks.drain(..) {
                    cb.done(time_ms);
                    answered.set(true);
                }
            },
            |_, _, ()| true,
        );
        if answered.get() {
            self.let_draw_at.insert(window, now);
            self.callbacks_may_have_changed();
        }
    }

    /// Whether a surface visible on `output_id` waits for a `wl_surface.frame` callback.
    #[must_use]
    pub fn has_frame_callbacks_waiting(&self, output_id: OutputId) -> bool {
        self.drawing_surfaces_on_output(output_id)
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
