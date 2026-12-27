//! The pointer: on a plane of its own where the hardware has one, else drawn into the frame.

use std::time::Instant;

use poise_math::{Point, Rect, SdrPlaneEncoder};
use poise_render::CursorDescriptor;
use poise_render::gles::ImportedTexture;
use poise_types::OutputTransform;
use smithay::backend::allocator::gbm::{GbmBuffer, GbmBufferFlags};
use smithay::backend::allocator::{Format as DrmFormat, Fourcc, Modifier};
use smithay::backend::drm::DrmDeviceFd;
use smithay::backend::drm::gbm::framebuffer_from_bo;
use smithay::backend::renderer::ImportMem;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::input::pointer::CursorImageStatus;
use smithay::reexports::drm::control::Device as ControlDevice;
use smithay::reexports::wayland_server::Resource;
use smithay::utils::Size;
use smithay::wayland::shm::with_buffer_contents;
use tracing::{trace, warn};

use super::framebuffer::{KmsFramebuffer, SharedFramebuffer};
use super::{KmsOutputPresenter, PresentOutcome};
use crate::desktop_compat::monotonic_now;
use crate::state::PoiseState;
use crate::xcursor::named_cursor_signature;

pub(super) struct CursorPlaneBuffer {
    /// `None` under `poise-host`: the framebuffer holds the buffer, and a GEM handle kept on the
    /// shared KMS file would outlive a killed Poise.
    _bo: Option<GbmBuffer>,
    pub(super) fb: KmsFramebuffer,
    pub(super) width: u32,
    pub(super) height: u32,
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

impl KmsOutputPresenter {
    /// Resolve a `CursorDescriptor` using real Xcursor dimensions & hotspot for named cursors.
    pub(super) fn resolve_cursor_descriptor(&mut self, state: &PoiseState) -> CursorDescriptor {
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
    pub(super) fn try_cursor_only_update(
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

    /// Upload (and cache) the active Xcursor image as a GLES `ImportedTexture` for software-cursor
    /// fallback rendering.
    pub(super) fn ensure_software_cursor_texture(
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
    pub(super) fn ensure_cursor_framebuffer(&mut self, state: &PoiseState) -> Result<(), String> {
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

/// The themed pointer of a frame that draws the pointer itself. A client's cursor is drawn from its
/// buffer, and the default one stands in while there is no such buffer.
pub(super) fn software_cursor_icon(
    state: &PoiseState,
) -> Option<smithay::input::pointer::CursorIcon> {
    match &state.cursor_status {
        CursorImageStatus::Hidden => None,
        CursorImageStatus::Named(icon) => Some(*icon),
        CursorImageStatus::Surface(_) => Some(smithay::input::pointer::CursorIcon::Default),
    }
}
