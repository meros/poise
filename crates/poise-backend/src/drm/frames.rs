//! When each screen draws: after a refresh, and only when something on it changed.
//!
//! [`super::scanout`] draws one frame and shows it; here is what decides that it is time.

use std::time::{Duration, Instant};

use poise_math::{Point, Rect};
use smithay::backend::drm::{DrmEvent, DrmEventMetadata, DrmEventTime};
use smithay::reexports::drm::control::crtc;
use smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback;
use tracing::{debug, error, info, warn};

use super::connectors::mode_info;
use super::{DARK_FRAME_INTERVAL, DrmRuntime, health, scanout, stall_watch};
use crate::drm::output::{mode_refresh_mhz, mode_vblank};
use crate::drm::scanout::KmsOutputPresenter;
use crate::drm::turns::{Mine, Other};
use crate::memory_pressure::memory_pressure;
use crate::nested::flush_pending_shm_uploads_gles;
use crate::protocols::screencopy::record_damage;
use crate::renderer::ScreenRenderer;
use crate::spring_clock::refresh_before;
use crate::stall;
use crate::state::PoiseState;

/// At most one slow frame log per output in this time.
const SLOW_FRAME_LOG_INTERVAL: Duration = Duration::from_secs(10);

/// A frame this slow is logged with where its time went.
const SLOW_FRAME: Duration = Duration::from_millis(250);

/// Conservative cursor bounding-box margin in logical pixels for multi-output cursor hit-testing.
const CURSOR_HIT_MARGIN: f32 = 128.0;

/// The program that drew `buffer`, for the log.
fn client_name(state: &PoiseState, buffer: u64) -> String {
    let program = state
        .committed_buffers
        .get(&buffer)
        .and_then(|record| {
            state.pid_of(&wayland_server::Resource::client(&*record.renderer_buffer)?)
        })
        .map(|pid| {
            let name = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
            format!("{}[{pid}]", name.trim())
        });
    program.unwrap_or_else(|| "unknown".into())
}

impl DrmRuntime {
    pub(super) fn handle_drm_event(
        &mut self,
        state: &mut PoiseState,
        dev_id: libc::dev_t,
        event: DrmEvent,
        metadata: Option<DrmEventMetadata>,
    ) {
        match event {
            DrmEvent::VBlank(crtc_handle) => {
                // Whatever made another output's commit busy on this device may be done now.
                if let Some(gpu) = self.gpus.get_mut(&dev_id) {
                    for presenter in gpu.outputs.values_mut() {
                        presenter.stats.vblank_on_device();
                    }
                }
                // Real kernel VBlank timestamp + accurate per-output presentation flags.
                let (timestamp, hw_seq, has_hw_clock) = match metadata {
                    Some(meta) => match meta.time {
                        DrmEventTime::Monotonic(ts) => (ts, Some(u64::from(meta.sequence)), true),
                        DrmEventTime::Realtime(_) => (
                            crate::desktop_compat::monotonic_now(),
                            Some(u64::from(meta.sequence)),
                            false,
                        ),
                    },
                    None => (crate::desktop_compat::monotonic_now(), None, false),
                };
                let kernel_flip = has_hw_clock.then_some(timestamp);
                let info = self
                    .gpus
                    .get_mut(&dev_id)
                    .and_then(|gpu| gpu.outputs.get_mut(&crtc_handle))
                    .map(|presenter| {
                        let was_direct = presenter.on_vblank(kernel_flip);
                        let frame = health::refresh_period(mode_refresh_mhz(&presenter.mode));
                        (
                            presenter.output_id,
                            was_direct,
                            presenter.needs_work(),
                            frame,
                        )
                    });
                let Some((output_id, was_direct_scanout, mut should_render, frame)) = info else {
                    return;
                };

                (state.resize_times.borrow_mut()).shown(Some(output_id), timestamp);
                self.try_confirm_lock(state);

                let mut flags = wp_presentation_feedback::Kind::Vsync
                    | wp_presentation_feedback::Kind::HwCompletion;
                if has_hw_clock {
                    flags |= wp_presentation_feedback::Kind::HwClock;
                }
                if was_direct_scanout {
                    flags |= wp_presentation_feedback::Kind::ZeroCopy;
                }
                let frame_time_ms = if has_hw_clock {
                    timestamp.as_millis() as u32
                } else {
                    state.now_ms() as u32
                };

                state.send_frame_callbacks_for_output(output_id, frame_time_ms);
                state.send_presentation_feedback_for_output(output_id, timestamp, hw_seq, flags);

                // Drive active animations directly from VBlank so springs run smoothly at exact
                // monitor refresh rate with zero perpetual timer wakeups.
                // While the pointer holds a window too: motion handled since the last pass moved the
                // cursor, and the frame below must show the window at that same position.
                let animating = state.scene.has_active_animations();
                let held = state.plan.dragging
                    && self.session_active
                    && self.pointer_presenter(state) == Some((dev_id, crtc_handle));
                if held && self.draw_later(dev_id, crtc_handle, kernel_flip) {
                    // Drawn by `post_dispatch` when it is due, with where the pointer is then.
                    return;
                }
                if (should_render || animating || state.look_animating())
                    && self.session_active
                    && !state.plan.dragging
                    && !state.is_session_locked()
                    && self.give_way(dev_id, crtc_handle, kernel_flip)
                {
                    return;
                }
                let started = held.then(crate::desktop_compat::monotonic_now);
                // The look's own effects too: what a pass between two refreshes made of them is
                // older than this frame.
                if self.session_active
                    && (animating || state.plan.dragging || state.look_animating())
                {
                    let dt = if state.motion_runs() {
                        let follows = self.refresh_to_follow(dev_id, crtc_handle, timestamp);
                        self.springs.to_refresh(follows, frame)
                    } else {
                        0.0
                    };
                    state.sync_scene(dt);
                    self.springs.ran(state.motion_runs());
                    state.rebase_pointer();
                    self.distribute_scene_damage(state);
                    should_render = self
                        .gpus
                        .get(&dev_id)
                        .and_then(|g| g.outputs.get(&crtc_handle))
                        .is_some_and(KmsOutputPresenter::needs_work);
                }

                if let Some(p) = self
                    .gpus
                    .get_mut(&dev_id)
                    .and_then(|g| g.outputs.get_mut(&crtc_handle))
                    .filter(|p| !p.has_changes())
                {
                    p.evenness.nothing_to_show();
                }

                if should_render && self.session_active {
                    self.render_single_output(state, dev_id, crtc_handle);
                    if let Some(read) = started {
                        self.drew_held(dev_id, crtc_handle, read);
                    }
                }
                self.end_waits(dev_id);
            }
            DrmEvent::Error(err) => {
                self.drm_errors += 1;
                error!(
                    ?dev_id,
                    total_errors = self.drm_errors,
                    "DRM device event error (GPU reset or device lost?): {err}"
                );
                if let Some(gpu) = self.gpus.get_mut(&dev_id) {
                    for presenter in gpu.outputs.values_mut() {
                        presenter.pending_damage.mark_full();
                        presenter.needs_redraw = true;
                    }
                }
            }
        }
    }

    /// The lit output that the pointer is on.
    fn pointer_presenter(&self, state: &PoiseState) -> Option<(libc::dev_t, crtc::Handle)> {
        let output = state.output_at(state.pointer_pos)?;
        self.gpus.iter().find_map(|(&dev, gpu)| {
            let (&crtc, _) = gpu
                .outputs
                .iter()
                .find(|(_, p)| p.output_id == output && p.power.lit())?;
            Some((dev, crtc))
        })
    }

    /// After a refresh at `flip`, while the pointer holds something: put the next frame of this
    /// output off, so that it shows the newest place of the pointer that the next refresh can
    /// show. `false` when it has to be drawn at once.
    fn draw_later(
        &mut self,
        dev_id: libc::dev_t,
        crtc: crtc::Handle,
        flip: Option<Duration>,
    ) -> bool {
        let presenter = self
            .gpus
            .get_mut(&dev_id)
            .and_then(|gpu| gpu.outputs.get_mut(&crtc));
        let (Some(p), Some(flip)) = (presenter, flip) else {
            return false;
        };
        // With variable refresh the screen waits for the frame, not the frame for the screen.
        if p.vrr.active() || p.vblank_pending {
            return false;
        }
        p.last_refresh = Some(flip);
        let wait = p
            .late_draw
            .wait(health::refresh_period(mode_refresh_mhz(&p.mode)));
        let since = crate::desktop_compat::monotonic_now().saturating_sub(flip);
        let left = wait.saturating_sub(since);
        if left.is_zero() {
            return false;
        }
        p.turns.go();
        p.draw_at = Some(Instant::now() + left);
        true
    }

    /// After a refresh at `flip`: put the next frame of this output off, so that another one's
    /// on the same GPU goes first ([`super::turns`]). `false` when it is drawn at once.
    fn give_way(
        &mut self,
        dev_id: libc::dev_t,
        crtc: crtc::Handle,
        flip: Option<Duration>,
    ) -> bool {
        let (Some(flip), Some(gpu), true) = (flip, self.gpus.get_mut(&dev_id), self.urgent_first)
        else {
            return false;
        };
        let others: Vec<_> = gpu
            .outputs
            .iter()
            .filter(|(c, p)| **c != crtc && p.vblank_pending && !p.vrr.active())
            .filter_map(|(_, p)| {
                let other = Other {
                    commit: p.stats.submitted_at()?,
                    drawing: p.drawing(),
                    period: health::refresh_period(mode_refresh_mhz(&p.mode)),
                    blank: mode_vblank(&p.mode),
                };
                Some((p.turns.clone(), other))
            })
            .collect();
        let Some(p) = gpu.outputs.get_mut(&crtc) else {
            return false;
        };
        if others.is_empty() || p.vrr.active() || p.vblank_pending {
            return false;
        }
        let now = crate::desktop_compat::monotonic_now();
        let period = health::refresh_period(mode_refresh_mhz(&p.mode));
        let mine = Mine {
            now,
            deadline: (flip + period).saturating_sub(mode_vblank(&p.mode)),
        };
        let others = others.iter().map(|(turns, other)| (turns, *other));
        let until = if self.test_give_way {
            Some(p.turns.wait_until(now + period / 4))
        } else {
            p.turns.give_way(mine, others)
        };
        let Some(until) = until else {
            return false;
        };
        p.last_refresh = Some(flip);
        p.draw_at = Some(Instant::now() + until.saturating_sub(now));
        true
    }

    /// An output had its turn: the frames that waited for it are due.
    fn end_waits(&mut self, dev_id: libc::dev_t) {
        let Some(gpu) = self.gpus.get_mut(&dev_id) else {
            return;
        };
        for p in gpu.outputs.values_mut() {
            if p.draw_at.is_some() && p.turns.gives_way() {
                p.draw_at = Some(Instant::now());
            }
        }
    }

    /// The outputs whose put-off frame is due now. They may draw from here on.
    pub(super) fn take_due_frames(&mut self) -> Vec<(libc::dev_t, crtc::Handle)> {
        let mut due = Vec::new();
        if self.presenters().all(|p| p.draw_at.is_none()) {
            return due;
        }
        let now = Instant::now();
        for (&dev, gpu) in &mut self.gpus {
            for (&crtc, p) in &mut gpu.outputs {
                if p.draw_at.is_some_and(|at| at <= now) {
                    p.draw_at = None;
                    due.push((dev, crtc));
                }
            }
        }
        due
    }

    /// A frame of a drag was drawn, with the pointer as it was at `read`: when it went out, note
    /// what it cost and which refresh it is for.
    pub(super) fn drew_held(&mut self, dev_id: libc::dev_t, crtc: crtc::Handle, read: Duration) {
        let Some(p) = self
            .gpus
            .get_mut(&dev_id)
            .and_then(|gpu| gpu.outputs.get_mut(&crtc))
        else {
            return;
        };
        if p.turns.go() {
            // It waited for another output, not for the pointer.
            p.last_refresh = None;
            if !p.vblank_pending && !p.has_changes() {
                p.evenness.nothing_to_show();
            }
            return;
        }
        if !p.vblank_pending {
            return;
        }
        let period = health::refresh_period(mode_refresh_mhz(&p.mode));
        let took = crate::desktop_compat::monotonic_now().saturating_sub(read);
        p.late_draw.drew(took);
        // Only right after a refresh is it known when the next one is.
        if let Some(refresh) = p.last_refresh.take() {
            let waited = read.saturating_sub(refresh);
            if waited < period {
                p.late_draw.aimed(refresh + period, read, waited);
            }
        }
    }

    /// Whether a frame for the output under the pointer comes by itself (its refresh or its
    /// timer), so that motion of what the pointer holds waits for it.
    pub(super) fn held_frame_comes(&self, state: &PoiseState) -> bool {
        state.held_motion_waits()
            && self
                .pointer_presenter(state)
                .and_then(|(dev, crtc)| self.gpus.get(&dev)?.outputs.get(&crtc))
                .is_some_and(|p| p.vblank_pending || p.draw_at.is_some())
    }

    pub(super) fn mark_all_outputs_full_redraw(&mut self) {
        for gpu in self.gpus.values_mut() {
            for presenter in gpu.outputs.values_mut() {
                presenter.pending_damage.mark_full();
                presenter.needs_redraw = true;
            }
        }
    }

    /// Mark `cursor_dirty` ONLY on outputs whose bounds intersect the old or new cursor location
    /// (or that still display a hardware cursor that must be hidden). Does NOT mark `needs_redraw`.
    pub(super) fn mark_cursor_dirty_for_motion(
        &mut self,
        state: &PoiseState,
        before: Point,
        after: Point,
    ) {
        let before_box = cursor_hit_box(before);
        let after_box = cursor_hit_box(after);
        for gpu in self.gpus.values_mut() {
            for presenter in gpu.outputs.values_mut() {
                let Some(out_rect) = state.output_rect_for(presenter.output_id) else {
                    continue;
                };
                if out_rect.intersects(before_box)
                    || out_rect.intersects(after_box)
                    || presenter.last_hardware_cursor
                {
                    presenter.cursor_dirty = true;
                }
            }
        }
    }

    /// Mark `cursor_dirty` on outputs intersecting `pos` (or currently showing a cursor) when the
    /// cursor image/shape changes.
    pub(super) fn mark_cursor_dirty_at(&mut self, state: &PoiseState, pos: Point) {
        let hit = cursor_hit_box(pos);
        for gpu in self.gpus.values_mut() {
            for presenter in gpu.outputs.values_mut() {
                let Some(out_rect) = state.output_rect_for(presenter.output_id) else {
                    continue;
                };
                if out_rect.intersects(hit) || presenter.last_hardware_cursor {
                    presenter.cursor_dirty = true;
                }
            }
        }
    }

    /// Distribute accumulated global scene damage into each output's private `pending_damage`
    /// tracker, then clear the global tracker.
    ///
    /// Because each output owns its own `pending_damage`, an output returning `WaitingVBlank`
    /// never loses its pending damage when another output renders.
    pub(super) fn distribute_scene_damage(&mut self, state: &mut PoiseState) {
        record_damage(state);
        if state.is_session_locked() && !state.lock_covers_screens() {
            // Every frame until the lock is confirmed is drawn whole on every output, so no buffer
            // keeps a part of the desktop; but only when something changed, not every turn. After
            // that the lock is damaged like any other content.
            if state.scene.damage.is_dirty() {
                self.mark_all_outputs_full_redraw();
                state.scene.damage.clear();
            }
            return;
        }
        if !state.scene.damage.is_dirty() {
            return;
        }
        for gpu in self.gpus.values_mut() {
            for presenter in gpu.outputs.values_mut() {
                let Some(out_rect) = state.output_rect_for(presenter.output_id) else {
                    continue;
                };
                let clipped = state.scene.damage.clipped(out_rect);
                if !clipped.is_empty() {
                    for r in clipped {
                        presenter.pending_damage.add_rect(r);
                    }
                    presenter.needs_redraw = true;
                }
            }
        }
        state.scene.damage.clear();
    }

    /// Upload pending `wl_shm` and `wp_single_pixel_buffer_v1` buffers into the primary GPU
    /// renderer. Client DMA-BUFs are NOT eagerly imported here — they are imported lazily inside
    /// `render_and_present` only when GLES3 actually composites them (skipping Direct Scanout).
    pub(super) fn upload_pending_shm_textures(&mut self, state: &mut PoiseState) {
        let Some(primary_id) = self.primary_gpu_id else {
            return;
        };
        let Some(gpu) = self.gpus.get_mut(&primary_id) else {
            return;
        };
        match &mut gpu.vulkan {
            Some(scene) => scene.flush_uploads(state),
            None => flush_pending_shm_uploads_gles(&mut gpu.renderer, state),
        }
    }

    /// Confirm a pending session lock once no screen shows a frame from before it. Also called
    /// without a vblank: an output can go away or be dark, and then no flip will come.
    pub(super) fn try_confirm_lock(&self, state: &mut PoiseState) {
        let since = state.session_locking_since();
        let mut shown = true;
        for presenter in self.presenters() {
            shown &= !since.is_some_and(|t| presenter.holds_back_lock(t));
        }
        // While switched away another VT has the screens; coming back starts with a new frame.
        state.confirm_session_lock(shown || !self.session_active);
    }

    /// Frame callbacks for outputs that have no flip coming: a client that asks for a frame
    /// without new content gets one when the next vblank would have been (once a second on a dark
    /// output), instead of the output redrawing to make a vblank.
    ///
    /// Since step 7a a commit that only asks for a frame draws nothing, so this is also how such a
    /// client is paced on a lit output. `state.frame_callbacks_waiting` (set by a commit that adds
    /// a callback) keeps the walk over visible surfaces out of every dispatch: once no output owes
    /// an answer it is cleared, and a callback of a surface no output draws (a hidden workspace)
    /// waits for the frame that shows it without keeping a timer running.
    pub(super) fn send_idle_frame_callbacks(&mut self, state: &mut PoiseState) {
        if !state.frame_callbacks_waiting {
            return;
        }
        let now = Instant::now();
        let time_ms = state.now_ms() as u32;
        let mut owed = false;
        for p in self.presenters_mut() {
            let Some(interval) = p.idle_frame_interval(DARK_FRAME_INTERVAL) else {
                // A flip is coming: its vblank answers them.
                continue;
            };
            if !state.has_frame_callbacks_waiting(p.output_id) {
                continue;
            }
            if now.saturating_duration_since(p.frame_done_at) >= interval {
                state.send_frame_callbacks_for_output(p.output_id, time_ms);
                p.frame_done_at = now;
            } else {
                owed = true;
            }
        }
        state.frame_callbacks_waiting = owed;
    }

    /// The refresh that a frame drawn now for this output follows on the screen, after the one at
    /// `flip`: a later one when the loop came too late for the next.
    ///
    /// Only from what is known now. A guess at how long the frame will take was wrong more often
    /// than right, and it moved the springs ahead for every other output too.
    fn refresh_to_follow(
        &self,
        dev_id: libc::dev_t,
        crtc: crtc::Handle,
        flip: Duration,
    ) -> Duration {
        let presenter = self.gpus.get(&dev_id).and_then(|g| g.outputs.get(&crtc));
        let Some(p) = presenter else {
            return flip;
        };
        if p.vrr.active() {
            // The screen waits for the frame: no refresh is ever over.
            return flip;
        }
        refresh_before(
            flip,
            crate::desktop_compat::monotonic_now() + mode_vblank(&p.mode),
            health::refresh_period(mode_refresh_mhz(&p.mode)),
        )
    }

    /// How far the springs move in a turn of the loop that no refresh drove. `due` are the outputs
    /// whose put-off frame is drawn in it.
    pub(super) fn step_between_refreshes(&mut self, due: &[(libc::dev_t, crtc::Handle)]) -> f32 {
        let frame = self.shortest_frame();
        let put_off = due.iter().find_map(|&(dev_id, crtc)| {
            let flip = self.gpus.get(&dev_id)?.outputs.get(&crtc)?.last_refresh?;
            Some(self.refresh_to_follow(dev_id, crtc, flip))
        });
        if let Some(refresh) = put_off {
            return self.springs.to_refresh(refresh, frame);
        }
        // A client drew, or the pointer moved. The next refresh moves the springs, by the time
        // until then.
        if self
            .presenters()
            .any(|p| p.vblank_pending || p.draw_at.is_some())
        {
            return 0.0;
        }
        self.springs
            .to_now(crate::desktop_compat::monotonic_now(), frame)
    }

    /// One frame of the fastest output, for a tick that no one output's vblank drove.
    fn shortest_frame(&self) -> Duration {
        self.gpus
            .values()
            .flat_map(|gpu| gpu.outputs.values())
            .map(|p| health::refresh_period(mode_refresh_mhz(&p.mode)))
            .min()
            .unwrap_or_else(|| health::refresh_period(0))
    }

    pub(super) fn any_output_vblank_pending(&self) -> bool {
        self.gpus
            .values()
            .any(|gpu| gpu.outputs.values().any(|p| p.vblank_pending))
    }

    pub(super) fn any_output_needs_work(&self) -> bool {
        self.gpus
            .values()
            .any(|gpu| gpu.outputs.values().any(KmsOutputPresenter::needs_work))
    }

    pub(super) fn render_dirty_outputs(&mut self, state: &mut PoiseState) {
        let targets: Vec<(libc::dev_t, crtc::Handle)> = self
            .gpus
            .iter()
            .flat_map(|(&dev_id, gpu)| {
                gpu.outputs
                    .iter()
                    .filter(|(_, p)| p.needs_work())
                    .map(move |(&crtc, _)| (dev_id, crtc))
            })
            .collect();
        for (dev_id, crtc) in targets {
            self.render_single_output(state, dev_id, crtc);
        }
    }

    fn render_single_output(
        &mut self,
        state: &mut PoiseState,
        dev_id: libc::dev_t,
        crtc: crtc::Handle,
    ) {
        if self.gpu_restoring() {
            return;
        }
        // The cursor is drawn where the pointer is now; what the pointer holds must be there too.
        // The loop has seen to it, but for an output beside the one the pointer is on.
        if state.held_motion_waits() {
            state.sync_scene(0.0);
            self.distribute_scene_damage(state);
        }
        // Upload any freshly committed SHM buffers (DMA-BUFs are imported lazily inside
        // `render_and_present` only when GLES compositing is actually needed).
        self.upload_pending_shm_textures(state);
        let Some(gpu) = self.gpus.get_mut(&dev_id) else {
            return;
        };
        let Some(presenter) = gpu.outputs.get_mut(&crtc) else {
            return;
        };
        if !presenter.needs_work() {
            return;
        }
        let on_its_way = presenter.vblank_pending;
        let was_lit = presenter.power.lit();
        let watch = self
            .stall_watch
            .get_or_insert_with(stall_watch::StallWatch::start);
        let watched = watch.as_ref().map(stall_watch::StallWatch::frame);
        let _ = poise_render::take_driver_time();
        let started = Instant::now();
        let used = stall::ThreadUse::now();
        let mut screen =
            ScreenRenderer::new(&mut gpu.vulkan, &mut gpu.renderer, &mut gpu.gles_backend);
        let fails = !was_lit && self.dark_release.released() && self.test_light_failures > 0;
        let mut result = if fails {
            self.test_light_failures -= 1;
            Err("POISE_TEST_LIGHT_FAILURES".to_string())
        } else {
            presenter.render_and_present(state, &mut screen)
        };
        if screen.failed() {
            drop(watched);
            // Not the screen's fault. Vulkan fails twice at most, then GLES draws this.
            self.replace_vulkan(state, dev_id);
            self.render_single_output(state, dev_id, crtc);
            return;
        }
        // Before HDR is blamed for its first frame, the same frame goes without VRR: that comes back
        // with the next fullscreen window, a refused HDR only with its setting.
        if let Err(err) = &result
            && !health::is_busy_error(err)
            && !health::is_away_error(err)
            && presenter.hdr.unproven()
            && presenter
                .vrr
                .commit_failed(&presenter.surface, &presenter.name)
        {
            state.set_vrr_active(presenter.output_id, false);
            result = presenter.render_and_present(state, &mut screen);
        }
        if let Err(err) = &result
            && !health::is_busy_error(err)
            && !health::is_away_error(err)
            && presenter.hdr.frame_failed()
        {
            // Never a dark screen because of HDR: the same frame again, in SDR.
            presenter.refuse_hdr(err);
            result = presenter.render_and_present(state, &mut screen);
        }
        // The mode was taken with a plain buffer, and the frame with a better one was not. Each turn
        // leaves something out, so this ends; after the plainest buffer a lower mode is tried below.
        let mut refusal: Option<String> = None;
        while let Err(err) = &result
            && !screen.failed()
            && presenter.surface.commit_pending()
            && (health::is_refused_modeset(err)
                // A plainer buffer that cannot be made or drawn counts as refused too.
                || (refusal.is_some() && !health::is_busy_error(err) && !health::is_away_error(err)))
        {
            let first = refusal.get_or_insert_with(|| err.clone());
            if presenter
                .vrr
                .commit_failed(&presenter.surface, &presenter.name)
            {
                state.set_vrr_active(presenter.output_id, false);
            } else if !presenter.try_plainer_layouts(err) {
                if !presenter.hdr.frame_failed() {
                    result = Err(std::mem::take(first));
                    break;
                }
                presenter.refuse_hdr(err);
            }
            result = presenter.render_and_present(state, &mut screen);
        }
        if screen.failed() {
            drop(watched);
            self.replace_vulkan(state, dev_id);
            self.render_single_output(state, dev_id, crtc);
            return;
        }
        let elapsed = started.elapsed();
        drop(watched);
        presenter.stats.record_frame_time(elapsed);
        if matches!(result, Ok(scanout::PresentOutcome::Composited { .. })) {
            presenter.drawn_after(&mut gpu.last_drawn);
            presenter.turns.drew(elapsed);
        }
        // Not again while that frame is on its way: it still shows the springs as they were.
        if presenter.vblank_pending && !on_its_way {
            // A frame that only fades moves nothing.
            let moves = state.scene.has_active_animations();
            (presenter.evenness).drew(self.springs.shows().filter(|_| moves));
        }
        let (last_log, unlogged) = &mut presenter.slow_frames;
        if elapsed >= SLOW_FRAME && last_log.is_some_and(|t| t.elapsed() < SLOW_FRAME_LOG_INTERVAL)
        {
            *unlogged += 1;
        } else if elapsed >= SLOW_FRAME {
            let steps = presenter.frame_steps;
            let used = used.since();
            let driver = poise_render::take_driver_time();
            let (slowest_call, slowest) = driver.slowest.unwrap_or_default();
            *last_log = Some(Instant::now());
            warn!(
                output = %presenter.name,
                total_ms = elapsed.as_millis() as u64,
                cpu_ms = used.cpu.as_millis() as u64,
                major_faults = used.major_faults,
                memory_pressure_10s = memory_pressure(),
                not_logged_before = std::mem::take(unlogged),
                import_ms = steps.import.as_millis() as u64,
                draw_ms = steps.draw.as_millis() as u64,
                kms_ms = elapsed.saturating_sub(steps.import + steps.draw).as_millis() as u64,
                driver_ms = driver.total.as_millis() as u64,
                driver_calls = driver.calls,
                slowest_call,
                slowest_call_ms = slowest.as_millis() as u64,
                slowest_import = %steps.slowest_import.map_or_else(String::new, |(buffer, took)| {
                    format!("{} {} ms", client_name(state, buffer), took.as_millis())
                }),
                unfinished_clients = %presenter
                    .unfinished_buffers
                    .iter()
                    .map(|&buffer| client_name(state, buffer))
                    .collect::<Vec<_>>()
                    .join(", "),
                bind_ms = steps
                    .draw
                    .saturating_sub(gl_total(&steps.gl) + steps.wallpaper + steps.cursor)
                    .as_millis() as u64,
                wallpaper_ms = steps.wallpaper.as_millis() as u64,
                cursor_ms = steps.cursor.as_millis() as u64,
                gl_start_ms = steps.gl.start.as_millis() as u64,
                gl_setup_ms = steps.gl.setup.as_millis() as u64,
                gl_prepass_ms = steps.gl.prepasses.as_millis() as u64,
                gl_passes_ms = steps.gl.passes.as_millis() as u64,
                gl_present_ms = steps.gl.present.as_millis() as u64,
                gl_finish_ms = steps.gl.finish.as_millis() as u64,
                "slow frame"
            );
        }
        if self.test_session_switches && !state.plan.dragging {
            presenter.held_check.let_go();
        } else if self.test_session_switches
            && matches!(
                result,
                Ok(scanout::PresentOutcome::DirectScanout { .. }
                    | scanout::PresentOutcome::Composited { .. }
                    | scanout::PresentOutcome::CursorOnly)
            )
            && state.output_at(state.pointer_pos) == Some(presenter.output_id)
        {
            presenter.held_check.committed(state, presenter.scale);
        }
        if presenter.log_rebuild_frame
            && matches!(result, Ok(scanout::PresentOutcome::Composited { .. }))
        {
            // The desktop shown again (an unlock's fade, a screen lit): it was freed while
            // hidden, so this frame made its targets anew.
            presenter.log_rebuild_frame = false;
            let steps = presenter.frame_steps;
            info!(
                output = %presenter.name,
                total_ms = elapsed.as_millis() as u64,
                draw_ms = steps.draw.as_millis() as u64,
                gl_prepass_ms = steps.gl.prepasses.as_millis() as u64,
                gl_passes_ms = steps.gl.passes.as_millis() as u64,
                gl_finish_ms = steps.gl.finish.as_millis() as u64,
                "first frame after the hidden desktop's memory was freed"
            );
        }
        let stale_gamma = (presenter.gamma_stale && presenter.power.lit())
            .then(|| std::mem::take(&mut presenter.gamma_stale))
            .map(|_| presenter.output_id);
        let frame_us = elapsed.as_micros().min(u128::from(u64::MAX)) as u64;
        if let Some(guard) = &mut self.vulkan_guard
            && matches!(
                result,
                Ok(scanout::PresentOutcome::DirectScanout { .. }
                    | scanout::PresentOutcome::Composited { .. })
            )
        {
            guard.drew();
        }
        if matches!(
            result,
            Ok(scanout::PresentOutcome::DirectScanout { .. }
                | scanout::PresentOutcome::Composited { .. })
        ) {
            let now = crate::desktop_compat::monotonic_now();
            state.note_frame(Some(presenter.output_id), now.saturating_sub(elapsed));
        }
        match result {
            Ok(scanout::PresentOutcome::DirectScanout { .. }) => {
                state.record_frame(frame_us, true);
            }
            Ok(scanout::PresentOutcome::Composited { .. }) => {
                state.record_frame(frame_us, false);
            }
            Ok(scanout::PresentOutcome::CursorOnly | scanout::PresentOutcome::WaitingVBlank) => {}
            Err(err) if health::is_busy_error(&err) => {
                let period = health::refresh_period(mode_refresh_mhz(&presenter.mode));
                let log = presenter.stats.held_busy(Instant::now(), period);
                let (name, total) = (presenter.name.clone(), presenter.stats.busy_commits);
                if log {
                    // Which other CRTCs on the device still had a flip in flight: a commit
                    // that the driver widens to them (shared bandwidth, watermarks) is refused
                    // until they are done.
                    let in_flight: Vec<&str> = gpu
                        .outputs
                        .iter()
                        .filter(|(c, p)| **c != crtc && p.vblank_pending)
                        .map(|(_, p)| p.name.as_str())
                        .collect();
                    info!(
                        output = %name,
                        total_busy = total,
                        ?in_flight,
                        "KMS commit busy, the frame waits for the next flip: {err}"
                    );
                }
            }
            Err(err) => {
                if presenter
                    .vrr
                    .commit_failed(&presenter.surface, &presenter.name)
                {
                    state.set_vrr_active(presenter.output_id, false);
                } else if health::is_refused_modeset(&err) && presenter.surface.commit_pending() {
                    let mode = mode_info(&presenter.mode);
                    state.frame_mode_refused(&presenter.name, mode, "the first frame was refused");
                }
                if presenter.stats.record_present_error() {
                    warn!(
                        output = %presenter.name,
                        total_errors = presenter.stats.present_errors,
                        "KMS frame present failed: {err}"
                    );
                }
            }
        }
        if !was_lit {
            self.after_power_on(state, dev_id, crtc);
        }
        if let Some(oid) = stale_gamma
            && let Err(err) = self.write_gamma(oid)
        {
            debug!(output = oid.0, "gamma after a colour change: {err}");
        }
    }

    /// Flip watchdog: a page flip whose VBlank never arrived (GPU hang/reset, lost event after
    /// resume) would otherwise freeze that output forever. Reset it and log.
    pub(super) fn recover_lost_flips(&mut self) {
        let now = Instant::now();
        for gpu in self.gpus.values_mut() {
            for presenter in gpu.outputs.values_mut() {
                if presenter.recover_if_flip_lost(now) {
                    if presenter.hdr.frame_failed() {
                        presenter.refuse_hdr("the first HDR frame never showed");
                    }
                    error!(
                        output = %presenter.name,
                        flip_timeouts = presenter.stats.flip_timeouts,
                        "page flip never completed (missed vblank / GPU hang?); reset KMS state"
                    );
                }
            }
        }
    }
}

fn cursor_hit_box(pos: Point) -> Rect {
    Rect::new(
        pos.x - CURSOR_HIT_MARGIN,
        pos.y - CURSOR_HIT_MARGIN,
        CURSOR_HIT_MARGIN * 2.0,
        CURSOR_HIT_MARGIN * 2.0,
    )
}

/// The CPU time of a GL frame's steps together.
fn gl_total(gl: &poise_render::FrameCpuTimes) -> Duration {
    gl.start + gl.setup + gl.prepasses + gl.passes + gl.present + gl.finish
}
