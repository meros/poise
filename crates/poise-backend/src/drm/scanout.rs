//! Atomic KMS Direct Scanout & Hardware Cursor Plane presenter.
//!
//! Directly consumes `poise_render::KmsScanoutPlan` produced by Plane 4's fast-path
//! analyzer and executes it against a real Smithay `DrmSurface`:
//! - Primary plane Direct Scanout: zero-copy `GbmFramebuffer` export of client DMA-BUFs +
//!   `linux-drm-syncobj-v1` acquire fence + `DrmSurface::test_state` validation + atomic
//!   `page_flip`/`commit`, with seamless GLES3 swapchain fallback on rejection.
//! - Hardware Cursor Plane: dedicated DRM cursor plane (`PlaneClaim`) with built-in arrow
//!   cursor or client cursor surface upload, coexisting cleanly with primary Direct Scanout.

use std::os::fd::AsFd;

use poise_math::LinearRgba;
use poise_render::gles::{DEFAULT_CLEAR_LINEAR, GlesRenderBackend};
use poise_render::{
    CursorPlanePlan, KmsCapabilities, PrimaryPlanePlan, RenderGraph, ScanoutDemotionReason,
};
use poise_wm::OutputId;
use smithay::backend::allocator::dmabuf::AsDmabuf;
use smithay::backend::allocator::gbm::{GbmAllocator, GbmBuffer, GbmBufferFlags, GbmDevice};
use smithay::backend::allocator::{Format as DrmFormat, Fourcc, Modifier, Slot, Swapchain};
use smithay::backend::drm::exporter::gbm::GbmFramebufferExporter;
use smithay::backend::drm::exporter::{ExportBuffer, ExportFramebuffer};
use smithay::backend::drm::gbm::{GbmFramebuffer, framebuffer_from_bo};
use smithay::backend::drm::{DrmDeviceFd, DrmSurface, PlaneClaim, PlaneConfig, PlaneState};
use smithay::backend::renderer::Bind;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::renderer::utils::Buffer as RendererBuffer;
use smithay::input::pointer::CursorImageStatus;
use smithay::reexports::drm::control::{Mode, connector, crtc, plane};
use smithay::reexports::drm::node::DrmNode;
use smithay::reexports::wayland_server::Resource;
use smithay::utils::{Buffer as BufferCoords, Physical, Rectangle, Size, Transform};
use smithay::wayland::shm::with_buffer_contents;
use tracing::{debug, trace, warn};

use crate::state::PoiseState;

/// Result of presenting one frame on a KMS CRTC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresentOutcome {
    /// Previous page-flip is still waiting for VBlank; redraw queued.
    WaitingVBlank,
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

struct PresentedFrame {
    _fb: GbmFramebuffer,
    _backing: PresentedBacking,
}

struct CursorPlaneBuffer {
    _bo: GbmBuffer,
    fb: GbmFramebuffer,
    width: u32,
    height: u32,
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
    pub exporter: GbmFramebufferExporter<DrmDeviceFd>,
    pub gbm: GbmDevice<DrmDeviceFd>,
    pub cursor_plane: Option<(plane::Handle, PlaneClaim)>,
    pub cursor_size: (u32, u32),
    cursor_fb: Option<CursorPlaneBuffer>,
    cursor_signature: Option<u64>,
    active_frame: Option<PresentedFrame>,
    pending_frame: Option<PresentedFrame>,
    pub vblank_pending: bool,
    pub needs_redraw: bool,
    pub powered: bool,
    pub last_direct_scanout: bool,
    pub last_hardware_cursor: bool,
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
        import_node: Option<DrmNode>,
        renderer_formats: &[DrmFormat],
        cursor_size: (u32, u32),
    ) -> Self {
        let (phys_w, phys_h) = mode.size();
        let (fourcc, modifiers) = select_swapchain_format(&surface, renderer_formats);
        let allocator = GbmAllocator::new(
            gbm.clone(),
            GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
        );
        let swapchain = Swapchain::new(
            allocator,
            u32::from(phys_w).max(1),
            u32::from(phys_h).max(1),
            fourcc,
            modifiers,
        );
        let exporter = GbmFramebufferExporter::new(gbm.clone(), import_node);

        let cursor_plane = if !surface.is_legacy() {
            surface
                .planes()
                .cursor
                .iter()
                .find_map(|p| surface.claim_plane(p.handle).map(|claim| (p.handle, claim)))
        } else {
            None
        };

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
            cursor_plane,
            cursor_size: (cursor_size.0.max(32), cursor_size.1.max(32)),
            cursor_fb: None,
            cursor_signature: None,
            active_frame: None,
            pending_frame: None,
            vblank_pending: false,
            needs_redraw: true,
            powered: true,
            last_direct_scanout: false,
            last_hardware_cursor: false,
        }
    }

    /// Resize the primary swapchain when switching DRM modes.
    pub fn update_mode(&mut self, mode: Mode, scale: f32) -> Result<(), String> {
        self.mode = mode;
        self.scale = scale.clamp(0.25, 8.0);
        let (w, h) = mode.size();
        self.surface
            .use_mode(mode)
            .map_err(|e| format!("drm use_mode failed: {e}"))?;
        self.swapchain
            .resize(u32::from(w).max(1), u32::from(h).max(1));
        self.needs_redraw = true;
        Ok(())
    }

    /// Retire the previous frame when `DrmEvent::VBlank(crtc)` arrives.
    pub fn on_vblank(&mut self) {
        if let Some(presented) = self.pending_frame.take() {
            // Dropping the old `active_frame` releases its `WlBuffer` + signals its
            // `linux-drm-syncobj-v1` release point (or returns its swapchain slot).
            self.active_frame = Some(presented);
        }
        self.vblank_pending = false;
    }

    /// Reset internal KMS state after VT switch reactivation (`SessionEvent::ActivateSession`).
    pub fn reset_after_vt_switch(&mut self) {
        if let Err(err) = self.surface.reset_state() {
            warn!(output = %self.name, "drm reset_state failed after VT switch: {err}");
        }
        self.vblank_pending = false;
        self.pending_frame = None;
        self.needs_redraw = true;
    }

    /// Compile Plane 4's `RenderGraph` + `KmsScanoutPlan` and submit to KMS (atomic Direct Scanout
    /// + hardware cursor plane when eligible, with seamless GLES3 swapchain fallback).
    pub fn render_and_present(
        &mut self,
        state: &mut PoiseState,
        renderer: &mut GlesRenderer,
        gles_backend: &mut GlesRenderBackend,
    ) -> Result<PresentOutcome, String> {
        if !self.powered {
            self.needs_redraw = false;
            return Ok(PresentOutcome::WaitingVBlank);
        }
        if self.vblank_pending {
            self.needs_redraw = true;
            return Ok(PresentOutcome::WaitingVBlank);
        }

        let Some(output_rect) = state.output_rect_for(self.output_id) else {
            return Ok(PresentOutcome::WaitingVBlank);
        };
        let (mode_w, mode_h) = self.mode.size();
        let physical_size =
            Size::<i32, Physical>::from((i32::from(mode_w).max(1), i32::from(mode_h).max(1)));

        let caps = KmsCapabilities {
            atomic: !self.surface.is_legacy(),
            direct_scanout_enabled: self.direct_scanout_enabled,
            hardware_cursor_enabled: self.hardware_cursor_enabled && self.cursor_plane.is_some(),
            cursor_max_size: self.cursor_size,
            scale: self.scale,
            session_locked: state.is_session_locked(),
        };
        let cursor = Some(state.cursor_descriptor(self.cursor_size));
        let mut damage = state.scene.damage.clipped(output_rect);
        if damage.is_empty() && self.needs_redraw {
            damage.push(output_rect);
        }
        let graph = RenderGraph::compile_for_output(
            &state.scene,
            output_rect,
            damage.clone(),
            caps,
            cursor,
        );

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

        // ── Fast Path: Atomic KMS Direct Scanout ─────────────────────────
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

                    if self.try_submit_planes(
                        &scanout_fb,
                        primary_src,
                        primary_dst,
                        acquire_fence.as_ref().map(|f| f.as_fd()),
                        cursor_geom,
                    ) {
                        trace!(
                            output = %self.name,
                            buffer_id = buffer.id,
                            hw_cursor = hw_cursor_active,
                            "atomic KMS direct scanout submitted"
                        );
                        self.pending_frame = Some(PresentedFrame {
                            _fb: scanout_fb,
                            _backing: PresentedBacking::DirectScanout(rec.renderer_buffer),
                        });
                        self.vblank_pending = true;
                        self.needs_redraw = false;
                        self.last_direct_scanout = true;
                        self.last_hardware_cursor = hw_cursor_active;
                        return Ok(PresentOutcome::DirectScanout {
                            hardware_cursor: hw_cursor_active,
                        });
                    }
                    debug!(
                        output = %self.name,
                        buffer_id = buffer.id,
                        "atomic direct scanout test rejected; falling back to GLES3 composite"
                    );
                }
                Ok(None) => {}
                Err(err) => {
                    debug!(
                        output = %self.name,
                        "direct scanout dmabuf fb export rejected ({err}); falling back to GLES3"
                    );
                }
            }
        }

        // ── Composited Path: GLES3 Swapchain + Optional Hardware Cursor ──
        let fallback_caps = KmsCapabilities {
            hardware_cursor_enabled: hw_cursor_active,
            ..caps
        };
        let comp_graph = if graph.direct_scanout
            || (!hw_cursor_active && graph.kms_plan.uses_hardware_cursor())
        {
            RenderGraph::compile_composited_fallback(
                &state.scene,
                output_rect,
                damage,
                fallback_caps,
                cursor,
                ScanoutDemotionReason::AtomicTestRejected,
            )
        } else {
            graph
        };

        let Some(slot) = self
            .swapchain
            .acquire()
            .map_err(|e| format!("swapchain acquire failed: {e}"))?
        else {
            self.needs_redraw = true;
            return Ok(PresentOutcome::WaitingVBlank);
        };

        let mut dmabuf = slot
            .export()
            .map_err(|e| format!("swapchain dmabuf export failed: {e}"))?;
        let mut target = renderer
            .bind(&mut dmabuf)
            .map_err(|e| format!("gles bind swapchain dmabuf failed: {e}"))?;

        let clear_color = if state.is_session_locked() {
            LinearRgba::BLACK
        } else {
            DEFAULT_CLEAR_LINEAR
        };

        let wallpaper = state.wallpaper_path.clone();
        gles_backend.ensure_wallpaper(renderer, wallpaper.as_deref());

        let (_stats, sync_point) = gles_backend
            .render_output_frame(
                renderer,
                &mut target,
                &comp_graph,
                &state.gles_textures,
                physical_size,
                self.scale,
                Transform::Normal,
                clear_color,
                None,
            )
            .map_err(|e| e.to_string())?;
        drop(target);

        // Export explicit GLES render finish fence if supported, otherwise wait synchronously.
        let render_fence = match sync_point.export() {
            Some(fd) => Some(fd),
            None => {
                let _ = sync_point.wait();
                None
            }
        };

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
        let primary_dst = Rectangle::from_size(physical_size);

        let submitted_with_hw_cursor = if cursor_geom.is_some()
            && self.try_submit_planes(
                &fb,
                primary_src,
                primary_dst,
                render_fence.as_ref().map(|f| f.as_fd()),
                cursor_geom,
            ) {
            true
        } else {
            // Retry primary-only if cursor plane failed atomic test.
            let primary_only = [PlaneState {
                handle: self.surface.plane(),
                config: Some(PlaneConfig {
                    src: primary_src,
                    dst: primary_dst,
                    transform: Transform::Normal,
                    alpha: 1.0,
                    damage_clips: None,
                    fb: *fb.as_ref(),
                    fence: render_fence.as_ref().map(|f| f.as_fd()),
                }),
            }];
            if self.surface.commit_pending() {
                self.surface
                    .commit(primary_only, true)
                    .map_err(|e| format!("drm commit failed: {e}"))?;
            } else {
                self.surface
                    .page_flip(primary_only, true)
                    .map_err(|e| format!("drm page_flip failed: {e}"))?;
            }
            false
        };

        self.swapchain.submitted(&slot);
        self.pending_frame = Some(PresentedFrame {
            _fb: fb,
            _backing: PresentedBacking::Composited(slot),
        });
        self.vblank_pending = true;
        self.needs_redraw = false;
        self.last_direct_scanout = false;
        self.last_hardware_cursor = submitted_with_hw_cursor;
        Ok(PresentOutcome::Composited {
            hardware_cursor: submitted_with_hw_cursor,
        })
    }

    fn try_submit_planes(
        &self,
        primary_fb: &GbmFramebuffer,
        primary_src: Rectangle<f64, BufferCoords>,
        primary_dst: Rectangle<i32, Physical>,
        primary_fence: Option<std::os::fd::BorrowedFd<'_>>,
        cursor_geom: Option<(i32, i32)>,
    ) -> bool {
        let mut planes = Vec::with_capacity(2);
        planes.push(PlaneState {
            handle: self.surface.plane(),
            config: Some(PlaneConfig {
                src: primary_src,
                dst: primary_dst,
                transform: Transform::Normal,
                alpha: 1.0,
                damage_clips: None,
                fb: *primary_fb.as_ref(),
                fence: primary_fence,
            }),
        });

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
            self.surface.commit(planes, true)
        } else {
            self.surface.page_flip(planes, true)
        };
        submit.is_ok()
    }

    /// Ensure the dedicated DRM cursor plane has an uploaded `GbmFramebuffer` matching `state.cursor_status`.
    fn ensure_cursor_framebuffer(&mut self, state: &PoiseState) -> Result<(), String> {
        let (cw, ch) = self.cursor_size;
        let signature = match &state.cursor_status {
            CursorImageStatus::Hidden => return Ok(()),
            CursorImageStatus::Named(_) => 1u64,
            CursorImageStatus::Surface(surf) => {
                let sid = state.surface_to_id.get(&surf.id()).copied();
                sid.and_then(|id| state.scene.surfaces.get(id))
                    .and_then(|s| s.effective_buffer(false))
                    .map_or(1u64, |b| b.id.saturating_add(10))
            }
        };
        if self.cursor_signature == Some(signature) && self.cursor_fb.is_some() {
            return Ok(());
        }

        let mut argb_pixels = vec![0u8; (cw * ch * 4) as usize];
        let mut populated_from_client = false;

        if let CursorImageStatus::Surface(surf) = &state.cursor_status
            && let Some(&sid) = state.surface_to_id.get(&surf.id())
            && let Some(&buf_id) = state.surface_latest_buffer.get(&sid)
            && let Some(rec) = state.committed_buffers.get(&buf_id)
        {
            let _ = with_buffer_contents(&rec.renderer_buffer, |ptr, len, spec| {
                if spec.width > 0 && spec.height > 0 && spec.stride > 0 {
                    let copy_w = (spec.width as u32).min(cw) as usize;
                    let copy_h = (spec.height as u32).min(ch) as usize;
                    let stride = spec.stride as usize;
                    if len >= stride.saturating_mul(copy_h) {
                        // SAFETY: `with_buffer_contents` guarantees `ptr` is valid for `len` bytes.
                        let src = unsafe { std::slice::from_raw_parts(ptr, len) };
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

        if !populated_from_client {
            render_default_arrow_cursor(&mut argb_pixels, cw, ch);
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
            _bo: gbm_buf,
            fb,
            width: cw,
            height: ch,
        });
        self.cursor_signature = Some(signature);
        Ok(())
    }
}

/// Choose the highest-priority scanout format supported by both the KMS primary plane and GLES3.
fn select_swapchain_format(
    surface: &DrmSurface,
    renderer_formats: &[DrmFormat],
) -> (Fourcc, Vec<Modifier>) {
    let preferred_fourccs = [
        Fourcc::Xrgb8888,
        Fourcc::Argb8888,
        Fourcc::Xbgr8888,
        Fourcc::Abgr8888,
    ];
    let plane_formats = &surface.plane_info().formats;

    for fourcc in preferred_fourccs {
        let mut modifiers: Vec<Modifier> = plane_formats
            .iter()
            .filter(|f| f.code == fourcc)
            .filter(|f| {
                renderer_formats
                    .iter()
                    .any(|rf| rf.code == fourcc && rf.modifier == f.modifier)
            })
            .map(|f| f.modifier)
            .collect();
        if !modifiers.is_empty() {
            // Ensure Linear is available as a safe fallback if supported.
            if !modifiers.contains(&Modifier::Linear) {
                modifiers.push(Modifier::Linear);
            }
            return (fourcc, modifiers);
        }
    }

    (Fourcc::Argb8888, vec![Modifier::Linear, Modifier::Invalid])
}

/// Rasterize a crisp white-with-dark-outline pointer arrow into a BGRA8888/ARGB8888-LE cursor buffer.
fn render_default_arrow_cursor(buf: &mut [u8], width: u32, height: u32) {
    let cursor_h = 20u32.min(height);
    for y in 0..cursor_h {
        let max_x = ((y + 1).min(13)).min(width);
        for x in 0..max_x {
            let is_edge = x == 0 || x + 1 == max_x || y + 1 == cursor_h;
            let idx = ((y * width + x) * 4) as usize;
            if idx + 4 <= buf.len() {
                if is_edge {
                    // Opaque dark outline (premultiplied BGRA in little-endian ARGB8888)
                    buf[idx] = 24;
                    buf[idx + 1] = 24;
                    buf[idx + 2] = 28;
                    buf[idx + 3] = 255;
                } else {
                    // Crisp white fill
                    buf[idx] = 250;
                    buf[idx + 1] = 250;
                    buf[idx + 2] = 255;
                    buf[idx + 3] = 255;
                }
            }
        }
    }
}
