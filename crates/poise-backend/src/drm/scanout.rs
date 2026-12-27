//! Atomic KMS Direct Scanout & Hardware Cursor Plane presenter.
//!
//! Directly consumes `poise_render::KmsScanoutPlan` produced by the fast-path
//! analyzer and executes it against a real Smithay `DrmSurface`:
//! - Primary plane Direct Scanout: zero-copy `GbmFramebuffer` export of client DMA-BUFs +
//!   `linux-drm-syncobj-v1` acquire fence + `DrmSurface::test_state` validation + atomic
//!   `page_flip`/`commit`, with seamless GLES3 swapchain fallback on rejection.
//! - Hardware Cursor Plane: dedicated DRM cursor plane (`PlaneClaim`) with cursor-plane-only
//!   fast-path updates (zero GLES3 re-composite on pointer motion), real Xcursor theme loading,
//!   and guaranteed software-cursor fallback when the cursor plane is unavailable or rejected.
//! - Per-output `DamageTracker` so multi-output `WaitingVBlank` never loses damage.
//! - GLES3 explicit-sync release retention: client `RendererBuffer`s stay pinned until the GLES
//!   render finish fence signals, preventing premature `linux-drm-syncobj-v1` release signals.

use std::os::fd::{AsFd, AsRawFd};
use std::time::{Duration, Instant};

use poise_math::{LinearRgba, Point, Rect};
use poise_render::gles::{DEFAULT_CLEAR_LINEAR, ImportedTexture};
use poise_render::{
    CursorDescriptor, CursorPlanePlan, KmsCapabilities, OverlayPlanePlan, PrimaryPlanePlan,
    RenderGraph, ScanoutDemotionReason,
};
use poise_scene::DamageTracker;
use poise_types::{AdaptiveSync, OutputId, OutputTransform};
use smithay::backend::allocator::dmabuf::AsDmabuf;
use smithay::backend::allocator::gbm::{GbmAllocator, GbmBuffer, GbmBufferFlags, GbmDevice};
use smithay::backend::allocator::{Format as DrmFormat, Fourcc, Modifier, Slot, Swapchain};
use smithay::backend::drm::exporter::gbm::GbmFramebufferExporter;
use smithay::backend::drm::exporter::{ExportBuffer, ExportFramebuffer};
use smithay::backend::drm::gbm::{GbmFramebuffer, framebuffer_from_bo};
use smithay::backend::drm::{
    DrmDeviceFd, DrmSurface, PlaneClaim, PlaneConfig, PlaneDamageClips, PlaneState,
};
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::renderer::utils::Buffer as RendererBuffer;
use smithay::backend::renderer::{Bind, ImportMem};
use smithay::input::pointer::CursorImageStatus;
use smithay::reexports::drm::control::atomic::AtomicModeReq;
use smithay::reexports::drm::control::{
    AtomicCommitFlags, Device as ControlDevice, Mode, connector, crtc, framebuffer, plane, property,
};
use smithay::reexports::drm::node::DrmNode;
use smithay::reexports::drm::{Device as DrmCapDevice, DriverCapability};
use smithay::reexports::wayland_server::Resource;
use smithay::utils::{Buffer as BufferCoords, Physical, Rectangle, Size, Transform};
use smithay::wayland::shm::with_buffer_contents;
use tracing::{debug, trace, warn};

use crate::desktop_compat::monotonic_now;
use crate::drm::evenness::{Evenness, Shown};
use crate::drm::hdr::ConnectorHdrState;
use crate::drm::health::{OutputStats, refresh_period};
use crate::drm::late_draw::LateDraw;
use crate::drm::output::{mode_refresh_mhz, mode_vblank};
use crate::drm::power::OutputPower;
use crate::drm::vrr::Vrr;
use crate::nested::{collect_graph_buffers, ensure_graph_dmabufs_imported};
use crate::outputs::TestRefusal;
use crate::renderer::{ScreenFrame, ScreenRenderer, VulkanScene};
use crate::state::PoiseState;
use crate::xcursor::{CursorThemeCache, named_cursor_signature};
use poise_math::SdrPlaneEncoder;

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

struct PreparedOverlay {
    plane_handle: plane::Handle,
    fb: KmsFramebuffer,
    src: Rectangle<f64, BufferCoords>,
    dst: Rectangle<i32, Physical>,
    alpha: f32,
    acquire_fence: Option<std::os::fd::OwnedFd>,
    buffer: RendererBuffer,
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

struct CursorPlaneBuffer {
    /// `None` under `poise-host`: the framebuffer holds the buffer, and a GEM handle kept on the
    /// shared KMS file would outlive a killed Poise.
    _bo: Option<GbmBuffer>,
    fb: KmsFramebuffer,
    width: u32,
    height: u32,
}

/// A framebuffer on the KMS file: Smithay's, or under `poise-host` one made from a dmabuf that
/// leaves no GEM handle on the shared file.
#[derive(Debug)]
pub enum KmsFramebuffer {
    Gbm(GbmFramebuffer),
    Shared(SharedFramebuffer),
}

impl AsRef<framebuffer::Handle> for KmsFramebuffer {
    fn as_ref(&self) -> &framebuffer::Handle {
        match self {
            Self::Gbm(fb) => fb.as_ref(),
            Self::Shared(fb) => &fb.fb,
        }
    }
}

impl smithay::backend::drm::Framebuffer for KmsFramebuffer {
    fn format(&self) -> DrmFormat {
        match self {
            Self::Gbm(fb) => smithay::backend::drm::Framebuffer::format(fb),
            Self::Shared(fb) => fb.format,
        }
    }
}

/// A framebuffer on the shared KMS file whose buffer only the framebuffer holds. Removed on drop.
#[derive(Debug)]
pub struct SharedFramebuffer {
    fb: framebuffer::Handle,
    format: DrmFormat,
    drm: DrmDeviceFd,
}

impl Drop for SharedFramebuffer {
    fn drop(&mut self) {
        if let Err(err) = self.drm.destroy_framebuffer(self.fb) {
            tracing::debug!(
                fb = u32::from(self.fb),
                "removing a framebuffer failed: {err}"
            );
        }
    }
}

struct PlanesOf {
    size: (u32, u32),
    format: Fourcc,
    modifier: Option<Modifier>,
    pitches: [u32; 4],
    handles: [Option<smithay::reexports::drm::buffer::Handle>; 4],
    offsets: [u32; 4],
}

impl smithay::reexports::drm::buffer::PlanarBuffer for PlanesOf {
    fn size(&self) -> (u32, u32) {
        self.size
    }
    fn format(&self) -> Fourcc {
        self.format
    }
    fn modifier(&self) -> Option<Modifier> {
        self.modifier
    }
    fn pitches(&self) -> [u32; 4] {
        self.pitches
    }
    fn handles(&self) -> [Option<smithay::reexports::drm::buffer::Handle>; 4] {
        self.handles
    }
    fn offsets(&self) -> [u32; 4] {
        self.offsets
    }
}

/// Put `dmabuf` on the KMS file `drm` as a framebuffer. The GEM handles of the import are closed
/// at once, so the framebuffer holds the only reference: a killed Poise leaves nothing else on the
/// shared file. Unlike Smithay's GBM import this opens no GBM device (no driver screen) there.
pub fn shared_framebuffer(
    drm: &DrmDeviceFd,
    dmabuf: &smithay::backend::allocator::dmabuf::Dmabuf,
    use_opaque: bool,
) -> std::io::Result<SharedFramebuffer> {
    use smithay::backend::allocator::Buffer as _;
    use smithay::reexports::drm::control::{Device as _, FbCmd2Flags};
    let mut handles = [None; 4];
    let mut pitches = [0; 4];
    let mut offsets = [0; 4];
    let mut opened = Vec::with_capacity(4);
    let mut result = Ok(());
    for (i, ((fd, offset), stride)) in dmabuf
        .handles()
        .zip(dmabuf.offsets())
        .zip(dmabuf.strides())
        .enumerate()
        .take(4)
    {
        match drm.prime_fd_to_buffer(fd) {
            Ok(h) => {
                if !opened.contains(&h) {
                    opened.push(h);
                }
                handles[i] = Some(h);
                offsets[i] = offset;
                pitches[i] = stride;
            }
            Err(err) => {
                result = Err(err);
                break;
            }
        }
    }
    let format = dmabuf.format();
    let code = if use_opaque {
        smithay::backend::allocator::format::get_opaque(format.code).unwrap_or(format.code)
    } else {
        format.code
    };
    let modifier = (format.modifier != Modifier::Invalid).then_some(format.modifier);
    let fb = result.and_then(|()| {
        let size = dmabuf.size();
        let planes = PlanesOf {
            size: (size.w as u32, size.h as u32),
            format: code,
            modifier,
            pitches,
            handles,
            offsets,
        };
        let flags = if modifier.is_some() {
            FbCmd2Flags::MODIFIERS
        } else {
            FbCmd2Flags::empty()
        };
        drm.add_planar_framebuffer(&planes, flags)
    });
    for h in opened {
        let _ = drm.close_buffer(h);
    }
    Ok(SharedFramebuffer {
        fb: fb?,
        format: DrmFormat {
            code,
            modifier: format.modifier,
        },
        drm: drm.clone(),
    })
}

/// An ARGB8888 cursor image as a framebuffer on the shared KMS file, from a dumb buffer whose
/// handle is closed once the framebuffer holds it.
fn shared_cursor(
    drm: &DrmDeviceFd,
    w: u32,
    h: u32,
    argb: &[u8],
) -> std::io::Result<SharedFramebuffer> {
    use smithay::reexports::drm::buffer::Buffer as _;
    let mut db = drm.create_dumb_buffer((w, h), Fourcc::Argb8888, 32)?;
    let filled = (|| {
        let pitch = db.pitch() as usize;
        let row = w as usize * 4;
        let mut map = drm.map_dumb_buffer(&mut db)?;
        for (y, src) in argb.chunks_exact(row).take(h as usize).enumerate() {
            map[y * pitch..y * pitch + row].copy_from_slice(src);
        }
        Ok::<_, std::io::Error>(())
    })();
    // Legacy AddFB with depth 32 and 32 bits per pixel is ARGB8888.
    let fb = filled.and_then(|()| ControlDevice::add_framebuffer(drm, &db, 32, 32));
    let _ = drm.destroy_dumb_buffer(db);
    Ok(SharedFramebuffer {
        fb: fb?,
        format: DrmFormat {
            code: Fourcc::Argb8888,
            modifier: Modifier::Linear,
        },
        drm: drm.clone(),
    })
}

/// Makes KMS framebuffers. Without `poise-host` this is Smithay's GBM exporter as is.
///
/// Under `poise-host` (`split`) Poise renders on a file of its own (the render node, or a private
/// open of the card), while framebuffers go on the KMS file that the host keeps for the session.
/// Every buffer, Poise's or a client's, then goes there as a dmabuf through
/// [`shared_framebuffer`]: a killed Poise leaves nothing on the shared file but framebuffers,
/// which the next one closes.
#[derive(Debug, Clone)]
pub struct KmsExporter {
    inner: GbmFramebufferExporter<DrmDeviceFd>,
    pub split: bool,
}

impl KmsExporter {
    /// `gbm`: the device buffers are allocated on; `split`: it is not the KMS file's.
    #[must_use]
    pub fn new(gbm: GbmDevice<DrmDeviceFd>, split: bool, import_node: Option<DrmNode>) -> Self {
        Self {
            inner: GbmFramebufferExporter::new(gbm, import_node),
            split,
        }
    }
}

type ExportError = smithay::backend::drm::exporter::gbm::Error;

fn import_error(err: std::io::Error) -> ExportError {
    ExportError::Gbm(smithay::backend::drm::gbm::Error::Import(err))
}

impl ExportFramebuffer<GbmBuffer> for KmsExporter {
    type Framebuffer = KmsFramebuffer;
    type Error = ExportError;

    fn add_framebuffer(
        &self,
        drm: &DrmDeviceFd,
        buffer: ExportBuffer<'_, GbmBuffer>,
        use_opaque: bool,
    ) -> Result<Option<KmsFramebuffer>, Self::Error> {
        if !self.split {
            return Ok(self
                .inner
                .add_framebuffer(drm, buffer, use_opaque)?
                .map(KmsFramebuffer::Gbm));
        }
        // A handle of the render file means nothing on the KMS file, even on the same card.
        let dmabuf = match buffer {
            ExportBuffer::Allocator(bo) => bo.export()?,
            ExportBuffer::Wayland(wl) => match smithay::wayland::dmabuf::get_dmabuf(wl) {
                Ok(dmabuf) => dmabuf.clone(),
                // Only dmabufs can be scanned out from here.
                Err(_) => return Ok(None),
            },
        };
        shared_framebuffer(drm, &dmabuf, use_opaque)
            .map(|fb| Some(KmsFramebuffer::Shared(fb)))
            .map_err(import_error)
    }

    fn can_add_framebuffer(&self, buffer: &ExportBuffer<'_, GbmBuffer>) -> bool {
        self.inner.can_add_framebuffer(buffer)
    }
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
    /// Whether the primary plane exposes `DRM_MODE_FB_DAMAGE_CLIPS`.
    pub has_fb_damage_clips: bool,
    /// Whether the DRM driver advertises asynchronous tearing page flips (`DRM_MODE_PAGE_FLIP_ASYNC`).
    pub async_flip_supported: bool,
    primary_fb_id_prop: Option<property::Handle>,
    primary_in_fence_prop: Option<property::Handle>,
    pub cursor_size: (u32, u32),
    pub cursor_theme: CursorThemeCache,
    cursor_fb: Option<CursorPlaneBuffer>,
    cursor_signature: Option<u64>,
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
    /// The gamma-control ramp while the output is HDR: Poise applies it to SDR light then, since
    /// the CRTC's LUT would apply it to PQ codes.
    pub hdr_ramp: Option<std::sync::Arc<[u16]>>,
    /// `sdr_brightness <nits>`; `None` follows the backlight.
    pub sdr_brightness: Option<f32>,
    /// Variable refresh rate: the setting, and whether it is on.
    pub vrr: Vrr,
    /// Pretend that KMS refuses modes (tests only).
    pub test_refusal: Option<TestRefusal>,
}

type SwapchainFormat = (Fourcc, Vec<Modifier>);

const fn is_10bit(code: Fourcc) -> bool {
    matches!(
        code,
        Fourcc::Xrgb2101010 | Fourcc::Xbgr2101010 | Fourcc::Argb2101010 | Fourcc::Abgr2101010
    )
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

/// Whether the kernel has a connector on the surface's CRTC (as of its last `reset_state`).
fn crtc_is_lit(surface: &DrmSurface) -> bool {
    surface.current_connectors().into_iter().next().is_some()
}

/// Ask KMS whether `surface` can show `mode`, and have the next frame set it. The screen may
/// already show it, after a takeover: then there is nothing to ask.
pub fn test_mode(
    surface: &DrmSurface,
    mode: Mode,
    pretend: Option<TestRefusal>,
) -> Result<(), String> {
    if pretend.is_some_and(|r| !r.late && r.refuses(&super::mode_info(&mode))) {
        return Err("poise_test_refuse_modes".to_string());
    }
    if crtc_is_lit(surface) && surface.current_mode() == mode && surface.pending_mode() == mode {
        return Ok(());
    }
    surface
        .use_mode(mode)
        .map_err(|e| format!("drm use_mode failed: {e}"))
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
            swapchain,
            exporter,
            gbm,
            modesets: std::cell::Cell::new(0),
            cursor_plane,
            overlay_planes,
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
            frame_done_at: Instant::now(),
            ready_fence: None,
            last_render_fence: None,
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
            hdr_ramp: None,
            sdr_brightness: None,
            vrr: Vrr::new(AdaptiveSync::Off),
            test_refusal: None,
        }
    }

    /// The gamma ramp Poise applies itself; a new one needs the whole picture drawn again.
    pub fn set_hdr_ramp(&mut self, ramp: Option<std::sync::Arc<[u16]>>) {
        if self.hdr_ramp != ramp {
            self.hdr_ramp = ramp;
            self.cursor_signature = None;
            self.pending_damage.mark_full();
            self.needs_redraw = true;
            self.cursor_dirty = true;
        }
    }

    /// Whether the primary plane and the renderer share a 10-bit format.
    #[must_use]
    pub const fn has_10bit_format(&self) -> bool {
        self.formats.1.is_some()
    }

    /// Bring the connector, the swapchain format and the output's colours to what `self.hdr`
    /// wants. Called with no flip in flight, before a frame is drawn.
    ///
    /// The connector is only switched while the CRTC is dark, and the kernel is asked before the
    /// screen goes dark: a screen that cannot do it never blinks. If the switch or the first frame
    /// fails, the output goes on in SDR.
    fn sync_color(&mut self, state: &mut PoiseState) -> Result<(), String> {
        if !self.hdr.take_dirty() {
            return Ok(());
        }
        let mut target = self.hdr.target();
        if self.hdr.must_switch(target.as_ref()) {
            if target.is_some()
                && let Err(err) =
                    self.hdr
                        .test(self.surface.device_fd(), self.connector, target.as_ref())
            {
                self.refuse_hdr(&err);
                target = None;
            }
            if self.hdr.must_switch(target.as_ref()) {
                self.switch_connector(&mut target).inspect_err(|_| {
                    // The caller tries again.
                    self.hdr.mark_dirty();
                })?;
            }
        }
        let _ = self.hdr.take_dirty();
        let ten_bit = target.is_some();
        let was_hdr = state.output_color_description_for(self.output_id).is_hdr();
        let format = self
            .formats
            .1
            .clone()
            .filter(|_| ten_bit)
            .unwrap_or_else(|| self.formats.0.clone());
        if format != self.swapchain_format {
            let (w, h) = self.framebuffer_size();
            self.swapchain = Swapchain::new(
                GbmAllocator::new(
                    self.gbm.clone(),
                    GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
                ),
                w,
                h,
                format.0,
                format.1.clone(),
            );
            self.swapchain_format = format;
        }
        state.set_output_color_description(
            self.output_id,
            target.unwrap_or_else(poise_math::ColorDescription::srgb),
        );
        // The cursor image and the gamma ramp depend on the encoding.
        self.cursor_signature = None;
        self.gamma_stale |= was_hdr != ten_bit;
        self.pending_damage.mark_full();
        self.needs_redraw = true;
        self.cursor_dirty = true;
        Ok(())
    }

    fn switch_connector(
        &mut self,
        target: &mut Option<poise_math::ColorDescription>,
    ) -> Result<(), String> {
        // Read before the screen goes dark: after a black picture, the kernel's word on its link.
        let link = super::object_property(self.surface.device_fd(), self.connector, "link-status");
        let link_was = match link {
            Some(0) => "good",
            Some(_) => "bad",
            None => "unknown",
        };
        if self.power.lit() {
            self.surface
                .clear()
                .map_err(|err| format!("dark for the HDR switch: {err}"))?;
            self.went_dark();
        }
        if let Err(err) = self
            .hdr
            .switch(self.surface.device_fd(), self.connector, target.as_ref())
        {
            if target.is_none() {
                return Err(err);
            }
            self.refuse_hdr(&err);
            *target = None;
            return self
                .hdr
                .switch(self.surface.device_fd(), self.connector, None);
        }
        tracing::info!(
            output = %self.name,
            hdr = target.is_some(),
            peak_nits = target.as_ref().map(poise_math::ColorDescription::effective_peak_nits),
            sdr_white_nits = target.as_ref().map(|t| t.luminances.reference_white_nits),
            link_was,
            "connector switched"
        );
        Ok(())
    }

    /// Back to SDR: the next frame switches the connector.
    pub fn refuse_hdr(&mut self, reason: &str) {
        warn!(output = %self.name, "HDR refused, the output stays SDR: {reason}");
        self.hdr.refuse(reason.to_string());
        self.pending_damage.mark_full();
        self.needs_redraw = true;
    }

    /// The CRTC was disabled: nothing of ours is on the screen any more.
    fn went_dark(&mut self) {
        self.power.turned_off();
        self.hdr.went_dark();
        self.active_frame = None;
        self.pending_frame = None;
        self.last_direct_scanout = false;
        self.last_hardware_cursor = false;
        self.last_overlay_count = 0;
        self.last_async_flip = false;
        self.swapchain.reset_buffer_ages();
    }

    /// Whether this output has pending primary-plane or cursor-plane work to present.
    #[must_use]
    pub fn needs_work(&self) -> bool {
        let now = Instant::now();
        self.draw_at.is_none()
            && (self.needs_redraw
                || self.pending_damage.is_dirty()
                || (self.cursor_dirty && self.vrr.cursor_wait(now).is_none()))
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

    /// Switch the output transform (call [`Self::test_transform`] first).
    pub fn set_transform(&mut self, transform: OutputTransform) {
        if self.transform == transform {
            return;
        }
        self.transform = transform;
        let (w, h) = self.framebuffer_size();
        self.swapchain.resize(w, h);
        self.pending_damage.mark_full();
        self.needs_redraw = true;
    }

    /// Ask KMS (atomic test-only commit) whether the primary plane can scan out with `transform`.
    pub fn test_transform(&mut self, transform: OutputTransform) -> Result<(), String> {
        if transform == OutputTransform::Normal {
            return Ok(());
        }
        if self.surface.is_legacy() {
            return Err("legacy KMS cannot rotate planes".to_string());
        }
        let (mw, mh) = self.mode.size();
        let (fw, fh) = transform.transformed_size(u32::from(mw).max(1), u32::from(mh).max(1));
        let allocator = GbmAllocator::new(
            self.gbm.clone(),
            GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
        );
        let mut probe = Swapchain::new(
            allocator,
            fw,
            fh,
            self.swapchain_format.0,
            self.swapchain_format.1.clone(),
        );
        let slot = probe
            .acquire()
            .map_err(|e| format!("probe buffer: {e}"))?
            .ok_or_else(|| "probe buffer unavailable".to_string())?;
        let fb = self
            .exporter
            .add_framebuffer(
                self.surface.device_fd(),
                ExportBuffer::Allocator(&*slot),
                true,
            )
            .map_err(|e| format!("probe fb: {e}"))?
            .ok_or_else(|| "probe fb export returned None".to_string())?;
        let plane = PlaneState {
            handle: self.surface.plane(),
            config: Some(PlaneConfig {
                src: Rectangle::from_size((f64::from(fw), f64::from(fh)).into()),
                dst: Rectangle::from_size((i32::from(mw), i32::from(mh)).into()),
                transform: crate::outputs::to_smithay_transform(transform),
                alpha: 1.0,
                damage_clips: None,
                fb: *fb.as_ref(),
                fence: None,
            }),
        };
        self.surface
            .test_state([plane], true)
            .map_err(|e| format!("KMS rejected transform {}: {e}", transform.sway_name()))
    }

    /// Resize the primary swapchain when switching DRM modes. A mode that is refused changes
    /// nothing.
    pub fn update_mode(&mut self, mode: Mode, scale: f32) -> Result<(), String> {
        test_mode(&self.surface, mode, self.test_refusal)?;
        self.mode = mode;
        self.scale = scale.clamp(0.25, 8.0);
        self.power.try_now();
        self.vrr.configure(self.vrr.setting);
        let (w, h) = self.framebuffer_size();
        self.swapchain.resize(w, h);
        self.pending_damage.mark_full();
        self.needs_redraw = true;
        Ok(())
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
        if self.hdr.frame_shown() {
            tracing::info!(output = %self.name, "first HDR frame on the screen");
        }
        if let Some(flip) = kernel_flip {
            let period = refresh_period(mode_refresh_mhz(&self.mode));
            self.late_draw.flipped(flip, period);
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
            "overlay_planes": self
                .overlay_planes
                .iter()
                .map(|(p, _)| u32::from(*p))
                .collect::<Vec<_>>(),
            "primary_plane": u32::from(self.surface.plane()),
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

    /// Reset internal KMS state after VT switch reactivation (`SessionEvent::ActivateSession`).
    pub fn reset_after_vt_switch(&mut self) {
        if let Err(err) = self.surface.reset_state() {
            warn!(output = %self.name, "drm reset_state failed after VT switch: {err}");
        }
        self.power.kernel_state_reset(crtc_is_lit(&self.surface));
        self.hdr
            .session_back(self.surface.device_fd(), self.connector);
        self.vblank_pending = false;
        self.pending_frame = None;
        self.active_frame = None;
        self.draw_at = None;
        self.stats.clear_pending_flip(false);
        self.pending_damage.mark_full();
        self.needs_redraw = true;
        self.cursor_dirty = true;
    }

    /// Resolve a `CursorDescriptor` using real Xcursor dimensions & hotspot for named cursors.
    fn resolve_cursor_descriptor(&mut self, state: &PoiseState) -> CursorDescriptor {
        match &state.cursor_status {
            CursorImageStatus::Named(icon) => {
                let target = self
                    .cursor_theme
                    .target_size_for_scale(self.scale, self.cursor_size);
                let loaded = self.cursor_theme.load(*icon, target);
                let inv_scale = 1.0 / self.scale.max(0.25);
                let hotspot = Point::new(
                    loaded.hotspot_x as f32 * inv_scale,
                    loaded.hotspot_y as f32 * inv_scale,
                );
                state.cursor_descriptor_with_named((loaded.width, loaded.height), hotspot)
            }
            _ => state.cursor_descriptor(self.cursor_size),
        }
    }

    /// Fast path for pointer motion / cursor shape updates when primary-plane scene content is
    /// unchanged: reuses the active primary FB and updates ONLY the DRM cursor plane with zero
    /// GLES3 composition.
    fn try_cursor_only_update(
        &mut self,
        state: &PoiseState,
        output_rect: Rect,
    ) -> Option<PresentOutcome> {
        if self.active_frame.is_none()
            || !self.hardware_cursor_enabled
            || self.cursor_plane.is_none()
            || self.last_overlay_count > 0
            || self.transform != OutputTransform::Normal
            || self.surface.commit_pending()
        {
            return None;
        }

        let cursor_desc = self.resolve_cursor_descriptor(state);
        let cursor_geom: Option<(i32, i32)> = if !cursor_desc.visible {
            None
        } else {
            let scale = self.scale.clamp(0.25, 8.0);
            let logical_x = cursor_desc.position.x - cursor_desc.hotspot.x;
            let logical_y = cursor_desc.position.y - cursor_desc.hotspot.y;
            let cw_logical = (cursor_desc.size.0.max(1) as f32) / scale;
            let ch_logical = (cursor_desc.size.1.max(1) as f32) / scale;
            let cursor_rect = Rect::new(logical_x, logical_y, cw_logical, ch_logical);
            if !cursor_rect.intersects(output_rect) {
                None
            } else if cursor_desc.size.0 <= self.cursor_size.0
                && cursor_desc.size.1 <= self.cursor_size.1
            {
                if self.ensure_cursor_framebuffer(state).is_err() || self.cursor_fb.is_none() {
                    return None;
                }
                Some(cursor_desc.plane_position(output_rect, scale))
            } else {
                // Cursor exceeds hardware plane dimensions -> software cursor composite required.
                return None;
            }
        };

        // If cursor is hidden/off-output AND was already off on the hardware cursor plane,
        // no KMS flip is needed at all!
        if cursor_geom.is_none() && !self.last_hardware_cursor {
            self.cursor_dirty = false;
            return Some(PresentOutcome::WaitingVBlank);
        }

        let active = self.active_frame.as_ref()?;
        if !self.try_submit_planes(
            &active.fb,
            active.primary_src,
            active.primary_dst,
            None,
            None,
            &[],
            cursor_geom,
        ) {
            return None;
        }

        self.vblank_pending = true;
        self.pending_was_direct_scanout = self.last_direct_scanout;
        self.ready_fence = None;
        self.stats
            .record_cursor_only_submit(Instant::now(), monotonic_now());
        self.cursor_dirty = false;
        self.last_hardware_cursor = cursor_geom.is_some();
        trace!(
            output = %self.name,
            hw_cursor = self.last_hardware_cursor,
            "cursor-only KMS plane flip submitted (zero GLES3 work)"
        );
        Some(PresentOutcome::CursorOnly)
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

        let (mode_w, mode_h) = self.mode.size();
        let crtc_size =
            Size::<i32, Physical>::from((i32::from(mode_w).max(1), i32::from(mode_h).max(1)));
        let (fb_w, fb_h) = self.framebuffer_size();
        let physical_size = Size::<i32, Physical>::from((fb_w as i32, fb_h as i32));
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
            overlay_planes_available: if untransformed && self.hdr_ramp.is_none() {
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

        // Why the picture of something fullscreen is drawn, for the health log.
        let mut refused = match &graph.kms_plan.primary {
            PrimaryPlanePlan::GpuComposite {
                reason: ScanoutDemotionReason::DisabledByConfig,
            } if !untransformed => ScanoutDemotionReason::OutputRotated,
            PrimaryPlanePlan::GpuComposite {
                reason: ScanoutDemotionReason::DisabledByConfig,
            } if self.hdr_ramp.is_some() => ScanoutDemotionReason::RampInHdr,
            PrimaryPlanePlan::GpuComposite { reason } => *reason,
            PrimaryPlanePlan::DirectScanout { .. } => ScanoutDemotionReason::NotADmabuf,
        };

        // Prepare hardware cursor plane buffer if cursor is active on this output.
        let mut hw_cursor_active = false;
        let cursor_geom = match graph.kms_plan.cursor {
            CursorPlanePlan::HardwarePlane { dst_x, dst_y, .. } => {
                if self.ensure_cursor_framebuffer(state).is_ok() && self.cursor_fb.is_some() {
                    hw_cursor_active = true;
                    Some((dst_x, dst_y))
                } else {
                    None
                }
            }
            CursorPlanePlan::Hidden | CursorPlanePlan::SoftwareComposite { .. } => None,
        };

        // ── Fast Path 1: Atomic KMS Direct Scanout (skips GLES DMA-BUF import!) ──
        if let PrimaryPlanePlan::DirectScanout {
            buffer,
            src_rect,
            dst_rect,
            ..
        } = &graph.kms_plan.primary
            && let Some(rec) = state.committed_buffers.get(&buffer.id).cloned()
            && rec.dmabuf.is_some()
        {
            match self.exporter.add_framebuffer(
                self.surface.device_fd(),
                ExportBuffer::Wayland(&rec.renderer_buffer),
                buffer.opaque,
            ) {
                Ok(Some(scanout_fb)) => {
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
                        output_rect,
                        primary_src,
                        primary_dst,
                    );

                    // Try async tearing page-flip (`DRM_MODE_PAGE_FLIP_ASYNC`) when requested by
                    // `wp_tearing_control_v1` and supported by the driver; fall back to vsync.
                    let mut used_async_flip = false;
                    let submitted = if graph.kms_plan.async_flip
                        && cursor_geom.is_none()
                        && !self.last_hardware_cursor
                        && self.last_overlay_count == 0
                        && self.try_submit_async_flip(
                            &scanout_fb,
                            acquire_fence.as_ref().map(|f| f.as_fd()),
                        ) {
                        used_async_flip = true;
                        true
                    } else {
                        self.try_submit_planes(
                            &scanout_fb,
                            primary_src,
                            primary_dst,
                            acquire_fence.as_ref().map(|f| f.as_fd()),
                            damage_clips.as_ref(),
                            &[],
                            cursor_geom,
                        )
                    };

                    if submitted {
                        trace!(
                            output = %self.name,
                            buffer_id = buffer.id,
                            hw_cursor = hw_cursor_active,
                            async_flip = used_async_flip,
                            "atomic KMS direct scanout submitted"
                        );
                        self.pending_frame = Some(PresentedFrame {
                            fb: scanout_fb,
                            primary_src,
                            primary_dst,
                            _backing: PresentedBacking::DirectScanout(rec.renderer_buffer),
                            _overlays: Vec::new(),
                            _damage_clips: damage_clips,
                            rendered,
                        });
                        self.pending_was_direct_scanout = true;
                        self.vblank_pending = true;
                        self.power.committed();
                        self.ready_fence = acquire_fence.as_ref().and_then(|f| f.try_clone().ok());
                        self.stats
                            .record_submit(Instant::now(), monotonic_now(), true);
                        self.vrr.content_submitted(Instant::now());
                        self.needs_redraw = false;
                        self.cursor_dirty = false;
                        self.pending_damage.clear();
                        self.last_direct_scanout = true;
                        self.last_hardware_cursor = hw_cursor_active;
                        self.last_overlay_count = 0;
                        self.last_async_flip = used_async_flip;
                        return Ok(PresentOutcome::DirectScanout {
                            hardware_cursor: hw_cursor_active,
                        });
                    }
                    refused = ScanoutDemotionReason::AtomicTestRejected;
                    debug!(
                        output = %self.name,
                        buffer_id = buffer.id,
                        "atomic direct scanout test rejected; falling back to GLES3 composite"
                    );
                }
                Ok(None) => refused = ScanoutDemotionReason::FramebufferRefused,
                Err(err) => {
                    refused = ScanoutDemotionReason::FramebufferRefused;
                    debug!(
                        output = %self.name,
                        "direct scanout dmabuf fb export rejected ({err}); falling back to GLES3"
                    );
                }
            }
        }

        // ── Composited Path: GLES3 Swapchain + Optional Hardware Overlays + Cursor ──
        let fallback_caps = KmsCapabilities {
            hardware_cursor_enabled: hw_cursor_active,
            ..caps.clone()
        };
        // Whether `comp_graph` is the kept one, which goes back once drawn.
        let mut kept =
            !(graph.direct_scanout || (!hw_cursor_active && graph.kms_plan.uses_hardware_cursor()));
        let mut comp_graph = if !kept {
            RenderGraph::compile_composited_fallback(
                &state.scene,
                output_rect,
                damage.clone(),
                fallback_caps.clone(),
                cursor,
                ScanoutDemotionReason::AtomicTestRejected,
            )
        } else {
            graph
        };

        // Export any promoted KMS overlay plane candidates up front; if any fails export (e.g.
        // SHM-only buffer), recompile without overlay offload before rendering the primary plane.
        let mut prepared_overlays = if !comp_graph.kms_plan.overlays.is_empty() {
            match self.prepare_overlay_planes(state, &comp_graph.kms_plan.overlays) {
                Some(ov) => ov,
                None => {
                    let no_ov_caps = KmsCapabilities {
                        overlay_planes_available: 0,
                        ..fallback_caps.clone()
                    };
                    comp_graph = RenderGraph::compile_composited_fallback(
                        &state.scene,
                        output_rect,
                        damage.clone(),
                        no_ov_caps,
                        cursor,
                        ScanoutDemotionReason::AtomicTestRejected,
                    );
                    kept = false;
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };

        let Some(slot) = self
            .swapchain
            .acquire()
            .map_err(|e| format!("swapchain acquire failed: {e}"))?
        else {
            self.needs_redraw = true;
            return Ok(PresentOutcome::WaitingVBlank);
        };
        let slot_age = slot.age();

        let mut dmabuf = slot
            .export()
            .map_err(|e| format!("swapchain dmabuf export failed: {e}"))?;

        let render_fence = self.render_graph_into_swapchain(
            state,
            renderer,
            &mut dmabuf,
            &comp_graph,
            physical_size,
            slot_age,
        )?;

        let fb = self
            .exporter
            .add_framebuffer(
                self.surface.device_fd(),
                ExportBuffer::Allocator(&*slot),
                true,
            )
            .map_err(|e| format!("swapchain fb export failed: {e}"))?
            .ok_or_else(|| "swapchain fb export returned None".to_string())?;

        let primary_src = Rectangle::<f64, BufferCoords>::from_size(
            (f64::from(physical_size.w), f64::from(physical_size.h)).into(),
        );
        let primary_dst = Rectangle::from_size(crtc_size);
        let mut damage_clips = self.build_damage_clips(
            &comp_graph.expanded_damage,
            output_rect,
            primary_src,
            primary_dst,
        );
        if kept {
            self.kept_graph.give_back(comp_graph);
        }

        // Try atomic commit with primary + overlays + hardware cursor.
        let (final_fb, submitted_with_hw_cursor, final_overlays) = if !prepared_overlays.is_empty()
            && self.try_submit_planes(
                &fb,
                primary_src,
                primary_dst,
                render_fence.as_ref().map(|f| f.as_fd()),
                damage_clips.as_ref(),
                &prepared_overlays,
                cursor_geom,
            ) {
            let pinned: Vec<PresentedOverlay> = prepared_overlays
                .drain(..)
                .map(|o| PresentedOverlay {
                    _fb: o.fb,
                    _buffer: o.buffer,
                })
                .collect();
            (fb, cursor_geom.is_some(), pinned)
        } else if !prepared_overlays.is_empty() {
            // Overlay planes rejected by KMS atomic test: re-render with all surfaces composited
            // into the primary plane (overlay_planes_available = 0), keeping cursor fallback safe.
            debug!(
                output = %self.name,
                overlay_count = prepared_overlays.len(),
                "KMS atomic test rejected overlay planes; falling back to GLES3 composition"
            );
            prepared_overlays.clear();
            drop(fb);
            drop(render_fence);
            let no_ov_caps = KmsCapabilities {
                overlay_planes_available: 0,
                hardware_cursor_enabled: hw_cursor_active,
                ..caps.clone()
            };
            let full_graph = RenderGraph::compile_composited_fallback(
                &state.scene,
                output_rect,
                damage.clone(),
                no_ov_caps,
                cursor,
                ScanoutDemotionReason::AtomicTestRejected,
            );
            let full_fence = self.render_graph_into_swapchain(
                state,
                renderer,
                &mut dmabuf,
                &full_graph,
                physical_size,
                0,
            )?;
            let full_fb = self
                .exporter
                .add_framebuffer(
                    self.surface.device_fd(),
                    ExportBuffer::Allocator(&*slot),
                    true,
                )
                .map_err(|e| format!("swapchain overlay-fallback fb export failed: {e}"))?
                .ok_or_else(|| "swapchain overlay-fallback fb export returned None".to_string())?;
            damage_clips = None;
            if cursor_geom.is_some()
                && self.try_submit_planes(
                    &full_fb,
                    primary_src,
                    primary_dst,
                    full_fence.as_ref().map(|f| f.as_fd()),
                    None,
                    &[],
                    cursor_geom,
                )
            {
                (full_fb, true, Vec::new())
            } else if cursor_geom.is_some() {
                drop(full_fb);
                drop(full_fence);
                let sw_caps = KmsCapabilities {
                    overlay_planes_available: 0,
                    hardware_cursor_enabled: false,
                    ..caps
                };
                let sw_graph = RenderGraph::compile_composited_fallback(
                    &state.scene,
                    output_rect,
                    damage,
                    sw_caps,
                    cursor,
                    ScanoutDemotionReason::SoftwareCursorRequired,
                );
                let sw_fence = self.render_graph_into_swapchain(
                    state,
                    renderer,
                    &mut dmabuf,
                    &sw_graph,
                    physical_size,
                    0,
                )?;
                let sw_fb = self
                    .exporter
                    .add_framebuffer(
                        self.surface.device_fd(),
                        ExportBuffer::Allocator(&*slot),
                        true,
                    )
                    .map_err(|e| format!("swapchain sw-cursor fb export failed: {e}"))?
                    .ok_or_else(|| "swapchain sw-cursor fb export returned None".to_string())?;
                self.submit_primary_no_cursor(
                    &sw_fb,
                    primary_src,
                    primary_dst,
                    sw_fence.as_ref().map(|f| f.as_fd()),
                    None,
                )?;
                (sw_fb, false, Vec::new())
            } else {
                self.submit_primary_no_cursor(
                    &full_fb,
                    primary_src,
                    primary_dst,
                    full_fence.as_ref().map(|f| f.as_fd()),
                    None,
                )?;
                (full_fb, false, Vec::new())
            }
        } else if cursor_geom.is_some()
            && self.try_submit_planes(
                &fb,
                primary_src,
                primary_dst,
                render_fence.as_ref().map(|f| f.as_fd()),
                damage_clips.as_ref(),
                &[],
                cursor_geom,
            )
        {
            (fb, true, Vec::new())
        } else if cursor_geom.is_some() {
            // Cursor plane rejected by KMS atomic test: NEVER drop the cursor silently!
            debug!(
                output = %self.name,
                "cursor plane rejected by KMS; re-rendering frame with software cursor fallback"
            );
            drop(fb);
            drop(render_fence);
            let sw_caps = KmsCapabilities {
                overlay_planes_available: 0,
                hardware_cursor_enabled: false,
                ..caps
            };
            let sw_graph = RenderGraph::compile_composited_fallback(
                &state.scene,
                output_rect,
                damage,
                sw_caps,
                cursor,
                ScanoutDemotionReason::SoftwareCursorRequired,
            );
            let sw_fence = self.render_graph_into_swapchain(
                state,
                renderer,
                &mut dmabuf,
                &sw_graph,
                physical_size,
                0,
            )?;
            let sw_fb = self
                .exporter
                .add_framebuffer(
                    self.surface.device_fd(),
                    ExportBuffer::Allocator(&*slot),
                    true,
                )
                .map_err(|e| format!("swapchain sw-cursor fb export failed: {e}"))?
                .ok_or_else(|| "swapchain sw-cursor fb export returned None".to_string())?;
            damage_clips = None;
            self.submit_primary_no_cursor(
                &sw_fb,
                primary_src,
                primary_dst,
                sw_fence.as_ref().map(|f| f.as_fd()),
                None,
            )?;
            (sw_fb, false, Vec::new())
        } else {
            self.submit_primary_no_cursor(
                &fb,
                primary_src,
                primary_dst,
                render_fence.as_ref().map(|f| f.as_fd()),
                damage_clips.as_ref(),
            )?;
            (fb, false, Vec::new())
        };

        let overlay_count = final_overlays.len();
        self.swapchain.submitted(&slot);
        self.pending_frame = Some(PresentedFrame {
            fb: final_fb,
            primary_src,
            primary_dst,
            _backing: PresentedBacking::Composited(slot),
            _overlays: final_overlays,
            _damage_clips: damage_clips,
            rendered,
        });
        self.pending_was_direct_scanout = false;
        self.vblank_pending = true;
        self.power.committed();
        self.ready_fence = self.last_render_fence.take();
        self.stats
            .record_submit(Instant::now(), monotonic_now(), false);
        if covered {
            self.stats.record_scanout_refused(refused.as_str());
        }
        self.vrr.content_submitted(Instant::now());
        self.needs_redraw = false;
        self.cursor_dirty = false;
        self.pending_damage.clear();
        self.pending_damage
            .add_rects(std::mem::take(&mut self.copies_wait_at));
        self.last_direct_scanout = false;
        self.last_hardware_cursor = submitted_with_hw_cursor;
        self.last_overlay_count = overlay_count;
        self.last_async_flip = false;
        Ok(PresentOutcome::Composited {
            hardware_cursor: submitted_with_hw_cursor,
        })
    }

    /// Lazily import graph DMA-BUFs, render `graph` into `dmabuf` with software cursor texture
    /// when needed, and retain sampled `RendererBuffer`s until the GLES finish fence signals.
    #[allow(clippy::too_many_arguments)]
    fn render_graph_into_swapchain(
        &mut self,
        state: &mut PoiseState,
        screen: &mut ScreenRenderer<'_>,
        dmabuf: &mut smithay::backend::allocator::dmabuf::Dmabuf,
        graph: &RenderGraph,
        physical_size: Size<i32, Physical>,
        buffer_age: u8,
    ) -> Result<Option<std::os::fd::OwnedFd>, String> {
        let (renderer, gles_backend) = match screen {
            ScreenRenderer::Gles { renderer, backend } => (&mut **renderer, &mut **backend),
            ScreenRenderer::Vulkan(scene) => {
                return self.render_graph_with_vulkan(state, scene, dmabuf, graph, buffer_age);
            }
        };
        let started = Instant::now();
        ensure_graph_dmabufs_imported(renderer, state, graph);
        let imported = Instant::now();
        self.frame_steps.import += imported - started;
        let sampled_buffers = collect_graph_buffers(graph, state);

        let cursor_started = Instant::now();
        let sw_cursor_tex = if matches!(
            graph.kms_plan.cursor,
            CursorPlanePlan::SoftwareComposite { .. }
        ) {
            self.ensure_software_cursor_texture(renderer, state)
        } else {
            None
        };
        self.frame_steps.cursor += cursor_started.elapsed();

        let mut target = renderer
            .bind(dmabuf)
            .map_err(|e| format!("gles bind swapchain dmabuf failed: {e}"))?;

        let clear_color = clear_color(state);

        // A new picture is decoded off this thread; this only uploads one that is ready.
        let wallpaper_started = Instant::now();
        let wallpaper = state.wallpaper.clone();
        gles_backend.ensure_wallpaper_in_background(
            renderer,
            wallpaper.as_ref(),
            state.wallpaper_output_sizes(),
        );
        self.frame_steps.wallpaper += wallpaper_started.elapsed();

        let is_10bit_target = is_10bit(self.swapchain_format.0);

        let (frame_stats, sync_point) = gles_backend
            .render_output_frame_with_options(
                renderer,
                &mut target,
                graph,
                &state.gles_textures,
                physical_size,
                self.scale,
                Transform::Normal,
                clear_color,
                sw_cursor_tex.as_ref(),
                buffer_age,
                is_10bit_target,
            )
            .map_err(|e| e.to_string())?;
        self.frame_steps.draw += imported.elapsed();
        self.frame_steps.gl = frame_stats.cpu;
        self.stats.missing_textures += frame_stats.missing_textures as u64;
        self.copies_wait_at = frame_stats.copies_wait_at;
        drop(target);

        // Export explicit GLES render finish fence and retain sampled client `RendererBuffer`s
        // until GPU sampling finishes (preventing premature syncobj release signaling).
        let render_fence = sync_point.export();
        self.last_render_fence = render_fence.as_ref().and_then(|f| f.try_clone().ok());
        if render_fence.is_some() {
            let _retained = state.retain_buffers_until_fence(sampled_buffers, &sync_point);
        } else {
            let _ = sync_point.wait();
            drop(sampled_buffers);
        }
        Ok(render_fence)
    }

    /// The same with Vulkan.
    fn render_graph_with_vulkan(
        &mut self,
        state: &mut PoiseState,
        scene: &mut VulkanScene,
        buffer: &smithay::backend::allocator::dmabuf::Dmabuf,
        graph: &RenderGraph,
        age: u8,
    ) -> Result<Option<std::os::fd::OwnedFd>, String> {
        let started = Instant::now();
        self.frame_steps.slowest_import = scene.import_and_time(state, graph);
        let sampled = collect_graph_buffers(graph, state);
        let imported = Instant::now();
        self.frame_steps.import += imported - started;

        if let CursorPlanePlan::SoftwareComposite { .. } = graph.kms_plan.cursor
            && let Some(icon) = software_cursor_icon(state)
        {
            let size = self
                .cursor_theme
                .target_size_for_scale(self.scale, self.cursor_size);
            scene.set_cursor(named_cursor_signature(icon, size), || {
                let image = self.cursor_theme.load(icon, size);
                (image.width, image.height, image.to_rgba8())
            });
        }
        let cursor_done = Instant::now();
        self.frame_steps.cursor += cursor_done - imported;
        scene.ensure_wallpaper(state, false);
        self.frame_steps.wallpaper += cursor_done.elapsed();

        let frame = ScreenFrame {
            buffer,
            age,
            clear: clear_color(state),
        };
        let (stats, done) = scene.draw_screen(graph, &frame)?;
        self.frame_steps.draw += imported.elapsed();
        self.stats.missing_textures += stats.missing_textures as u64;
        self.copies_wait_at = stats.copies_wait_at;
        self.unfinished_buffers = stats.unfinished_buffers;

        // The clients get their buffers back when Vulkan has read them. No fence means that it has.
        let fence = done.export();
        self.last_render_fence = fence.as_ref().and_then(|f| f.try_clone().ok());
        if fence.is_some() {
            let _retained = state.retain_buffers_until_fence(sampled, &done);
        }
        Ok(fence)
    }

    /// Build a `DRM_MODE_FB_DAMAGE_CLIPS` kernel blob for the primary plane when supported by the
    /// driver and damage is a strict subset of the output.
    fn build_damage_clips(
        &self,
        expanded_damage: &[Rect],
        output_rect: Rect,
        primary_src: Rectangle<f64, BufferCoords>,
        primary_dst: Rectangle<i32, Physical>,
    ) -> Option<PlaneDamageClips> {
        if !self.has_fb_damage_clips
            || self.surface.is_legacy()
            || self.transform != OutputTransform::Normal
            || expanded_damage.is_empty()
        {
            return None;
        }
        let scale = self.scale.clamp(0.25, 8.0);
        let mut phys_rects = Vec::with_capacity(expanded_damage.len());
        for d in expanded_damage {
            let Some(clipped) = d.intersection(output_rect) else {
                continue;
            };
            let x0 =
                (((clipped.x - output_rect.x) * scale).floor() as i32).clamp(0, primary_dst.size.w);
            let y0 =
                (((clipped.y - output_rect.y) * scale).floor() as i32).clamp(0, primary_dst.size.h);
            let x1 = (((clipped.right() - output_rect.x) * scale).ceil() as i32)
                .clamp(0, primary_dst.size.w);
            let y1 = (((clipped.bottom() - output_rect.y) * scale).ceil() as i32)
                .clamp(0, primary_dst.size.h);
            if x1 > x0 && y1 > y0 {
                phys_rects.push(Rectangle::new((x0, y0).into(), (x1 - x0, y1 - y0).into()));
            }
        }
        if phys_rects.is_empty() {
            return None;
        }
        let is_full = phys_rects.iter().any(|r| {
            r.loc.x <= 0
                && r.loc.y <= 0
                && r.size.w >= primary_dst.size.w
                && r.size.h >= primary_dst.size.h
        });
        if is_full {
            return None;
        }
        PlaneDamageClips::from_damage(
            self.surface.device_fd(),
            primary_src,
            primary_dst,
            phys_rects,
        )
        .ok()
        .flatten()
    }

    /// Export DMA-BUF framebuffers for all promoted KMS overlay plane candidates.
    /// Returns `None` if any candidate lacks a DMA-BUF or fails framebuffer export.
    fn prepare_overlay_planes(
        &mut self,
        state: &PoiseState,
        plans: &[OverlayPlanePlan],
    ) -> Option<Vec<PreparedOverlay>> {
        if plans.len() > self.overlay_planes.len() {
            return None;
        }
        let mut out = Vec::with_capacity(plans.len());
        for (idx, plan) in plans.iter().enumerate() {
            let rec = state.committed_buffers.get(&plan.buffer.id)?;
            rec.dmabuf.as_ref()?;
            let fb = self
                .exporter
                .add_framebuffer(
                    self.surface.device_fd(),
                    ExportBuffer::Wayland(&rec.renderer_buffer),
                    plan.buffer.opaque,
                )
                .ok()??;
            let acquire_fence = rec
                .acquire_point
                .as_ref()
                .and_then(|pt| pt.export_sync_file().ok());
            let (plane_handle, _) = self.overlay_planes[idx];
            let src = Rectangle::<f64, BufferCoords>::new(
                (f64::from(plan.src_rect.x), f64::from(plan.src_rect.y)).into(),
                (f64::from(plan.src_rect.w), f64::from(plan.src_rect.h)).into(),
            );
            let dst = Rectangle::<i32, Physical>::new(
                (
                    plan.dst_rect.x.round() as i32,
                    plan.dst_rect.y.round() as i32,
                )
                    .into(),
                (
                    plan.dst_rect.w.round().max(1.0) as i32,
                    plan.dst_rect.h.round().max(1.0) as i32,
                )
                    .into(),
            );
            out.push(PreparedOverlay {
                plane_handle,
                fb,
                src,
                dst,
                alpha: plan.alpha,
                acquire_fence,
                buffer: rec.renderer_buffer.clone(),
            });
        }
        Some(out)
    }

    /// Submit a tearing asynchronous page flip (`DRM_MODE_PAGE_FLIP_ASYNC`) on the primary plane
    /// via atomic commit after validating with `TEST_ONLY | PAGE_FLIP_ASYNC`.
    fn try_submit_async_flip(
        &self,
        primary_fb: &KmsFramebuffer,
        primary_fence: Option<std::os::fd::BorrowedFd<'_>>,
    ) -> bool {
        if self.surface.is_legacy() || !self.async_flip_supported || self.surface.commit_pending() {
            return false;
        }
        let Some(fb_prop) = self.primary_fb_id_prop else {
            return false;
        };
        let mut req = AtomicModeReq::new();
        req.add_property(
            self.surface.plane(),
            fb_prop,
            property::Value::Framebuffer(Some(*primary_fb.as_ref())),
        );
        if let Some(fence_prop) = self.primary_in_fence_prop {
            let val = primary_fence.map_or(-1_i64, |f| i64::from(f.as_raw_fd()));
            req.add_property(
                self.surface.plane(),
                fence_prop,
                property::Value::SignedRange(val),
            );
        }
        let fd = self.surface.device_fd();
        if fd
            .atomic_commit(
                AtomicCommitFlags::TEST_ONLY | AtomicCommitFlags::PAGE_FLIP_ASYNC,
                req.clone(),
            )
            .is_err()
        {
            return false;
        }
        fd.atomic_commit(
            AtomicCommitFlags::PAGE_FLIP_EVENT
                | AtomicCommitFlags::NONBLOCK
                | AtomicCommitFlags::PAGE_FLIP_ASYNC,
            req,
        )
        .is_ok()
    }

    /// `poise_test_refuse_modes ... late`.
    fn pretend_late_refusal(&self) -> bool {
        self.test_refusal
            .is_some_and(|r| r.late && r.refuses(&super::mode_info(&self.mode)))
            && self.surface.commit_pending()
    }

    fn submit_primary_no_cursor(
        &self,
        primary_fb: &KmsFramebuffer,
        primary_src: Rectangle<f64, BufferCoords>,
        primary_dst: Rectangle<i32, Physical>,
        primary_fence: Option<std::os::fd::BorrowedFd<'_>>,
        damage_clips: Option<&PlaneDamageClips>,
    ) -> Result<(), String> {
        if self.hdr.pretend_refusal() {
            return Err("drm commit failed: refused by POISE_TEST_HDR".to_string());
        }
        let mut planes = Vec::with_capacity(2 + self.overlay_planes.len());
        planes.push(PlaneState {
            handle: self.surface.plane(),
            config: Some(PlaneConfig {
                src: primary_src,
                dst: primary_dst,
                transform: crate::outputs::to_smithay_transform(self.transform),
                alpha: 1.0,
                damage_clips: damage_clips.map(PlaneDamageClips::blob),
                fb: *primary_fb.as_ref(),
                fence: primary_fence,
            }),
        });
        for (ov_handle, _) in &self.overlay_planes {
            planes.push(PlaneState {
                handle: *ov_handle,
                config: None,
            });
        }
        if let Some((cursor_handle, _)) = &self.cursor_plane {
            planes.push(PlaneState {
                handle: *cursor_handle,
                config: None,
            });
        }
        if self.pretend_late_refusal() {
            // As the kernel says it.
            return Err("drm commit failed: poise_test_refuse_modes (os error 28)".to_string());
        }
        if self.surface.commit_pending() {
            self.modesets.set(self.modesets.get() + 1);
            self.surface
                .commit(planes, true)
                .map_err(|e| format!("drm commit failed: {e}"))?;
        } else {
            self.surface
                .page_flip(planes, true)
                .map_err(|e| format!("drm page_flip failed: {e}"))?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn try_submit_planes(
        &self,
        primary_fb: &KmsFramebuffer,
        primary_src: Rectangle<f64, BufferCoords>,
        primary_dst: Rectangle<i32, Physical>,
        primary_fence: Option<std::os::fd::BorrowedFd<'_>>,
        damage_clips: Option<&PlaneDamageClips>,
        overlays: &[PreparedOverlay],
        cursor_geom: Option<(i32, i32)>,
    ) -> bool {
        if self.hdr.pretend_refusal() || self.pretend_late_refusal() {
            return false;
        }
        let mut planes = Vec::with_capacity(2 + self.overlay_planes.len());
        planes.push(PlaneState {
            handle: self.surface.plane(),
            config: Some(PlaneConfig {
                src: primary_src,
                dst: primary_dst,
                transform: crate::outputs::to_smithay_transform(self.transform),
                alpha: 1.0,
                damage_clips: damage_clips.map(PlaneDamageClips::blob),
                fb: *primary_fb.as_ref(),
                fence: primary_fence,
            }),
        });

        for (ov_handle, _) in &self.overlay_planes {
            let config = overlays
                .iter()
                .find(|o| o.plane_handle == *ov_handle)
                .map(|o| PlaneConfig {
                    src: o.src,
                    dst: o.dst,
                    transform: Transform::Normal,
                    alpha: o.alpha,
                    damage_clips: None,
                    fb: *o.fb.as_ref(),
                    fence: o.acquire_fence.as_ref().map(|f| f.as_fd()),
                });
            planes.push(PlaneState {
                handle: *ov_handle,
                config,
            });
        }

        if let Some((cursor_handle, _)) = &self.cursor_plane {
            let config = match (cursor_geom, &self.cursor_fb) {
                (Some((dx, dy)), Some(cfb)) => Some(PlaneConfig {
                    src: Rectangle::from_size((f64::from(cfb.width), f64::from(cfb.height)).into()),
                    dst: Rectangle::new(
                        (dx, dy).into(),
                        (cfb.width as i32, cfb.height as i32).into(),
                    ),
                    transform: Transform::Normal,
                    alpha: 1.0,
                    damage_clips: None,
                    fb: *cfb.fb.as_ref(),
                    fence: None,
                }),
                _ => None,
            };
            planes.push(PlaneState {
                handle: *cursor_handle,
                config,
            });
        }

        let allow_modeset = self.surface.commit_pending();
        if self
            .surface
            .test_state(planes.clone(), allow_modeset)
            .is_err()
        {
            return false;
        }
        let submit = if allow_modeset {
            self.modesets.set(self.modesets.get() + 1);
            self.surface.commit(planes, true)
        } else {
            self.surface.page_flip(planes, true)
        };
        submit.is_ok()
    }

    /// Upload (and cache) the active Xcursor image as a GLES `ImportedTexture` for software-cursor
    /// fallback rendering.
    fn ensure_software_cursor_texture(
        &mut self,
        renderer: &mut GlesRenderer,
        state: &PoiseState,
    ) -> Option<ImportedTexture> {
        let icon = software_cursor_icon(state)?;
        let target = self
            .cursor_theme
            .target_size_for_scale(self.scale, self.cursor_size);
        let sig = named_cursor_signature(icon, target);
        if let Some((cached_sig, tex)) = &self.sw_cursor_tex
            && *cached_sig == sig
        {
            return Some(tex.clone());
        }
        let loaded = self.cursor_theme.load(icon, target);
        let rgba = loaded.to_rgba8();
        match renderer.import_memory(
            &rgba,
            Fourcc::Abgr8888,
            Size::from((loaded.width as i32, loaded.height as i32)),
            false,
        ) {
            Ok(gles_tex) => {
                let imported = ImportedTexture::from_2d(gles_tex, false);
                self.sw_cursor_tex = Some((sig, imported.clone()));
                Some(imported)
            }
            Err(err) => {
                warn!(output = %self.name, "failed to upload software cursor texture: {err}");
                None
            }
        }
    }

    /// Ensure the dedicated DRM cursor plane has an uploaded `GbmFramebuffer` matching `state.cursor_status`.
    fn ensure_cursor_framebuffer(&mut self, state: &PoiseState) -> Result<(), String> {
        let (cw, ch) = self.cursor_size;
        let target_size = self
            .cursor_theme
            .target_size_for_scale(self.scale, self.cursor_size);
        let signature = match &state.cursor_status {
            CursorImageStatus::Hidden => return Ok(()),
            CursorImageStatus::Named(icon) => named_cursor_signature(*icon, target_size),
            CursorImageStatus::Surface(surf) => {
                let sid = state.surface_to_id.get(&surf.id()).copied();
                sid.and_then(|id| state.scene.surfaces.get(id))
                    .and_then(|s| s.effective_buffer(false))
                    .map_or_else(
                        || {
                            named_cursor_signature(
                                smithay::input::pointer::CursorIcon::Default,
                                target_size,
                            )
                        },
                        |b| b.id.saturating_add(10),
                    )
            }
        };
        if self.cursor_signature == Some(signature) && self.cursor_fb.is_some() {
            return Ok(());
        }

        let mut argb_pixels = vec![0u8; (cw * ch * 4) as usize];
        let mut populated_from_client = false;

        if let CursorImageStatus::Surface(surf) = &state.cursor_status {
            let client_buf = state
                .surface_to_id
                .get(&surf.id())
                .and_then(|sid| state.surface_latest_buffer.get(sid))
                .and_then(|buf_id| state.committed_buffers.get(buf_id))
                .map(|rec| rec.renderer_buffer.clone())
                .or_else(|| {
                    smithay::wayland::compositor::with_states(surf, |states| {
                        states
                            .data_map
                            .get::<smithay::backend::renderer::utils::RendererSurfaceStateUserData>(
                            )
                            .and_then(|d| d.lock().ok())
                            .and_then(|g| g.buffer().cloned())
                    })
                });
            if let Some(buf) = client_buf {
                let _ = with_buffer_contents(&buf, |ptr, len, spec| {
                    if spec.width > 0 && spec.height > 0 && spec.stride > 0 {
                        let copy_w = (spec.width as u32).min(cw) as usize;
                        let copy_h = (spec.height as u32).min(ch) as usize;
                        let stride = spec.stride as usize;
                        let offset = spec.offset.max(0) as usize;
                        if len >= offset.saturating_add(stride.saturating_mul(copy_h)) {
                            // SAFETY: `with_buffer_contents` guarantees `ptr` is valid for `len` bytes.
                            let src = unsafe {
                                std::slice::from_raw_parts(ptr.add(offset), stride * copy_h)
                            };
                            for row in 0..copy_h {
                                let s = &src[row * stride..row * stride + copy_w * 4];
                                let d = &mut argb_pixels
                                    [row * (cw as usize) * 4..row * (cw as usize) * 4 + copy_w * 4];
                                d.copy_from_slice(s);
                            }
                            populated_from_client = true;
                        }
                    }
                });
            }
        }

        if !populated_from_client {
            let icon = match &state.cursor_status {
                CursorImageStatus::Named(icon) => *icon,
                _ => smithay::input::pointer::CursorIcon::Default,
            };
            let loaded = self.cursor_theme.load(icon, target_size);
            let copy_w = loaded.width.min(cw) as usize;
            let copy_h = loaded.height.min(ch) as usize;
            let src_stride = (loaded.width as usize) * 4;
            let dst_stride = (cw as usize) * 4;
            for row in 0..copy_h {
                let s = &loaded.argb8888[row * src_stride..row * src_stride + copy_w * 4];
                let d = &mut argb_pixels[row * dst_stride..row * dst_stride + copy_w * 4];
                d.copy_from_slice(s);
            }
        }

        if self.hdr.on() {
            // No shader draws this plane, and the screen reads PQ.
            SdrPlaneEncoder::new(
                &state.output_color_description_for(self.output_id),
                self.hdr_ramp.as_deref(),
            )
            .encode_argb8888(&mut argb_pixels);
        }
        if self.exporter.split {
            // A dumb buffer on the KMS file; its handle is closed once the framebuffer holds it.
            let fb = shared_cursor(self.surface.device_fd(), cw, ch, &argb_pixels)
                .map_err(|e| format!("failed to make the cursor framebuffer: {e}"))?;
            self.cursor_fb = Some(CursorPlaneBuffer {
                _bo: None,
                fb: KmsFramebuffer::Shared(fb),
                width: cw,
                height: ch,
            });
            self.cursor_signature = Some(signature);
            return Ok(());
        }
        let mut bo = self
            .gbm
            .create_buffer_object::<()>(
                cw,
                ch,
                Fourcc::Argb8888,
                GbmBufferFlags::CURSOR | GbmBufferFlags::WRITE,
            )
            .or_else(|_| {
                self.gbm.create_buffer_object::<()>(
                    cw,
                    ch,
                    Fourcc::Argb8888,
                    GbmBufferFlags::SCANOUT | GbmBufferFlags::WRITE,
                )
            })
            .map_err(|e| format!("failed to allocate cursor GBM BO: {e}"))?;

        bo.write(&argb_pixels)
            .map_err(|e| format!("failed to upload cursor pixels: {e}"))?;
        let gbm_buf = GbmBuffer::from_bo(bo, true);
        let fb = framebuffer_from_bo(self.surface.device_fd(), &gbm_buf, false)
            .map_err(|e| format!("failed to create cursor DRM fb: {e}"))?;

        self.cursor_fb = Some(CursorPlaneBuffer {
            _bo: Some(gbm_buf),
            fb: KmsFramebuffer::Gbm(fb),
            width: cw,
            height: ch,
        });
        self.cursor_signature = Some(signature);
        Ok(())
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

/// The themed pointer of a frame that draws the pointer itself. A client's cursor is drawn from its
/// buffer, and the default one stands in while there is no such buffer.
fn software_cursor_icon(state: &PoiseState) -> Option<smithay::input::pointer::CursorIcon> {
    match &state.cursor_status {
        CursorImageStatus::Hidden => None,
        CursorImageStatus::Named(icon) => Some(*icon),
        CursorImageStatus::Surface(_) => Some(smithay::input::pointer::CursorIcon::Default),
    }
}

/// Look up `"FB_ID"`, `"IN_FENCE_FD"`, and `"FB_DAMAGE_CLIPS"` on `plane` once so per-frame
/// submission incurs zero property-lookup ioctls.
fn probe_primary_plane_props(
    fd: &DrmDeviceFd,
    handle: plane::Handle,
) -> (Option<property::Handle>, Option<property::Handle>, bool) {
    let Ok(props) = fd.get_properties(handle) else {
        return (None, None, false);
    };
    let mut fb_id = None;
    let mut in_fence = None;
    let mut has_damage_clips = false;
    for &prop in props.as_props_and_values().0 {
        let Ok(info) = fd.get_property(prop) else {
            continue;
        };
        match info.name().to_string_lossy().as_ref() {
            "FB_ID" => fb_id = Some(prop),
            "IN_FENCE_FD" => in_fence = Some(prop),
            "FB_DAMAGE_CLIPS" => has_damage_clips = true,
            _ => {}
        }
    }
    (fb_id, in_fence, has_damage_clips)
}

/// Choose the highest-priority scanout format supported by both the KMS primary plane and renderer.
///
/// When `prefer_10bit` is `true` (HDR10 output), prefers 10-bit formats (`XRGB2101010`,
/// `XBGR2101010`, `ARGB2101010`, `ABGR2101010`) before falling back to 8-bit formats.
/// Only modifiers both sides accept are offered to GBM (on Intel Xe2 that is the tiled/CCS set
/// plus `Linear`). `Linear` is kept as a fallback only when both sides support it, and the
/// implicit-modifier fallback never mixes `Invalid` with explicit modifiers (GBM rejects that).
pub(crate) fn choose_swapchain_format(
    plane_formats: &[DrmFormat],
    renderer_formats: &[DrmFormat],
    prefer_10bit: bool,
) -> (Fourcc, Vec<Modifier>) {
    let sdr_fourccs = [
        Fourcc::Xrgb8888,
        Fourcc::Argb8888,
        Fourcc::Xbgr8888,
        Fourcc::Abgr8888,
    ];
    let hdr_fourccs = [
        Fourcc::Xrgb2101010,
        Fourcc::Xbgr2101010,
        Fourcc::Argb2101010,
        Fourcc::Abgr2101010,
        Fourcc::Xrgb8888,
        Fourcc::Argb8888,
        Fourcc::Xbgr8888,
        Fourcc::Abgr8888,
    ];
    let preferred_fourccs: &[Fourcc] = if prefer_10bit {
        &hdr_fourccs
    } else {
        &sdr_fourccs
    };
    let renderer_has = |f: &DrmFormat| renderer_formats.contains(f);

    for &fourcc in preferred_fourccs {
        let mut modifiers: Vec<Modifier> = plane_formats
            .iter()
            .filter(|f| f.code == fourcc && f.modifier != Modifier::Invalid && renderer_has(f))
            .map(|f| f.modifier)
            .collect();
        modifiers.sort_by_key(|m| u64::from(*m));
        modifiers.dedup();
        if !modifiers.is_empty() {
            // Keep Linear last so GBM prefers the tiled/compressed layouts.
            if let Some(pos) = modifiers.iter().position(|m| *m == Modifier::Linear) {
                let linear = modifiers.remove(pos);
                modifiers.push(linear);
            }
            return (fourcc, modifiers);
        }
    }

    // No explicit-modifier overlap (legacy plane without IN_FORMATS, or a driver without
    // modifier support): let GBM pick an implicit layout the scanout engine accepts.
    for &fourcc in preferred_fourccs {
        let plane_ok = plane_formats.iter().any(|f| f.code == fourcc);
        let renderer_ok = renderer_formats.iter().any(|f| f.code == fourcc);
        if plane_ok && renderer_ok {
            return (fourcc, vec![Modifier::Invalid]);
        }
    }
    (Fourcc::Xrgb8888, vec![Modifier::Invalid])
}

#[cfg(test)]
mod format_tests {
    use super::*;

    fn f(code: Fourcc, modifier: Modifier) -> DrmFormat {
        DrmFormat { code, modifier }
    }

    // I915_FORMAT_MOD_4_TILED_LNL_CCS, as advertised by the Xe2 (Lunar Lake) primary planes.
    const LNL_CCS: u64 = 0x0100_0000_0000_0010;
    const TILED_4: u64 = 0x0100_0000_0000_0009;

    #[test]
    fn intersects_plane_and_renderer_modifiers_with_linear_last() {
        let plane = vec![
            f(Fourcc::Xrgb8888, Modifier::Linear),
            f(Fourcc::Xrgb8888, Modifier::from(LNL_CCS)),
            f(Fourcc::Xrgb8888, Modifier::from(TILED_4)),
        ];
        let renderer = vec![
            f(Fourcc::Xrgb8888, Modifier::Linear),
            f(Fourcc::Xrgb8888, Modifier::from(TILED_4)),
        ];
        let (code, mods) = choose_swapchain_format(&plane, &renderer, false);
        assert_eq!(code, Fourcc::Xrgb8888);
        assert_eq!(mods, vec![Modifier::from(TILED_4), Modifier::Linear]);
    }

    #[test]
    fn never_adds_linear_the_plane_does_not_support() {
        let plane = vec![f(Fourcc::Xrgb8888, Modifier::from(TILED_4))];
        let renderer = vec![
            f(Fourcc::Xrgb8888, Modifier::Linear),
            f(Fourcc::Xrgb8888, Modifier::from(TILED_4)),
        ];
        let (_, mods) = choose_swapchain_format(&plane, &renderer, false);
        assert_eq!(mods, vec![Modifier::from(TILED_4)]);
    }

    #[test]
    fn implicit_fallback_never_mixes_invalid_with_explicit() {
        let plane = vec![f(Fourcc::Argb8888, Modifier::Invalid)];
        let renderer = vec![f(Fourcc::Argb8888, Modifier::Linear)];
        let (code, mods) = choose_swapchain_format(&plane, &renderer, false);
        assert_eq!(code, Fourcc::Argb8888);
        assert_eq!(mods, vec![Modifier::Invalid]);
    }

    #[test]
    fn prefers_xrgb_over_argb() {
        let both = vec![
            f(Fourcc::Argb8888, Modifier::Linear),
            f(Fourcc::Xrgb8888, Modifier::Linear),
        ];
        let (code, _) = choose_swapchain_format(&both, &both, false);
        assert_eq!(code, Fourcc::Xrgb8888);
    }

    #[test]
    fn prefers_10bit_format_when_hdr_requested_and_falls_back_cleanly() {
        let formats = vec![
            f(Fourcc::Xrgb8888, Modifier::Linear),
            f(Fourcc::Xrgb2101010, Modifier::from(TILED_4)),
            f(Fourcc::Xrgb2101010, Modifier::Linear),
        ];
        let (code_hdr, mods_hdr) = choose_swapchain_format(&formats, &formats, true);
        assert_eq!(code_hdr, Fourcc::Xrgb2101010);
        assert_eq!(mods_hdr, vec![Modifier::from(TILED_4), Modifier::Linear]);

        let sdr_only = vec![f(Fourcc::Xrgb8888, Modifier::Linear)];
        let (code_fb, _) = choose_swapchain_format(&sdr_only, &sdr_only, true);
        assert_eq!(code_fb, Fourcc::Xrgb8888);
    }
}
