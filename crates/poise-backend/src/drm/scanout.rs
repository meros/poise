//! Draws one frame of a screen and shows it, in the cheapest way that the hardware takes.
//!
//! [`KmsOutputPresenter`] stands for one lit screen. `render_and_present` takes the plan that
//! `poise-render` made for the frame and tries, in this order:
//!
//! 1. only the pointer moved: its plane alone changes, and nothing is drawn
//! 2. direct scanout: the client's own buffer goes on the screen
//! 3. drawing: GLES or Vulkan draws into the screen's next buffer
//!
//! Each way is one commit and no test before it ([`Screen`]). What the kernel refuses falls through to
//! the next way. A frame keeps its buffers until the screen has left them ([`super::in_flight`]), and a
//! client's until the GPU has read it too, so no `linux-drm-syncobj-v1` release goes out early. Damage
//! is kept per screen.
//!
//! The steps are in `scanout/`: [`draw`], [`commit`] (which picture on which plane), [`cursor`] and
//! [`mode`] (mode, rotation, colours, buffer format).

mod commit;
mod cursor;
mod draw;
mod mode;

use std::time::{Duration, Instant};

use poise_buffer::format::is_yuv;
use poise_buffer::{
    CardFile, Fence, FormatSet, GbmAllocator, GbmBuffer, GbmBufferFlags, GbmDevice, Layouts, Slot,
    Swapchain,
};
use poise_kms::{Card, CommitId, Crop, Framebuffer, OutputState, Place};
use poise_math::{Point, Rect, YuvCoding, YuvMatrix, YuvRange};
use poise_render::{
    FramePlan, FrameSetup, KmsCapabilities, MainPicture, Planner, RenderGraph,
    ScanoutDemotionReason, Unusable,
};
use poise_scene::{BufferHandle, DamageTracker};
use poise_types::{AdaptiveSync, OutputId, OutputTransform};
use smithay::backend::renderer::utils::Buffer as RendererBuffer;
use smithay::reexports::drm::Device as DrmCapDevice;
use smithay::reexports::drm::DriverCapability;
use smithay::reexports::drm::control::plane;
use tracing::{debug, trace};

use crate::desktop_compat::monotonic_now;
use crate::drm::evenness::{Evenness, Shown};
use crate::drm::hdr::ScreenHdr;
use crate::drm::health::{FrameError, OutputStats, refresh_period};
use crate::drm::in_flight::{Frame as InFlightFrame, InFlight, Look};
use crate::drm::late_draw::LateDraw;
use crate::drm::link::Link;
use crate::drm::output::{mode_refresh_mhz, mode_vblank};
use crate::drm::power::OutputPower;
use crate::drm::screen::{Picture, Screen, fill};
use crate::drm::turns::{Came, Turns};
use crate::drm::vrr::Vrr;
use crate::renderer::AnyScene;
use crate::state::{CommittedBufferRecord, PoiseState};
use crate::xcursor::CursorThemeCache;

use commit::{crop_of, place_of};

/// Time spent in the GPU steps of one frame. The rest of a frame is KMS: test and commit.
#[derive(Debug, Default, Clone, Copy)]
pub struct FrameSteps {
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

/// The buffers that a frame shows. Dropping an app's own gives it back to the app, with its
/// `linux-drm-syncobj-v1` release point; dropping a slot gives it back to the swapchain.
#[derive(Debug, Default)]
struct FrameBuffers {
    _drawn: Option<Slot<GbmBuffer>>,
    _client: Option<RendererBuffer>,
    _overlays: Vec<RendererBuffer>,
}

/// A frame in a buffer of the swapchain, ready to be shown.
struct Drawn {
    picture: Framebuffer,
    /// Signals when the GPU has finished it.
    fence: Option<Fence>,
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

/// Per-CRTC atomic KMS presenter wiring `poise-render`'s `KmsScanoutPlan` to hardware planes.
pub struct KmsOutputPresenter {
    /// Its mode, its planes, and how a frame gets there.
    pub screen: Screen,
    /// The card, for the pointer's buffers and what a connector says.
    pub(super) file: CardFile,
    pub output_id: OutputId,
    pub name: String,
    pub scale: f32,
    pub direct_scanout_enabled: bool,
    pub hardware_cursor_enabled: bool,
    /// Whether the overlay planes may be used: `overlays on|off`, else what the driver is good for.
    pub overlays_enabled: bool,
    pub swapchain: Swapchain<GbmAllocator>,
    /// Allocates the swapchain, on Poise's own render file.
    pub gbm: GbmDevice,
    /// Whether the DRM driver advertises asynchronous tearing page flips (`DRM_MODE_PAGE_FLIP_ASYNC`).
    pub async_flip_supported: bool,
    pub cursor_size: (u32, u32),
    pub cursor_theme: CursorThemeCache,
    cursor_fb: Option<(Framebuffer, (u32, u32))>,
    /// What `cursor_fb` shows, and in which size.
    cursor_signature: Option<(u64, (u32, u32))>,
    /// What is on the screen and on its way there.
    frames: InFlight<FrameBuffers>,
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
    /// Where the last drawn frame lacks small copies, which the next one makes.
    copies_wait_at: Vec<Rect>,
    /// Buffers in the last frame that their clients were still drawing into.
    pub(super) unfinished_buffers: Vec<u64>,
    /// What goes on which plane.
    planner: Planner,
    /// Wanted power state and whether the CRTC is really on.
    pub power: OutputPower,
    /// The night light's, of this output.
    ramp: NightRamp,
    /// Since the computer woke up, until HDR is back.
    awake_since: Option<Instant>,
    /// When this output's clients last got their frame callbacks (vblank or idle tick).
    pub frame_done_at: Instant,
    /// The render finish fence of the last frame drawn into the swapchain.
    last_render_fence: Option<Fence>,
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
    /// What the buffers may be in SDR, and in HDR if there is a format with 10 bits.
    sdr_layouts: Layouts,
    hdr_layouts: Option<Layouts>,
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

/// The kernel's names for how a plane reads YUV, for `poisectl debug dump`.
const fn coding_names(coding: YuvCoding) -> [&'static str; 2] {
    let matrix = match coding.matrix {
        YuvMatrix::Bt601 => "ITU-R BT.601 YCbCr",
        YuvMatrix::Bt709 => "ITU-R BT.709 YCbCr",
        YuvMatrix::Bt2020 => "ITU-R BT.2020 YCbCr",
    };
    let range = match coding.range {
        YuvRange::Narrow => "YCbCr limited range",
        YuvRange::Full => "YCbCr full range",
    };
    [matrix, range]
}

/// The same fence once more. `None` too when there are no more files to have.
fn copy_of(fence: Option<&Fence>) -> Option<Fence> {
    fence.and_then(|fence| fence.try_clone().ok())
}

impl KmsOutputPresenter {
    /// For `screen`, which shows nothing of this yet. `settings`: whether direct scanout and the
    /// pointer's own plane may be used.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        card: &Card,
        file: CardFile,
        screen: Screen,
        name: String,
        scale: f32,
        (direct_scanout_enabled, hardware_cursor_enabled): (bool, bool),
        gbm: GbmDevice,
        drawn_formats: &FormatSet,
        cursor_size: (u32, u32),
    ) -> Self {
        let (phys_w, phys_h) = screen.mode.size();
        let mut planes = card.planes();
        let shown = planes.find(|p| p.id == screen.planes.primary);
        let shown = &shown.map(|p| p.formats.clone()).unwrap_or_default();
        let sdr_layouts = Layouts::for_screen(shown, drawn_formats);
        let hdr_layouts = Layouts::for_hdr(shown, drawn_formats);
        tracing::info!(
            output = %name,
            fourcc = ?sdr_layouts.fourcc(),
            modifiers = ?sdr_layouts.steps()[0],
            hdr_fourcc = ?hdr_layouts.as_ref().map(Layouts::fourcc),
            "selected KMS swapchain format"
        );
        let allocator = GbmAllocator::new(
            gbm.clone(),
            GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
        );
        let swapchain = Swapchain::new(
            allocator,
            (u32::from(phys_w).max(1), u32::from(phys_h).max(1)),
            sdr_layouts.clone(),
        );
        let async_flip_supported = file
            .get_driver_capability(DriverCapability::AtomicASyncPageFlip)
            .is_ok_and(|v| v != 0);
        let power = OutputPower::new(card.is_lit(screen.crtc));
        let late_draw = LateDraw::new(refresh_period(mode_refresh_mhz(&screen.mode)));
        Self {
            screen,
            file,
            output_id: OutputId(0),
            name,
            scale: scale.clamp(0.25, 8.0),
            direct_scanout_enabled,
            hardware_cursor_enabled,
            overlays_enabled: true,
            swapchain,
            gbm,
            async_flip_supported,
            cursor_size: (cursor_size.0.max(32), cursor_size.1.max(32)),
            cursor_theme: CursorThemeCache::from_env(),
            cursor_fb: None,
            cursor_signature: None,
            frames: InFlight::default(),
            draw_at: None,
            last_refresh: None,
            held_check: HeldCheck::default(),
            late_draw,
            evenness: Evenness::default(),
            needs_redraw: true,
            cursor_dirty: true,
            pending_damage: DamageTracker::new(),
            copies_wait_at: Vec::new(),
            unfinished_buffers: Vec::new(),
            planner: Planner::new(),
            power,
            ramp: NightRamp::None,
            awake_since: None,
            frame_done_at: Instant::now(),
            last_render_fence: None,
            turns: Turns::default(),
            stats: OutputStats::default(),
            frame_steps: FrameSteps::default(),
            slow_frames: (None, 0),
            log_rebuild_frame: false,
            transform: OutputTransform::Normal,
            hdr: ScreenHdr::default(),
            sdr_layouts,
            hdr_layouts,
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
        self.frames.gone();
        self.swapchain.forget_contents();
    }

    /// Whether a commit is on its way to the screen.
    #[must_use]
    pub const fn vblank_pending(&self) -> bool {
        self.frames.coming().is_some()
    }

    /// Whether the pointer is on a plane of its own here.
    #[must_use]
    pub const fn shows_cursor_plane(&self) -> bool {
        self.frames.look().hardware_cursor
    }

    /// Whether the next frame may set a mode.
    #[must_use]
    pub fn sets_mode(&self, card: &Card) -> bool {
        self.screen.sets_mode(card)
    }

    /// Whether the picture on this output is to change, apart from the cursor.
    #[must_use]
    pub fn has_changes(&self) -> bool {
        self.needs_redraw || self.pending_damage.is_dirty()
    }

    /// Whether this output has pending primary-plane or cursor-plane work to present.
    #[must_use]
    pub fn needs_work(&self) -> bool {
        let now = Instant::now();
        self.draw_at.is_none()
            && (self.has_changes()
                || self.screen.gamma_due()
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
            .then(|| refresh_period(mode_refresh_mhz(&self.screen.mode)))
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
        let on_screen = self.frames.rendered();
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
        let result = self.screen.turn_off(card);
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
        let (w, h) = self.screen.mode.size();
        self.transform
            .transformed_size(u32::from(w).max(1), u32::from(h).max(1))
    }

    /// The screen shows `commit`, and lets go of the frame before. Returns whether an app's own buffer
    /// fills the screen. `None`: it is not the commit on its way, but one that was given up.
    ///
    /// `kernel_flip` is the flip's timestamp on `CLOCK_MONOTONIC` when the kernel gave one: a
    /// miss is judged by when the screen changed, not by when the event loop got to the event.
    pub fn on_vblank(&mut self, commit: CommitId, kernel_flip: Option<Duration>) -> Option<bool> {
        let shown = self.frames.shown(commit)?;
        self.frame_done_at = Instant::now();
        let gpu_done = shown.ready.and_then(|f| f.signaled_at());
        let sdr_showed = self.hdr.sdr_first_shows();
        if self.hdr.frame_shown() {
            tracing::info!(
                output = %self.name,
                since_wake_ms = self.awake_since.take().map(|t| t.elapsed().as_millis() as u64),
                "first HDR frame on the screen"
            );
        } else if !sdr_showed && self.hdr.sdr_first_shows() {
            tracing::info!(
                output = %self.name,
                since_wake_ms = self.awake_since.map(|t| t.elapsed().as_millis() as u64),
                "SDR picture on the screen after the sleep; HDR follows"
            );
        }
        if let Some(flip) = kernel_flip {
            let period = refresh_period(mode_refresh_mhz(&self.screen.mode));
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
                blank: mode_vblank(&self.screen.mode),
                commit: self.stats.submitted_at(),
                gpu_done,
            });
        }
        if self.stats.record_vblank(
            Instant::now(),
            kernel_flip,
            gpu_done,
            (!self.vrr.active()).then(|| mode_vblank(&self.screen.mode)),
            mode_refresh_mhz(&self.screen.mode),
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
        card.give_up(self.screen.crtc);
        self.frames.lose();
        self.pending_damage.mark_full();
        self.needs_redraw = true;
        true
    }

    /// A frame of this output went to the GPU, right after the one that `last` is the fence of.
    pub fn drawn_after(&mut self, last: &mut Option<Fence>) {
        let fence = copy_of(self.frames.ready());
        self.frames.drawn_after(std::mem::replace(last, fence));
    }

    /// Whether the GPU still draws the frame in flight.
    #[must_use]
    pub fn drawing(&self) -> bool {
        self.frames
            .ready()
            .is_some_and(|fence| !fence.is_signaled())
    }

    /// JSON snapshot for `poisectl debug dump`.
    #[must_use]
    pub fn debug_json(&self, card: &Card) -> serde_json::Value {
        let lit = card.state(self.screen.crtc).and_then(OutputState::lit);
        let layer = |id: plane::Handle| lit?.layers.iter().find(|l| l.plane == id);
        let planes = &self.screen.planes;
        let coding = |id| {
            let video = layer(id).filter(|l| is_yuv(l.picture.format().code));
            video.map(|l| coding_names(l.coding))
        };
        let shown = std::iter::once(planes.primary).chain(planes.overlays.iter().copied());
        let (w, h) = self.screen.mode.size();
        let look = self.frames.look();
        serde_json::json!({
            "name": self.name,
            "output_id": self.output_id.0,
            "crtc": u32::from(self.screen.crtc),
            "connector": u32::from(self.screen.connector),
            "mode": format!("{w}x{h}@{:.3}", f64::from(mode_refresh_mhz(&self.screen.mode)) / 1000.0),
            "scale": self.scale,
            "powered": self.power.wanted(),
            "lit": self.power.lit(),
            "direct_scanout_enabled": self.direct_scanout_enabled,
            "hardware_cursor_enabled": self.hardware_cursor_enabled,
            "cursor_plane": planes.cursor.map(u32::from),
            "overlays_enabled": self.overlays_enabled,
            "overlay_planes": planes.overlays.iter().copied().map(u32::from).collect::<Vec<_>>(),
            "primary_plane": u32::from(planes.primary),
            "video_coding": shown.map(coding).collect::<Vec<_>>(),
            "async_flip_supported": self.async_flip_supported,
            "swapchain_fourcc": format!("{:?}", self.swapchain.fourcc()),
            "swapchain_modifiers": self
                .swapchain
                .modifiers()
                .iter()
                .map(|m| format!("{m:?}"))
                .collect::<Vec<_>>(),
            "vblank_pending": self.vblank_pending(),
            "modesets": self.screen.modesets(),
            "needs_redraw": self.needs_redraw,
            "cursor_dirty": self.cursor_dirty,
            "last_direct_scanout": look.direct,
            "primary_format": layer(planes.primary)
                .map(|l| l.picture.format().code.to_string()),
            "last_hardware_cursor": look.hardware_cursor,
            "last_overlay_count": look.overlays,
            "last_async_flip": look.async_flip,
            "hdr": self.hdr.debug_json(),
            "adaptive_sync": self.vrr.setting.name(),
            "vrr_active": self.vrr.active(),
            "vrr_refused": self.vrr.refused(),
            "stats": self.stats,
            "drag": self.late_draw.totals,
            "motion": self.evenness.totals,
            "gave_way": self.turns.gave_way(),
            "held_check": self.held_check,
        })
    }

    /// What the card refused it may take now.
    pub fn ask_for_planes_again(&mut self) {
        self.planner.start_anew();
    }

    /// Draws the whole next frame, into new buffers: another renderer took over.
    pub fn renderer_changed(&mut self) {
        self.swapchain.free_buffers();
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
        self.awake_since = sdr_first.then(Instant::now);
        sdr_first
    }

    /// Reset internal KMS state after VT switch reactivation (`SessionEvent::ActivateSession`).
    pub fn reset_after_vt_switch(&mut self, card: &Card) {
        self.power.kernel_state_reset(card.is_lit(self.screen.crtc));
        self.screen.planes.look_again(card);
        self.planner.start_anew();
        self.hdr.session_back();
        self.frames.gone();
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
        if !self.power.may_render(Instant::now()) {
            return Ok(PresentOutcome::WaitingVBlank);
        }
        if self.vblank_pending() {
            // Preserve `pending_damage`, `needs_redraw`, and `cursor_dirty` intact until VBlank.
            return Ok(PresentOutcome::WaitingVBlank);
        }
        if self.link.mode_due() {
            // With a mode, `Card` tells the kernel that the link counts as good again, and the driver
            // trains it anew.
            self.screen.set_mode_again();
            self.link.mode_set(Instant::now());
        }
        self.sync_color(card, state);

        let Some(output_rect) = state.output_rect_for(self.output_id) else {
            return Ok(PresentOutcome::WaitingVBlank);
        };
        let rendered = Instant::now();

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

        if !self.has_changes() && self.screen.gamma_due() {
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
        let vrr_changed = self.vrr.update(&mut self.screen, card, &self.name, covered);
        if vrr_changed {
            state.set_vrr_active(self.output_id, self.vrr.active());
        }

        let mut plan = self.plan_frame(card, state, output_rect, vrr_changed);
        let sent = self.show_plan(card, state, scene, &mut plan, rendered);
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
            self.screen.planes.overlays.len()
        } else {
            0
        };
        let caps = KmsCapabilities {
            atomic: true,
            direct_scanout_enabled: self.direct_scanout_enabled,
            hardware_cursor_enabled: self.hardware_cursor_enabled
                && self.screen.planes.cursor.is_some(),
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
            && (self.ensure_cursor_framebuffer(card, state).is_err() || self.cursor_fb.is_none())
        {
            plan.without(&state.scene, Unusable::Cursor);
        }
        plan
    }

    /// Whether `plane` shows this client buffer in the
    /// colours that Poise would draw.
    fn plane_reads(card: &Card, plane: plane::Handle, record: &CommittedBufferRecord) -> bool {
        let yuv = (record.dmabuf.as_ref()).is_some_and(|d| is_yuv(d.format().code));
        !yuv || card.reads(plane, record.coding)
    }

    /// Shows the frame as `plan` has it, and where that cannot be as it goes on.
    fn show_plan(
        &mut self,
        card: &mut Card,
        state: &mut PoiseState,
        scene: &mut AnyScene,
        plan: &mut FramePlan,
        rendered: Instant,
    ) -> Result<PresentOutcome, FrameError> {
        if let MainPicture::Client {
            buffer,
            src,
            dst,
            tears,
        } = plan.main()
        {
            let way = (crop_of(src), place_of(dst), tears);
            match self.show_client_buffer(card, state, plan, buffer, way, rendered)? {
                Ok(outcome) => return Ok(outcome),
                Err(why) => plan.without(&state.scene, why),
            };
        }
        self.show_drawn(card, state, scene, plan, rendered)
    }

    /// Direct scanout: the client's own buffer goes on the screen, without import or drawing.
    /// The inner `Err` says why the frame must be drawn.
    fn show_client_buffer(
        &mut self,
        card: &mut Card,
        state: &PoiseState,
        plan: &FramePlan,
        buffer: BufferHandle,
        (crop, place, tears): (Crop, Place, bool),
        rendered: Instant,
    ) -> Result<Result<PresentOutcome, Unusable>, FrameError> {
        let unusable = |why| Ok(Err(Unusable::Client(why)));
        let record = state.committed_buffers.get(&buffer.id);
        let Some((rec, dmabuf)) = record.and_then(|rec| Some((rec, rec.dmabuf.as_ref()?))) else {
            return unusable(ScanoutDemotionReason::NotADmabuf);
        };
        if !Self::plane_reads(card, self.screen.planes.primary, rec) {
            return unusable(ScanoutDemotionReason::VideoCoding);
        }
        let shown = match card.framebuffer(dmabuf, buffer.opaque) {
            Ok(shown) => shown,
            Err(err) => {
                debug!(output = %self.name, "the card does not show a window's buffer: {err}");
                return unusable(ScanoutDemotionReason::FramebufferRefused);
            }
        };
        let acquire_fence = rec.acquire_point.as_ref().and_then(|pt| pt.fence().ok());
        let damage = self.damage_clips(plan, crop, place);
        let picture = Picture {
            picture: shown,
            crop,
            place,
            transform: OutputTransform::Normal,
            alpha: u16::MAX,
            coding: rec.coding,
            ready: acquire_fence.as_ref(),
            damage: &damage,
        };

        // In the middle of a refresh when the window asks for it with `wp_tearing_control_v1`, and
        // the card can; else with the next refresh.
        let torn = (tears.then(|| self.screen.tear(card, &picture))).and_then(Result::ok);
        let async_flip = torn.is_some();
        let commit = match torn {
            Some(commit) => commit,
            None => match self.submit(card, &picture, &[], plan.cursor_at()) {
                Ok(commit) => commit,
                Err(err) if err.says_nothing() => return Err(err),
                Err(err) => {
                    debug!(
                        output = %self.name,
                        buffer_id = buffer.id,
                        "a window's buffer cannot go to the screen, so it is drawn: {err}"
                    );
                    return Ok(Err(Unusable::Refused));
                }
            },
        };

        let hardware_cursor = plan.cursor_at().is_some();
        trace!(
            output = %self.name,
            buffer_id = buffer.id,
            hw_cursor = hardware_cursor,
            async_flip,
            "atomic KMS direct scanout submitted"
        );
        self.frame_submitted(
            commit,
            InFlightFrame {
                buffers: FrameBuffers {
                    _client: Some(rec.renderer_buffer.clone()),
                    ..FrameBuffers::default()
                },
                rendered,
                look: Look {
                    direct: true,
                    hardware_cursor,
                    drawn_cursor: false,
                    overlays: 0,
                    async_flip,
                },
                ready: acquire_fence,
            },
        );
        Ok(Ok(PresentOutcome::DirectScanout { hardware_cursor }))
    }

    /// Draws the frame into the screen's next buffer and shows that. Windows that have a plane of
    /// their own (overlays) are not in it, and neither is a pointer that has one.
    fn show_drawn(
        &mut self,
        card: &mut Card,
        state: &mut PoiseState,
        scene: &mut AnyScene,
        plan: &mut FramePlan,
        rendered: Instant,
    ) -> Result<PresentOutcome, FrameError> {
        // Before anything is drawn: a window in shared memory, say, has no buffer for a plane.
        let mut overlays = self.prepare_overlay_planes(card, state, plan.overlays());
        if overlays.is_none() {
            plan.without(&state.scene, Unusable::Overlays);
        }

        let Some(slot) = self
            .swapchain
            .acquire()
            .map_err(|e| format!("swapchain acquire failed: {e}"))?
        else {
            self.needs_redraw = true;
            return Ok(PresentOutcome::WaitingVBlank);
        };
        let crop = Crop::whole(self.framebuffer_size());
        let place = fill(&self.screen.mode);
        let mut damage = self.damage_clips(plan, crop, place);
        let commit = loop {
            let drawn = self.draw_into(card, state, scene, &slot, plan.graph())?;
            let picture = Picture {
                picture: drawn.picture,
                crop,
                place,
                transform: self.transform,
                alpha: u16::MAX,
                coding: YuvCoding::default(),
                ready: drawn.fence.as_ref(),
                damage: &damage,
            };
            let windows = overlays.as_deref().unwrap_or_default();
            let err = match self.submit(card, &picture, windows, plan.cursor_at()) {
                Ok(commit) => break commit,
                // The same frame can be shown a refresh later, planes and all.
                Err(err) if err.says_nothing() => return Err(err),
                Err(err) => err,
            };
            let refused = (windows.len(), plan.cursor_at().is_some());
            if !plan.without(&state.scene, Unusable::Refused) {
                return Err(err);
            }
            debug!(
                output = %self.name,
                overlays = refused.0,
                hw_cursor = refused.1,
                "the card refused a plane, so more is drawn: {err}"
            );
            if plan.overlays().is_empty() {
                overlays = None;
            }
            // A buffer that was drawn again has changed everywhere.
            damage.clear();
        };

        self.swapchain.submitted(&slot);
        let ready = self.last_render_fence.take();
        let overlays = overlays.unwrap_or_default();
        let hardware_cursor = plan.cursor_at().is_some();
        let look = Look {
            direct: false,
            hardware_cursor,
            drawn_cursor: plan.draws_cursor(),
            overlays: overlays.len(),
            async_flip: false,
        };
        self.frame_submitted(
            commit,
            InFlightFrame {
                buffers: FrameBuffers {
                    _drawn: Some(slot),
                    _client: None,
                    _overlays: overlays.into_iter().map(|o| o.buffer).collect(),
                },
                rendered,
                look,
                ready,
            },
        );
        self.pending_damage
            .add_rects(std::mem::take(&mut self.copies_wait_at));
        Ok(PresentOutcome::Composited { hardware_cursor })
    }

    /// Draws `graph` into `slot`: what changed since its picture, or all of it.
    fn draw_into(
        &mut self,
        card: &mut Card,
        state: &mut PoiseState,
        scene: &mut AnyScene,
        slot: &Slot<GbmBuffer>,
        graph: &RenderGraph,
    ) -> Result<Drawn, String> {
        let age = self.swapchain.begin(slot);
        let dmabuf = slot
            .export()
            .map_err(|e| format!("swapchain dmabuf export failed: {e}"))?;
        let fence = self.render_graph_into_swapchain(state, scene, &dmabuf, graph, age)?;
        let picture = card
            .framebuffer(&dmabuf, true)
            .map_err(|e| format!("the card does not show the swapchain's buffer: {e}"))?;
        Ok(Drawn { picture, fence })
    }

    /// The kernel took the frame: nothing is left to draw until its refresh.
    fn frame_submitted(&mut self, commit: CommitId, frame: InFlightFrame<FrameBuffers>) {
        let direct = frame.look.direct;
        self.frames.sent(commit, frame);
        self.power.committed();
        self.stats
            .record_submit(Instant::now(), monotonic_now(), direct);
        self.vrr.content_submitted(Instant::now());
        self.needs_redraw = false;
        self.cursor_dirty = false;
        self.pending_damage.clear();
    }
}
