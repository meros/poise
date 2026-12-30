//! Draws one frame of a screen and shows it, in the cheapest way that the hardware takes.
//!
//! [`KmsOutputPresenter`] stands for one lit screen. `render_and_present` takes the plan that
//! `poise-render` made for the frame and tries, in this order:
//!
//! 1. only the pointer moved: its plane alone changes, and nothing is drawn
//! 2. direct scanout: the client's own buffer goes on the screen, after a test commit
//! 3. drawing: GLES or Vulkan draws into the screen's next buffer
//!
//! What the kernel refuses falls through to the next way. A buffer stays pinned until the refresh
//! after which the screen no longer reads it, and a client's until the GPU has read it too, so no
//! `linux-drm-syncobj-v1` release goes out early. Damage is kept per screen.
//!
//! The steps are in `scanout/`: [`draw`], [`commit`] (planes and page flip), [`cursor`],
//! [`framebuffer`], [`mode`] (mode, rotation, colours, buffer format) and [`layouts`] (what is tried
//! when the card refuses a buffer).

mod commit;
mod cursor;
mod draw;
mod framebuffer;
mod layouts;
mod mode;

use std::os::fd::AsFd;
use std::time::{Duration, Instant};

use poise_math::{Point, Rect, is_yuv_format};
use poise_render::gles::ImportedTexture;
use poise_render::{
    CursorDescriptor, CursorPlanePlan, KmsCapabilities, PrimaryPlanePlan, RenderGraph,
    ScanoutDemotionReason,
};
use poise_scene::DamageTracker;
use poise_types::{AdaptiveSync, OutputId, OutputTransform};
use smithay::backend::allocator::dmabuf::AsDmabuf;
use smithay::backend::allocator::gbm::{GbmAllocator, GbmBuffer, GbmBufferFlags, GbmDevice};
use smithay::backend::allocator::{
    Buffer as _, Format as DrmFormat, Fourcc, Modifier, Slot, Swapchain,
};
use smithay::backend::drm::exporter::ExportBuffer;
use smithay::backend::drm::exporter::ExportFramebuffer;
use smithay::backend::drm::{DrmDeviceFd, DrmSurface, PlaneClaim, PlaneDamageClips};
use smithay::backend::renderer::utils::Buffer as RendererBuffer;
use smithay::reexports::drm::Device as DrmCapDevice;
use smithay::reexports::drm::DriverCapability;
use smithay::reexports::drm::control::{Mode, connector, crtc, plane, property};
use smithay::reexports::drm::node::DrmNode;
use smithay::utils::{Buffer as BufferCoords, Physical, Rectangle, Size};
use tracing::{debug, trace, warn};

use crate::desktop_compat::monotonic_now;
use crate::drm::evenness::{Evenness, Shown};
use crate::drm::hdr::ConnectorHdrState;
use crate::drm::health::{OutputStats, refresh_period};
use crate::drm::late_draw::LateDraw;
use crate::drm::link::Link;
use crate::drm::output::{mode_refresh_mhz, mode_vblank};
use crate::drm::plane_color::PlaneColor;
use crate::drm::power::OutputPower;
use crate::drm::turns::{Came, Turns};
use crate::drm::vrr::Vrr;
use crate::outputs::TestRefusal;
use crate::renderer::ScreenRenderer;
use crate::state::{CommittedBufferRecord, PoiseState};
use crate::xcursor::CursorThemeCache;

use cursor::CursorPlaneBuffer;
pub use framebuffer::{KmsExporter, KmsFramebuffer, SharedFramebuffer, shared_framebuffer};
pub(crate) use mode::choose_swapchain_format;
pub use mode::test_mode;
use mode::{SwapchainFormat, crtc_is_lit, is_10bit, probe_primary_plane_props};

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

/// RAII guard keeping scanned-out buffers pinned until the next VBlank retires them.
#[allow(dead_code)]
enum PresentedBacking {
    /// Keeps client `WlBuffer` alive and signals `linux-drm-syncobj-v1` release point on drop.
    DirectScanout(RendererBuffer),
    /// Keeps swapchain slot pinned until the next VBlank retires this frame.
    Composited(Slot<GbmBuffer>),
}

struct PresentedOverlay {
    _fb: KmsFramebuffer,
    _buffer: RendererBuffer,
}

struct PresentedFrame {
    fb: KmsFramebuffer,
    primary_src: Rectangle<f64, BufferCoords>,
    primary_dst: Rectangle<i32, Physical>,
    _backing: PresentedBacking,
    _overlays: Vec<PresentedOverlay>,
    _damage_clips: Option<PlaneDamageClips>,
    /// When rendering started, so a session lock can tell frames from before and after it.
    rendered: Instant,
}

/// What every way to show one frame starts from.
struct Frame {
    /// When its drawing started.
    rendered: Instant,
    output_rect: Rect,
    damage: Vec<Rect>,
    /// What the planes of the screen can do now.
    caps: KmsCapabilities,
    cursor: Option<CursorDescriptor>,
    /// Where the pointer's own plane goes, when it is used.
    cursor_at: Option<(i32, i32)>,
}

impl Frame {
    /// A graph that is drawn, with no more planes than `caps` allows.
    fn compile(
        &self,
        state: &PoiseState,
        caps: KmsCapabilities,
        why: ScanoutDemotionReason,
    ) -> RenderGraph {
        RenderGraph::compile_composited_fallback(
            &state.scene,
            self.output_rect,
            self.damage.clone(),
            caps,
            self.cursor,
            why,
        )
    }

    /// The same with every window drawn, and the pointer still on its plane if it was.
    fn compile_without_overlays(&self, state: &PoiseState) -> RenderGraph {
        let caps = KmsCapabilities {
            overlay_planes_available: 0,
            hardware_cursor_enabled: self.cursor_at.is_some(),
            ..self.caps.clone()
        };
        self.compile(state, caps, ScanoutDemotionReason::AtomicTestRejected)
    }

    /// The same with the pointer drawn too.
    fn compile_without_planes(&self, state: &PoiseState) -> RenderGraph {
        let caps = KmsCapabilities {
            overlay_planes_available: 0,
            hardware_cursor_enabled: false,
            ..self.caps.clone()
        };
        self.compile(state, caps, ScanoutDemotionReason::SoftwareCursorRequired)
    }
}

/// A frame in a buffer of the swapchain, ready to be shown.
struct Drawn {
    fb: KmsFramebuffer,
    /// Signals when the GPU has finished it.
    fence: Option<std::os::fd::OwnedFd>,
}

/// Per-CRTC atomic KMS presenter wiring `poise-render`'s `KmsScanoutPlan` to hardware planes.
pub struct KmsOutputPresenter {
    pub surface: DrmSurface,
    pub crtc: crtc::Handle,
    pub connector: connector::Handle,
    pub mode: Mode,
    pub output_id: OutputId,
    pub name: String,
    pub scale: f32,
    pub direct_scanout_enabled: bool,
    pub hardware_cursor_enabled: bool,
    /// Whether `overlay_planes` may be used: `overlays on|off`, else what the driver is good for.
    pub overlays_enabled: bool,
    pub swapchain: Swapchain<GbmAllocator<DrmDeviceFd>>,
    pub exporter: KmsExporter,
    /// Allocates the swapchain: on Poise's own render file under `poise-host`, else the KMS file's
    /// (cursor buffers too).
    pub gbm: GbmDevice<DrmDeviceFd>,
    /// Commits that needed a modeset. After a takeover with the same mode this stays 0.
    pub modesets: std::cell::Cell<u32>,
    pub cursor_plane: Option<(plane::Handle, PlaneClaim)>,
    /// Claimed dedicated KMS hardware overlay planes available for direct offload on this CRTC.
    pub overlay_planes: Vec<(plane::Handle, PlaneClaim)>,
    /// How the primary plane, and then each of `overlay_planes`, reads YUV.
    plane_colors: Vec<PlaneColor>,
    /// Whether the primary plane exposes `DRM_MODE_FB_DAMAGE_CLIPS`.
    pub has_fb_damage_clips: bool,
    /// Whether the DRM driver advertises asynchronous tearing page flips (`DRM_MODE_PAGE_FLIP_ASYNC`).
    pub async_flip_supported: bool,
    primary_fb_id_prop: Option<property::Handle>,
    primary_in_fence_prop: Option<property::Handle>,
    pub cursor_size: (u32, u32),
    pub cursor_theme: CursorThemeCache,
    cursor_fb: Option<CursorPlaneBuffer>,
    /// What `cursor_fb` shows, and in which size.
    cursor_signature: Option<(u64, (u32, u32))>,
    sw_cursor_tex: Option<(u64, ImportedTexture)>,
    active_frame: Option<PresentedFrame>,
    pending_frame: Option<PresentedFrame>,
    pending_was_direct_scanout: bool,
    pub vblank_pending: bool,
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
    /// The finish fence of the frame that the GPU got right before the one in flight.
    drawn_before: Option<std::os::fd::OwnedFd>,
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
    /// The output's render graph, patched where a drag step moved a window.
    kept_graph: poise_render::KeptGraph,
    /// Wanted power state and whether the CRTC is really on.
    pub power: OutputPower,
    /// The gamma ramp changed while the CRTC was off; write it once it is on.
    pub gamma_stale: bool,
    /// Since the computer woke up, until HDR is back.
    awake_since: Option<Instant>,
    /// When this output's clients last got their frame callbacks (vblank or idle tick).
    pub frame_done_at: Instant,
    /// The fence of the frame in flight (render finish, or a direct-scanout client's acquire
    /// point): when it signaled is when the frame was ready, which judges a missed flip.
    ready_fence: Option<std::os::fd::OwnedFd>,
    /// The render finish fence of the last frame drawn into the swapchain.
    last_render_fence: Option<std::os::fd::OwnedFd>,
    pub last_direct_scanout: bool,
    pub last_hardware_cursor: bool,
    pub last_overlay_count: usize,
    pub last_async_flip: bool,
    /// Swapchain format/modifiers negotiated between the primary plane and GLES.
    pub swapchain_format: (Fourcc, Vec<Modifier>),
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
    /// HDR10 on the connector (`HDR_OUTPUT_METADATA`, `Colorspace`, `max bpc`).
    pub hdr: ConnectorHdrState,
    /// The swapchain format for SDR, and the 10-bit one for HDR if there is any.
    formats: (SwapchainFormat, Option<SwapchainFormat>),
    /// The formats that the renderer can draw in with a layout that the driver chooses.
    driver_chooses: Vec<Fourcc>,
    /// How many of [`layouts::steps`] the card refused in this mode.
    layout_step: usize,
    /// The gamma-control ramp while the output is HDR: Poise applies it to SDR light then, since
    /// the CRTC's LUT would apply it to PQ codes.
    pub hdr_ramp: Option<std::sync::Arc<[u16]>>,
    /// `sdr_brightness <nits>`; `None` follows the backlight.
    pub sdr_brightness: Option<f32>,
    /// Variable refresh rate: the setting, and whether it is on.
    pub vrr: Vrr,
    /// What was done about a link that went bad.
    pub(super) link: Link,
    /// Pretend that KMS refuses modes (tests only).
    pub test_refusal: Option<TestRefusal>,
}

/// Checks each committed frame of a drag: the cursor plane and the window must come from the same
/// pointer position, so the cursor is over the same point of the window in all of them.
#[derive(Debug, Clone, Copy, Default, serde::Serialize)]
pub struct HeldCheck {
    /// The first point of this drag.
    #[serde(skip)]
    first: Option<(poise_scene::SurfaceId, Point)>,
    pub frames: u64,
    /// Frames where the cursor was more than a pixel from that point, or over another surface.
    pub apart: u64,
}

impl HeldCheck {
    /// A frame went out with the cursor and the scene as they are in `state`.
    fn seen(&mut self, over: Option<(poise_scene::SurfaceId, Point)>, scale: f32) {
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

impl KmsOutputPresenter {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        surface: DrmSurface,
        crtc: crtc::Handle,
        connector: connector::Handle,
        mode: Mode,
        output_id: OutputId,
        name: String,
        scale: f32,
        direct_scanout_enabled: bool,
        hardware_cursor_enabled: bool,
        gbm: GbmDevice<DrmDeviceFd>,
        split: bool,
        import_node: Option<DrmNode>,
        renderer_formats: &[DrmFormat],
        cursor_size: (u32, u32),
    ) -> Self {
        let (phys_w, phys_h) = mode.size();
        let formats = {
            let plane_formats: Vec<DrmFormat> =
                surface.plane_info().formats.iter().copied().collect();
            let hdr = choose_swapchain_format(&plane_formats, renderer_formats, true);
            (
                choose_swapchain_format(&plane_formats, renderer_formats, false),
                is_10bit(hdr.0).then_some(hdr),
            )
        };
        let (fourcc, modifiers) = formats.0.clone();
        tracing::info!(
            output = %name,
            ?fourcc,
            modifiers = ?modifiers,
            hdr_fourcc = ?formats.1.as_ref().map(|f| f.0),
            "selected KMS swapchain format"
        );
        let allocator = GbmAllocator::new(
            gbm.clone(),
            GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
        );
        let swapchain = Swapchain::new(
            allocator,
            u32::from(phys_w).max(1),
            u32::from(phys_h).max(1),
            fourcc,
            modifiers.clone(),
        );
        let exporter = KmsExporter::new(gbm.clone(), split, import_node);

        let cursor_plane = if !surface.is_legacy() {
            surface
                .planes()
                .cursor
                .iter()
                .find_map(|p| surface.claim_plane(p.handle).map(|claim| (p.handle, claim)))
        } else {
            None
        };

        let overlay_planes = if !surface.is_legacy() {
            surface
                .planes()
                .overlay
                .iter()
                .filter_map(|p| surface.claim_plane(p.handle).map(|claim| (p.handle, claim)))
                .collect()
        } else {
            Vec::new()
        };

        let (primary_fb_id_prop, primary_in_fence_prop, has_fb_damage_clips) =
            if !surface.is_legacy() {
                probe_primary_plane_props(surface.device_fd(), surface.plane())
            } else {
                (None, None, false)
            };

        let plane_colors = if surface.is_legacy() {
            Vec::new()
        } else {
            std::iter::once(surface.plane())
                .chain(overlay_planes.iter().map(|(p, _)| *p))
                .map(|p| PlaneColor::of(surface.device_fd(), p))
                .collect()
        };

        let async_flip_supported = if !surface.is_legacy() {
            surface
                .device_fd()
                .get_driver_capability(DriverCapability::AtomicASyncPageFlip)
                .unwrap_or(0)
                != 0
        } else {
            surface
                .device_fd()
                .get_driver_capability(DriverCapability::ASyncPageFlip)
                .unwrap_or(0)
                != 0
        };

        let power = OutputPower::new(crtc_is_lit(&surface));
        Self {
            surface,
            crtc,
            connector,
            mode,
            output_id,
            name,
            scale: scale.clamp(0.25, 8.0),
            direct_scanout_enabled,
            hardware_cursor_enabled,
            overlays_enabled: true,
            swapchain,
            exporter,
            gbm,
            modesets: std::cell::Cell::new(0),
            cursor_plane,
            overlay_planes,
            plane_colors,
            has_fb_damage_clips,
            async_flip_supported,
            primary_fb_id_prop,
            primary_in_fence_prop,
            cursor_size: (cursor_size.0.max(32), cursor_size.1.max(32)),
            cursor_theme: CursorThemeCache::from_env(),
            cursor_fb: None,
            cursor_signature: None,
            sw_cursor_tex: None,
            active_frame: None,
            pending_frame: None,
            pending_was_direct_scanout: false,
            vblank_pending: false,
            draw_at: None,
            last_refresh: None,
            held_check: HeldCheck::default(),
            late_draw: LateDraw::new(refresh_period(mode_refresh_mhz(&mode))),
            evenness: Evenness::default(),
            needs_redraw: true,
            cursor_dirty: true,
            pending_damage: DamageTracker::new(),
            copies_wait_at: Vec::new(),
            unfinished_buffers: Vec::new(),
            kept_graph: poise_render::KeptGraph::new(),
            power,
            gamma_stale: false,
            awake_since: None,
            frame_done_at: Instant::now(),
            ready_fence: None,
            last_render_fence: None,
            turns: Turns::default(),
            drawn_before: None,
            last_direct_scanout: false,
            last_hardware_cursor: false,
            last_overlay_count: 0,
            last_async_flip: false,
            swapchain_format: (fourcc, modifiers),
            stats: OutputStats::default(),
            frame_steps: FrameSteps::default(),
            slow_frames: (None, 0),
            log_rebuild_frame: false,
            transform: OutputTransform::Normal,
            hdr: ConnectorHdrState::default(),
            formats,
            driver_chooses: (renderer_formats.iter())
                .filter(|f| f.modifier == Modifier::Invalid)
                .map(|f| f.code)
                .collect(),
            layout_step: 0,
            hdr_ramp: None,
            sdr_brightness: None,
            vrr: Vrr::new(AdaptiveSync::Off),
            link: Link::default(),
            test_refusal: None,
        }
    }

    /// The CRTC was disabled: nothing of ours is on the screen any more.
    fn went_dark(&mut self) {
        self.power.turned_off();
        self.hdr.went_dark();
        self.evenness.not_shown();
        self.active_frame = None;
        self.pending_frame = None;
        self.last_direct_scanout = false;
        self.last_hardware_cursor = false;
        self.last_overlay_count = 0;
        self.last_async_flip = false;
        self.swapchain.reset_buffer_ages();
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
            && (self.has_changes() || (self.cursor_dirty && self.vrr.cursor_wait(now).is_none()))
            && self.power.may_render(now)
            && self.stats.ready(now)
    }

    /// When the event loop must wake up to show a pointer move held back while the rate varies.
    #[must_use]
    pub fn cursor_due_in(&self, now: Instant) -> Option<std::time::Duration> {
        self.vrr
            .cursor_wait(now)
            .filter(|_| self.cursor_dirty && !self.vblank_pending && self.power.lit())
    }

    /// How often clients on this output get frame callbacks while no flip is coming: `dark` on a
    /// dark output, one refresh period on a lit one that has nothing to draw. `None` while a flip
    /// is in flight or a frame is about to be drawn: that vblank sends them.
    #[must_use]
    pub fn idle_frame_interval(&self, dark: std::time::Duration) -> Option<std::time::Duration> {
        if !self.power.lit() {
            return Some(dark);
        }
        (!self.vblank_pending && self.draw_at.is_none() && !self.needs_work())
            .then(|| refresh_period(mode_refresh_mhz(&self.mode)))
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
        let on_screen = self.active_frame.as_ref().map(|f| f.rendered);
        crate::session_lock::holds_back_lock(since, self.can_show_content(), on_screen)
    }

    /// Disable the CRTC and all its planes if `power off` asked for it and no flip is in flight.
    /// Mode, VRR and connector stay recorded in the surface, so the next frame restores them.
    /// Returns `true` when the screen went dark. On an error it is still lit, and stays in use.
    pub fn turn_off_if_due(&mut self) -> Result<bool, String> {
        if !self.power.must_turn_off(self.vblank_pending) {
            return Ok(false);
        }
        // A blocking commit: the kernel is done with our buffers when it returns.
        let result = self.surface.clear();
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
        let (w, h) = self.mode.size();
        self.transform
            .transformed_size(u32::from(w).max(1), u32::from(h).max(1))
    }

    /// Retire the previous frame when `DrmEvent::VBlank(crtc)` arrives.
    /// Returns `true` if the frame that just became visible used zero-copy Direct Scanout.
    ///
    /// `kernel_flip` is the flip's timestamp on `CLOCK_MONOTONIC` when the kernel gave one: a
    /// miss is judged by when the screen changed, not by when the event loop got to the event.
    pub fn on_vblank(&mut self, kernel_flip: Option<Duration>) -> bool {
        self.frame_done_at = Instant::now();
        let gpu_done = self
            .ready_fence
            .take()
            .and_then(|f| crate::drm::fence_time::signaled_at(f.as_fd()));
        if let Some(presented) = self.pending_frame.take() {
            // Dropping the old `active_frame` releases its `WlBuffer` + signals its
            // `linux-drm-syncobj-v1` release point (or returns its swapchain slot).
            self.active_frame = Some(presented);
        }
        let was_direct = self.pending_was_direct_scanout;
        self.vblank_pending = false;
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
            let period = refresh_period(mode_refresh_mhz(&self.mode));
            self.late_draw.flipped(flip, period);
            let gpu_free = self
                .drawn_before
                .take()
                .and_then(|f| crate::drm::fence_time::signaled_at(f.as_fd()));
            self.turns.came(Came {
                flip,
                period,
                commit: self.stats.submitted_at(),
                gpu_done: gpu_done.filter(|_| !was_direct),
                gpu_free,
            });
            self.evenness.flipped(Shown {
                flip,
                period,
                blank: mode_vblank(&self.mode),
                commit: self.stats.submitted_at(),
                gpu_done,
            });
        }
        if self.stats.record_vblank(
            Instant::now(),
            kernel_flip,
            gpu_done,
            (!self.vrr.active()).then(|| mode_vblank(&self.mode)),
            mode_refresh_mhz(&self.mode),
        ) {
            trace!(
                output = %self.name,
                latency_ms = self.stats.last_flip_latency_ms,
                "missed vblank"
            );
        }
        was_direct
    }

    /// Recover from a page flip whose VBlank never arrived (GPU hang/reset, suspend race): drop
    /// the in-flight frame, reset the KMS surface state and schedule a full redraw.
    /// Returns `true` when a stuck flip was found and reset.
    pub fn recover_if_flip_lost(&mut self, now: Instant) -> bool {
        if !self.vblank_pending || !self.stats.flip_timed_out(now) {
            return false;
        }
        self.stats.clear_pending_flip(true);
        if let Err(err) = self.surface.reset_state() {
            warn!(output = %self.name, "drm reset_state after lost flip failed: {err}");
        }
        self.vblank_pending = false;
        self.pending_frame = None;
        self.pending_damage.mark_full();
        self.needs_redraw = true;
        true
    }

    /// A frame of this output went to the GPU, right after the one that `last` is the fence of.
    pub fn drawn_after(&mut self, last: &mut Option<std::os::fd::OwnedFd>) {
        let fence = self.ready_fence.as_ref().and_then(|f| f.try_clone().ok());
        self.drawn_before = std::mem::replace(last, fence);
    }

    /// Whether the GPU still draws the frame in flight.
    #[must_use]
    pub fn drawing(&self) -> bool {
        self.ready_fence
            .as_ref()
            .is_some_and(|f| crate::drm::fence_time::signaled_at(f.as_fd()).is_none())
    }

    /// JSON snapshot for `poisectl debug dump`.
    #[must_use]
    pub fn debug_json(&self) -> serde_json::Value {
        let (w, h) = self.mode.size();
        serde_json::json!({
            "name": self.name,
            "output_id": self.output_id.0,
            "crtc": u32::from(self.crtc),
            "connector": u32::from(self.connector),
            "mode": format!("{w}x{h}@{:.3}", f64::from(mode_refresh_mhz(&self.mode)) / 1000.0),
            "scale": self.scale,
            "powered": self.power.wanted(),
            "lit": self.power.lit(),
            "atomic": !self.surface.is_legacy(),
            "direct_scanout_enabled": self.direct_scanout_enabled,
            "hardware_cursor_enabled": self.hardware_cursor_enabled,
            "cursor_plane": self.cursor_plane.as_ref().map(|(p, _)| u32::from(*p)),
            "overlays_enabled": self.overlays_enabled,
            "overlay_planes": self
                .overlay_planes
                .iter()
                .map(|(p, _)| u32::from(*p))
                .collect::<Vec<_>>(),
            "primary_plane": u32::from(self.surface.plane()),
            "video_coding": self.plane_colors.iter().map(PlaneColor::debug_json).collect::<Vec<_>>(),
            "has_fb_damage_clips": self.has_fb_damage_clips,
            "async_flip_supported": self.async_flip_supported,
            "swapchain_fourcc": format!("{:?}", self.swapchain_format.0),
            "swapchain_modifiers": self
                .swapchain_format
                .1
                .iter()
                .map(|m| format!("{m:?}"))
                .collect::<Vec<_>>(),
            "vblank_pending": self.vblank_pending,
            "modesets": self.modesets.get(),
            "needs_redraw": self.needs_redraw,
            "cursor_dirty": self.cursor_dirty,
            "last_direct_scanout": self.last_direct_scanout,
            "primary_format": self.active_frame.as_ref().map(|f| {
                smithay::backend::drm::Framebuffer::format(&f.fb).code.to_string()
            }),
            "last_hardware_cursor": self.last_hardware_cursor,
            "last_overlay_count": self.last_overlay_count,
            "last_async_flip": self.last_async_flip,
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

    /// Draws the whole next frame, into new buffers: another renderer took over.
    pub fn renderer_changed(&mut self) {
        self.swapchain.reset_buffers();
        self.pending_damage.mark_full();
        self.needs_redraw = true;
        self.cursor_dirty = true;
    }

    /// The computer slept: the next frame sets up the connector ([`ConnectorHdrState::after_sleep`]).
    /// Returns whether HDR comes back only after an SDR picture.
    pub fn after_sleep(&mut self) -> bool {
        self.pending_damage.mark_full();
        self.needs_redraw = true;
        let sdr_first =
            self.hdr
                .after_sleep(self.surface.device_fd(), self.connector, self.power.lit());
        self.awake_since = sdr_first.then(Instant::now);
        sdr_first
    }

    /// Reset internal KMS state after VT switch reactivation (`SessionEvent::ActivateSession`).
    pub fn reset_after_vt_switch(&mut self) {
        if let Err(err) = self.surface.reset_state() {
            warn!(output = %self.name, "drm reset_state failed after VT switch: {err}");
        }
        self.power.kernel_state_reset(crtc_is_lit(&self.surface));
        self.hdr
            .session_back(self.surface.device_fd(), self.connector);
        for color in &mut self.plane_colors {
            *color = PlaneColor::of(self.surface.device_fd(), color.plane());
        }
        self.vblank_pending = false;
        self.pending_frame = None;
        self.active_frame = None;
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
        state: &mut PoiseState,
        renderer: &mut ScreenRenderer<'_>,
    ) -> Result<PresentOutcome, String> {
        self.frame_steps = FrameSteps::default();
        if !self.power.may_render(Instant::now()) {
            return Ok(PresentOutcome::WaitingVBlank);
        }
        if self.vblank_pending {
            // Preserve `pending_damage`, `needs_redraw`, and `cursor_dirty` intact until VBlank.
            return Ok(PresentOutcome::WaitingVBlank);
        }
        if self.link.mode_due() {
            self.renew_link()?;
        }
        self.sync_color(state)?;

        let Some(output_rect) = state.output_rect_for(self.output_id) else {
            return Ok(PresentOutcome::WaitingVBlank);
        };
        let rendered = Instant::now();

        // ── Fast Path 0: Hardware Cursor-Plane-Only Update (zero GLES3 work) ──
        if !self.needs_redraw && !self.pending_damage.is_dirty() && self.cursor_dirty {
            if let Some(outcome) = self.try_cursor_only_update(state, output_rect) {
                return Ok(outcome);
            }
            // Hardware cursor plane unavailable or rejected: fall through to software composite
            // ONLY for this output.
            self.needs_redraw = true;
            self.pending_damage.mark_full();
        }

        if !self.needs_redraw && !self.pending_damage.is_dirty() {
            self.cursor_dirty = false;
            return Ok(PresentOutcome::WaitingVBlank);
        }

        let covered = state.output_shows_fullscreen(self.output_id);
        let vrr_changed = self.vrr.update(&self.surface, &self.name, covered);
        if vrr_changed {
            state.set_vrr_active(self.output_id, self.vrr.active());
        }

        let (graph, frame) = self.plan_frame(state, output_rect, vrr_changed, rendered);
        let refused = match self.show_client_buffer(state, &graph, &frame) {
            Ok(outcome) => return Ok(outcome),
            Err(why) => why,
        };
        let outcome = self.show_drawn(state, renderer, graph, &frame)?;
        if covered && matches!(outcome, PresentOutcome::Composited { .. }) {
            self.stats.record_scanout_refused(refused.as_str());
        }
        Ok(outcome)
    }

    /// What to draw and which planes may show it, with the pointer's own plane made ready.
    fn plan_frame(
        &mut self,
        state: &PoiseState,
        output_rect: Rect,
        vrr_changed: bool,
        rendered: Instant,
    ) -> (RenderGraph, Frame) {
        // Rotated outputs always composite into a rotated framebuffer; the plane planner's
        // direct-scanout and cursor-plane geometry assume an unrotated CRTC.
        let untransformed = self.transform == OutputTransform::Normal;

        let caps = KmsCapabilities {
            atomic: !self.surface.is_legacy(),
            direct_scanout_enabled: self.direct_scanout_enabled
                && untransformed
                && self.hdr_ramp.is_none(),
            hardware_cursor_enabled: self.hardware_cursor_enabled
                && self.cursor_plane.is_some()
                && untransformed,
            cursor_max_size: self.cursor_size,
            scale: self.scale,
            session_locked: state.is_session_locked(),
            output_color: state.output_color_description_for(self.output_id),
            sdr_ramp: self.hdr_ramp.clone(),
            overlay_planes_available: if self.overlays_enabled
                && untransformed
                && self.hdr_ramp.is_none()
            {
                self.overlay_planes.len()
            } else {
                0
            },
            async_flip_supported: self.async_flip_supported && untransformed,
            tearing_requested: false,
        };
        let cursor = Some(self.resolve_cursor_descriptor(state));
        let mut damage = self.pending_damage.clipped(output_rect);
        if damage.is_empty() && self.needs_redraw {
            damage.push(output_rect);
        }
        let mut graph = self.kept_graph.take(
            &state.scene,
            output_rect,
            damage.clone(),
            caps.clone(),
            cursor,
        );
        // Query `wp_tearing_control_v1` committed hint for a fullscreen Direct Scanout surface.
        if let PrimaryPlanePlan::DirectScanout { surface, .. } = &graph.kms_plan.primary {
            let wants_tearing = state.surface_allows_tearing(*surface);
            // An async flip carries the framebuffer only, so it cannot turn VRR on or off.
            graph.kms_plan.async_flip = caps.async_flip_supported && wants_tearing && !vrr_changed;
        }

        // Prepare hardware cursor plane buffer if cursor is active on this output.
        let cursor_at = match graph.kms_plan.cursor {
            CursorPlanePlan::HardwarePlane { dst_x, dst_y, .. } => {
                (self.ensure_cursor_framebuffer(state).is_ok() && self.cursor_fb.is_some())
                    .then_some((dst_x, dst_y))
            }
            CursorPlanePlan::Hidden | CursorPlanePlan::SoftwareComposite { .. } => None,
        };
        let frame = Frame {
            rendered,
            output_rect,
            damage,
            caps,
            cursor,
            cursor_at,
        };
        (graph, frame)
    }

    /// Why the planner has the picture drawn, for the health log.
    fn why_drawn(&self, plan: &PrimaryPlanePlan) -> ScanoutDemotionReason {
        match plan {
            PrimaryPlanePlan::GpuComposite {
                reason: ScanoutDemotionReason::DisabledByConfig,
            } if self.transform != OutputTransform::Normal => ScanoutDemotionReason::OutputRotated,
            PrimaryPlanePlan::GpuComposite {
                reason: ScanoutDemotionReason::DisabledByConfig,
            } if self.hdr_ramp.is_some() => ScanoutDemotionReason::RampInHdr,
            PrimaryPlanePlan::GpuComposite { reason } => *reason,
            PrimaryPlanePlan::DirectScanout { .. } => ScanoutDemotionReason::NotADmabuf,
        }
    }

    /// Whether a plane (0 is the primary one, then the overlays) shows this client buffer in the
    /// colours that Poise would draw.
    fn plane_reads(&mut self, plane: usize, record: &CommittedBufferRecord) -> bool {
        let yuv = (record.dmabuf.as_ref()).is_some_and(|d| is_yuv_format(d.format().code as u32));
        !yuv || (self.plane_colors.get_mut(plane))
            .is_some_and(|p| p.set(self.surface.device_fd(), record.coding))
    }

    /// Direct scanout: the client's own buffer goes on the screen, without import or drawing.
    /// `Err` says why the frame must be drawn.
    fn show_client_buffer(
        &mut self,
        state: &PoiseState,
        graph: &RenderGraph,
        frame: &Frame,
    ) -> Result<PresentOutcome, ScanoutDemotionReason> {
        let PrimaryPlanePlan::DirectScanout {
            buffer,
            src_rect,
            dst_rect,
            ..
        } = &graph.kms_plan.primary
        else {
            return Err(self.why_drawn(&graph.kms_plan.primary));
        };
        let Some(rec) = state
            .committed_buffers
            .get(&buffer.id)
            .filter(|rec| rec.dmabuf.is_some())
            .cloned()
        else {
            return Err(self.why_drawn(&graph.kms_plan.primary));
        };
        if !self.plane_reads(0, &rec) {
            return Err(ScanoutDemotionReason::VideoCoding);
        }
        let fb = match self.exporter.add_framebuffer(
            self.surface.device_fd(),
            ExportBuffer::Wayland(&rec.renderer_buffer),
            buffer.opaque,
        ) {
            Ok(Some(fb)) => fb,
            Ok(None) => return Err(ScanoutDemotionReason::FramebufferRefused),
            Err(err) => {
                debug!(
                    output = %self.name,
                    "direct scanout dmabuf fb export rejected ({err}); falling back to GLES3"
                );
                return Err(ScanoutDemotionReason::FramebufferRefused);
            }
        };
        let acquire_fence = rec
            .acquire_point
            .as_ref()
            .and_then(|pt| pt.export_sync_file().ok());

        let primary_src = Rectangle::<f64, BufferCoords>::new(
            (f64::from(src_rect.x), f64::from(src_rect.y)).into(),
            (f64::from(src_rect.w), f64::from(src_rect.h)).into(),
        );
        let primary_dst = Rectangle::<i32, Physical>::new(
            (dst_rect.x.round() as i32, dst_rect.y.round() as i32).into(),
            (
                dst_rect.w.round().max(1.0) as i32,
                dst_rect.h.round().max(1.0) as i32,
            )
                .into(),
        );
        let damage_clips = self.build_damage_clips(
            &graph.expanded_damage,
            frame.output_rect,
            primary_src,
            primary_dst,
        );

        // Try async tearing page-flip (`DRM_MODE_PAGE_FLIP_ASYNC`) when requested by
        // `wp_tearing_control_v1` and supported by the driver; fall back to vsync.
        let async_flip = graph.kms_plan.async_flip
            && frame.cursor_at.is_none()
            && !self.last_hardware_cursor
            && self.last_overlay_count == 0
            && self.try_submit_async_flip(&fb, acquire_fence.as_ref().map(|f| f.as_fd()));
        let submitted = async_flip
            || self.try_submit_planes(
                &fb,
                primary_src,
                primary_dst,
                acquire_fence.as_ref().map(|f| f.as_fd()),
                damage_clips.as_ref(),
                &[],
                frame.cursor_at,
            );
        if !submitted {
            debug!(
                output = %self.name,
                buffer_id = buffer.id,
                "atomic direct scanout test rejected; falling back to GLES3 composite"
            );
            return Err(ScanoutDemotionReason::AtomicTestRejected);
        }

        let hardware_cursor = frame.cursor_at.is_some();
        trace!(
            output = %self.name,
            buffer_id = buffer.id,
            hw_cursor = hardware_cursor,
            async_flip,
            "atomic KMS direct scanout submitted"
        );
        self.ready_fence = acquire_fence.as_ref().and_then(|f| f.try_clone().ok());
        self.last_async_flip = async_flip;
        self.frame_submitted(
            PresentedFrame {
                fb,
                primary_src,
                primary_dst,
                _backing: PresentedBacking::DirectScanout(rec.renderer_buffer),
                _overlays: Vec::new(),
                _damage_clips: damage_clips,
                rendered: frame.rendered,
            },
            true,
            hardware_cursor,
        );
        Ok(PresentOutcome::DirectScanout { hardware_cursor })
    }

    /// Draws the frame into the screen's next buffer and shows that. Windows that the planner gave
    /// a plane of their own (overlays) are not in it, and neither is a pointer that has one.
    fn show_drawn(
        &mut self,
        state: &mut PoiseState,
        renderer: &mut ScreenRenderer<'_>,
        graph: RenderGraph,
        frame: &Frame,
    ) -> Result<PresentOutcome, String> {
        // Whether `graph` is the kept one, which goes back once drawn.
        let mut kept = !(graph.direct_scanout
            || (frame.cursor_at.is_none() && graph.kms_plan.uses_hardware_cursor()));
        let mut graph = if kept {
            graph
        } else {
            let caps = KmsCapabilities {
                hardware_cursor_enabled: frame.cursor_at.is_some(),
                ..frame.caps.clone()
            };
            frame.compile(state, caps, ScanoutDemotionReason::AtomicTestRejected)
        };

        // Export any promoted KMS overlay plane candidates up front; if any fails export (e.g.
        // SHM-only buffer), recompile without overlay offload before rendering the primary plane.
        let mut overlays = Vec::new();
        if !graph.kms_plan.overlays.is_empty() {
            match self.prepare_overlay_planes(state, &graph.kms_plan.overlays) {
                Some(prepared) => overlays = prepared,
                None => {
                    graph = frame.compile_without_overlays(state);
                    kept = false;
                }
            }
        }

        let Some(slot) = self
            .swapchain
            .acquire()
            .map_err(|e| format!("swapchain acquire failed: {e}"))?
        else {
            self.needs_redraw = true;
            return Ok(PresentOutcome::WaitingVBlank);
        };
        let age = slot.age();
        let mut drawn = self.draw_into(state, renderer, &slot, &graph, age)?;

        let (fb_w, fb_h) = self.framebuffer_size();
        let primary_src =
            Rectangle::<f64, BufferCoords>::from_size((f64::from(fb_w), f64::from(fb_h)).into());
        let (mode_w, mode_h) = self.mode.size();
        let primary_dst = Rectangle::from_size(Size::<i32, Physical>::from((
            i32::from(mode_w).max(1),
            i32::from(mode_h).max(1),
        )));
        let mut damage_clips = self.build_damage_clips(
            &graph.expanded_damage,
            frame.output_rect,
            primary_src,
            primary_dst,
        );
        if kept {
            self.kept_graph.give_back(graph);
        }

        // What the kernel refuses is drawn into the frame instead: first the overlays, then the
        // pointer. A buffer that was drawn again has changed everywhere, so it has no clips.
        let mut cursor_at = frame.cursor_at;
        loop {
            if overlays.is_empty() && cursor_at.is_none() {
                self.submit_primary_no_cursor(
                    &drawn.fb,
                    primary_src,
                    primary_dst,
                    drawn.fence.as_ref().map(|f| f.as_fd()),
                    damage_clips.as_ref(),
                )?;
                break;
            }
            if self.try_submit_planes(
                &drawn.fb,
                primary_src,
                primary_dst,
                drawn.fence.as_ref().map(|f| f.as_fd()),
                damage_clips.as_ref(),
                &overlays,
                cursor_at,
            ) {
                break;
            }
            let graph = if overlays.is_empty() {
                debug!(
                    output = %self.name,
                    "cursor plane rejected by KMS; re-rendering frame with software cursor fallback"
                );
                cursor_at = None;
                frame.compile_without_planes(state)
            } else {
                debug!(
                    output = %self.name,
                    overlay_count = overlays.len(),
                    "KMS atomic test rejected overlay planes; falling back to GLES3 composition"
                );
                overlays.clear();
                frame.compile_without_overlays(state)
            };
            drop(drawn);
            drawn = self.draw_into(state, renderer, &slot, &graph, 0)?;
            damage_clips = None;
        }

        self.swapchain.submitted(&slot);
        self.ready_fence = self.last_render_fence.take();
        self.last_async_flip = false;
        self.frame_submitted(
            PresentedFrame {
                fb: drawn.fb,
                primary_src,
                primary_dst,
                _backing: PresentedBacking::Composited(slot),
                _overlays: overlays
                    .into_iter()
                    .map(|o| PresentedOverlay {
                        _fb: o.fb,
                        _buffer: o.buffer,
                    })
                    .collect(),
                _damage_clips: damage_clips,
                rendered: frame.rendered,
            },
            false,
            cursor_at.is_some(),
        );
        self.pending_damage
            .add_rects(std::mem::take(&mut self.copies_wait_at));
        Ok(PresentOutcome::Composited {
            hardware_cursor: cursor_at.is_some(),
        })
    }

    /// Draws `graph` into `slot`, whose picture is `age` frames old (0: draw all of it).
    fn draw_into(
        &mut self,
        state: &mut PoiseState,
        renderer: &mut ScreenRenderer<'_>,
        slot: &Slot<GbmBuffer>,
        graph: &RenderGraph,
        age: u8,
    ) -> Result<Drawn, String> {
        let mut dmabuf = slot
            .export()
            .map_err(|e| format!("swapchain dmabuf export failed: {e}"))?;
        let (fb_w, fb_h) = self.framebuffer_size();
        let size = Size::<i32, Physical>::from((fb_w as i32, fb_h as i32));
        let fence =
            self.render_graph_into_swapchain(state, renderer, &mut dmabuf, graph, size, age)?;
        let fb = self
            .exporter
            .add_framebuffer(
                self.surface.device_fd(),
                ExportBuffer::Allocator(&**slot),
                true,
            )
            .map_err(|e| format!("swapchain fb export failed: {e}"))?
            .ok_or_else(|| "swapchain fb export returned None".to_string())?;
        Ok(Drawn { fb, fence })
    }

    /// The kernel took the frame: nothing is left to draw until its refresh.
    fn frame_submitted(&mut self, frame: PresentedFrame, direct: bool, hardware_cursor: bool) {
        self.last_overlay_count = frame._overlays.len();
        self.pending_frame = Some(frame);
        self.pending_was_direct_scanout = direct;
        self.vblank_pending = true;
        self.power.committed();
        self.stats
            .record_submit(Instant::now(), monotonic_now(), direct);
        self.vrr.content_submitted(Instant::now());
        self.needs_redraw = false;
        self.cursor_dirty = false;
        self.pending_damage.clear();
        self.last_direct_scanout = direct;
        self.last_hardware_cursor = hardware_cursor;
    }
}
