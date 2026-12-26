//! Client buffers: shm, DMA-BUF and single-pixel buffers, explicit sync, and the damage they bring.

use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use calloop::generic::Generic;
use calloop::{Interest, Mode as CalloopMode, PostAction};
use poise_math::{LinearRgba, Rect};
use poise_render::RgbaFrame;
use poise_scene::{BufferHandle, SceneNodeId, SurfaceId};
use poise_shell::Shell;
use poise_types::WindowId;
use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::allocator::format::FormatSet;
use smithay::backend::allocator::{
    Buffer as AllocatorBuffer, Format as DrmFormat, Fourcc, Modifier,
};
use smithay::backend::drm::DrmDeviceFd;
use smithay::backend::egl::EGLDevice;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::renderer::sync::{Fence, SyncPoint};
use smithay::backend::renderer::utils::{Buffer as RendererBuffer, RendererSurfaceStateUserData};
use smithay::backend::renderer::{ImportDma, buffer_dimensions};
use smithay::input::pointer::CursorImageStatus;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Buffer as BufferCoords, Rectangle};
use smithay::wayland::buffer::BufferHandler;
use smithay::wayland::compositor::{
    BufferAssignment, CompositorHandler, SurfaceAttributes, add_blocker, with_states,
};
use smithay::wayland::dmabuf::{
    DmabufFeedback, DmabufFeedbackBuilder, DmabufGlobal, DmabufHandler, DmabufState,
    ImportNotifier, get_dmabuf,
};
use smithay::wayland::drm_syncobj::{
    DrmSyncPoint, DrmSyncobjCachedState, DrmSyncobjHandler, DrmSyncobjState,
    supports_syncobj_eventfd,
};
use smithay::wayland::shm::{ShmHandler, ShmState, with_buffer_contents};
use smithay::wayland::single_pixel_buffer::get_single_pixel_buffer;
use smithay::wayland::viewporter::ViewportCachedState;
use smithay::{delegate_dmabuf, delegate_drm_syncobj, delegate_shm, delegate_single_pixel_buffer};
use tracing::{debug, info, warn};

use super::PoiseState;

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
    pub acquire_point: Option<DrmSyncPoint>,
    pub width: u32,
    pub height: u32,
    pub opaque: bool,
}

impl PoiseState {
    /// Advertise `zwp-linux-dmabuf-v1` v4 with default device/scanout feedback (bare-metal DRM/KMS).
    pub fn init_dmabuf_with_feedback(&mut self, feedback: &DmabufFeedback) {
        if let Some(old) = self.dmabuf_global.take() {
            self.dmabuf_state
                .destroy_global::<Self>(&self.display_handle, old);
        }
        self.dmabuf_formats = FormatSet::default();
        let global = self
            .dmabuf_state
            .create_global_with_default_feedback::<Self>(&self.display_handle, feedback);
        self.dmabuf_global = Some(global);
        info!("initialized zwp-linux-dmabuf-v1 v4 global with scanout feedback");
    }

    /// Advertise `zwp-linux-dmabuf-v1` backed by the active `GlesRenderer`'s EGL import formats.
    pub fn init_dmabuf_from_renderer(&mut self, renderer: &GlesRenderer) {
        let node = render_node_of(renderer)
            .and_then(|path| std::fs::metadata(path).ok())
            .map(|meta| meta.rdev() as libc::dev_t)
            .filter(|&dev_t| dev_t != 0);
        let captures = renderer.egl_context().dmabuf_render_formats();
        self.init_dmabufs(renderer.dmabuf_formats(), captures, node);
    }

    /// After the renderer lost its textures: queues what every surface shows from shared memory for
    /// upload again. Dmabufs are imported when a frame needs them. Pictures of buffers that a client
    /// has taken back or destroyed, as an animation may still show, are gone.
    pub(crate) fn upload_client_buffers_again(&mut self) {
        self.vulkan_textures.clear();
        self.gles_textures.clear();
        self.pending_shm_uploads.clear();
        for (object, &surface_id) in &self.surface_to_id {
            let Some(&buffer_id) = self.surface_latest_buffer.get(&surface_id) else {
                continue;
            };
            if self.committed_buffers.contains_key(&buffer_id) {
                continue;
            }
            let Ok(surface) = WlSurface::from_id(&self.display_handle, object.clone()) else {
                continue;
            };
            let Some(buffer) = surface_buffer(&surface) else {
                continue;
            };
            let live = self
                .scene
                .surfaces
                .get(surface_id)
                .and_then(|s| s.live_buffer)
                .filter(|b| b.id == buffer_id);
            let Some(BufferHandle {
                width,
                height,
                opaque,
                ..
            }) = live
            else {
                continue;
            };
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

    /// The same for the Vulkan renderer. A window shows its frames through `presenter`, which may
    /// have to draw the clients' buffers itself one day, so only what both can read is offered.
    pub(crate) fn init_dmabuf_from_vulkan(
        &mut self,
        scene: &crate::renderer::VulkanScene,
        presenter: Option<&GlesRenderer>,
    ) {
        let (clients, captures) = scene.formats();
        let both = presenter.map(ImportDma::dmabuf_formats);
        let clients = clients
            .into_iter()
            .filter(|f| both.as_ref().is_none_or(|b| b.contains(f)))
            .collect();
        let node = scene.vk.capabilities().render_node;
        self.init_dmabufs(clients, &captures.into_iter().collect(), node);
    }

    /// Advertise `zwp-linux-dmabuf-v1` for buffers with these `formats`: v4 with default feedback
    /// when the DRM render node is known, otherwise v3. Captures may go into buffers with one of
    /// `captures`.
    fn init_dmabufs(
        &mut self,
        formats: FormatSet,
        captures: &FormatSet,
        drm_dev: Option<libc::dev_t>,
    ) {
        let format_count = formats.iter().count();
        if format_count == 0 {
            warn!("the renderer reported no dmabuf formats; keeping existing dmabuf global");
            return;
        }
        if let Some(old) = self.dmabuf_global.take() {
            self.dmabuf_state
                .destroy_global::<Self>(&self.display_handle, old);
        }
        self.dmabuf_formats = formats.clone();
        if let Some(dev_t) = drm_dev {
            self.screencopy.set_dmabuf_device(dev_t, captures);
        }
        let global = if let Some(dev_t) = drm_dev {
            match DmabufFeedbackBuilder::new(dev_t, formats.clone()).build() {
                Ok(feedback) => {
                    info!(
                        format_count,
                        "advertising zwp-linux-dmabuf-v1 v4 with default feedback"
                    );
                    self.dmabuf_state
                        .create_global_with_default_feedback::<Self>(
                            &self.display_handle,
                            &feedback,
                        )
                }
                Err(err) => {
                    warn!("dmabuf feedback build failed ({err}); falling back to v3 global");
                    self.dmabuf_state
                        .create_global::<Self>(&self.display_handle, formats)
                }
            }
        } else {
            info!(
                format_count,
                "advertising zwp-linux-dmabuf-v1 v3 (no DRM render node)"
            );
            self.dmabuf_state
                .create_global::<Self>(&self.display_handle, formats)
        };
        self.dmabuf_global = Some(global);
    }

    /// Advertise `zwp-linux-dmabuf-v1` v3 with a static format list (headless / fallback).
    pub fn init_dmabuf_v3(&mut self, formats: Vec<DrmFormat>) {
        if let Some(old) = self.dmabuf_global.take() {
            self.dmabuf_state
                .destroy_global::<Self>(&self.display_handle, old);
        }
        self.dmabuf_formats = formats.iter().copied().collect();
        let global = self
            .dmabuf_state
            .create_global::<Self>(&self.display_handle, formats);
        self.dmabuf_global = Some(global);
    }

    /// Initialize or update `linux-drm-syncobj-v1` explicit sync when the DRM kernel driver
    /// supports `DRM_IOCTL_SYNCOBJ_EVENTFD`.
    pub fn init_drm_syncobj(&mut self, import_device: DrmDeviceFd) -> bool {
        if !supports_syncobj_eventfd(&import_device) {
            warn!("DRM device does not support syncobj_eventfd; linux-drm-syncobj-v1 disabled");
            return false;
        }
        if let Some(syncobj) = &mut self.drm_syncobj_state {
            syncobj.update_device(import_device);
            info!("updated linux-drm-syncobj-v1 import device");
        } else {
            self.drm_syncobj_state = Some(DrmSyncobjState::new::<Self>(
                &self.display_handle,
                import_device,
            ));
            info!("initialized wp-linux-drm-syncobj-manager-v1 explicit sync global");
        }
        true
    }

    /// Hold back a commit until the client's GPU work on its buffer is done
    /// (`linux-drm-syncobj-v1` acquire point). Nothing else waits for it: sampled too early, the
    /// buffer is still empty, and the window stays blank until the client commits again.
    pub(super) fn wait_for_acquire_point(&mut self, surface: &WlSurface) {
        let acquire_point = with_states(surface, |states| {
            states
                .cached_state
                .get::<DrmSyncobjCachedState>()
                .pending()
                .acquire_point
                .clone()
        });
        let Some(acquire_point) = acquire_point.filter(|p| !Fence::is_signaled(p)) else {
            return;
        };
        let Some(client) = surface.client() else {
            return;
        };
        let (blocker, source) = match acquire_point.generate_blocker() {
            Ok(pair) => pair,
            Err(err) => {
                warn!("cannot wait for a client's acquire point: {err}");
                return;
            }
        };
        let inserted = self.loop_handle.insert_source(source, move |(), _, state| {
            let dh = state.display_handle.clone();
            state
                .client_compositor_state(&client)
                .blocker_cleared(state, &dh);
            Ok(())
        });
        match inserted {
            Ok(_) => {
                debug!(surface = ?surface.id(), "commit waits for the client's GPU work");
                add_blocker(surface, blocker);
            }
            Err(err) => warn!("cannot watch a client's acquire point: {err}"),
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

    /// Retain `buffers` (clones of `RendererBuffer`) until the GLES render finish `sync_point`
    /// signals, preventing `linux-drm-syncobj-v1` release points and `wl_buffer.release` from
    /// firing while the GPU is still sampling client DMA-BUFs.
    ///
    /// Returns `true` when an async calloop fence watcher took ownership of `buffers`. When
    /// `false` is returned (fence already reached or export unsupported), the caller is
    /// responsible for waiting on `sync_point` (if not reached) before dropping any buffers.
    pub fn retain_buffers_until_fence(
        &mut self,
        buffers: Vec<RendererBuffer>,
        sync_point: &SyncPoint,
    ) -> bool {
        if buffers.is_empty() || sync_point.is_reached() {
            return false;
        }
        let Some(fence_fd) = sync_point.export() else {
            return false;
        };
        let counter = Arc::clone(&self.in_flight_gl_releases);
        counter.fetch_add(1, Ordering::Relaxed);
        let mut held = Some(buffers);
        let inserted = self.loop_handle.insert_source(
            Generic::new(fence_fd, Interest::READ, CalloopMode::OneShot),
            move |_, _, _state| {
                drop(held.take());
                counter.fetch_sub(1, Ordering::Relaxed);
                Ok(PostAction::Remove)
            },
        );
        if let Err(err) = inserted {
            warn!("failed to register GLES release fence watcher ({err}); waiting synchronously");
            self.in_flight_gl_releases.fetch_sub(1, Ordering::Relaxed);
            let _ = sync_point.wait();
            return false;
        }
        true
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

    pub(super) fn prune_unused_textures_with(&mut self, shell: &dyn Shell) {
        let mut live_ids = self.shown_buffers();
        for id in shell.retained_buffers() {
            live_ids.insert(id);
        }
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
            if let Some(wl_surf) = self.surface_id_to_wl.get(&sid)
                && let Some(frame) = decode_surface_shm_rgba(wl_surf)
            {
                return Ok((frame, false));
            }
        }
        if let Some(frozen) = src.frozen_snapshot {
            if let Some(frame) = self.cpu_buffer_snapshots.get(&frozen.id) {
                return Ok((frame.clone(), true));
            }
            if let Some(wl_surf) = self.surface_id_to_wl.get(&sid)
                && let Some(frame) = decode_surface_shm_rgba(wl_surf)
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
        acquire_point: Option<DrmSyncPoint>,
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

        // 1. DMA-BUF (`zwp-linux-dmabuf-v1`) — zero-copy direct scanout & lazy GLES import.
        if let Ok(dmabuf) = get_dmabuf(&renderer_buffer) {
            let size = dmabuf.size();
            let width = size.w.max(1) as u32;
            let height = size.h.max(1) as u32;
            let opaque = is_fourcc_opaque(dmabuf.format().code);
            let buffer_id = self.next_buffer_id;
            self.next_buffer_id += 1;

            let handle = BufferHandle {
                id: buffer_id,
                width,
                height,
                opaque,
                generation: buffer_id,
            };
            let surface_dmg = buffer_damage_to_scene_rects(&buffer_damage, width, height);
            self.scene
                .surfaces
                .commit_buffer(surface_id, Some(handle), surface_dmg);
            // DMA-BUF frames have no CPU pixel copy; GPU edge sampling runs lazily on grow.
            self.scene.surfaces.set_edge_color(surface_id, None);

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
                    width,
                    height,
                    opaque,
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
            self.mark_surface_damage(surface_id, width, height, &buffer_damage);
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
            };
            self.scene.surfaces.commit_buffer(
                surface_id,
                Some(handle),
                vec![Rect::new(0.0, 0.0, 1.0, 1.0)],
            );
            self.scene.surfaces.set_edge_color(
                surface_id,
                poise_scene::dominant_edge_color(4, 4, |_, _| [r, g, b, a]),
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
            self.mark_surface_damage(surface_id, 1, 1, &[]);
            drop(renderer_buffer);
            return;
        }

        // 3. `wl_shm`: zero-copy commit staging (no 33 MB pixel copy or 33 MB snapshot clone).
        let mut shm_meta: Option<(u32, u32, bool, Option<LinearRgba>)> = None;
        let _ = with_buffer_contents(&renderer_buffer, |ptr, len, spec| {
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
                    let swap_rb = matches!(
                        spec.format,
                        wayland_server::protocol::wl_shm::Format::Argb8888
                            | wayland_server::protocol::wl_shm::Format::Xrgb8888
                    );
                    // SAFETY: `with_buffer_contents` guarantees `ptr` is valid for `len` bytes.
                    let slice = unsafe {
                        std::slice::from_raw_parts(ptr.add(offset), stride * (h as usize))
                    };
                    let edge = sample_shm_edge_color(slice, stride, w, h, swap_rb, opaque);
                    shm_meta = Some((w, h, opaque, edge));
                }
            }
        });

        if let Some((width, height, opaque, edge_color)) = shm_meta {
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
                            && b.width == width
                            && b.height == height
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

            let (buffer_id, reuse_existing) = if can_reuse {
                (prev_id.unwrap(), true)
            } else {
                let id = self.next_buffer_id;
                self.next_buffer_id += 1;
                (id, false)
            };

            let handle = BufferHandle {
                id: buffer_id,
                width,
                height,
                opaque,
                generation: self.next_buffer_id,
            };
            let surface_dmg = buffer_damage_to_scene_rects(&buffer_damage, width, height);
            self.scene
                .surfaces
                .commit_buffer(surface_id, Some(handle), surface_dmg);
            self.scene.surfaces.set_edge_color(surface_id, edge_color);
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
            self.mark_surface_damage(surface_id, width, height, &buffer_damage);
        }
    }

    /// Translate surface-local buffer damage rects into exact world-space scene damage through
    /// each referencing node's `world_transform` (`Mat4::transform_rect_aabb`), covering scaled
    /// windows, subsurfaces, popups, and `CloneNode` thumbnails without falling back to full-desktop
    /// damage across unaffected outputs.
    fn mark_surface_damage(
        &mut self,
        surface_id: SurfaceId,
        buf_w: u32,
        buf_h: u32,
        buffer_damage: &[Rectangle<i32, BufferCoords>],
    ) {
        if self.is_session_locked() && !self.lock_hides_desktop() {
            self.scene.damage.mark_full();
            return;
        }
        // Cursor surfaces are handled on the hardware cursor plane (or cursor fallback), never via
        // full desktop damage.
        if let CursorImageStatus::Surface(cursor_wl) = &self.cursor_status
            && self.surface_to_id.get(&cursor_wl.id()) == Some(&surface_id)
        {
            return;
        }

        let paint_list = self.scene.collect_paint_order();
        let mut matched_any = false;
        let mut world_damage = Vec::new();
        for node in paint_list.iter() {
            if node.surface_id() != Some(surface_id) || node.world_bounds.is_empty() {
                continue;
            }
            matched_any = true;
            if buffer_damage.is_empty() || buf_w == 0 || buf_h == 0 {
                world_damage.push(node.world_bounds);
                continue;
            }
            if node
                .buffer
                .is_none_or(|b| b.width != buf_w || b.height != buf_h)
            {
                // The node still shows an older buffer of another size: redraw all of it.
                world_damage.push(node.world_bounds);
                continue;
            }
            // Through the node's crop of the buffer (window geometry, viewport), as drawn.
            world_damage.extend(buffer_damage.iter().filter_map(|d| {
                node.buffer_damage_to_world(Rect::new(
                    d.loc.x as f32,
                    d.loc.y as f32,
                    d.size.w as f32,
                    d.size.h as f32,
                ))
            }));
        }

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
        let Some(wl_surf) = self.surface_id_to_wl.get(&surface_id) else {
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

fn buffer_damage_to_scene_rects(
    damage: &[Rectangle<i32, BufferCoords>],
    width: u32,
    height: u32,
) -> Vec<Rect> {
    if damage.is_empty() {
        return vec![Rect::new(0.0, 0.0, width as f32, height as f32)];
    }
    let out: Vec<Rect> = damage
        .iter()
        .filter(|d| d.size.w > 0 && d.size.h > 0)
        .map(|d| {
            Rect::new(
                d.loc.x as f32,
                d.loc.y as f32,
                d.size.w as f32,
                d.size.h as f32,
            )
        })
        .collect();
    if out.is_empty() {
        vec![Rect::new(0.0, 0.0, width as f32, height as f32)]
    } else {
        out
    }
}

/// The buffer a surface shows, which its client gets back with the next commit.
fn surface_buffer(surface: &WlSurface) -> Option<RendererBuffer> {
    with_states(surface, |states| {
        states
            .data_map
            .get::<RendererSurfaceStateUserData>()
            .and_then(|d| d.lock().ok())
            .and_then(|g| g.buffer().cloned())
    })
}

/// Lazily decode a surface's current `wl_shm` (or `wp_single_pixel_buffer_v1`) buffer into a
/// top-down `RgbaFrame` on demand (used by `capture_window_rgba` and software offscreen capture).
fn decode_surface_shm_rgba(surface: &WlSurface) -> Option<RgbaFrame> {
    let buffer = surface_buffer(surface)?;
    if let Ok(spb) = get_single_pixel_buffer(&buffer) {
        let rgba = vec![
            (spb.r >> 24) as u8,
            (spb.g >> 24) as u8,
            (spb.b >> 24) as u8,
            (spb.a >> 24) as u8,
        ];
        return RgbaFrame::from_rgba(1, 1, rgba).ok();
    }
    decode_shm_buffer_rgba(&buffer)
}

/// Decode a `wl_shm` `WlBuffer` into a top-down RGBA8 [`RgbaFrame`].
pub(crate) fn decode_shm_buffer_rgba(buffer: &WlBuffer) -> Option<RgbaFrame> {
    let mut out = None;
    let _ = with_buffer_contents(buffer, |ptr, len, spec| {
        if spec.width <= 0 || spec.height <= 0 || spec.stride <= 0 {
            return;
        }
        let w = spec.width as u32;
        let h = spec.height as u32;
        let stride = spec.stride as usize;
        let offset = spec.offset.max(0) as usize;
        let needed = offset.saturating_add(stride.saturating_mul(h as usize));
        if len < needed || stride < (w as usize).saturating_mul(4) {
            return;
        }
        let opaque = matches!(
            spec.format,
            wayland_server::protocol::wl_shm::Format::Xrgb8888
                | wayland_server::protocol::wl_shm::Format::Xbgr8888
        );
        let swap_rb = matches!(
            spec.format,
            wayland_server::protocol::wl_shm::Format::Argb8888
                | wayland_server::protocol::wl_shm::Format::Xrgb8888
        );
        // SAFETY: `with_buffer_contents` guarantees `ptr` is valid for `len` bytes.
        let slice = unsafe { std::slice::from_raw_parts(ptr.add(offset), stride * (h as usize)) };
        let mut rgba = vec![0u8; (w as usize) * (h as usize) * 4];
        for row in 0..(h as usize) {
            let src_row = &slice[row * stride..row * stride + (w as usize) * 4];
            let dst_row = &mut rgba[row * (w as usize) * 4..(row + 1) * (w as usize) * 4];
            if swap_rb {
                for px in 0..(w as usize) {
                    let i = px * 4;
                    dst_row[i] = src_row[i + 2];
                    dst_row[i + 1] = src_row[i + 1];
                    dst_row[i + 2] = src_row[i];
                    dst_row[i + 3] = if opaque { 255 } else { src_row[i + 3] };
                }
            } else if opaque {
                for px in 0..(w as usize) {
                    let i = px * 4;
                    dst_row[i] = src_row[i];
                    dst_row[i + 1] = src_row[i + 1];
                    dst_row[i + 2] = src_row[i + 2];
                    dst_row[i + 3] = 255;
                }
            } else {
                dst_row.copy_from_slice(src_row);
            }
        }
        out = RgbaFrame::from_rgba(w, h, rgba).ok();
    });
    out
}

/// The edge colour of a `wl_shm` frame, read in place.
fn sample_shm_edge_color(
    slice: &[u8],
    stride: usize,
    width: u32,
    height: u32,
    swap_rb: bool,
    opaque: bool,
) -> Option<LinearRgba> {
    poise_scene::dominant_edge_color(width, height, |x, y| {
        let i = y * stride + x * 4;
        let [r, g, b, a] = [slice[i], slice[i + 1], slice[i + 2], slice[i + 3]];
        let a = if opaque { 255 } else { a };
        if swap_rb { [b, g, r, a] } else { [r, g, b, a] }
    })
}

#[must_use]
pub fn is_fourcc_opaque(fourcc: Fourcc) -> bool {
    matches!(
        fourcc,
        Fourcc::Xrgb8888
            | Fourcc::Xbgr8888
            | Fourcc::Rgbx8888
            | Fourcc::Bgrx8888
            | Fourcc::Xrgb2101010
            | Fourcc::Xbgr2101010
            | Fourcc::Rgb565
            | Fourcc::Nv12
    )
}

#[must_use]
pub fn default_dmabuf_formats() -> Vec<DrmFormat> {
    let mut formats = Vec::new();
    for code in [
        Fourcc::Argb8888,
        Fourcc::Xrgb8888,
        Fourcc::Abgr8888,
        Fourcc::Xbgr8888,
        Fourcc::Argb2101010,
        Fourcc::Xrgb2101010,
    ] {
        formats.push(DrmFormat {
            code,
            modifier: Modifier::Linear,
        });
        formats.push(DrmFormat {
            code,
            modifier: Modifier::Invalid,
        });
    }
    formats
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

impl DmabufHandler for PoiseState {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf_state
    }

    fn dmabuf_imported(
        &mut self,
        _global: &DmabufGlobal,
        dmabuf: Dmabuf,
        notifier: ImportNotifier,
    ) {
        let size = dmabuf.size();
        if size.w <= 0 || size.h <= 0 || dmabuf.num_planes() == 0 {
            notifier.failed();
            return;
        }
        if self.dmabuf_formats.iter().next().is_some()
            && !self.dmabuf_formats.contains(&dmabuf.format())
        {
            warn!(format = ?dmabuf.format(), "rejecting unsupported dmabuf format");
            notifier.failed();
            return;
        }
        if notifier.successful::<Self>().is_err() {
            debug!("dmabuf client disconnected before import confirmation");
        }
    }
}

impl DrmSyncobjHandler for PoiseState {
    fn drm_syncobj_state(&mut self) -> Option<&mut DrmSyncobjState> {
        self.drm_syncobj_state.as_mut()
    }
}

delegate_shm!(PoiseState);
delegate_dmabuf!(PoiseState);
delegate_drm_syncobj!(PoiseState);
delegate_single_pixel_buffer!(PoiseState);

/// The device file of the GPU that `renderer` draws with: its render node, if it has one.
pub(crate) fn render_node_of(renderer: &GlesRenderer) -> Option<PathBuf> {
    let device = EGLDevice::device_for_display(renderer.egl_context().display()).ok()?;
    device
        .render_device_path()
        .ok()
        .or_else(|| device.drm_device_path().ok())
}
