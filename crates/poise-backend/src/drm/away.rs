//! The session leaves and comes back (a VT switch, sleep), and the GPU memory it gives up meanwhile.
//!
//! Memory is also freed while a lock or dark screens hide the desktop ([`super::hidden_release`]).

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use calloop::{LoopHandle, RegistrationToken};
use smithay::backend::egl::EGLContext;
use smithay::backend::renderer::Renderer;
use smithay::reexports::drm::Device as _;
use tracing::{debug, info, warn};

use super::gpus::GpuDevice;
use super::{DrmRuntime, gpu_restore, hidden_release};
use crate::drm::gpu_restore::{GpuMemory, GpuRestore, Outcome, RESTORE_LIMIT, VulkanWaker};
use crate::state::PoiseState;

impl DrmRuntime {
    pub(super) fn on_pause_session(&mut self, state: &mut PoiseState) {
        info!("libseat paused session (VT switched away or suspending); dropping DRM master");
        self.untold.told();
        self.session_active = false;
        self.session_pauses += 1;
        // The first frame on return is the lock.
        state.cut_lock_fade("the session is paused");
        // Keys and buttons down now are released for clients, and new input waits for drawing.
        state.hold_input();
        self.paused_at = Some(Instant::now());
        self.emergency.reset();
        self.libinput.suspend();
        for gpu in self.gpus.values_mut().filter(|g| g.file.took_master()) {
            if let Err(err) = gpu.file.release_master_lock() {
                warn!("giving the screens to the next session failed: {err}");
            }
        }
        self.release_gpu_memory(state);
        if let Some((restore, _)) = &mut self.gpu_restore {
            restore.leave();
        }
    }

    pub(super) fn on_activate_session(&mut self, state: &mut PoiseState) {
        let paused_for_ms = self
            .paused_at
            .take()
            .map(|t| t.elapsed().as_millis() as u64);
        info!(
            ?paused_for_ms,
            "libseat activated session (VT switched back / resumed); regaining DRM master"
        );
        self.untold.told();
        self.session_active = true;
        self.emergency.reset();
        let started = Instant::now();
        self.springs.restart(crate::desktop_compat::monotonic_now());
        if let Err(err) = self.libinput.resume() {
            warn!("failed to resume libinput on VT activation: {err:?}");
        }
        let input_done = Instant::now();
        let (mut devices, mut scan) = (Duration::ZERO, Duration::ZERO);
        let dev_ids: Vec<libc::dev_t> = self.gpus.keys().copied().collect();
        for dev_id in &dev_ids {
            let t = Instant::now();
            if let Some(gpu) = self.gpus.get_mut(dev_id) {
                // No retry here: in a login session logind takes the card back, once, and does not
                // say when that fails. The kernel refuses Poise (EACCES); only releasing and taking the
                // device anew could help.
                if gpu.file.took_master()
                    && let Err(err) = gpu.file.acquire_master_lock()
                {
                    warn!(?dev_id, "failed to reactivate DRM device: {err}");
                }
                // The other session may have left anything there.
                for &crtc in gpu.outputs.keys() {
                    gpu.card.give_up(crtc);
                }
                if let Err(err) = gpu.card.forget() {
                    warn!(?dev_id, "the card does not say what it shows: {err}");
                }
                if let Err(err) = gpu.card.clear_unknown(&[]) {
                    warn!(?dev_id, "the screens cannot be turned off first: {err}");
                }
                for presenter in gpu.outputs.values_mut() {
                    presenter.reset_after_vt_switch(&gpu.card);
                }
            }
            let t2 = Instant::now();
            devices += t2 - t;
            self.scan_gpu_connectors(state, *dev_id);
            scan += t2.elapsed();
        }
        let t = Instant::now();
        self.apply_output_power(state);
        let power = t.elapsed();
        let with_gamma: Vec<poise_types::OutputId> = self.gamma_tables.keys().copied().collect();
        for oid in with_gamma {
            if let Err(err) = self.write_gamma(oid) {
                warn!(
                    output = oid.0,
                    "re-applying gamma after VT switch failed: {err}"
                );
            }
        }
        let memory = self.primary_gpu_memory();
        info!(
            input_ms = (input_done - started).as_millis() as u64,
            devices_ms = devices.as_millis() as u64,
            scan_ms = scan.as_millis() as u64,
            power_ms = power.as_millis() as u64,
            total_ms = started.elapsed().as_millis() as u64,
            gpu_total_kib = memory.map(|m| m.total_kib),
            gpu_purgeable_kib = memory.map(|m| m.purgeable_kib),
            gpu_evicted_kib = memory.map(GpuMemory::evicted_kib),
            "session back"
        );
        // The first GPU work brings back every buffer the kernel pushed out, which can block for
        // seconds. The helper does it; the screens stay dark and input waits until it is done.
        let now = Instant::now();
        match self.gpu_restore.as_mut().map(|(r, _)| r.begin(now)) {
            Some(true) => {
                info!(
                    limit_s = RESTORE_LIMIT.as_secs(),
                    "bringing GPU memory back before drawing; input waits"
                );
            }
            Some(false) => {
                warn!("GPU restore helper is gone; drawing directly, which may block");
                self.resume_drawing(state);
            }
            None => self.resume_drawing(state),
        }
    }

    /// `poise_test_session pause|resume`: what a VT switch does, without one.
    pub(super) fn test_session_switch(&mut self, state: &mut PoiseState, active: bool) {
        if !self.test_session_switches {
            warn!("poise_test_session needs LIBSEAT_BACKEND=noop; ignored");
            return;
        }
        if let Some(host) = self.session.host() {
            // The host plays the seat; it answers with `Pause` or `Activate`.
            host.test_session(active);
            return;
        }
        match (self.session_active, active) {
            (true, false) => self.on_pause_session(state),
            (false, true) => self.on_activate_session(state),
            _ => {}
        }
    }

    /// Free GPU memory that the next frame can make again, so less of it goes to swap while
    /// another session has the screens, and less comes back on return.
    fn release_gpu_memory(&mut self, state: &mut PoiseState) {
        if self.gpu_restore.as_ref().is_some_and(|(r, _)| r.is_busy()) {
            // GL work now would wait for the helper.
            debug!("GPU restore still running; keeping GPU memory");
            return;
        }
        let Some(took) = self.free_rebuildable(state, true) else {
            return;
        };
        // Mesa keeps what was freed in its cache as purgeable: the kernel drops it, not swaps it.
        let memory = self.primary_gpu_memory();
        info!(
            took_ms = took.as_millis() as u64,
            gpu_total_kib = memory.map(|m| m.total_kib),
            gpu_purgeable_kib = memory.map(|m| m.purgeable_kib),
            "freed rebuildable GPU memory on pause"
        );
    }

    /// Free the render targets, pyramids and texture imports of the primary GPU, which the next
    /// frame makes again as far as it needs them, and with `swapchains` the swapchains' buffers too (only while
    /// nothing is on screen). `None` when there is no GPU to free on.
    fn free_rebuildable(&mut self, state: &mut PoiseState, swapchains: bool) -> Option<Duration> {
        let gpu = self.primary_gpu_id.and_then(|id| self.gpus.get_mut(&id))?;
        let started = Instant::now();
        // The GPU brings back every buffer it knows before it draws anything, also those of windows
        // that the next frame does not show.
        state.forget_dmabuf_textures();
        if let Err(err) = gpu.gles_backend.release_rebuildable(&mut gpu.renderer) {
            warn!("freeing render targets failed: {err}");
        }
        if let Err(err) = gpu.renderer.cleanup_texture_cache() {
            warn!("freeing texture cache failed: {err}");
        }
        if let Some(scene) = &mut gpu.vulkan {
            let wanted = &state.vulkan_textures;
            scene.vk.retain_textures(|id| wanted.contains(&id));
            scene.vk.release_rebuildable();
            if let Err(err) = scene.vk.trim(Duration::ZERO) {
                warn!("freeing Vulkan memory failed: {err}");
            }
        }
        if swapchains {
            for presenter in gpu.outputs.values_mut() {
                presenter.swapchain.free_buffers();
            }
            // The kernel keeps a buffer for as long as it has a framebuffer.
            gpu.card.sweep();
        }
        Some(started.elapsed())
    }

    /// Whether nothing shows the desktop: the lock covers every screen at rest (confirmed, no
    /// fade), or no screen is lit.
    fn desktop_hidden(&self, state: &PoiseState) -> bool {
        state.lock_covers_screens() || !self.presenters().any(|p| p.power.lit())
    }

    /// Free the hidden desktop's GPU memory once it has been hidden for a while
    /// (`hidden_release`), and note the frames that make it again when it shows.
    pub(super) fn step_hidden_release(&mut self, state: &mut PoiseState) {
        if self.gpu_restoring() || self.gpu_restore.as_ref().is_some_and(|(r, _)| r.is_busy()) {
            return;
        }
        let hidden = self.desktop_hidden(state);
        match self.hidden_release.step(hidden, Instant::now()) {
            hidden_release::Step::Nothing => {}
            hidden_release::Step::Release => {
                let before = self.primary_gpu_memory();
                let Some(took) = self.free_rebuildable(state, false) else {
                    return;
                };
                info!(
                    took_ms = took.as_millis() as u64,
                    locked = state.is_session_locked(),
                    gpu_total_kib = before.map(|m| m.total_kib),
                    gpu_evicted_kib = before.map(GpuMemory::evicted_kib),
                    "freed the hidden desktop's GPU memory"
                );
            }
            hidden_release::Step::Trim { round } => {
                self.trim_freed_buffers(round, "the hidden desktop's");
            }
            hidden_release::Step::Shown => {
                for gpu in self.gpus.values_mut() {
                    for presenter in gpu.outputs.values_mut() {
                        presenter.log_rebuild_frame = true;
                    }
                }
            }
        }
        self.step_dark_release(state);
    }

    /// After a release, let go of what it freed (`hidden_release`: round 1 has Mesa mark its
    /// cached buffers purgeable, round 2 has it close them).
    fn trim_freed_buffers(&mut self, round: u8, whose: &str) {
        if let Some(gpu) = self.primary_gpu_id.and_then(|id| self.gpus.get_mut(&id)) {
            // SAFETY: `with_context` makes the renderer's context current.
            let _ = gpu
                .renderer
                .with_context(|gl| unsafe { poise_render::gles::trim_freed_buffers(gl) })
                .map_err(|err| warn!("trimming freed GPU buffers failed: {err}"));
            // What hidden windows had uploaded went to the GPU with the release, and the
            // freed images waited for it. No frame may come for a long time to free them.
            if let Some(scene) = &mut gpu.vulkan {
                scene.release_uploads();
            }
        }
        let after = self.primary_gpu_memory();
        info!(
            round,
            gpu_total_kib = after.map(|m| m.total_kib),
            gpu_purgeable_kib = after.map(|m| m.purgeable_kib),
            gpu_evicted_kib = after.map(GpuMemory::evicted_kib),
            "let Mesa give {whose} buffers back"
        );
        // The rest of the total is the screens' own buffers and what the drivers keep.
        if let Some(scene) = self
            .primary_gpu_id
            .and_then(|id| self.gpus.get(&id)?.vulkan.as_ref())
        {
            info!(memory = %scene.memory_json(), "what the renderer still holds, in bytes");
        }
    }

    /// Frees the screens' own buffers once all screens have been dark for a while, with what an
    /// earlier release under the lock left or the lock screen has made since. The swapchain's
    /// GBM buffers are scanout buffers, which Mesa never caches: they close at once (once idle).
    /// The rest of the release (effect targets) goes through Mesa's cache like any other, so the
    /// two trims follow here as well.
    fn step_dark_release(&mut self, state: &mut PoiseState) {
        let dark = !self.presenters().any(|p| p.power.lit());
        match self.dark_release.step(dark, Instant::now()) {
            hidden_release::Step::Release => {
                if let Some(took) = self.free_rebuildable(state, true) {
                    info!(
                        took_ms = took.as_millis() as u64,
                        "freed the dark screens' buffers"
                    );
                }
            }
            hidden_release::Step::Trim { round } => {
                self.trim_freed_buffers(round, "the dark screens'");
            }
            hidden_release::Step::Nothing | hidden_release::Step::Shown => {}
        }
    }

    /// Start the helper that brings GPU memory back, with its own GL context on the GPU's display.
    pub(super) fn spawn_gpu_restore(
        self_rc: &Rc<RefCell<Self>>,
        loop_handle: &LoopHandle<'static, PoiseState>,
        gpu: &GpuDevice,
        vulkan: VulkanWaker,
    ) -> Option<(GpuRestore, RegistrationToken)> {
        let context = match EGLContext::new(gpu.renderer.egl_context().display()) {
            Ok(c) => c,
            Err(err) => {
                warn!(
                    "no GL context for the GPU restore helper ({err}); coming back to Poise \
                     may block while the kernel brings GPU memory back"
                );
                return None;
            }
        };
        let (done, finished) = calloop::channel::channel();
        let rt_weak = Rc::downgrade(self_rc);
        let token = loop_handle
            .insert_source(finished, move |event, (), state| {
                if let (calloop::channel::Event::Msg(f), Some(rt)) = (event, rt_weak.upgrade()) {
                    rt.borrow_mut().on_gpu_restored(state, f);
                }
            })
            .map_err(|err| warn!("GPU restore helper not registered: {err}"))
            .ok()?;
        match GpuRestore::spawn(move || gpu_restore::gl_job(context, vulkan), done) {
            Ok(restore) => Some((restore, token)),
            Err(err) => {
                warn!("GPU restore helper did not start: {err}");
                loop_handle.remove(token);
                None
            }
        }
    }

    pub(super) fn primary_gpu_memory(&self) -> Option<GpuMemory> {
        use std::os::fd::{AsFd, AsRawFd};
        let gpu = self.gpus.get(&self.primary_gpu_id?)?;
        GpuMemory::of_process(gpu.file.as_fd().as_raw_fd())
    }

    /// Whether drawing waits for the helper.
    pub(super) fn gpu_restoring(&self) -> bool {
        self.gpu_restore
            .as_ref()
            .is_some_and(|(r, _)| r.is_waiting())
    }

    fn on_gpu_restored(&mut self, state: &mut PoiseState, finished: gpu_restore::Finished) {
        let Some((restore, _)) = &mut self.gpu_restore else {
            return;
        };
        match restore.finish(finished, Instant::now()) {
            None => return,
            Some(Outcome::Restored(took)) => {
                let memory = self.primary_gpu_memory();
                info!(
                    took_ms = took.as_millis() as u64,
                    gpu_evicted_kib = memory.map(GpuMemory::evicted_kib),
                    "GPU memory restored; drawing"
                );
            }
            Some(Outcome::Failed(err)) => {
                warn!("GPU restore failed ({err}); drawing directly, which may block");
            }
        }
        self.resume_drawing(state);
    }

    /// Draw every screen from the current state, the lock included, and let input through.
    pub(super) fn resume_drawing(&mut self, state: &mut PoiseState) {
        state.resume_input();
        state.scene.damage.mark_full();
        self.distribute_scene_damage(state);
        self.render_dirty_outputs(state);
    }
}
