//! Buffers on the GPU: which formats Poise takes, and when one is ready to be read.

use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use calloop::generic::Generic;
use calloop::{EventSource, Interest, Mode as CalloopMode, PostAction};
use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::allocator::format::FormatSet;
use smithay::backend::allocator::{Buffer, Format as DrmFormat, Fourcc, Modifier};
use smithay::backend::drm::DrmDeviceFd;
use smithay::backend::egl::EGLDevice;
use smithay::backend::renderer::ImportDma;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::renderer::sync::{Fence, SyncPoint};
use smithay::backend::renderer::utils::Buffer as RendererBuffer;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::compositor::{
    Blocker, BufferAssignment, CompositorHandler, SurfaceAttributes, add_blocker, with_states,
};
use smithay::wayland::dmabuf::{
    DmabufFeedback, DmabufFeedbackBuilder, DmabufGlobal, DmabufHandler, DmabufState,
    ImportNotifier, get_dmabuf,
};
use smithay::wayland::drm_syncobj::{
    DrmSyncobjCachedState, DrmSyncobjHandler, DrmSyncobjState, supports_syncobj_eventfd,
};
use tracing::{debug, info, warn};
use wayland_server::Resource;

use crate::state::PoiseState;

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

    /// Hold back a commit until the client's GPU work on its buffer is done: until its acquire point
    /// (`linux-drm-syncobj-v1`), or for a client without one until the fence in the dmabuf itself.
    ///
    /// Nothing else waits for an acquire point: sampled too early, the buffer is still empty, and
    /// the window stays blank until the client commits again. The fence in a dmabuf the kernel does
    /// wait for, but with all of our frame: one client that takes a second for a picture would stop
    /// the whole screen for that second. Held back, its window shows the last picture meanwhile.
    pub(in crate::state) fn wait_for_client_drawing(&mut self, surface: &WlSurface) {
        let (acquire_point, dmabuf) = with_states(surface, |states| {
            let acquire_point = states
                .cached_state
                .get::<DrmSyncobjCachedState>()
                .pending()
                .acquire_point
                .clone();
            let mut attributes = states.cached_state.get::<SurfaceAttributes>();
            let dmabuf = match &attributes.pending().buffer {
                Some(BufferAssignment::NewBuffer(buffer)) if acquire_point.is_none() => {
                    get_dmabuf(buffer).ok().cloned()
                }
                _ => None,
            };
            (acquire_point, dmabuf)
        });
        if let Some(point) = acquire_point {
            if Fence::is_signaled(&point) {
                return;
            }
            match point.generate_blocker() {
                Ok((blocker, source)) => self.hold_commit(surface, blocker, source),
                Err(err) => warn!("cannot wait for a client's acquire point: {err}"),
            }
        } else if let Some(dmabuf) = dmabuf
            && let Ok((blocker, source)) = dmabuf.generate_blocker(Interest::READ)
        {
            self.hold_commit(surface, blocker, source);
        }
    }

    /// The surface's next commit waits for `blocker`, which `source` releases.
    fn hold_commit<S>(
        &mut self,
        surface: &WlSurface,
        blocker: impl Blocker + Send + 'static,
        source: S,
    ) where
        S: EventSource<Event = (), Ret = std::io::Result<()>> + 'static,
    {
        let Some(client) = surface.client() else {
            return;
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
            Err(err) => warn!("cannot watch a client's GPU work: {err}"),
        }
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

/// The device file of the GPU that `renderer` draws with: its render node, if it has one.
pub(crate) fn render_node_of(renderer: &GlesRenderer) -> Option<PathBuf> {
    let device = EGLDevice::device_for_display(renderer.egl_context().display()).ok()?;
    device
        .render_device_path()
        .ok()
        .or_else(|| device.drm_device_path().ok())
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
