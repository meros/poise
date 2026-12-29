//! The pointer: on a plane of its own where the hardware has one, else drawn into the frame.

use std::time::Instant;

use poise_math::{Rect, SdrPlaneEncoder};
use poise_render::CursorDescriptor;
use poise_render::gles::ImportedTexture;
use poise_types::OutputTransform;
use smithay::backend::allocator::gbm::{GbmBuffer, GbmBufferFlags};
use smithay::backend::allocator::{Format as DrmFormat, Fourcc, Modifier};
use smithay::backend::drm::DrmDeviceFd;
use smithay::backend::drm::gbm::framebuffer_from_bo;
use smithay::backend::renderer::ImportMem;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::input::pointer::{CursorIcon, CursorImageStatus};
use smithay::reexports::drm::control::Device as ControlDevice;
use smithay::utils::Size;
use tracing::{trace, warn};

use super::framebuffer::{KmsFramebuffer, SharedFramebuffer};
use super::{KmsOutputPresenter, PresentOutcome};
use crate::desktop_compat::monotonic_now;
use crate::state::PoiseState;
use crate::xcursor::{LoadedCursor, ThemedPointer, resize_image};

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
    /// Resolve a `CursorDescriptor` using real Xcursor dimensions & hotspot for themed cursors.
    pub(super) fn resolve_cursor_descriptor(&mut self, state: &PoiseState) -> CursorDescriptor {
        let Some(pointer) = state.themed_pointer() else {
            return state.cursor_descriptor(self.scale, self.cursor_size);
        };
        let scale = self.scale;
        state.themed_cursor_descriptor(self.load_themed(state, pointer), scale)
    }

    fn themed_size(&self) -> u32 {
        self.cursor_theme
            .target_size_for_scale(self.scale, self.cursor_size)
    }

    fn load_themed(&mut self, state: &PoiseState, pointer: ThemedPointer) -> &LoadedCursor {
        let size = self.themed_size();
        self.cursor_theme
            .load(pointer, size, state.theme_pictures())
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
        let pointer = software_pointer(state)?;
        let sig = pointer.signature(self.themed_size());
        if let Some((cached_sig, tex)) = &self.sw_cursor_tex
            && *cached_sig == sig
        {
            return Some(tex.clone());
        }
        let loaded = self.load_themed(state, pointer);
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
        let Some(pointer) = software_pointer(state) else {
            return Ok(());
        };
        // A client's own picture; the default pointer stands in while it has none.
        let own = match (&state.cursor_status, state.themed_pointer()) {
            (CursorImageStatus::Surface(surface), None) => Some(surface),
            _ => None,
        };
        let descriptor = own.map(|_| state.cursor_descriptor(self.scale, self.cursor_size));
        let own_buffer = descriptor.and_then(|d| Some((d.buffer?.id, d.size)));
        let signature =
            own_buffer.unwrap_or_else(|| (pointer.signature(self.themed_size()), (0, 0)));
        if self.cursor_signature == Some(signature) && self.cursor_fb.is_some() {
            return Ok(());
        }

        let own_image = own.zip(own_buffer).and_then(|(surface, (_, size))| {
            Some(resize_image(state.client_pointer_image(surface)?, size))
        });
        let image = match &own_image {
            Some(image) => image,
            None => self.load_themed(state, pointer),
        };
        let mut argb_pixels = vec![0u8; (cw * ch * 4) as usize];
        let copied = image.width.min(cw) as usize * 4;
        let rows = image.argb8888.chunks_exact(image.width as usize * 4);
        for (to, from) in argb_pixels.chunks_exact_mut(cw as usize * 4).zip(rows) {
            to[..copied].copy_from_slice(&from[..copied]);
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

/// The themed pointer of a frame that draws the pointer itself. A client's own picture is drawn
/// from its buffer, and the default pointer stands in while there is no such buffer.
pub(super) fn software_pointer(state: &PoiseState) -> Option<ThemedPointer> {
    let hidden = matches!(state.cursor_status, CursorImageStatus::Hidden);
    let default = ThemedPointer::Icon(CursorIcon::Default);
    (!hidden).then(|| state.themed_pointer().unwrap_or(default))
}
