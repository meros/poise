//! The graphics cards of the seat: opened, given a renderer, and let go.
//!
//! One card draws every screen, the primary one. GLES can always draw; Vulkan does when it is asked
//! for and proves that it can. When Vulkan fails, a new device takes over, or GLES does.

use std::cell::RefCell;
use std::collections::HashMap;
use std::os::fd::{AsFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use calloop::generic::Generic;
use calloop::{Interest, Mode as PollMode, PostAction, RegistrationToken};
use poise_buffer::{
    Allocator, CardAllocator, CardFile, DrmNode, Fence, FormatSet, GbmAllocator, GbmBufferFlags,
    GbmDevice, Layouts, Modifier, NodeType,
};
use poise_kms::pretend::{PretendHdr, PretendRefusals, Refusals};
use poise_kms::{Card, DrmCard, Kernel};
use poise_render::gles::{GlDevice, GlesRenderer, WallpaperWaker};
use poise_render::{Renderer, RendererPreference, RendererSelectionReport, VulkanDevicePreference};
use smithay::reexports::drm::control::{PlaneType, connector, crtc};
use smithay::reexports::drm::{Device as _, DriverCapability};
use tracing::{debug, error, info, warn};

use super::connectors::ConnectorMeta;
use super::takeover;
use super::{DrmRuntime, card_retry};
use crate::auto_renderer::Guard;
use crate::drm::card_retry::Tried;
use crate::drm::scanout::KmsOutputPresenter;
use crate::quirks::{CardQuirks, driver_of, is_software_gl};
use crate::renderer::{AnyScene, GlesScene, VulkanScene, report_gles, start_vulkan};
use crate::safety;
use crate::state::PoiseState;

/// A Vulkan renderer that fails is made again, but not when the last one failed this recently: then
/// GLES draws until Poise ends.
const VULKAN_RETRY_AFTER: Duration = Duration::from_secs(60);

pub(super) struct GpuDevice {
    pub(super) node: DrmNode,
    pub(super) render_node: Option<DrmNode>,
    /// What `card` pretends to refuse, on a seat for tests.
    pub(super) refusals: Option<Refusals>,
    /// The card's screens, planes and framebuffers. Nothing else makes buffers on its file.
    pub(super) card: Card,
    /// The same file, for what does not go through `card`: connectors, gamma, HDR.
    pub(super) file: CardFile,
    pub(super) cursor_size: (u32, u32),
    pub(super) quirks: CardQuirks,
    /// Makes the screens' buffers, on Poise's own file, where the renderer is too. The card's may be
    /// shared with `poise-host`, where a driver screen would outlive a killed Poise.
    pub(super) allocator: CardAllocator,
    /// Draws with the device that [`Self::gl`] gives, unless Vulkan does.
    pub(super) gles: GlesScene,
    /// Draws the screens and captures when `auto` or `--renderer vulkan` leads to it. GLES
    /// stays ready to take over.
    pub(super) vulkan: Option<Box<VulkanScene>>,
    /// Called when a wallpaper is ready to be drawn.
    wallpaper_waker: Option<WallpaperWaker>,
    /// What GLES can read, and what it can draw into. Some drivers read more than they draw.
    pub(super) reads: FormatSet,
    draws: FormatSet,
    pub(super) outputs: HashMap<crtc::Handle, KmsOutputPresenter>,
    pub(super) connector_to_crtc: HashMap<connector::Handle, crtc::Handle>,
    /// Every connected connector (lit or not).
    pub(super) connectors: HashMap<connector::Handle, ConnectorMeta>,
    pub(super) events_token: RegistrationToken,
    /// The finish fence of the last frame it got, of any output.
    pub(super) last_drawn: Option<Fence>,
}

/// Which of them draws the screens and captures.
pub(super) fn drawing<'a>(
    vulkan: &'a mut Option<Box<VulkanScene>>,
    gles: &'a mut GlesScene,
) -> &'a mut AnyScene {
    match vulkan {
        Some(vulkan) => &mut **vulkan,
        None => gles,
    }
}

impl GpuDevice {
    pub(super) fn scene(&mut self) -> &mut AnyScene {
        drawing(&mut self.vulkan, &mut self.gles)
    }

    /// The card's GL, also while Vulkan draws.
    pub(super) fn gl(&mut self) -> &mut GlDevice {
        &mut self.gles.renderer.device
    }

    /// Starts Vulkan on this GPU when it is asked for, and has it draw into buffers made as the
    /// screens' are. Without it GLES draws, and the answer says why.
    fn start_vulkan(&mut self, requested: RendererPreference) -> RendererSelectionReport {
        self.vulkan = None;
        let gl_name = self.gles.renderer.device_name().to_string();
        let gl_is_software = is_software_gl(&gl_name);
        // Any other GPU could not read these buffers, or only by way of the CPU.
        let device = match self.render_node {
            // A virtual machine's card has a render node but no GPU behind it: nothing to look for.
            Some(_) if requested == RendererPreference::Auto && gl_is_software => {
                VulkanDevicePreference::Software
            }
            Some(node) => VulkanDevicePreference::RenderNode(node.dev_id()),
            None if gl_is_software => VulkanDevicePreference::Software,
            None => {
                let why = (requested != RendererPreference::Gles)
                    .then(|| "the GPU has no render node".to_string());
                if let Some(why) = &why {
                    warn!("Vulkan cannot draw here, using GLES: {why}");
                }
                return report_gles(requested, &gl_name, why);
            }
        };
        let (scene, mut report) = start_vulkan(requested, device);
        let Some(mut scene) = scene else {
            report.device_name = gl_name;
            return report;
        };
        if let Err(why) = self.prove_vulkan(&mut scene) {
            warn!("Vulkan cannot draw the screens, using GLES: {why}");
            return report_gles(requested, &gl_name, Some(why));
        }
        if let Some(waker) = &self.wallpaper_waker {
            scene.set_wallpaper_waker(waker.clone());
        }
        self.vulkan = Some(Box::new(scene));
        report
    }

    /// Draws into one buffer of every kind that a screen of this GPU may get.
    fn prove_vulkan(&self, scene: &mut VulkanScene) -> Result<(), String> {
        let formats = self
            .draws
            .intersection(&scene.renderer.dmabuf_render_formats());
        let mut kinds = Vec::new();
        for plane in self.card.planes().filter(|p| p.kind == PlaneType::Primary) {
            let sdr = Layouts::for_screen(&plane.formats, &formats);
            let hdr = Layouts::for_hdr(&plane.formats, &formats);
            for kind in [sdr].into_iter().chain(hdr) {
                if !kinds.contains(&kind) {
                    kinds.push(kind);
                }
            }
        }
        let mut allocator = self.allocator.clone();
        for layouts in kinds {
            let (fourcc, modifiers) = (layouts.fourcc(), &layouts.steps()[0]);
            if modifiers.contains(&Modifier::Invalid) {
                return Err(format!(
                    "no layout of {fourcc} that Vulkan and the screen share"
                ));
            }
            let buffer = allocator
                .create_buffer((256, 256), fourcc, modifiers)
                .map_err(|e| format!("no {fourcc} test buffer: {e}"))?;
            let dmabuf = buffer
                .export()
                .map_err(|e| format!("no dmabuf of a {fourcc} test buffer: {e}"))?;
            scene.prove(&dmabuf)?;
        }
        Ok(())
    }

    /// What a screen's buffers may be: GLES can draw into all of them, so that it can take over.
    pub(super) fn screen_formats(&self) -> FormatSet {
        match &self.vulkan {
            Some(scene) => self
                .draws
                .intersection(&scene.renderer.dmabuf_render_formats()),
            None => self.draws.clone(),
        }
    }

    /// What clients may send, by the same rule.
    fn client_formats(&self) -> FormatSet {
        match &self.vulkan {
            Some(scene) => self.reads.intersection(&scene.renderer.dmabuf_formats()),
            None => self.reads.clone(),
        }
    }
}

impl DrmRuntime {
    /// A card was plugged in. It may be too early to open it ([`card_retry`]).
    pub(super) fn card_announced(
        self_rc: &Rc<RefCell<Self>>,
        state: &mut PoiseState,
        dev_id: libc::dev_t,
        path: &Path,
    ) {
        self_rc.borrow_mut().forget_card_retry(dev_id);
        let Err(err) = Self::add_gpu_device(self_rc, state, dev_id, path, false) else {
            return;
        };
        debug!(path = %path.display(), "cannot open the new card yet: {err}");
        let handle = self_rc.borrow().loop_handle.clone();
        let (weak, path) = (Rc::downgrade(self_rc), path.to_path_buf());
        let timer = card_retry::retry(&handle, move |state: &mut PoiseState, last| {
            let Some(rt) = weak.upgrade() else {
                return Tried::Done;
            };
            match Self::add_gpu_device(&rt, state, dev_id, &path, false) {
                Err(err) if last => {
                    warn!(path = %path.display(), "gave up on a new card that does not open: {err}");
                }
                Err(_) => return Tried::Again,
                Ok(()) => {}
            }
            rt.borrow_mut().cards_to_retry.remove(&dev_id);
            Tried::Done
        });
        if let Some(timer) = timer {
            self_rc.borrow_mut().cards_to_retry.insert(dev_id, timer);
        }
    }

    fn forget_card_retry(&mut self, dev_id: libc::dev_t) {
        if let Some(timer) = self.cards_to_retry.remove(&dev_id) {
            self.loop_handle.remove(timer);
        }
    }

    /// Open the card at `path` and take it in use. `Err` when it cannot be opened, which may work
    /// later; what else is wrong with it is logged here.
    pub(super) fn add_gpu_device(
        self_rc: &Rc<RefCell<Self>>,
        state: &mut PoiseState,
        dev_id: libc::dev_t,
        path: &Path,
        is_primary: bool,
    ) -> Result<(), String> {
        let mut rt = self_rc.borrow_mut();
        if !device_allowed(&rt.device_allowlist, path) {
            info!(path = %path.display(), "skipping DRM device not in --drm-device list");
            return Ok(());
        }
        let node = DrmNode::from_path(path).map_err(|err| format!("no DRM node: {err}"))?;
        let opened = rt.session.borrow_mut().open(path);
        let fd = opened.map_err(|err| format!("the seat does not open it: {err}"))?;
        rt.opened_cards.insert(dev_id, path.to_path_buf());
        let drm_fd = CardFile::new(fd);
        {
            // A new card's first opener has the lock already, and logind and seatd see to it themselves.
            let mut session = rt.session.borrow_mut();
            if let Err(err) = session.take_card(drm_fd.as_fd())
                && !session.has_card(drm_fd.as_fd())
            {
                warn!(path = %path.display(), "another program decides what this card shows: {err}");
            }
        }
        let hosted = rt.host.is_some();

        let driver = driver_of(&drm_fd);
        // Only on a seat for tests.
        let refusals = rt.test_session_switches.then(Refusals::default);
        let card = DrmCard::new(drm_fd.clone()).and_then(|kernel| {
            let kernel: Box<dyn Kernel> = match (rt.pretend_hdr, refusals.clone()) {
                (None, None) => Box::new(kernel),
                (None, Some(refusals)) => Box::new(PretendRefusals::new(kernel, refusals)),
                (Some(answer), refusals) => {
                    let card = PretendRefusals::new(kernel, refusals.unwrap_or_default());
                    Box::new(PretendHdr::new(card, answer))
                }
            };
            if !hosted {
                return Card::new(kernel);
            }
            // The host makes no framebuffers, so any on the shared file are the last Poise's.
            let (card, left) = Card::taking_over(kernel)?;
            takeover::tell(path, left);
            Ok(card)
        });
        let mut card = match card {
            Ok(card) => card,
            Err(err) => {
                let why = no_use(path, &driver, &err);
                warn!("{why}");
                rt.unusable_cards.push(why);
                return Ok(());
            }
        };
        // A takeover keeps the screens lit with the last Poise's frame until the first flip. After
        // another program the screens start dark.
        if rt.takeover.is_none()
            && let Err(err) = card.clear_unknown(&[])
        {
            warn!(path = %path.display(), "the screens cannot be turned off first: {err}");
        }

        // Everything that renders lives on a file of this process, so the kernel frees it when Poise
        // dies; the card's file only gets framebuffers.
        let opened =
            open_render_file(&node, &drm_fd, true).and_then(|(own_file, on_render_node)| {
                let (gbm, gl) = open_gles(&own_file)?;
                if !on_render_node || !is_software_gl(gl.name()) {
                    return Ok((own_file, gbm, gl));
                }
                // Mesa then draws into the card's dumb buffers, which a render node does not give
                // out: a virtual machine without 3D.
                drop((gl, gbm));
                let (own_file, _) = open_render_file(&node, &drm_fd, false)?;
                open_gles(&own_file).map(|(gbm, gl)| (own_file, gbm, gl))
            });
        let (own_file, gbm, gl) = match opened {
            Ok(opened) => opened,
            Err(err) => {
                warn!(path = %path.display(), "cannot draw on this card: {err}");
                return Ok(());
            }
        };

        let reads = gl.dmabuf_formats();
        let draws = gl.dmabuf_render_formats();
        let render_node = node.node_with_type(NodeType::Render).and_then(Result::ok);

        let rt_weak = Rc::downgrade(self_rc);
        let events = Generic::new(drm_fd.clone(), Interest::READ, PollMode::Level);
        let events = rt.loop_handle.insert_source(events, move |_, _, state| {
            if let Some(rt) = rt_weak.upgrade() {
                rt.borrow_mut().handle_kms_events(state, dev_id);
            }
            Ok(PostAction::Continue)
        });
        let events_token = match events {
            Ok(token) => token,
            Err(err) => {
                error!(path = %path.display(), "cannot wait for the card's events: {err}");
                return Ok(());
            }
        };

        // As large as the hardware's plane; 64 where the driver does not say.
        let size = |of| drm_fd.get_driver_capability(of).map_or(64, |v| v as u32);
        let cursor_size = (
            size(DriverCapability::CursorWidth),
            size(DriverCapability::CursorHeight),
        );
        info!(
            path = %path.display(),
            driver,
            cursor_w = cursor_size.0,
            cursor_h = cursor_size.1,
            formats = reads.len(),
            "initialized DRM/KMS + GBM + GLES3 GPU device"
        );

        // A wallpaper picture is decoded off the loop; when it is ready, draw again.
        let mut gles = GlesScene::new(GlesRenderer::on(gl));
        let mut wallpaper_waker: Option<WallpaperWaker> = None;
        match calloop::ping::make_ping() {
            Ok((ping, ready)) => {
                let _ = rt
                    .loop_handle
                    .insert_source(ready, |(), &mut (), state| state.scene.damage.mark_full())
                    .map_err(|err| warn!("no wake-up for a loaded wallpaper: {err}"));
                let waker: WallpaperWaker = Arc::new(move || ping.ping());
                gles.set_wallpaper_waker(waker.clone());
                wallpaper_waker = Some(waker);
            }
            Err(err) => warn!("no wake-up for a loaded wallpaper: {err}"),
        }

        let flags = GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT;
        let gpu = GpuDevice {
            node,
            render_node,
            refusals,
            card,
            file: drm_fd,
            cursor_size,
            quirks: CardQuirks::of(&driver),
            allocator: CardAllocator::Gbm(GbmAllocator::new(gbm, flags)),
            gles,
            vulkan: None,
            last_drawn: None,
            wallpaper_waker,
            reads,
            draws,
            outputs: HashMap::new(),
            connector_to_crtc: HashMap::new(),
            connectors: HashMap::new(),
            events_token,
        };
        rt.gpus.insert(dev_id, gpu);

        if is_primary || rt.primary_gpu_id.is_none() {
            rt.primary_gpu_id = Some(dev_id);
            // Before anyone is told which buffers can be drawn.
            rt.start_renderer(state, dev_id);
            rt.configure_primary_gpu_protocols(state, dev_id, own_file);
            if let Some((old, token)) = rt.gpu_restore.take() {
                rt.loop_handle.remove(token);
                if old.is_waiting() {
                    state.resume_input();
                }
            }
            rt.gpu_restore = Self::spawn_gpu_restore(
                self_rc,
                &rt.loop_handle,
                &rt.gpus[&dev_id],
                rt.vulkan_waker.clone(),
            );
        }

        rt.scan_gpu_connectors(state, dev_id);
        if rt.takeover.is_some() {
            rt.release_unused_crtcs(dev_id);
        }
        Ok(())
    }

    /// Starts what draws the screens of a GPU, and reports what that is.
    fn start_renderer(&mut self, state: &mut PoiseState, dev_id: libc::dev_t) {
        // Before the driver is loaded: what it does to this process, the next one must know.
        let mut refused = None;
        if self.renderer == RendererPreference::Auto
            && self.vulkan_guard.is_none()
            && crate::auto_renderer::forbidden_by_file().is_none()
        {
            let cold = self.takeover.is_none();
            match Guard::start(&safety::state_dir(), &self.seat_name, cold) {
                Ok(guard) => self.vulkan_guard = Some(guard),
                Err(why) => refused = Some(why),
            }
        }
        let Some(gpu) = self.gpus.get_mut(&dev_id) else {
            return;
        };
        state.renderer = Some(match refused {
            Some(why) => {
                warn!("drawing with GLES: {why}");
                gpu.vulkan = None;
                report_gles(self.renderer, gpu.gles.renderer.device_name(), Some(why))
            }
            None => gpu.start_vulkan(self.renderer),
        });
        if gpu.vulkan.is_none() {
            self.vulkan_guard = self.vulkan_guard.take().and_then(Guard::not_used);
        }
        let Some(gpu) = self.gpus.get(&dev_id) else {
            return;
        };
        self.vulkan_waker
            .set(gpu.vulkan.as_ref().map(|scene| scene.renderer.waker()));
    }

    /// GLES draws, or Poise ends as it should.
    pub(super) fn vulkan_ended(&mut self) {
        if let Some(guard) = self.vulkan_guard.take() {
            guard.ended();
        }
    }

    /// Vulkan could not draw a frame: the device is lost, or out of memory. A new one takes over
    /// with the buffers that the clients show now, and when that fails soon too, GLES does.
    pub(super) fn replace_vulkan(&mut self, state: &mut PoiseState, dev_id: libc::dev_t) {
        let Some(gpu) = self.gpus.get_mut(&dev_id) else {
            return;
        };
        let started = Instant::now();
        let why = gpu
            .vulkan
            .take()
            .and_then(|scene| scene.failed)
            .unwrap_or_default();
        self.vulkan_waker.set(None);
        self.vulkan_failures += 1;
        let last = self.vulkan_failed_at.replace(started);
        if last.is_some_and(|t| started.saturating_duration_since(t) < VULKAN_RETRY_AFTER) {
            error!("Vulkan failed again, GLES draws from now on: {why}");
            let name = gpu.gles.renderer.device_name();
            state.renderer = Some(report_gles(self.renderer, name, Some(why)));
            self.vulkan_ended();
        } else {
            error!("Vulkan failed, starting it again: {why}");
            self.start_renderer(state, dev_id);
        }
        state.upload_client_buffers_again();
        for presenter in self.presenters_mut() {
            presenter.renderer_changed();
        }
        warn!(
            took_ms = started.elapsed().as_millis() as u64,
            vulkan = self
                .gpus
                .get(&dev_id)
                .is_some_and(|gpu| gpu.vulkan.is_some()),
            "a new renderer draws the screens"
        );
    }

    fn configure_primary_gpu_protocols(
        &mut self,
        state: &mut PoiseState,
        dev_id: libc::dev_t,
        drm_fd: CardFile,
    ) {
        let Some(gpu) = self.gpus.get(&dev_id) else {
            return;
        };
        let main_node = gpu.render_node.unwrap_or(gpu.node);
        let client_formats = gpu.client_formats();

        // Collect primary-plane scanout formats across CRTCs.
        let mut scanout_formats = Vec::new();
        let planes = gpu.card.planes().filter(|p| p.kind == PlaneType::Primary);
        for fmt in planes.flat_map(|p| p.formats.iter()) {
            if client_formats.contains(fmt) && !scanout_formats.contains(fmt) {
                scanout_formats.push(*fmt);
            }
        }

        match state.init_dmabuf_for_card(main_node.dev_id(), &client_formats, scanout_formats) {
            Ok(()) => {
                state.captures_into(main_node.dev_id(), &gpu.screen_formats());
            }
            Err(err) => {
                warn!("failed to build dmabuf feedback ({err}); falling back to v3 dmabuf global");
                state.init_dmabuf_v3(client_formats);
            }
        }

        // Enable `linux-drm-syncobj-v1` explicit sync on the primary GPU. Client timelines are
        // imported into Poise's own file, so a killed Poise leaves none on the shared one.
        let _ = state.init_drm_syncobj(drm_fd);
    }

    pub(super) fn remove_gpu_device(&mut self, state: &mut PoiseState, dev_id: libc::dev_t) {
        self.forget_card_retry(dev_id);
        if let Some(path) = self.opened_cards.remove(&dev_id)
            && let Some(host) = &self.host
        {
            host.card_gone(&path);
        }
        let Some(gpu) = self.gpus.remove(&dev_id) else {
            return;
        };
        self.loop_handle.remove(gpu.events_token);
        if self.primary_gpu_id == Some(dev_id)
            && let Some((restore, token)) = self.gpu_restore.take()
        {
            self.loop_handle.remove(token);
            if restore.is_waiting() {
                state.resume_input();
            }
        }
        if gpu.vulkan.is_some() {
            self.vulkan_waker.set(None);
        }
        drop(gpu.outputs);
        for meta in gpu.connectors.into_values() {
            state.unregister_head(&meta.name);
        }
        if self.primary_gpu_id == Some(dev_id) {
            self.primary_gpu_id = self.gpus.keys().next().copied();
        }
        state.request_output_reconcile();
        self.process_output_requests(state);
        info!(?dev_id, "removed DRM GPU device");
    }
}

/// Why a card is passed over, for the log and the console.
fn no_use(path: &Path, driver: &str, why: &std::io::Error) -> String {
    format!(
        "Poise cannot use the graphics card {} ({driver}): it needs a driver with atomic commits ({why})",
        path.display()
    )
}

/// What Poise ends with at its start, if it has to: no card can be used, and some cannot be `because`.
/// Without any card it waits for one.
pub(super) fn no_card(usable: usize, because: &[String]) -> Option<String> {
    (usable == 0 && !because.is_empty()).then(|| because.join("; "))
}

/// A file of this process on the GPU of `node`, for GBM and EGL: the render node, or where there is
/// none (vkms), a private open of the card, authenticated through the KMS file `kms`.
///
/// Returns whether the file is the render node, which `render_node` allows.
fn open_render_file(
    node: &DrmNode,
    kms: &CardFile,
    render_node: bool,
) -> Result<(CardFile, bool), String> {
    use smithay::reexports::drm::Device as _;
    use std::os::unix::fs::OpenOptionsExt;
    let open = |path: &Path| {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_CLOEXEC)
            .open(path)
            .map(|f| CardFile::new(OwnedFd::from(f)))
            .map_err(|e| format!("{}: {e}", path.display()))
    };
    if render_node
        && let Some(path) = node.dev_path_with_type(NodeType::Render)
        && let Ok(fd) = open(&path)
    {
        info!(path = %path.display(), "rendering on the render node");
        return Ok((fd, true));
    }
    let path = node.dev_path().ok_or("the card has no device path")?;
    let fd = open(&path)?;
    // Deprecated in favour of render nodes, which is the path above; a card without one has no
    // other way to share its buffers with a second file.
    #[allow(deprecated)]
    let token = fd
        .generate_auth_token()
        .map_err(|e| format!("auth token: {e}"))?;
    #[allow(deprecated)]
    kms.authenticate_auth_token(token)
        .map_err(|e| format!("authenticating a second open of {}: {e}", path.display()))?;
    info!(path = %path.display(), "rendering on a private open of the card");
    Ok((fd, false))
}

/// GBM and GLES on `file`.
fn open_gles(file: &CardFile) -> Result<(GbmDevice, GlDevice), String> {
    let gbm = GbmDevice::new(file.clone()).map_err(|e| format!("GBM: {e}"))?;
    let gl = GlDevice::on_gbm(gbm.clone()).map_err(|e| e.to_string())?;
    Ok((gbm, gl))
}

/// Resolve `--drm-device` paths (by-path symlinks included) to their device nodes.
pub(super) fn canonical_device_list(devices: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    devices
        .iter()
        .map(|p| {
            p.canonicalize()
                .map_err(|e| format!("--drm-device {}: {e}", p.display()))
        })
        .collect()
}

/// Whether `path` may be opened: always with an empty allowlist, else only a listed node.
fn device_allowed(allowlist: &[PathBuf], path: &Path) -> bool {
    if allowlist.is_empty() {
        return true;
    }
    let resolved = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    allowlist.contains(&resolved)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_card_without_atomic_commits_ends_poise_only_when_it_is_the_only_one() {
        let err = std::io::Error::from_raw_os_error(95);
        let why = no_use(Path::new("/dev/dri/card7"), "ancient", &err);
        assert_eq!(no_card(1, std::slice::from_ref(&why)), None);
        assert_eq!(no_card(0, &[]), None, "one may still be plugged in");
        let told = no_card(0, &[why]).expect("it ends");
        for part in ["/dev/dri/card7", "ancient", "atomic commits", "os error 95"] {
            assert!(told.contains(part), "{told}");
        }
    }
}
