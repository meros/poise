//! The pointer: on a plane of its own where the hardware has one, else drawn into the frame.

use std::time::Instant;

use poise_buffer::dmabuf::{Dmabuf, DmabufFlags, Plane};
use poise_buffer::{CardFile, Format, Fourcc, Modifier};
use poise_kms::{Card, Refusal};
use poise_math::{Rect, SdrPlaneEncoder};
use poise_render::CursorDescriptor;
use poise_render::gles::ImportedTexture;
use poise_types::OutputTransform;
use smithay::backend::renderer::ImportMem;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::input::pointer::{CursorIcon, CursorImageStatus};
use smithay::reexports::drm::control::Device as ControlDevice;
use smithay::utils::Size;
use tracing::{trace, warn};

use super::{KmsOutputPresenter, PresentOutcome};
use crate::desktop_compat::monotonic_now;
use crate::drm::health::FrameError;
use crate::state::PoiseState;
use crate::xcursor::{LoadedCursor, ThemedPointer, resize_image};

/// A picture of the pointer, 32 bits a pixel, in memory that every card can show. The file keeps no
/// handle of it: one on the file that `poise-host` keeps would outlive a killed Poise.
fn cursor_buffer(file: &CardFile, size: (u32, u32), argb: &[u8]) -> std::io::Result<Dmabuf> {
    use smithay::reexports::drm::buffer::Buffer as _;
    let mut memory = file.create_dumb_buffer(size, Fourcc::Argb8888, 32)?;
    let stride = memory.pitch();
    let filled = (|| {
        let row = size.0 as usize * 4;
        let mut map = file.map_dumb_buffer(&mut memory)?;
        for (to, from) in map.chunks_mut(stride as usize).zip(argb.chunks_exact(row)) {
            to[..row].copy_from_slice(from);
        }
        Ok::<_, std::io::Error>(())
    })();
    let flags = (libc::O_CLOEXEC | libc::O_RDWR) as u32;
    let exported = filled.and_then(|()| file.buffer_to_prime_fd(memory.handle(), flags));
    let _ = file.destroy_dumb_buffer(memory);
    let plane = Plane {
        fd: exported?,
        offset: 0,
        stride,
    };
    let format = Format {
        code: Fourcc::Argb8888,
        modifier: Modifier::Invalid,
    };
    Dmabuf::new(vec![plane], size, format, DmabufFlags::empty(), file.node())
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
        card: &mut Card,
        state: &PoiseState,
        output_rect: Rect,
    ) -> Result<Option<PresentOutcome>, FrameError> {
        if self.active_frame.is_none()
            || !self.hardware_cursor_enabled
            || self.screen.planes.cursor.is_none()
            || self.last_overlay_count > 0
            || self.transform != OutputTransform::Normal
            || self.screen.sets_mode(card)
        {
            return Ok(None);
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
                if self.ensure_cursor_framebuffer(card, state).is_err() || self.cursor_fb.is_none()
                {
                    return Ok(None);
                }
                Some(cursor_desc.plane_position(output_rect, scale))
            } else {
                // Cursor exceeds hardware plane dimensions -> software cursor composite required.
                return Ok(None);
            }
        };

        // If cursor is hidden/off-output AND was already off on the hardware cursor plane,
        // no KMS flip is needed at all!
        if cursor_geom.is_none() && !self.last_hardware_cursor {
            self.cursor_dirty = false;
            return Ok(Some(PresentOutcome::WaitingVBlank));
        }

        let pointer = self.pointer_at(cursor_geom);
        match self.screen.point(card, pointer.as_ref()) {
            Ok(commit) => self.flip = Some(commit),
            // It says nothing of the pointer, which goes there a refresh later.
            Err(refusal @ (Refusal::Busy | Refusal::Away)) => {
                return Err(FrameError::Refused {
                    refusal,
                    sets_mode: false,
                });
            }
            Err(_) => return Ok(None),
        }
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
        Ok(Some(PresentOutcome::CursorOnly))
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

    /// Ensure the dedicated DRM cursor plane has a picture matching `state.cursor_status`.
    pub(super) fn ensure_cursor_framebuffer(
        &mut self,
        card: &mut Card,
        state: &PoiseState,
    ) -> Result<(), String> {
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
        let buffer = cursor_buffer(&self.file, (cw, ch), &argb_pixels)
            .map_err(|e| format!("no buffer for the cursor: {e}"))?;
        let shown = card
            .framebuffer(&buffer, false)
            .map_err(|e| format!("the card does not show the cursor's buffer: {e}"))?;
        self.cursor_fb = Some((shown, (cw, ch)));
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
