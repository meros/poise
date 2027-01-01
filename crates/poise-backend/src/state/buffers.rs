//! Client buffers: shm, DMA-BUF and single-pixel buffers, explicit sync, and the damage they bring.

mod dmabuf;
mod pixels;

use poise_buffer::format::is_yuv;
use poise_buffer::{Dmabuf, TimelinePoint};
use poise_math::{
    ColorDescription, ColorPrimaries, NamedPrimaries, PrimariesSpec, Rect, YuvCoding, YuvMatrix,
    YuvRange,
};
use poise_render::RgbaFrame;
use poise_scene::{BufferHandle, ResolvedNode, SceneNodeId};
use poise_shell::Shell;
use poise_types::{LayerPlane, OutputTransform, SurfaceId, WindowId};
use poise_wayland::{BufferChange, Coding};
use smithay::backend::renderer::buffer_dimensions;
use smithay::backend::renderer::utils::{Buffer as RendererBuffer, RendererSurfaceStateUserData};
use smithay::input::pointer::CursorImageStatus;
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Buffer as BufferCoords, Rectangle};
use smithay::wayland::buffer::BufferHandler;
use smithay::wayland::compositor::{BufferAssignment, SurfaceAttributes, SurfaceData, with_states};
use smithay::wayland::dmabuf::get_dmabuf;
use smithay::wayland::drm_syncobj::DrmSyncobjCachedState;
use smithay::wayland::shm::{ShmHandler, ShmState, with_buffer_contents};
use smithay::wayland::single_pixel_buffer::get_single_pixel_buffer;
use smithay::wayland::viewporter::ViewportCachedState;
use smithay::{delegate_dmabuf, delegate_drm_syncobj, delegate_shm, delegate_single_pixel_buffer};
use tracing::debug;
use wayland_server::Resource;

use super::PoiseState;
use pixels::{decode_surface_shm_rgba, surface_buffer};

pub use dmabuf::default_dmabuf_formats;
pub(crate) use dmabuf::render_node_of;
pub use pixels::is_fourcc_opaque;
pub(crate) use pixels::{as_shown, decode_shm_buffer_rgba};

/// Pending CPU-backed (`wp_single_pixel_buffer_v1` or `wl_shm`) upload queued for GLES texture
/// creation or partial-damage `update_memory`.
///
/// `Shm` entries hold a lightweight `RendererBuffer` reference instead of eagerly copying 33 MB
/// per 4K commit into heap memory; pixels are uploaded straight from the SHM pool on the render
/// turn, honoring `wl_surface.damage_buffer` sub-rects whenever the existing texture is reusable.
#[derive(Debug, Clone)]
pub enum PendingShmUpload {
    SinglePixel {
        surface_id: SurfaceId,
        buffer_id: u64,
        opaque: bool,
        rgba: [u8; 4],
    },
    Shm {
        surface_id: SurfaceId,
        buffer_id: u64,
        reuse_existing: bool,
        width: u32,
        height: u32,
        opaque: bool,
        buffer: RendererBuffer,
        damage_rects: Vec<Rectangle<i32, BufferCoords>>,
    },
}

impl PendingShmUpload {
    #[must_use]
    pub fn surface_id(&self) -> SurfaceId {
        match self {
            Self::SinglePixel { surface_id, .. } | Self::Shm { surface_id, .. } => *surface_id,
        }
    }

    #[must_use]
    pub fn buffer_id(&self) -> u64 {
        match self {
            Self::SinglePixel { buffer_id, .. } | Self::Shm { buffer_id, .. } => *buffer_id,
        }
    }

    /// Upload it for surface `to` instead, if it is for `from`.
    pub(super) fn move_to(&mut self, from: SurfaceId, to: SurfaceId) {
        match self {
            Self::SinglePixel { surface_id, .. } | Self::Shm { surface_id, .. } => {
                if *surface_id == from {
                    *surface_id = to;
                }
            }
        }
    }
}

/// Newly committed DMA-BUF queued for GLES texture import (when GPU compositing is required).
#[derive(Debug, Clone)]
pub struct PendingDmabufImport {
    pub surface_id: SurfaceId,
    pub buffer_id: u64,
    pub dmabuf: Dmabuf,
}

/// Tracked committed Wayland buffer with optional DMA-BUF and `linux-drm-syncobj-v1` acquire point.
///
/// Holding `renderer_buffer` keeps the underlying `WlBuffer` alive and ensures Smithay signals
/// any attached `linux-drm-syncobj-v1` release point + `wl_buffer.release` once all references drop.
#[derive(Debug, Clone)]
pub struct CommittedBufferRecord {
    pub buffer_id: u64,
    pub surface_id: SurfaceId,
    pub renderer_buffer: RendererBuffer,
    pub dmabuf: Option<Dmabuf>,
    pub acquire_point: Option<TimelinePoint>,
    pub width: u32,
    pub height: u32,
    pub opaque: bool,
    /// How a video buffer is coded. RGB has the default, whatever its app says.
    pub coding: YuvCoding,
}

impl PoiseState {
    /// After the renderer lost its textures: queues what every surface shows from shared memory for
    /// upload again. Dmabufs are imported when a frame needs them. Pictures of buffers that a client
    /// has taken back or destroyed, as an animation may still show, are gone.
    pub(crate) fn upload_client_buffers_again(&mut self) {
        self.vulkan_textures.clear();
        self.gles_textures.clear();
        self.pending_shm_uploads.clear();
        for (surface_id, surface) in self.clients.surfaces.iter() {
            let Some(&buffer_id) = self.surface_latest_buffer.get(&surface_id) else {
                continue;
            };
            if self.committed_buffers.contains_key(&buffer_id) {
                continue;
            }
            if !surface.is_alive() {
                continue;
            }
            let Some(buffer) = surface_buffer(surface) else {
                continue;
            };
            let live = self
                .scene
                .surfaces
                .get(surface_id)
                .and_then(|s| s.live_buffer)
                .filter(|b| b.id == buffer_id);
            let Some(live) = live else {
                continue;
            };
            let ((width, height), opaque) = (live.stored_size(), live.opaque);
            self.pending_shm_uploads
                .push(match get_single_pixel_buffer(&buffer) {
                    Ok(pixel) => PendingShmUpload::SinglePixel {
                        surface_id,
                        buffer_id,
                        opaque,
                        rgba: [pixel.r, pixel.g, pixel.b, pixel.a].map(|c| (c >> 24) as u8),
                    },
                    Err(_) => PendingShmUpload::Shm {
                        surface_id,
                        buffer_id,
                        reuse_existing: false,
                        width,
                        height,
                        opaque,
                        buffer,
                        damage_rects: Vec::new(),
                    },
                });
        }
    }

    /// Give a replayed buffer back at once if the crop of its surface does not fit into it.
    ///
    /// `poise-host` replays the last few buffers with explicit sync and not only the newest, since
    /// the old Poise may owe their release. It has set the state of the surface before, which is
    /// that of the newest one. When the picture has grown, the crop (`wp_viewport.set_source`)
    /// reaches outside of the older ones, and taking them would disconnect the client.
    pub(super) fn skip_outgrown_replay(&self, surface: &WlSurface) {
        if surface.client().is_none_or(|c| !self.is_returning(&c)) {
            return;
        }
        let skipped = with_states(surface, |states| {
            let crop = {
                let mut viewport = states.cached_state.get::<ViewportCachedState>();
                viewport.pending().src?
            };
            let mut attributes = states.cached_state.get::<SurfaceAttributes>();
            let attributes = attributes.pending();
            let Some(BufferAssignment::NewBuffer(buffer)) = &attributes.buffer else {
                return None;
            };
            let size = buffer_dimensions(buffer)?
                .to_logical(attributes.buffer_scale, attributes.buffer_transform.into())
                .to_f64();
            if Rectangle::from_size(size).contains_rect(crop) {
                return None;
            }
            let mut sync = states.cached_state.get::<DrmSyncobjCachedState>();
            let sync = sync.pending();
            let buffer = buffer.clone();
            attributes.buffer = None;
            // No points: the client has destroyed the object that they were set on.
            Some(
                match (sync.acquire_point.take(), sync.release_point.take()) {
                    (Some(acquire), Some(release)) => {
                        RendererBuffer::with_explicit(buffer, acquire, release)
                    }
                    _ => RendererBuffer::with_implicit(buffer),
                },
            )
        });
        if skipped.is_some() {
            debug!(surface = ?surface.id(), "a replayed buffer is smaller than the crop; released");
        }
        // Dropping it releases it, and signals the release point.
    }

    /// Lets go of the textures of clients' dmabufs. A frame that shows one imports it again, which
    /// copies nothing. Until then the GPU need not have it in memory to draw something else.
    pub(crate) fn forget_dmabuf_textures(&mut self) {
        for (id, buffer) in &self.committed_buffers {
            if buffer.dmabuf.is_some() {
                self.gles_textures.remove(id);
                self.vulkan_textures.remove(id);
            }
        }
    }

    /// The clients' dmabufs of `drawn` that only a fade still shows. The renderer copies them, for a
    /// client may need its buffer before the fade is over: Chrome has too few to draw a window that
    /// changes its size again, and would answer late.
    pub(crate) fn only_fading(&self, drawn: &[u64]) -> Vec<u64> {
        if self.shell.is_out() {
            return Vec::new();
        }
        let mut fading = self.shell.get().retained_buffers();
        fading.retain(|id| {
            drawn.contains(id)
                && (self.committed_buffers.get(id)).is_some_and(|record| record.dmabuf.is_some())
        });
        if fading.is_empty() {
            return fading;
        }
        // The change was called back, or the window is held: it is the client's picture again.
        let current = |id: u64| {
            self.clients.surfaces.ids().any(|sid| {
                self.scene.surfaces.get(sid).is_some_and(|s| {
                    [s.live_buffer, s.frozen_snapshot]
                        .into_iter()
                        .flatten()
                        .any(|b| b.id == id)
                })
            })
        };
        fading.retain(|id| !current(*id));
        fading
    }

    /// The frame that copied them was drawn. It holds the buffers itself until the GPU is done.
    pub(crate) fn give_back_copied(&mut self) {
        for id in std::mem::take(&mut self.copied_buffers) {
            self.committed_buffers.remove(&id);
        }
    }

    /// Whether the renderer that draws has a texture of this client buffer.
    fn has_texture(&self, buffer_id: u64) -> bool {
        self.gles_textures.contains_key(&buffer_id) || self.vulkan_textures.contains(&buffer_id)
    }

    pub(super) fn drop_texture(&mut self, buffer_id: u64) {
        self.gles_textures.remove(&buffer_id);
        self.vulkan_textures.remove(&buffer_id);
    }

    /// Prune stale GPU textures and buffers no longer referenced by any live buffer, frozen
    /// snapshot, active resize crossfade snapshot, or closing/hiding ghost animation.
    pub fn prune_unused_textures(&mut self) {
        self.with_shell(|shell, me| me.prune_unused_textures_with(shell));
    }

    /// [`Self::prune_unused_textures_with`], if a surface or what the shell retains is another
    /// than at the last time.
    pub(super) fn prune_what_was_let_go(&mut self, shell: &dyn Shell) {
        let (surfaces, retained) = &self.pruned_at;
        if *surfaces != self.scene.surfaces.generation() || *retained != shell.retained_buffers() {
            self.prune_unused_textures_with(shell);
        }
    }

    pub(super) fn prune_unused_textures_with(&mut self, shell: &dyn Shell) {
        let mut live_ids = self.shown_buffers();
        let retained = shell.retained_buffers();
        live_ids.extend(&retained);
        self.pruned_at = (self.scene.surfaces.generation(), retained);
        self.committed_buffers.retain(|id, _| live_ids.contains(id));
        self.gles_textures.retain(|id, _| live_ids.contains(id));
        self.vulkan_textures.retain(|id| live_ids.contains(id));
        self.cpu_buffer_snapshots
            .retain(|id, _| live_ids.contains(id));
        self.pending_dmabuf_imports
            .retain(|u| live_ids.contains(&u.buffer_id));
        self.pending_shm_uploads
            .retain(|u| live_ids.contains(&u.buffer_id()));
    }

    /// Capture a managed window's latest or frozen RGBA8 framebuffer without switching workspaces,
    /// mutating layout, or stealing user focus.
    ///
    /// Returns `(frame, from_frozen_snapshot)`.
    pub fn capture_window_rgba(&self, window: WindowId) -> Result<(RgbaFrame, bool), String> {
        self.refuse_while_locked("window capture")
            .map_err(|e| e.to_string())?;
        if self.window_privacy(window).is_private() {
            return Err(format!(
                "window {} is private (poise_private): no picture of it is given",
                window.raw()
            ));
        }
        let sid = self
            .window_surface_id(window)
            .ok_or_else(|| format!("window {} has no attached Wayland surface", window.raw()))?;
        let src = self
            .scene
            .surfaces
            .get(sid)
            .ok_or_else(|| format!("surface {} not registered in SurfaceStore", sid.0))?;

        if let Some(live) = src.live_buffer {
            if let Some(frame) = self.cpu_buffer_snapshots.get(&live.id) {
                return Ok((frame.clone(), false));
            }
            // Lazily decode live `wl_shm` buffers on demand so normal SHM commits avoid 33 MB
            // per-frame CPU snapshot clones.
            if let Some(wl_surf) = self.clients.surfaces.object(sid)
                && let Some(frame) = decode_surface_shm_rgba(wl_surf, live.turn)
            {
                return Ok((frame, false));
            }
        }
        if let Some(frozen) = src.frozen_snapshot {
            if let Some(frame) = self.cpu_buffer_snapshots.get(&frozen.id) {
                return Ok((frame.clone(), true));
            }
            if let Some(wl_surf) = self.clients.surfaces.object(sid)
                && let Some(frame) = decode_surface_shm_rgba(wl_surf, frozen.turn)
            {
                return Ok((frame, true));
            }
        }
        Err(format!(
            "window {} has no readable CPU buffer snapshot (unmapped or GPU-only DMA-BUF)",
            window.raw()
        ))
    }

    pub(super) fn record_committed_buffer(
        &mut self,
        surface: &WlSurface,
        surface_id: SurfaceId,
        acquire_point: Option<TimelinePoint>,
    ) {
        let prev_commit = self.surface_damage_commits.get(&surface_id).copied();
        let (renderer_buf_opt, new_commit, buffer_damage) = with_states(surface, |states| {
            let guard = states
                .data_map
                .get::<RendererSurfaceStateUserData>()
                .and_then(|d| d.lock().ok());
            match guard {
                Some(g) => {
                    let buf = g.buffer().cloned();
                    let cur = g.current_commit();
                    let dmg: Vec<Rectangle<i32, BufferCoords>> =
                        g.damage_since(prev_commit).into_iter().collect();
                    (buf, Some(cur), dmg)
                }
                None => (None, None, Vec::new()),
            }
        });
        if let Some(cur) = new_commit {
            self.surface_damage_commits.insert(surface_id, cur);
        }

        let Some(renderer_buffer) = renderer_buf_opt else {
            return;
        };
        self.record_buffer(
            surface,
            surface_id,
            renderer_buffer,
            acquire_point,
            buffer_damage,
        );
    }

    /// How the video buffer that a surface shows is coded; `None` for anything else.
    pub(super) fn video_coding_of(&self, surface_id: SurfaceId) -> Option<YuvCoding> {
        let id = self.surface_latest_buffer.get(&surface_id)?;
        let record = self.committed_buffers.get(id)?;
        let format = record.dmabuf.as_ref()?.format();
        is_yuv(format.code).then_some(record.coding)
    }

    /// How `dmabuf`, which the surface shows, is coded.
    fn coding_of(&self, surface_id: SurfaceId, dmabuf: &Dmabuf) -> YuvCoding {
        if !is_yuv(dmabuf.format().code) {
            return YuvCoding::default();
        }
        let source = self.scene.surfaces.get(surface_id);
        let said = self.clients.said(surface_id, |said| said.coding).flatten();
        video_coding(said, source.and_then(|s| s.color_description.as_ref()))
    }

    /// `surface` is about to commit. What its app said of the coding has to fit the buffer.
    pub(super) fn check_coding(&mut self, surface: &WlSurface) {
        let replayed = surface.client().is_some_and(|c| self.is_returning(&c));
        let buffer = with_states(surface, |states| {
            let mut attributes = states.cached_state.get::<SurfaceAttributes>();
            match &attributes.pending().buffer {
                Some(BufferAssignment::NewBuffer(buffer)) => BufferChange::New {
                    yuv: get_dmabuf(buffer).is_ok_and(|d| is_yuv(d.format().code)),
                },
                Some(BufferAssignment::Removed) => BufferChange::Removed,
                None => BufferChange::Same,
            }
        });
        let surface = self.clients.surfaces.name(surface);
        self.clients.check_coding(surface, buffer, replayed);
    }

    /// After a commit without a new buffer: when the app has said something else about how its video
    /// is coded, the buffer it shows is recorded anew, so that the renderers read it again.
    pub(super) fn recode_shown_video(&mut self, surface: &WlSurface, surface_id: SurfaceId) {
        let shown = (self.surface_latest_buffer.get(&surface_id))
            .and_then(|id| self.committed_buffers.get(id));
        let Some(record) = shown else { return };
        let Some(dmabuf) = &record.dmabuf else { return };
        if self.coding_of(surface_id, dmabuf) == record.coding {
            return;
        }
        let buffer = record.renderer_buffer.clone();
        let acquire_point = record.acquire_point.clone();
        self.record_buffer(surface, surface_id, buffer, acquire_point, Vec::new());
    }

    /// After a commit without a new buffer: when the app has turned the picture that it shows, that
    /// is another picture. Returns whether it has.
    pub(super) fn turn_shown_picture(
        &mut self,
        surface: &WlSurface,
        surface_id: SurfaceId,
    ) -> bool {
        let source = self.scene.surfaces.get(surface_id);
        let Some(live) = source.and_then(|s| s.live_buffer) else {
            return false;
        };
        if with_states(surface, stored_turn) == live.turn {
            return false;
        }
        let Some(buffer) = surface_buffer(surface) else {
            return false;
        };
        let record = self.committed_buffers.get(&live.id);
        let acquire_point = record.and_then(|r| r.acquire_point.clone());
        self.record_buffer(surface, surface_id, buffer, acquire_point, Vec::new());
        true
    }

    /// `buffer_damage` in pixels of the buffer; none is all of it.
    fn record_buffer(
        &mut self,
        surface: &WlSurface,
        surface_id: SurfaceId,
        renderer_buffer: RendererBuffer,
        acquire_point: Option<TimelinePoint>,
        mut buffer_damage: Vec<Rectangle<i32, BufferCoords>>,
    ) {
        let turn = with_states(surface, stored_turn);
        // 1. DMA-BUF (`zwp-linux-dmabuf-v1`) — zero-copy direct scanout & lazy GLES import.
        if let Ok(dmabuf) = get_dmabuf(&renderer_buffer) {
            let stored = dmabuf.size();
            let (width, height) = turn.transformed_size(stored.0, stored.1);
            let opaque = is_fourcc_opaque(dmabuf.format().code);
            let coding = self.coding_of(surface_id, dmabuf);
            let before = (self.surface_latest_buffer.get(&surface_id))
                .and_then(|id| self.committed_buffers.get(id));
            if before.is_some_and(|b| b.coding != coding) {
                // The same numbers are other colours now.
                buffer_damage.clear();
            }
            let buffer_id = self.next_buffer_id;
            self.next_buffer_id += 1;

            let handle = BufferHandle {
                id: buffer_id,
                width,
                height,
                opaque,
                generation: buffer_id,
                turn,
            };
            let surface_dmg = shown_damage(&buffer_damage, handle);
            self.scene
                .surfaces
                .commit_buffer(surface_id, Some(handle), surface_dmg);

            self.surface_latest_buffer.insert(surface_id, buffer_id);

            let dmabuf_cloned = dmabuf.clone();
            self.committed_buffers.insert(
                buffer_id,
                CommittedBufferRecord {
                    buffer_id,
                    surface_id,
                    renderer_buffer,
                    dmabuf: Some(dmabuf_cloned.clone()),
                    acquire_point,
                    width: stored.0,
                    height: stored.1,
                    opaque,
                    coding,
                },
            );
            // Keep `pending_dmabuf_imports` populated for non-DRM backends; DRM imports lazily
            // from `committed_buffers` only when GLES actually composites the buffer.
            self.pending_dmabuf_imports
                .retain(|u| u.surface_id != surface_id);
            self.pending_dmabuf_imports.push(PendingDmabufImport {
                surface_id,
                buffer_id,
                dmabuf: dmabuf_cloned,
            });
            self.prune_unused_textures();
            self.mark_surface_damage(surface_id, handle, &buffer_damage);
            return;
        }

        // 2. `wp_single_pixel_buffer_v1` (used heavily by GTK4).
        if let Ok(spb) = get_single_pixel_buffer(&renderer_buffer) {
            let r = (spb.r >> 24) as u8;
            let g = (spb.g >> 24) as u8;
            let b = (spb.b >> 24) as u8;
            let a = (spb.a >> 24) as u8;
            let opaque = a == 255;
            let buffer_id = self.next_buffer_id;
            self.next_buffer_id += 1;
            let handle = BufferHandle {
                id: buffer_id,
                width: 1,
                height: 1,
                opaque,
                generation: buffer_id,
                turn,
            };
            self.scene.surfaces.commit_buffer(
                surface_id,
                Some(handle),
                vec![Rect::new(0.0, 0.0, 1.0, 1.0)],
            );
            self.surface_latest_buffer.insert(surface_id, buffer_id);
            let rgba = [r, g, b, a];
            if let Ok(frame) = RgbaFrame::from_rgba(1, 1, rgba.to_vec()) {
                self.cpu_buffer_snapshots.insert(buffer_id, frame);
            }
            self.pending_shm_uploads
                .retain(|u| u.surface_id() != surface_id);
            self.pending_shm_uploads
                .push(PendingShmUpload::SinglePixel {
                    surface_id,
                    buffer_id,
                    opaque,
                    rgba,
                });
            self.prune_unused_textures();
            self.mark_surface_damage(surface_id, handle, &[]);
            drop(renderer_buffer);
            return;
        }

        // 3. `wl_shm`: zero-copy commit staging (no 33 MB pixel copy or 33 MB snapshot clone).
        let mut shm_meta: Option<(u32, u32, bool)> = None;
        let _ = with_buffer_contents(&renderer_buffer, |_, len, spec| {
            if spec.width > 0 && spec.height > 0 && spec.stride > 0 {
                let w = spec.width as u32;
                let h = spec.height as u32;
                let stride = spec.stride as usize;
                let offset = spec.offset.max(0) as usize;
                let needed = offset.saturating_add(stride.saturating_mul(h as usize));
                if len >= needed && stride >= (w as usize).saturating_mul(4) {
                    let opaque = matches!(
                        spec.format,
                        wayland_server::protocol::wl_shm::Format::Xrgb8888
                            | wayland_server::protocol::wl_shm::Format::Xbgr8888
                    );
                    shm_meta = Some((w, h, opaque));
                }
            }
        });

        if let Some((width, height, opaque)) = shm_meta {
            // Check whether we can update the surface's existing GLES texture in place via
            // partial-damage `update_memory` instead of allocating a fresh GPU texture.
            let prev_id = self.surface_latest_buffer.get(&surface_id).copied();
            let can_reuse = prev_id.is_some_and(|old_id| {
                let same_dims = self
                    .scene
                    .surfaces
                    .get(surface_id)
                    .and_then(|s| s.live_buffer)
                    .is_some_and(|b| {
                        b.id == old_id
                            && b.stored_size() == (width, height)
                            // Or what is kept by its number would show the old turn.
                            && b.turn == turn
                            && b.opaque == opaque
                    });
                let pinned_elsewhere = self.scene.surfaces.get(surface_id).is_some_and(|s| {
                    s.resize_snapshot.is_some_and(|r| r.buffer.id == old_id)
                        || s.frozen_snapshot.is_some_and(|f| {
                            f.id == old_id && s.live_buffer.map(|l| l.id) != Some(old_id)
                        })
                }) || self.shell.get().retained_buffers().contains(&old_id);
                same_dims && !pinned_elsewhere && self.has_texture(old_id)
            });

            // Each commit has a number of its own, also in a texture that is kept: the small copy of
            // the picture is made again when it changes.
            let commit = self.next_buffer_id;
            self.next_buffer_id += 1;
            let (buffer_id, reuse_existing) = match prev_id.filter(|_| can_reuse) {
                Some(kept) => (kept, true),
                None => (commit, false),
            };

            let shown = turn.transformed_size(width, height);
            let handle = BufferHandle {
                id: buffer_id,
                width: shown.0,
                height: shown.1,
                opaque,
                generation: commit,
                turn,
            };
            let surface_dmg = shown_damage(&buffer_damage, handle);
            self.scene
                .surfaces
                .commit_buffer(surface_id, Some(handle), surface_dmg);
            self.surface_latest_buffer.insert(surface_id, buffer_id);

            // Coalesce or supersede any un-uploaded SHM entry for this surface so queued uploads
            // stay O(1) even in headless mode without a GLES renderer.
            let mut merged_damage = buffer_damage.clone();
            let mut merged_reuse = reuse_existing;
            self.pending_shm_uploads.retain(|existing| {
                if existing.surface_id() != surface_id {
                    return true;
                }
                if let PendingShmUpload::Shm {
                    buffer_id: old_id,
                    reuse_existing: old_reuse,
                    damage_rects: old_dmg,
                    ..
                } = existing
                    && *old_id == buffer_id
                {
                    if !*old_reuse || old_dmg.is_empty() {
                        merged_reuse = false;
                        merged_damage.clear();
                    } else if !merged_damage.is_empty() {
                        merged_damage.extend_from_slice(old_dmg);
                    }
                }
                false
            });

            self.pending_shm_uploads.push(PendingShmUpload::Shm {
                surface_id,
                buffer_id,
                reuse_existing: merged_reuse,
                width,
                height,
                opaque,
                buffer: renderer_buffer,
                damage_rects: merged_damage,
            });
            self.prune_unused_textures();
            self.mark_surface_damage(surface_id, handle, &buffer_damage);
        }
    }

    /// `buffer_damage` is in `buffer` as it is stored; none is all of it.
    ///
    /// Translate surface-local buffer damage rects into exact world-space scene damage through
    /// each referencing node's `world_transform` (`Mat4::transform_rect_aabb`), covering scaled
    /// windows, subsurfaces, popups, and `CloneNode` thumbnails without falling back to full-desktop
    /// damage across unaffected outputs.
    fn mark_surface_damage(
        &mut self,
        surface_id: SurfaceId,
        buffer: BufferHandle,
        buffer_damage: &[Rectangle<i32, BufferCoords>],
    ) {
        if self.is_session_locked() && !self.lock_hides_desktop() {
            self.scene.damage.mark_full();
            return;
        }
        // Cursor surfaces are handled on the hardware cursor plane (or cursor fallback), never via
        // full desktop damage.
        if let CursorImageStatus::Surface(cursor_wl) = &self.cursor_status
            && self.clients.surfaces.id(cursor_wl) == Some(surface_id)
        {
            return;
        }

        let paint_list = self.scene.collect_paint_order();
        let mut matched_any = false;
        let mut world_damage = Vec::new();
        // Behind windows only what shows between them: they need not be drawn again.
        let shown = self.lies_behind_windows(surface_id).then(|| {
            let mine = |n: &ResolvedNode| n.surface_id() == Some(surface_id);
            (paint_list.iter().enumerate())
                .filter(|(_, node)| mine(node))
                .flat_map(|(at, _)| self.shown_of(&paint_list, at))
                .collect::<Vec<Rect>>()
        });
        for node in paint_list.iter() {
            if node.surface_id() != Some(surface_id) || node.world_bounds.is_empty() {
                continue;
            }
            matched_any = true;
            if buffer_damage.is_empty() || buffer.width == 0 || buffer.height == 0 {
                world_damage.push(node.world_bounds);
                continue;
            }
            if node
                .buffer
                .is_none_or(|b| b.width != buffer.width || b.height != buffer.height)
            {
                // The node still shows an older buffer of another size: redraw all of it.
                world_damage.push(node.world_bounds);
                continue;
            }
            // Through the node's crop of the buffer (window geometry, viewport), as drawn.
            world_damage.extend(
                buffer_damage
                    .iter()
                    .filter_map(|d| node.buffer_damage_to_world(shown_part(*d, buffer))),
            );
        }
        if let Some(shown) = &shown {
            world_damage = (world_damage.iter())
                .flat_map(|d| shown.iter().filter_map(|s| s.intersection(*d)))
                .collect();
        }
        self.scene.surfaces.set_shown(surface_id, shown);

        if matched_any {
            self.scene.damage.add_rects(world_damage);
            return;
        }

        // Fallback when the surface hasn't been projected into the scene graph yet (first commit).
        // A surface whose node exists but is not in the paint order is not drawn (a window on a
        // hidden workspace, a panel under a fullscreen window): its commit damages nothing.
        if self.hidden_by_lock(surface_id) {
            return;
        }
        let Some(wl_surf) = self.clients.surfaces.object(surface_id) else {
            self.scene.damage.mark_full();
            return;
        };
        let key = wl_surf.id();
        let projected =
            |node: Option<SceneNodeId>| node.is_some_and(|n| self.scene.get(n).is_some());
        let bounds = if let Some(&win) = self.surface_to_window.get(&key) {
            if projected(self.window_anchor(win)) {
                return;
            }
            self.window_plan(win).map(|p| p.frame)
        } else if let Some(layer) = self.layer_surfaces.get(&key) {
            if projected(Some(layer.scene_node)) {
                return;
            }
            Some(layer.rect)
        } else if let Some(sub) = self.subsurfaces.get(&surface_id) {
            if projected(Some(sub.scene_node)) {
                return;
            }
            self.scene.world_bounds(sub.scene_node)
        } else if let Some(node_id) = self.popups.scene_node_for(&key) {
            if projected(Some(node_id)) {
                return;
            }
            self.scene.world_bounds(node_id)
        } else {
            None
        };
        if let Some(world_rect) = bounds.filter(|r| !r.is_empty()) {
            self.scene.damage.add_rect(world_rect);
        } else {
            self.scene.damage.mark_full();
        }
    }
}

impl PoiseState {
    /// Whether `surface` is one that all windows cover: a wallpaper, or a video as one.
    pub(crate) fn lies_behind_windows(&self, surface: SurfaceId) -> bool {
        self.layer_surfaces.values().any(|l| {
            l.surface_id == surface
                && matches!(l.layer, LayerPlane::Background | LayerPlane::Bottom)
        })
    }

    /// The parts of `paint_list[at]` that can be seen on any output.
    pub(crate) fn shown_of(&self, paint_list: &[ResolvedNode], at: usize) -> Vec<Rect> {
        let node = &paint_list[at];
        let outputs = self.outputs.keys().filter_map(|id| {
            let rect = self.output_rect_for(*id)?;
            let mine = node.only_output.is_none_or(|o| o.approx_eq(rect, 1.0));
            (mine && node.world_bounds.intersects(rect)).then(|| (rect, self.output_scale(*id)))
        });
        outputs
            .flat_map(|(rect, scale)| poise_render::shown_below(paint_list, at, rect, scale))
            .filter_map(|r| r.intersection(node.world_bounds))
            .collect()
    }
}

/// How the app stores the picture that it has committed.
pub(super) fn stored_turn(states: &SurfaceData) -> OutputTransform {
    let mut attributes = states.cached_state.get::<SurfaceAttributes>();
    let turn = u32::from(attributes.current().buffer_transform);
    OutputTransform::from_wl_value(turn).unwrap_or_default()
}

/// Where `part` of `buffer` as it is stored shows.
fn shown_part(part: Rectangle<i32, BufferCoords>, buffer: BufferHandle) -> Rect {
    buffer.shown_rect(Rect::new(
        part.loc.x as f32,
        part.loc.y as f32,
        part.size.w as f32,
        part.size.h as f32,
    ))
}

/// `damage` of `buffer` as it is stored, where it shows; none is all of it.
fn shown_damage(damage: &[Rectangle<i32, BufferCoords>], buffer: BufferHandle) -> Vec<Rect> {
    let out: Vec<Rect> = (damage.iter())
        .filter(|d| d.size.w > 0 && d.size.h > 0)
        .map(|d| shown_part(*d, buffer))
        .collect();
    if out.is_empty() {
        vec![Rect::new(
            0.0,
            0.0,
            buffer.width as f32,
            buffer.height as f32,
        )]
    } else {
        out
    }
}

impl BufferHandler for PoiseState {
    fn buffer_destroyed(&mut self, buffer: &WlBuffer) {
        let destroyed_ids: Vec<u64> = self
            .committed_buffers
            .iter()
            .filter_map(|(&id, rec)| (*rec.renderer_buffer == *buffer).then_some(id))
            .collect();
        if destroyed_ids.is_empty() {
            return;
        }
        // A client that quits can take its buffers down before the surface that shows them. The
        // picture stays as long as it shows, also one that GLES has not imported yet.
        let shown = self.shown_buffers();
        for id in destroyed_ids {
            if shown.contains(&id) {
                if self.has_texture(id) {
                    self.committed_buffers.remove(&id);
                }
                continue;
            }
            self.committed_buffers.remove(&id);
            if !self.shell.get().retained_buffers().contains(&id) {
                self.drop_texture(id);
            }
        }
    }
}

impl ShmHandler for PoiseState {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}

delegate_shm!(PoiseState);
delegate_dmabuf!(PoiseState);
delegate_drm_syncobj!(PoiseState);
delegate_single_pixel_buffer!(PoiseState);

/// How a video buffer is coded: as its app `said`, or else in BT.709 narrow range, or BT.2020 if
/// the app has said that its picture has those primaries.
fn video_coding(said: Option<Coding>, description: Option<&ColorDescription>) -> YuvCoding {
    if let Some(Coding::Yuv(coding)) = said {
        return coding;
    }
    let bt2020 = description.is_some_and(|d| match &d.primaries {
        PrimariesSpec::Named(named) => *named == NamedPrimaries::Bt2020,
        PrimariesSpec::Custom(custom) => custom.approx_eq(&ColorPrimaries::BT2020, 1e-3),
    });
    if bt2020 {
        YuvCoding::new(YuvMatrix::Bt2020, YuvRange::Narrow)
    } else {
        YuvCoding::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_is_coded_as_its_app_says_or_as_its_colors_suggest() {
        let bt2020 = YuvCoding::new(YuvMatrix::Bt2020, YuvRange::Narrow);
        let said = YuvCoding::new(YuvMatrix::Bt601, YuvRange::Full);
        let hdr = ColorDescription::hdr10_bt2020_pq(1000.0, 203.0);
        let custom = ColorDescription {
            primaries: PrimariesSpec::Custom(ColorPrimaries::BT2020),
            ..hdr.clone()
        };
        assert_eq!(video_coding(None, None), YuvCoding::default());
        let srgb = ColorDescription::srgb();
        assert_eq!(video_coding(None, Some(&srgb)), YuvCoding::default());
        for description in [&hdr, &custom] {
            assert_eq!(video_coding(None, Some(description)), bt2020);
            // RGB is no answer for a video.
            assert_eq!(video_coding(Some(Coding::Rgb), Some(description)), bt2020);
            let coding = video_coding(Some(Coding::Yuv(said)), Some(description));
            assert_eq!(coding, said);
        }
    }
}
