//! Draws one frame of a screen and shows it, in the cheapest way that the hardware takes.
//!
//! [`KmsOutputPresenter`] stands for one lit screen. `render_and_present` takes the plan that
//! `poise-render` made for the frame and tries, in this order:
//!
//! 1. only the pointer moved: its plane alone changes, and nothing is drawn
//! 2. direct scanout: the client's own buffer goes on the screen
//! 3. drawing: GLES or Vulkan draws into the screen's next buffer
//!
//! Each way is one commit and no test before it. What the kernel refuses falls through to the next way.
//! Damage is kept per screen.
//!
//! The three parts of a frame each have a place of their own, and only meet here:
//!
//! - which picture goes on which plane: [`Planner`], in `poise-render`
//! - drawing it: [`Drawing`]
//! - showing it, and keeping its buffers until the screen has left them: [`Showing`]
//!
//! What a frame needs of [`PoiseState`] is read here, and what it says to it is said here. `scanout/` has
//! [`pictures`] (from the plan to what the card reads), [`cursor`], [`mode`] (mode, rotation, colours,
//! buffer format) and [`dump`].

mod cursor;
mod dump;
mod mode;
mod pictures;

use std::time::{Duration, Instant};

use poise_buffer::{CardAllocator, CardBuffer, Dmabuf, Fence, FormatSet, Layouts, Slot};
use poise_kms::{Card, CommitId, Crop};
use poise_math::{LinearRgba, Point, Rect, YuvCoding};
use poise_render::gles::DEFAULT_CLEAR_LINEAR;
use poise_render::{
    CursorPlanePlan, FramePlan, FrameSetup, KmsCapabilities, MainPicture, Planner, RenderGraph,
    Unusable,
};
use poise_scene::DamageTracker;
use poise_types::{AdaptiveSync, OutputId, OutputTransform};
use smithay::backend::renderer::utils::Buffer as RendererBuffer;
use tracing::{debug, info, trace};

use crate::clock;
use crate::clock::monotonic_now;
use crate::drm::drawing::Drawing;
use crate::drm::evenness::{Evenness, Shown};
use crate::drm::hdr::ScreenHdr;
use crate::drm::health::{FrameError, OutputStats, refresh_period};
use crate::drm::late_draw::LateDraw;
use crate::drm::link::Link;
use crate::drm::output::{mode_refresh_mhz, mode_vblank};
use crate::drm::power::OutputPower;
use crate::drm::turns::{Came, Turns};
use crate::drm::vrr::Vrr;
use crate::nested::collect_graph_buffers;
use crate::outputs::HdrSwitch;
use crate::renderer::AnyScene;
use crate::state::PoiseState;
use crate::xcursor::CursorThemeCache;
use poise_kms::screen::{Screen, fill};
use poise_kms::showing::{Layered, NewFrame, Sent, Showing};

use pictures::{crop_of, place_of};

/// Where the time of one frame went, on the processor.
#[derive(Debug, Default, Clone, Copy)]
pub struct FrameSteps {
    /// Deciding what goes on which plane, with the render graph.
    pub plan: Duration,
    /// Asking the kernel, as often as it took.
    pub show: Duration,
    /// Importing client buffers into GL.
    pub import: Duration,
    /// The buffer that took longest to import, with Vulkan.
    pub slowest_import: Option<(u64, Duration)>,
    /// Drawing into the swapchain buffer, with what the draw needs first (binding, wallpaper).
    pub draw: Duration,
    /// The part of `draw` that uploads a wallpaper picture that became ready.
    pub wallpaper: Duration,
    /// The part of `draw` that makes the software cursor's texture.
    pub cursor: Duration,
    /// The GL frame's own steps, the part of `draw` after binding and the wallpaper.
    pub gl: poise_render::FrameCpuTimes,
}

/// Result of presenting one frame on a KMS CRTC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresentOutcome {
    /// Previous page-flip is still waiting for VBlank; redraw queued.
    WaitingVBlank,
    /// Only the hardware cursor plane was updated (primary plane untouched; zero GLES3 work).
    CursorOnly,
    /// Client buffer was scanned out directly on the KMS primary plane (zero GPU composition).
    DirectScanout { hardware_cursor: bool },
    /// Frame was composited via GLES3 into the GBM swapchain and flipped atomically.
    Composited { hardware_cursor: bool },
}

/// A buffer that the screen reads. Dropping an app's own gives it back to the app, with its
/// `linux-drm-syncobj-v1` release point; dropping a slot gives it back to the swapchain.
#[derive(Debug)]
pub enum FrameBuffer {
    Drawn(Slot<CardBuffer>),
    /// An app's own, with the number of the commit that brought it.
    Client(u64, RendererBuffer),
}

/// What a night light has set for an output.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum NightRamp {
    #[default]
    None,
    /// The last Poise's stays on the screen: the app that set it may not be back yet.
    Left,
    /// All of red, then of green, then of blue.
    Set(std::sync::Arc<[u16]>),
}

/// One lit screen: what its frames are made with, and when the next one is due.
pub struct KmsOutputPresenter {
    /// What goes on which plane.
    planner: Planner,
    pub draw: Drawing,
    pub show: Showing<FrameBuffer>,
    pub output_id: OutputId,
    pub name: String,
    pub scale: f32,
    pub direct_scanout_enabled: bool,
    pub hardware_cursor_enabled: bool,
    /// Whether the overlay planes may be used: `overlays on|off`, else what the driver is good for.
    pub overlays_enabled: bool,
    /// Whether the DRM driver advertises asynchronous tearing page flips (`DRM_MODE_PAGE_FLIP_ASYNC`).
    pub async_flip_supported: bool,
    pub cursor_size: (u32, u32),
    pub cursor_theme: CursorThemeCache,
    /// What the picture for the pointer's plane is of, and in which size.
    cursor_signature: Option<(u64, (u32, u32))>,
    /// The next frame waits until then, for the newest place of the pointer that holds something.
    pub draw_at: Option<Instant>,
    /// The refresh that the next such frame comes after, when it is known.
    pub last_refresh: Option<Duration>,
    /// Filled only where session switches are tested (`dev/run-vkms.sh`).
    pub held_check: HeldCheck,
    /// How long such a frame may wait, from how the ones before went.
    pub late_draw: LateDraw,
    /// What decides whether a frame lets another output's go first.
    pub turns: Turns,
    /// How evenly animations run here.
    pub evenness: Evenness,
    /// Primary plane / scene content needs a render or scanout update.
    pub needs_redraw: bool,
    /// Cursor position, visibility, or image changed on this output (handled via cursor fast-path
    /// when a hardware cursor plane is available).
    pub cursor_dirty: bool,
    /// Per-output accumulated scene damage (immune to multi-output damage clobber).
    pub pending_damage: DamageTracker,
    /// Wanted power state and whether the CRTC is really on.
    pub power: OutputPower,
    /// The night light's, of this output.
    ramp: NightRamp,
    /// Since the computer woke up, until HDR is back.
    awake_since: Option<Instant>,
    /// When this output's clients last got their frame callbacks (vblank or idle tick).
    pub frame_done_at: Instant,
    /// Frame-time / VBlank health counters (`poisectl debug dump`).
    pub stats: OutputStats,
    /// Where the time of the last `render_and_present` went, for the slow frame log.
    pub frame_steps: FrameSteps,
    /// When a slow frame was last logged, and how many were not logged since.
    pub slow_frames: (Option<Instant>, u32),
    /// The next composited frame is the first after the hidden desktop's memory was freed
    /// (`hidden_release`): it is logged with its time.
    pub log_rebuild_frame: bool,
    /// Output transform, realised with the primary plane's KMS `rotation` property.
    pub transform: OutputTransform,
    /// Whether the picture is HDR10.
    pub hdr: ScreenHdr,
    /// The night light's ramp while the output is HDR: Poise applies it to SDR light then, since
    /// the card's table would apply it to PQ codes.
    hdr_ramp: Option<std::sync::Arc<[u16]>>,
    /// `sdr_brightness <nits>`; `None` follows the backlight.
    pub sdr_brightness: Option<f32>,
    /// Variable refresh rate: the setting, and whether it is on.
    pub vrr: Vrr,
    /// What was done about a link that went bad.
    pub(super) link: Link,
}

/// Checks each committed frame of a drag: the cursor plane and the window must come from the same
/// pointer position, so the cursor is over the same point of the window in all of them.
#[derive(Debug, Clone, Copy, Default, serde::Serialize)]
pub struct HeldCheck {
    /// The first point of this drag.
    #[serde(skip)]
    first: Option<(poise_types::SurfaceId, Point)>,
    pub frames: u64,
    /// Frames where the cursor was more than a pixel from that point, or over another surface.
    pub apart: u64,
}

impl HeldCheck {
    /// A frame went out with the cursor and the scene as they are in `state`.
    fn seen(&mut self, over: Option<(poise_types::SurfaceId, Point)>, scale: f32) {
        self.frames += 1;
        let pixel = 1.0 / scale.max(0.25) + 0.01;
        match (self.first, over) {
            (None, over) => self.first = over,
            (Some((a, p)), Some((b, q)))
                if a == b && (p.x - q.x).abs() <= pixel && (p.y - q.y).abs() <= pixel => {}
            _ => self.apart += 1,
        }
    }

    pub const fn let_go(&mut self) {
        self.first = None;
    }

    pub fn committed(&mut self, state: &PoiseState, scale: f32) {
        let hit = poise_input::hit_test(&state.scene, state.pointer_pos);
        self.seen(hit.map(|h| (h.surface_id, h.local_pos)), scale);
    }
}

/// What the buffers of `screen` may be in SDR, and in HDR if there is a format with 10 bits.
fn buffer_layouts(card: &Card, screen: &Screen, drawn: &FormatSet) -> (Layouts, Option<Layouts>) {
    let mut planes = card.planes();
    let shown = planes.find(|p| p.id == screen.planes.primary);
    let shown = shown.map(|p| p.formats.clone()).unwrap_or_default();
    (
        Layouts::for_screen(&shown, drawn),
        Layouts::for_hdr(&shown, drawn),
    )
}

impl KmsOutputPresenter {
    /// For `screen`, which shows nothing of this yet. `settings`: whether direct scanout and the
    /// pointer's own plane may be used.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        card: &Card,
        screen: Screen,
        name: String,
        scale: f32,
        (direct_scanout_enabled, hardware_cursor_enabled): (bool, bool),
        allocator: CardAllocator,
        drawn_formats: &FormatSet,
    ) -> Self {
        let (phys_w, phys_h) = screen.mode.size();
        let (sdr_layouts, hdr_layouts) = buffer_layouts(card, &screen, drawn_formats);
        info!(
            output = %name,
            fourcc = ?sdr_layouts.fourcc(),
            modifiers = ?sdr_layouts.steps()[0],
            hdr_fourcc = ?hdr_layouts.as_ref().map(Layouts::fourcc),
            "selected KMS swapchain format"
        );
        let size = (u32::from(phys_w).max(1), u32::from(phys_h).max(1));
        let about = card.about();
        let (async_flip_supported, pointer) = (about.tears, about.pointer);
        let power = OutputPower::new(card.is_lit(screen.crtc));
        let late_draw = LateDraw::new(refresh_period(mode_refresh_mhz(&screen.mode)));
        Self {
            planner: Planner::new(),
            draw: Drawing::new(allocator, size, sdr_layouts, hdr_layouts),
            show: Showing::new(screen),
            output_id: OutputId(0),
            name,
            scale: scale.clamp(0.25, 8.0),
            direct_scanout_enabled,
            hardware_cursor_enabled,
            overlays_enabled: true,
            async_flip_supported,
            cursor_size: (pointer.0.max(32), pointer.1.max(32)),
            cursor_theme: CursorThemeCache::from_env(),
            cursor_signature: None,
            draw_at: None,
            last_refresh: None,
            held_check: HeldCheck::default(),
            late_draw,
            evenness: Evenness::default(),
            needs_redraw: true,
            cursor_dirty: true,
            pending_damage: DamageTracker::new(),
            power,
            ramp: NightRamp::None,
            awake_since: None,
            frame_done_at: clock::now(),
            turns: Turns::default(),
            stats: OutputStats::default(),
            frame_steps: FrameSteps::default(),
            slow_frames: (None, 0),
            log_rebuild_frame: false,
            transform: OutputTransform::Normal,
            hdr: ScreenHdr::default(),
            hdr_ramp: None,
            sdr_brightness: None,
            vrr: Vrr::new(AdaptiveSync::Off),
            link: Link::default(),
        }
    }

    /// The CRTC was disabled: nothing of ours is on the screen any more.
    fn went_dark(&mut self) {
        self.power.turned_off();
        self.hdr.went_dark();
        self.evenness.not_shown();
        self.show.gone();
        self.draw.swapchain.forget_contents();
    }

    /// Whether a commit is on its way to the screen.
    #[must_use]
    pub const fn vblank_pending(&self) -> bool {
        self.show.frames().coming().is_some()
    }

    /// Whether the pointer is on a plane of its own here.
    #[must_use]
    pub const fn shows_cursor_plane(&self) -> bool {
        self.show.frames().look().hardware_cursor
    }

    /// Whether the next frame may set a mode.
    #[must_use]
    pub fn sets_mode(&self, card: &Card) -> bool {
        self.show.screen.sets_mode(card)
    }

    /// Whether the picture on this output is to change, apart from the cursor.
    #[must_use]
    pub fn has_changes(&self) -> bool {
        self.needs_redraw || self.pending_damage.is_dirty()
    }

    /// Asks for a new picture when the one that the screen has holds an app's buffer that is not
    /// shown any more. Most new buffers bring a change that is drawn anyway. One that changes
    /// nothing in sight does not, and an app that waits for the old buffer, as Chrome does, would
    /// stand still for good.
    pub fn give_old_buffers_back(&mut self, state: &PoiseState) {
        let Some((main, windows)) = self.show.frames().newest() else {
            return;
        };
        let old = |buffer: &FrameBuffer| match buffer {
            FrameBuffer::Client(id, _) => !state.committed_buffers.contains_key(id),
            FrameBuffer::Drawn(_) => false,
        };
        self.needs_redraw |= old(main) || windows.iter().any(old);
    }

    /// Whether this output has pending primary-plane or cursor-plane work to present.
    #[must_use]
    pub fn needs_work(&self) -> bool {
        let now = clock::now();
        self.draw_at.is_none()
            && (self.has_changes()
                || self.show.screen.gamma_due()
                || (self.cursor_dirty && self.vrr.cursor_wait(now).is_none()))
            && self.power.may_render(now)
            && (self.power.lit() || self.hdr.leaves_for(now).is_none())
            && self.stats.ready(now)
    }

    /// When the event loop must wake up to show a pointer move held back while the rate varies.
    #[must_use]
    pub fn cursor_due_in(&self, now: Instant) -> Option<std::time::Duration> {
        self.vrr
            .cursor_wait(now)
            .filter(|_| self.cursor_dirty && !self.vblank_pending() && self.power.lit())
    }

    /// How often clients on this output get frame callbacks while no flip is coming: `dark` on a
    /// dark output, one refresh period on a lit one that has nothing to draw. `None` while a flip
    /// is in flight or a frame is about to be drawn: that vblank sends them.
    #[must_use]
    pub fn idle_frame_interval(&self, dark: std::time::Duration) -> Option<std::time::Duration> {
        if !self.power.lit() {
            return Some(dark);
        }
        (!self.vblank_pending() && self.draw_at.is_none() && !self.needs_work())
            .then(|| refresh_period(mode_refresh_mhz(&self.show.screen.mode)))
    }

    /// Whether the screen can show a frame right now. Not the same as "asked to be on": after
    /// `power off` the last frame stays visible until the CRTC is disabled.
    #[must_use]
    pub const fn can_show_content(&self) -> bool {
        self.power.lit()
    }

    /// Whether a lock requested at `since` must wait for this output.
    #[must_use]
    pub fn holds_back_lock(&self, since: Instant) -> bool {
        let on_screen = self.show.frames().rendered();
        crate::session_lock::holds_back_lock(since, self.can_show_content(), on_screen)
    }

    /// Disable the CRTC and all its planes if `power off` asked for it and no flip is in flight.
    /// The next frame lights it as it was.
    /// Returns `true` when the screen went dark. On an error it is still lit, and stays in use.
    pub fn turn_off_if_due(&mut self, card: &mut Card) -> Result<bool, String> {
        if !self.power.must_turn_off(self.vblank_pending()) {
            return Ok(false);
        }
        // A blocking commit: the kernel is done with our buffers when it returns.
        let result = self.show.screen.turn_off(card);
        self.pending_damage.mark_full();
        self.needs_redraw = true;
        self.cursor_dirty = true;
        if let Err(err) = result {
            self.power.set_wanted(true);
            return Err(format!("disabling the CRTC failed: {err}"));
        }
        self.went_dark();
        Ok(true)
    }

    /// Framebuffer size: the mode size with 90°/270° transforms swapping the axes.
    #[must_use]
    pub fn framebuffer_size(&self) -> (u32, u32) {
        let (w, h) = self.show.screen.mode.size();
        self.transform
            .transformed_size(u32::from(w).max(1), u32::from(h).max(1))
    }

    /// The screen shows `commit`, and lets go of the frame before. Returns whether an app's own buffer
    /// fills the screen. `None`: it is not the commit on its way, but one that was given up.
    ///
    /// `kernel_flip` is the flip's timestamp on `CLOCK_MONOTONIC` when the kernel gave one: a
    /// miss is judged by when the screen changed, not by when the event loop got to the event.
    pub fn on_vblank(&mut self, commit: CommitId, kernel_flip: Option<Duration>) -> Option<bool> {
        let shown = self.show.shown(commit)?;
        self.frame_done_at = clock::now();
        let gpu_done = shown.ready.and_then(|f| f.signaled_at());
        let sdr_showed = self.hdr.sdr_first_shows();
        if self.hdr.frame_shown() {
            info!(
                output = %self.name,
                since_wake_ms = self.awake_since.take().map(|t| clock::since(t).as_millis() as u64),
                "first HDR frame on the screen"
            );
        } else if !sdr_showed && self.hdr.sdr_first_shows() {
            info!(
                output = %self.name,
                since_wake_ms = self.awake_since.map(|t| clock::since(t).as_millis() as u64),
                "SDR picture on the screen after the sleep; HDR follows"
            );
        }
        if let Some(flip) = kernel_flip {
            let period = refresh_period(mode_refresh_mhz(&self.show.screen.mode));
            self.late_draw.flipped(flip, period);
            let gpu_free = shown.gpu_free.and_then(|f| f.signaled_at());
            self.turns.came(Came {
                flip,
                period,
                commit: self.stats.submitted_at(),
                gpu_done: gpu_done.filter(|_| !shown.direct),
                gpu_free,
            });
            self.evenness.flipped(Shown {
                flip,
                period,
                blank: mode_vblank(&self.show.screen.mode),
                commit: self.stats.submitted_at(),
                gpu_done,
            });
        }
        if self.stats.record_vblank(
            clock::now(),
            kernel_flip,
            gpu_done,
            (!self.vrr.active()).then(|| mode_vblank(&self.show.screen.mode)),
            mode_refresh_mhz(&self.show.screen.mode),
        ) {
            trace!(
                output = %self.name,
                latency_ms = self.stats.last_flip_latency_ms,
                "missed vblank"
            );
        }
        Some(shown.direct)
    }

    /// Recover from a page flip whose VBlank never arrived (GPU hang/reset, suspend race): drop
    /// the in-flight frame and schedule a full redraw.
    /// Returns `true` when a stuck flip was found and reset.
    pub fn recover_if_flip_lost(&mut self, card: &mut Card, now: Instant) -> bool {
        if !self.vblank_pending() || !self.stats.flip_timed_out(now) {
            return false;
        }
        self.stats.clear_pending_flip(true);
        self.show.give_up(card);
        self.pending_damage.mark_full();
        self.needs_redraw = true;
        true
    }

    /// A frame of this output went to the GPU, right after the one that `last` is the fence of.
    pub fn drawn_after(&mut self, last: &mut Option<Fence>) {
        *last = self.show.drawn_after(last.take());
    }

    /// Whether the GPU still draws the frame in flight.
    #[must_use]
    pub fn drawing(&self) -> bool {
        self.show
            .frames()
            .ready()
            .is_some_and(|fence| !fence.is_signaled())
    }

    /// What the card refused it may take now.
    pub fn ask_for_planes_again(&mut self) {
        self.planner.start_anew();
    }

    /// Another renderer took over, which draws `drawn_formats`: the whole next frame, into new buffers
    /// from `allocator`.
    pub fn renderer_changed(
        &mut self,
        card: &Card,
        allocator: CardAllocator,
        drawn_formats: &FormatSet,
    ) {
        let (sdr, hdr) = buffer_layouts(card, &self.show.screen, drawn_formats);
        let had_10bit = self.draw.has_10bit_format();
        self.draw.renderer_changed(allocator, sdr, hdr);
        if had_10bit && !self.draw.has_10bit_format() {
            self.refuse_hdr("what draws now has no format with 10 bits for this screen");
        }
        self.pending_damage.mark_full();
        self.needs_redraw = true;
        self.cursor_dirty = true;
    }

    /// The computer slept: the next frame sends all that the screen is set to. `direct`: with HDR, if it
    /// was on. Returns whether HDR comes back only after an SDR picture.
    pub fn after_sleep(&mut self, direct: bool) -> bool {
        self.pending_damage.mark_full();
        self.needs_redraw = true;
        let sdr_first = self.hdr.after_sleep(direct);
        self.awake_since = sdr_first.then(clock::now);
        sdr_first
    }

    /// Reset internal KMS state after VT switch reactivation (`SessionEvent::ActivateSession`).
    pub fn reset_after_vt_switch(&mut self, card: &Card) {
        self.power
            .kernel_state_reset(card.is_lit(self.show.screen.crtc));
        self.show.screen.planes.look_again(card);
        self.planner.start_anew();
        self.hdr.session_back();
        self.show.gone();
        self.draw_at = None;
        self.turns.go();
        self.evenness.not_shown();
        self.stats.clear_pending_flip(false);
        self.pending_damage.mark_full();
        self.needs_redraw = true;
        self.cursor_dirty = true;
    }

    /// Compile the `RenderGraph` + `KmsScanoutPlan` and submit to KMS (cursor-only fast
    /// path, atomic Direct Scanout, or GLES3 swapchain with explicit sync release retention and
    /// guaranteed software-cursor fallback).
    pub(crate) fn render_and_present(
        &mut self,
        card: &mut Card,
        state: &mut PoiseState,
        scene: &mut AnyScene,
    ) -> Result<PresentOutcome, FrameError> {
        self.frame_steps = FrameSteps::default();
        if !self.power.may_render(clock::now()) {
            return Ok(PresentOutcome::WaitingVBlank);
        }
        if self.vblank_pending() {
            // Preserve `pending_damage`, `needs_redraw`, and `cursor_dirty` intact until VBlank.
            return Ok(PresentOutcome::WaitingVBlank);
        }
        if self.link.mode_due() {
            // With a mode, `Card` tells the kernel that the link counts as good again, and the driver
            // trains it anew.
            self.show.screen.set_mode_again();
            self.link.mode_set(clock::now());
        }
        let direct = state.output_mgmt.hdr_switch == HdrSwitch::Direct;
        if let Some(colours) = self.sync_color(card, direct) {
            state.set_output_color_description(self.output_id, colours);
        }

        let Some(output_rect) = state.output_rect_for(self.output_id) else {
            return Ok(PresentOutcome::WaitingVBlank);
        };
        let began = clock::now();

        // ── Fast Path 0: Hardware Cursor-Plane-Only Update (zero GLES3 work) ──
        if !self.needs_redraw && !self.pending_damage.is_dirty() && self.cursor_dirty {
            if let Some(outcome) = self.try_cursor_only_update(card, state, output_rect)? {
                return Ok(outcome);
            }
            // Hardware cursor plane unavailable or rejected: fall through to software composite
            // ONLY for this output.
            self.needs_redraw = true;
            self.pending_damage.mark_full();
        }

        if !self.has_changes() && self.show.screen.gamma_due() {
            if let Some(outcome) = self.try_ramp_only_update(card)? {
                return Ok(outcome);
            }
            self.needs_redraw = true;
            self.pending_damage.mark_full();
        }

        if !self.needs_redraw && !self.pending_damage.is_dirty() {
            self.cursor_dirty = false;
            return Ok(PresentOutcome::WaitingVBlank);
        }

        let covered = state.output_shows_fullscreen(self.output_id);
        let vrr_changed = self
            .vrr
            .update(&mut self.show.screen, card, &self.name, covered);
        if vrr_changed {
            state.set_vrr_active(self.output_id, self.vrr.active());
        }

        let planning = clock::now();
        let mut plan = self.plan_frame(card, state, output_rect, vrr_changed);
        self.frame_steps.plan = clock::since(planning);
        let sent = self.carry_out(card, state, scene, &mut plan, began);
        if covered && matches!(sent, Ok(PresentOutcome::Composited { .. })) {
            self.stats
                .record_scanout_refused(plan.drawn_because().as_str());
        }
        match sent {
            Ok(PresentOutcome::WaitingVBlank) | Err(_) => self.planner.dropped(plan),
            Ok(_) => self.planner.shown(plan),
        }
        sent
    }

    /// What goes on which plane, with the pointer's own plane made ready.
    fn plan_frame(
        &mut self,
        card: &mut Card,
        state: &PoiseState,
        output_rect: Rect,
        vrr_changed: bool,
    ) -> FramePlan {
        let overlays = if self.overlays_enabled {
            self.show.screen.planes.overlays.len()
        } else {
            0
        };
        let caps = KmsCapabilities {
            atomic: true,
            direct_scanout_enabled: self.direct_scanout_enabled,
            hardware_cursor_enabled: self.hardware_cursor_enabled
                && self.show.screen.planes.cursor.is_some(),
            cursor_max_size: self.cursor_size,
            scale: self.scale,
            apps_are_drawn: state.is_session_locked(),
            output_color: state.output_color_description_for(self.output_id),
            sdr_ramp: self.hdr_ramp.clone(),
            overlay_planes_available: overlays,
            // An async flip carries the framebuffer only, so it cannot turn VRR on or off.
            async_flip_supported: self.async_flip_supported && !vrr_changed,
            tearing_requested: false,
            rotated: self.transform != OutputTransform::Normal,
        };
        let cursor = Some(self.resolve_cursor_descriptor(state));
        let mut damage = self.pending_damage.clipped(output_rect);
        if damage.is_empty() && self.needs_redraw {
            damage.push(output_rect);
        }
        let setup = FrameSetup {
            output_rect,
            damage,
            caps,
            cursor,
        };
        let tears = |surface| state.surface_allows_tearing(surface);
        let mut plan = self.planner.plan(&state.scene, setup, tears);
        if plan.cursor_at().is_some()
            && (self.ensure_cursor_framebuffer(card, state).is_err() || !self.show.has_pointer())
        {
            plan.without(&state.scene, Unusable::Cursor);
        }
        plan
    }

    /// Shows the frame as `plan` has it, and where that cannot be as it goes on.
    fn carry_out(
        &mut self,
        card: &mut Card,
        state: &mut PoiseState,
        scene: &mut AnyScene,
        plan: &mut FramePlan,
        began: Instant,
    ) -> Result<PresentOutcome, FrameError> {
        if let MainPicture::Client {
            buffer,
            src,
            dst,
            tears,
        } = plan.main()
        {
            let layout = (crop_of(src), place_of(dst), u16::MAX);
            let plane = self.show.screen.planes.primary;
            let why = match self.client_picture(card, state, plane, buffer, layout) {
                Ok(main) => match self.show_directly(card, plan, main, tears, began) {
                    Err(err) if !err.says_nothing() => {
                        debug!(
                            output = %self.name,
                            buffer_id = buffer.id,
                            "a window's buffer cannot go to the screen, so it is drawn: {err}"
                        );
                        Unusable::Refused
                    }
                    answer => return answer,
                },
                Err(why) => Unusable::Client(why),
            };
            plan.without(&state.scene, why);
        }
        self.draw_and_show(card, state, scene, plan, began)
    }

    /// Direct scanout: `main` is the client's own buffer. Nothing is imported or drawn.
    fn show_directly(
        &mut self,
        card: &mut Card,
        plan: &FramePlan,
        main: Layered<FrameBuffer>,
        tears: bool,
        began: Instant,
    ) -> Result<PresentOutcome, FrameError> {
        let frame = NewFrame {
            damage: self.damage_clips(plan, main.crop, main.place),
            main,
            windows: Vec::new(),
            pointer: plan.cursor_at(),
            drawn_pointer: false,
            direct: true,
            tears,
            began,
        };
        let sent = self.submit(card, &frame)?;
        trace!(
            output = %self.name,
            hw_cursor = frame.pointer.is_some(),
            async_flip = sent.torn(),
            "atomic KMS direct scanout submitted"
        );
        Ok(self.frame_sent(sent, frame))
    }

    /// Draws the frame into the screen's next buffer and shows that. Windows that have a plane of
    /// their own (overlays) are not in it, and neither is a pointer that has one.
    fn draw_and_show(
        &mut self,
        card: &mut Card,
        state: &mut PoiseState,
        scene: &mut AnyScene,
        plan: &mut FramePlan,
        began: Instant,
    ) -> Result<PresentOutcome, FrameError> {
        // Before anything is drawn: a window in shared memory, say, has no buffer for a plane.
        let mut windows = self.overlay_pictures(card, state, plan).unwrap_or_else(|| {
            plan.without(&state.scene, Unusable::Overlays);
            Vec::new()
        });
        let Some(mut slot) = self.draw.next()? else {
            self.needs_redraw = true;
            return Ok(PresentOutcome::WaitingVBlank);
        };
        let crop = Crop::whole(self.framebuffer_size());
        let place = fill(&self.show.screen.mode);
        let mut damage = self.damage_clips(plan, crop, place);
        loop {
            let (picture, ready) = self.draw_into(state, scene, &slot, plan.graph())?;
            let picture = card
                .framebuffer(&picture, true)
                .map_err(|e| format!("the card does not show the swapchain's buffer: {e}"))?;
            let frame = NewFrame {
                main: Layered {
                    picture,
                    crop,
                    place,
                    transform: self.transform,
                    alpha: u16::MAX,
                    coding: YuvCoding::default(),
                    ready,
                    buffer: FrameBuffer::Drawn(slot),
                },
                damage,
                windows,
                pointer: plan.cursor_at(),
                drawn_pointer: plan.draws_cursor(),
                direct: false,
                tears: false,
                began,
            };
            let err = match self.submit(card, &frame) {
                Ok(sent) => return Ok(self.frame_sent(sent, frame)),
                // The same frame can be shown a refresh later, planes and all.
                Err(err) if err.says_nothing() => return Err(err),
                Err(err) => err,
            };
            let FrameBuffer::Drawn(back) = frame.main.buffer else {
                return Err(err);
            };
            if !plan.without(&state.scene, Unusable::Refused) {
                return Err(err);
            }
            debug!(
                output = %self.name,
                overlays = frame.windows.len(),
                hw_cursor = frame.pointer.is_some(),
                "the card refused a plane, so more is drawn: {err}"
            );
            slot = back;
            windows = frame.windows;
            if plan.overlays().is_empty() {
                windows.clear();
            }
            // A buffer that was drawn again has changed everywhere.
            damage = Vec::new();
        }
    }

    /// Draws `graph` into `slot`, after the renderer got what it shows of the clients' buffers. Those
    /// are held until the GPU has read them. Gives the picture, and the fence that it is done with.
    fn draw_into(
        &mut self,
        state: &mut PoiseState,
        scene: &mut AnyScene,
        slot: &Slot<CardBuffer>,
        graph: &RenderGraph,
    ) -> Result<(Dmabuf, Option<Fence>), String> {
        let started = clock::now();
        self.frame_steps.slowest_import = scene.import_and_time(state, graph);
        let sampled = collect_graph_buffers(graph, state);
        let imported = clock::now();
        self.frame_steps.import += imported - started;

        if let CursorPlanePlan::SoftwareComposite { .. } = graph.kms_plan.cursor {
            self.give_themed_pointer(state, scene);
        }
        let cursor_done = clock::now();
        self.frame_steps.cursor += cursor_done - imported;
        // A new picture is decoded off this thread; this only uploads one that is ready.
        scene.ensure_wallpaper(state, false);
        self.frame_steps.wallpaper += clock::since(cursor_done);

        let drawn = self.draw.draw(scene, slot, graph, clear_color(state))?;
        self.frame_steps.draw += clock::since(imported);
        self.frame_steps.gl = drawn.times;
        self.stats.missing_textures += drawn.missing_textures as u64;
        state.retain_buffers_until_fence(sampled, drawn.done.as_ref());
        Ok((drawn.picture, drawn.done))
    }

    /// Asks the card once to show `frame`. What it refuses, the screen does not show; it goes on with
    /// the frame before.
    fn submit(
        &mut self,
        card: &mut Card,
        frame: &NewFrame<FrameBuffer>,
    ) -> Result<Sent, FrameError> {
        let started = clock::now();
        let sets_mode = self.show.screen.sets_mode(card);
        let link_was = self.link_before_switch(card);
        let sent = self.show.show(card, frame);
        self.frame_steps.show += clock::since(started);
        if sent.is_err() && self.power.lit() && !card.is_lit(self.show.screen.crtc) {
            self.went_dark();
        }
        let sent = sent.map_err(|refusal| FrameError::Refused { refusal, sets_mode })?;
        if let Some(link_was) = link_was {
            let screen = &self.show.screen;
            let hdr = screen.signal.hdr;
            info!(
                output = %self.name,
                hdr = hdr.is_some(),
                peak_nits = hdr.map(|hdr| hdr.max_luminance),
                max_bpc = screen.signal.max_bpc,
                direct = screen.direct,
                link_was,
                "connector switched"
            );
        }
        Ok(sent)
    }

    /// The card took the frame: nothing is left to draw until its refresh.
    fn frame_sent(&mut self, sent: Sent, frame: NewFrame<FrameBuffer>) -> PresentOutcome {
        let (direct, hardware_cursor) = (frame.direct, frame.pointer.is_some());
        self.pending_damage.clear();
        if let FrameBuffer::Drawn(slot) = &frame.main.buffer {
            self.pending_damage.add_rects(self.draw.sent(slot));
        }
        self.show.keep(sent, frame);
        self.power.committed();
        self.stats
            .record_submit(clock::now(), monotonic_now(), direct);
        let (steps, times) = (&self.frame_steps, &mut self.stats.steps);
        times.plan.add(steps.plan);
        if !direct {
            times.draw.add(steps.import + steps.draw);
        }
        times.show.add(steps.show);
        self.vrr.content_submitted(clock::now());
        self.needs_redraw = false;
        self.cursor_dirty = false;
        if direct {
            PresentOutcome::DirectScanout { hardware_cursor }
        } else {
            PresentOutcome::Composited { hardware_cursor }
        }
    }
}

/// What a screen shows where nothing is.
fn clear_color(state: &PoiseState) -> LinearRgba {
    if state.is_session_locked() && state.lock_hides_desktop() {
        LinearRgba::BLACK
    } else {
        DEFAULT_CLEAR_LINEAR
    }
}
