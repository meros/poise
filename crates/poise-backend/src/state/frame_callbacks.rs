//! Which clients wait for a frame callback, and answering them.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use poise_types::{OutputId, SurfaceId, WindowId};
use serde_json::{Value, json};
use smithay::reexports::wayland_server::Resource;
use smithay::wayland::compositor::{
    SurfaceAttributes, TraversalAction, with_states, with_surface_tree_downward,
};
use tracing::warn;

use super::PoiseState;
use crate::desktop_compat::monotonic_now;
use crate::frame_waits::WaitsFor;

/// A window is filmed when its new pictures are at most this far apart.
const FILMED_WITHIN_MS: u64 = 100;

/// The windows that clients take pictures of, one after the other.
#[derive(Debug, Default)]
pub(crate) struct Filmed {
    /// When a client last got a new picture of each window, in `now_ms`.
    given_at: BTreeMap<WindowId, u64>,
    /// Those that draw their next picture in the next frame, before it is asked for.
    may_draw: BTreeSet<WindowId>,
}

impl Filmed {
    pub(crate) fn forget(&mut self, window: WindowId) {
        self.given_at.remove(&window);
        self.may_draw.remove(&window);
    }
}

impl PoiseState {
    /// The surfaces whose clients draw at the pace of `output_id`: those visible on it, and its
    /// windows out of sight that a client waits for a new picture of (a pinned workspace) or films
    /// ([`Self::gave_new_picture`]). Such a window draws as often as its pictures are asked for,
    /// and not at all under a lock.
    ///
    /// On an output that is off nobody sees anything, so its windows and panels wait until it is
    /// on, like those of a hidden workspace. The lock draws there too: one that fades out before
    /// it unlocks would never unlock.
    fn drawing_surfaces_on_output(&self, output_id: OutputId) -> poise_scene::SurfaceSet {
        let mut surfaces = poise_scene::SurfaceSet::default();
        if !self.output_off(output_id) {
            surfaces = self.visible_surfaces_on_output(output_id);
            self.leave_views_to_their_pace(output_id, &mut surfaces);
        } else if let Some(lock) = self.lock_screens.surfaces.get(&output_id) {
            self.collect_surface_with_subsurfaces(*lock, &mut surfaces);
        }
        if !self.is_session_locked() {
            let filmed = self.filmed.borrow();
            let next = filmed.may_draw.iter().copied();
            for window in self.captures.awaited_windows().chain(next) {
                if self.pace_output(window) == Some(output_id)
                    && let Some(sid) = self.window_surface_id(window)
                {
                    self.collect_surface_with_subsurfaces(sid, &mut surfaces);
                }
            }
        }
        surfaces
    }

    /// The output at whose pace `window` draws while it is captured.
    fn pace_output(&self, window: WindowId) -> Option<OutputId> {
        (self.window_plan(window).and_then(|p| p.output))
            .filter(|o| self.outputs.contains_key(o))
            .or(self.primary_output_id)
    }

    /// A client got a new picture of `window`. Of one that is filmed the next picture is asked for
    /// soon, so the window draws it already in the next frame: waiting for the question costs a
    /// frame for every picture, and a video at 60 is seen at 30.
    ///
    /// One picture now and then does not count: the window would draw once more for nobody, and
    /// the next picture would show that old state.
    pub(crate) fn gave_new_picture(&self, window: WindowId) {
        let now = self.now_ms();
        let mut filmed = self.filmed.borrow_mut();
        let last = filmed.given_at.insert(window, now);
        if last.is_some_and(|at| now.saturating_sub(at) <= FILMED_WITHIN_MS) {
            filmed.may_draw.insert(window);
        }
    }

    /// Fire `wl_surface.frame` callbacks ONLY for surfaces that draw at the pace of `output_id`
    /// (visible on it, or captured out of sight), stamped with `time_ms` (real kernel VBlank millisecond timestamp on DRM/KMS).
    pub fn send_frame_callbacks_for_output(&self, output_id: OutputId, time_ms: u32) {
        self.callbacks_may_have_changed();
        let surfaces = self.drawing_surfaces_on_output(output_id);
        (self.filmed.borrow_mut().may_draw).retain(|w| self.pace_output(*w) != Some(output_id));
        let waited = self.resizes_waiting_for_callback();
        for sid in surfaces {
            let Some(wl_surf) = self.clients.surfaces.object(sid) else {
                continue;
            };
            if !wl_surf.is_alive() {
                continue;
            }
            let answered = with_states(wl_surf, |states| {
                let mut attrs = states.cached_state.get::<SurfaceAttributes>();
                let waiting = attrs.current().frame_callbacks.drain(..);
                waiting.map(|cb| cb.done(time_ms)).count() > 0
            });
            if answered {
                self.frame_waits.borrow_mut().answered(sid, self.now_ms());
            }
        }
        for window in waited {
            if !self.window_waits_for_callback(window) {
                (self.resize_times.borrow_mut()).callback(window, monotonic_now());
            }
        }
    }

    /// The windows with a new size on its way that wait for a frame callback.
    fn resizes_waiting_for_callback(&self) -> Vec<WindowId> {
        let mut windows = self.resize_times.borrow().windows();
        windows.retain(|w| self.window_waits_for_callback(*w));
        windows
    }

    /// Whether `window` waits for a frame callback, on any of its surfaces.
    pub(crate) fn window_waits_for_callback(&self, window: WindowId) -> bool {
        let Some(root) = self.window_object(window) else {
            return false;
        };
        let waits = std::cell::Cell::new(false);
        with_surface_tree_downward(
            root,
            (),
            |_, _, ()| TraversalAction::DoChildren(()),
            |_, states, ()| {
                let mut attrs = states.cached_state.get::<SurfaceAttributes>();
                if !attrs.current().frame_callbacks.is_empty() {
                    waits.set(true);
                }
            },
            |_, _, ()| !waits.get(),
        );
        waits.get()
    }

    /// Answer the frame callbacks of `window` now, without a frame: it has another size, or
    /// it comes into sight, and many apps draw only after this. Otherwise one in sight is answered
    /// by its output's next frame; an answer here as well would let an app that draws on every
    /// callback run faster than the screen.
    ///
    /// Never sooner than one refresh after the last answer here, for the same reason. It then has
    /// its answer when it shows.
    pub(crate) fn let_draw_now(&mut self, window: WindowId) {
        let Some(root) = self.window_object(window).cloned() else {
            return;
        };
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
            |surface, states, ()| {
                let mut attrs = states.cached_state.get::<SurfaceAttributes>();
                let waiting = attrs.current().frame_callbacks.drain(..);
                if waiting.map(|cb| cb.done(time_ms)).count() > 0 {
                    answered.set(true);
                    if let Some(sid) = self.clients.surfaces.id(surface) {
                        self.frame_waits.borrow_mut().answered(sid, now);
                    }
                }
            },
            |_, _, ()| true,
        );
        if answered.get() {
            self.draws_at_once.remove(&window);
            self.let_draw_at.insert(window, now);
            (self.resize_times.borrow_mut()).callback(window, monotonic_now());
            self.callbacks_may_have_changed();
        }
    }

    /// A commit of `window` took effect. While it has not drawn the size it was told, a callback
    /// that it asks for is answered at once, one for each change: GTK asks after the configure,
    /// and an app in the middle of a picture asks with that one.
    pub(crate) fn let_draw_its_size(&mut self, window: WindowId) {
        if !self.draws_at_once.contains(&window) {
            return;
        }
        if self.transactions.lags(window) {
            self.let_draw_now(window);
        } else {
            self.draws_at_once.remove(&window);
        }
    }

    /// Whether a surface visible on `output_id` waits for a `wl_surface.frame` callback.
    #[must_use]
    pub fn has_frame_callbacks_waiting(&self, output_id: OutputId) -> bool {
        self.drawing_surfaces_on_output(output_id)
            .into_iter()
            .filter_map(|sid| self.clients.surfaces.object(sid))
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

    /// `root` and its subsurfaces.
    pub(crate) fn surfaces_of_window(&self, root: SurfaceId) -> Vec<SurfaceId> {
        let mut parts = poise_scene::SurfaceSet::default();
        self.collect_surface_with_subsurfaces(root, &mut parts);
        parts.into_iter().collect()
    }

    /// In how long a surface has waited to draw for too long. `None` when none waits.
    pub(crate) fn next_long_wait(&self) -> Option<Duration> {
        let due = self.frame_waits.borrow().next_due(self.now_ms());
        due.map(Duration::from_millis)
    }

    /// Say which windows in sight stand still, and what they wait for.
    ///
    /// A buffer that an app has replaced should be back long ago, whoever holds it. Everything is
    /// gone over and drawn once more then, so that whoever holds an old picture takes the new one.
    pub(crate) fn tell_long_waits(&mut self) {
        let now = self.now_ms();
        loop {
            let Some(stuck) = self.frame_waits.borrow_mut().take_due(now) else {
                return;
            };
            let mut root = stuck.surface;
            while let Some(part) = self.subsurfaces.get(&root) {
                root = part.parent_surface;
            }
            let Some(&window) = self.surface_to_window.get(&root) else {
                continue;
            };
            let Some(waited_ms) = self.frame_waits.borrow().stands_still(window, stuck, now) else {
                continue;
            };
            warn!(
                %window,
                app = self.world.window(window).map(|w| w.app_id.as_str()),
                waited_ms,
                waits = %self.frame_wait_json(window, root, now),
                "a window in sight stands still: it waits for {}",
                stuck.waits_for.name()
            );
            if stuck.waits_for == WaitsFor::OldBuffer {
                self.scene_sync_pending = true;
                self.flush_scene_sync();
                self.scene.damage.mark_full();
            }
        }
    }

    /// What each window waits for, for the dump.
    pub(crate) fn frame_waits_json(&self) -> Value {
        let now = self.now_ms();
        let windows: BTreeMap<_, _> = self.window_toplevels.iter().collect();
        let windows = windows.into_iter();
        windows
            .map(|(&window, &root)| self.frame_wait_json(window, root, now))
            .collect()
    }

    fn frame_wait_json(&self, window: WindowId, root: SurfaceId, now: u64) -> Value {
        let parts = self.surfaces_of_window(root);
        let mut says = self.frame_waits.borrow().json(window, &parts, now);
        let buffers = self.committed_buffers.values();
        let kept = buffers.filter(|b| parts.contains(&b.surface_id)).count();
        says["app"] = json!(self.world.window(window).map(|w| &w.app_id));
        says["told_suspended"] = json!(self.clients.planned(root).map(|state| state.suspended));
        says["buffers_kept"] = json!(kept);
        says["sizes_answered"] = json!(self.clients.answers(root).map(|a| a.all));
        says["output"] = json!(
            self.window_plan(window)
                .and_then(|p| p.output)
                .map(|o| o.raw())
        );
        says
    }

    fn scan_pending_frame_callbacks(&self) -> bool {
        self.clients.surfaces.iter().any(|(sid, wl_surf)| {
            if !wl_surf.is_alive() {
                return false;
            }
            let has_frame = with_states(wl_surf, |states| {
                let mut attrs = states.cached_state.get::<SurfaceAttributes>();
                !attrs.current().frame_callbacks.is_empty()
            });
            has_frame || self.clients.waits_to_be_shown(sid)
        })
    }
}
