//! The graphics cards of the seat: opened, given a renderer, and let go.
//!
//! One card draws every screen, the primary one. Its own Vulkan does once it has proved that it can;
//! else, and when it fails, Vulkan on the processor draws into buffers that this card shows
//! ([`recovery`]).

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::{Deref, DerefMut};
use std::os::fd::{AsFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use calloop::generic::Generic;
use calloop::{Interest, Mode as PollMode, PostAction, RegistrationToken};
use poise_buffer::{
    Allocator, CardAllocator, CardFile, DrmNode, DumbAllocator, Fence, FormatSet, GbmAllocator,
    GbmBufferFlags, GbmDevice, Layouts, Modifier, NodeType,
};
use poise_kms::pretend::{PretendRefusals, Refusals};
use poise_kms::{Card, DrmCard, Kernel};
use poise_render::card_reader::CardReader;
use poise_render::gles::{GlDevice, GlesRenderer, WallpaperWaker};
use poise_render::{RendererPreference, RendererSelectionReport, VulkanDevicePreference};
use smithay::reexports::drm::control::{PlaneType, connector, crtc};
use tracing::{debug, error, info, warn};

use super::connectors::ConnectorMeta;
use super::takeover;
use super::{DrmRuntime, card_retry};
use crate::auto_renderer::Guard;
use crate::clock;
use crate::drm::card_retry::Tried;
use crate::drm::scanout::KmsOutputPresenter;
use crate::quirks::{CardQuirks, driver_of, is_software_gl};
use crate::recovery::{self, Draws, Event};
use crate::renderer::{
    AnyScene, GlesScene, VulkanScene, auto_takes_software, report_gles, report_vulkan,
};
use crate::safety;
use crate::state::PoiseState;

pub(super) struct GpuDevice {
    /// None for the card of a test.
    pub(super) node: Option<DrmNode>,
    pub(super) render_node: Option<DrmNode>,
    /// What `card` pretends to refuse, on a seat for tests.
    pub(super) refusals: Option<Refusals>,
    /// The card's screens, planes and framebuffers. Nothing else makes buffers on its file.
    pub(super) card: Card,
    /// The same file, for the seat, and for what the kernel counts for us on it.
    pub(super) file: CardFile,
    pub(super) quirks: CardQuirks,
    /// Makes the screens' buffers, on Poise's own file, where the renderer is too. The card's may be
    /// shared with `poise-host`, where a driver screen would outlive a killed Poise.
    pub(super) allocator: CardAllocator,
    /// The card's driver, for buffers in its own memory. None for the card of a test.
    gbm: Option<GbmDevice>,
    pub(super) gles: Spare,
    /// Draws the screens and captures, but for `--renderer gles`.
    pub(super) vulkan: Option<Box<VulkanScene>>,
    /// Which of them draws, and on what.
    pub(super) drawing: Draws,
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

/// A card that was opened, and all that draws and shows on it.
pub(super) struct Opened {
    pub(super) node: Option<DrmNode>,
    pub(super) render_node: Option<DrmNode>,
    pub(super) refusals: Option<Refusals>,
    pub(super) card: Card,
    pub(super) file: CardFile,
    /// A file of this process, for the timelines of apps.
    pub(super) own_file: Option<CardFile>,
    pub(super) allocator: CardAllocator,
    pub(super) gbm: Option<GbmDevice>,
    pub(super) gles: Spare,
    pub(super) reads: FormatSet,
    pub(super) draws: FormatSet,
}

/// What draws unless Vulkan does.
pub(super) enum Spare {
    Gles(Box<GlesScene>),
    #[cfg(any(test, feature = "fake"))]
    Test(Box<AnyScene>),
}

impl Spare {
    /// Only a real card has GL.
    pub(super) fn gl(&mut self) -> Option<&mut GlDevice> {
        match self {
            Self::Gles(scene) => Some(&mut scene.renderer.device),
            #[cfg(any(test, feature = "fake"))]
            Self::Test(_) => None,
        }
    }
}

impl Deref for Spare {
    type Target = AnyScene;

    fn deref(&self) -> &AnyScene {
        match self {
            Self::Gles(scene) => &**scene,
            #[cfg(any(test, feature = "fake"))]
            Self::Test(scene) => scene,
        }
    }
}

impl DerefMut for Spare {
    fn deref_mut(&mut self) -> &mut AnyScene {
        match self {
            Self::Gles(scene) => &mut **scene,
            #[cfg(any(test, feature = "fake"))]
            Self::Test(scene) => scene,
        }
    }
}

/// Which of them draws the screens and captures.
pub(super) fn drawing<'a>(
    vulkan: &'a mut Option<Box<VulkanScene>>,
    gles: &'a mut Spare,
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

    /// Whether the card's own Vulkan is worth a look when `asked_for` allows it.
    fn has_gpu(&self, asked_for: RendererPreference) -> bool {
        // A virtual machine's card has a render node, but no GPU behind it.
        auto_takes_software()
            || (self.render_node.is_some()
                && (asked_for == RendererPreference::Vulkan || self.renders()))
    }

    /// Apps can draw on this card.
    fn renders(&self) -> bool {
        self.quirks.renders && !is_software_gl(self.gles.renderer.device_name())
    }

    /// Lets `with` draw the screens from now on, if it works: it has drawn into a buffer of every kind
    /// that a screen of this card may get. `because` is why it is not what was asked for.
    fn draw_with(
        &mut self,
        with: Draws,
        asked_for: RendererPreference,
        because: Option<&str>,
    ) -> Result<RendererSelectionReport, String> {
        self.vulkan = None;
        let because = because.map(str::to_string);
        // The card of a test keeps its own.
        if let Some(gbm) = &self.gbm {
            self.allocator = on_the_card(gbm);
        }
        let mut scene = match with {
            Draws::Gles => {
                self.drawing = with;
                let name = self.gles.renderer.device_name();
                return Ok(report_gles(asked_for, name, because));
            }
            Draws::Card => {
                // Any other GPU could not read these buffers, or only by way of the CPU.
                let device = match self.render_node {
                    Some(node) if !auto_takes_software() || self.renders() => {
                        VulkanDevicePreference::RenderNode(node.dev_id())
                    }
                    _ => VulkanDevicePreference::Software,
                };
                let scene = VulkanScene::start(device)?;
                let caps = scene.renderer.capabilities();
                if asked_for == RendererPreference::Auto
                    && (caps.is_software || caps.is_virtual)
                    && !auto_takes_software()
                {
                    return Err(format!("{} is not a real GPU", caps.device_name));
                }
                scene
            }
            Draws::Software => {
                let mut scene = VulkanScene::start_software()?;
                let node = self.node.as_ref().ok_or("the card has no node")?;
                match open_render_file(node, &self.file, false) {
                    Ok((file, _)) => {
                        self.allocator = CardAllocator::Dumb(DumbAllocator::new(file));
                    }
                    Err(err) => warn!("the card's own driver makes the screens' buffers: {err}"),
                }
                if self.renders() {
                    scene.reader = self.gbm.clone().and_then(CardReader::new);
                    if scene.reader.is_none() {
                        warn!("what apps draw on the card cannot be read; they get no GPU buffers");
                    }
                }
                scene
            }
        };
        self.prove_vulkan(&mut scene)?;
        if let Some(waker) = &self.wallpaper_waker {
            scene.set_wallpaper_waker(waker.clone());
        }
        let report = report_vulkan(asked_for, &scene, because);
        self.vulkan = Some(Box::new(scene));
        self.drawing = with;
        Ok(report)
    }

    /// Draws into one buffer of every kind that a screen of this GPU may get.
    fn prove_vulkan(&self, scene: &mut VulkanScene) -> Result<(), String> {
        let formats = scene.renderer.dmabuf_render_formats();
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
            if modifiers.contains(&Modifier::Invalid)
                && !formats.iter().any(|f| f.modifier == Modifier::Invalid)
            {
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

    /// What a screen's buffers may be.
    pub(super) fn screen_formats(&self) -> FormatSet {
        match &self.vulkan {
            Some(scene) => scene.renderer.dmabuf_render_formats(),
            None => self.draws.clone(),
        }
    }

    /// What clients may send. On a real card software reads it through the card's driver, and without
    /// that they get no buffers on the card at all.
    pub(super) fn client_formats(&self) -> FormatSet {
        let Some(scene) = &self.vulkan else {
            return self.reads.clone();
        };
        match &scene.reader {
            Some(_) => {
                let known = self.reads.iter().filter(|f| CardReader::knows(f.code));
                known.copied().collect()
            }
            None if self.drawing == Draws::Software && self.renders() => FormatSet::default(),
            None => scene.renderer.dmabuf_formats(),
        }
    }

    /// The buffers that apps may hand over for their captures. Software on a real card gives the
    /// pictures in shared memory: nothing says that the processor can write to every card's memory.
    fn capture_formats(&self) -> FormatSet {
        if self.drawing == Draws::Software && self.renders() {
            FormatSet::default()
        } else {
            self.screen_formats()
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
        #[cfg(any(test, feature = "fake"))]
        let opened = match &rt.stage {
            Some(stage) => stage.open().map(Some).map_err(|err| err.to_string()),
            None => rt.open_card(dev_id, path),
        };
        #[cfg(not(any(test, feature = "fake")))]
        let opened = rt.open_card(dev_id, path);
        let Some(opened) = opened? else {
            return Ok(());
        };
        let Opened {
            node,
            render_node,
            refusals,
            mut card,
            file,
            own_file,
            allocator,
            gbm,
            mut gles,
            reads,
            draws,
        } = opened;
        // A takeover keeps the screens lit with the last Poise's frame until the first flip. After
        // another program the screens start dark.
        if rt.takeover.is_none()
            && let Err(err) = card.clear_unknown(&[])
        {
            warn!(path = %path.display(), "the screens cannot be turned off first: {err}");
        }

        let rt_weak = Rc::downgrade(self_rc);
        let events = card.news().map_err(|err| err.to_string()).and_then(|news| {
            let events = Generic::new(news, Interest::READ, PollMode::Level);
            let added = rt.loop_handle.insert_source(events, move |_, _, state| {
                if let Some(rt) = rt_weak.upgrade() {
                    rt.borrow_mut().handle_kms_events(state, dev_id);
                }
                Ok(PostAction::Continue)
            });
            added.map_err(|err| err.to_string())
        });
        let events_token = match events {
            Ok(token) => token,
            Err(err) => {
                error!(path = %path.display(), "cannot wait for the card's events: {err}");
                return Ok(());
            }
        };

        let about = card.about();
        info!(
            path = %path.display(),
            driver = about.driver,
            cursor_w = about.pointer.0,
            cursor_h = about.pointer.1,
            formats = reads.len(),
            "initialized the graphics card"
        );

        // A wallpaper picture is decoded off the loop; when it is ready, draw again.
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

        let gpu = GpuDevice {
            node,
            render_node,
            refusals,
            card,
            file,
            quirks: CardQuirks::of(&about.driver),
            allocator,
            gbm,
            gles,
            vulkan: None,
            drawing: Draws::Gles,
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
            let rt = &mut *rt;
            if let Some(gpu) = rt.gpus.get_mut(&dev_id) {
                let waker = rt.vulkan_waker.clone();
                rt.gpu_restore = Self::spawn_gpu_restore(self_rc, &rt.loop_handle, gpu, waker);
            }
        }

        rt.scan_gpu_connectors(state, dev_id);
        if rt.takeover.is_some() {
            rt.release_unused_crtcs(dev_id);
        }
        Ok(())
    }

    /// Opens the card at `path` and makes what draws on it. `Err` as in [`Self::add_gpu_device`]; `None`
    /// when it is of no use, which is logged here.
    fn open_card(&mut self, dev_id: libc::dev_t, path: &Path) -> Result<Option<Opened>, String> {
        let node = DrmNode::from_path(path).map_err(|err| format!("no DRM node: {err}"))?;
        let opened = self.session.borrow_mut().open(path);
        let fd = opened.map_err(|err| format!("the seat does not open it: {err}"))?;
        self.opened_cards.insert(dev_id, path.to_path_buf());
        let drm_fd = CardFile::new(fd);
        {
            // A new card's first opener has the lock already, and logind and seatd see to it themselves.
            let mut session = self.session.borrow_mut();
            if let Err(err) = session.take_card(drm_fd.as_fd())
                && !session.has_card(drm_fd.as_fd())
            {
                warn!(path = %path.display(), "another program decides what this card shows: {err}");
            }
        }
        let hosted = self.host.is_some();

        // Only on a seat for tests.
        let refusals = self.test_session_switches.then(Refusals::default);
        let card = DrmCard::new(drm_fd.clone()).and_then(|kernel| {
            let kernel: Box<dyn Kernel> = match refusals.clone() {
                None => Box::new(kernel),
                Some(refusals) => Box::new(PretendRefusals::new(kernel, refusals)),
            };
            if !hosted {
                return Card::new(kernel);
            }
            // The host makes no framebuffers, so any on the shared file are the last Poise's.
            let (card, left) = Card::taking_over(kernel)?;
            takeover::tell(path, left);
            Ok(card)
        });
        let card = match card {
            Ok(card) => card,
            Err(err) => {
                let why = no_use(path, &driver_of(&drm_fd), &err);
                warn!("{why}");
                self.unusable_cards.push(why);
                return Ok(None);
            }
        };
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
                return Ok(None);
            }
        };

        let reads = gl.dmabuf_formats();
        let draws = gl.dmabuf_render_formats();
        Ok(Some(Opened {
            render_node: node.node_with_type(NodeType::Render).and_then(Result::ok),
            node: Some(node),
            refusals,
            card,
            file: drm_fd,
            own_file: Some(own_file),
            allocator: on_the_card(&gbm),
            gbm: Some(gbm),
            gles: Spare::Gles(Box::new(GlesScene::new(GlesRenderer::on(gl)))),
            reads,
            draws,
        }))
    }

    /// Starts what draws the screens of a GPU, and reports what that is.
    fn start_renderer(&mut self, state: &mut PoiseState, dev_id: libc::dev_t) {
        if self.gpus.get(&dev_id).is_some_and(|gpu| gpu.gbm.is_none()) {
            // The card of a test brings what draws on it.
            self.draw_from_now_on(state, dev_id, Some(Draws::Gles), None);
            return;
        }
        let mut warned = None;
        if self.renderer == RendererPreference::Auto {
            warned = crate::auto_renderer::forbidden_by_file();
            if warned.is_none() && self.vulkan_guard.is_none() {
                // Before the driver is loaded: what it does to this process, the next must know.
                let cold = self.takeover.is_none();
                match Guard::start(&safety::state_dir(), &self.seat_name, cold) {
                    Ok(guard) => self.vulkan_guard = Some(guard),
                    Err(why) => warned = Some(why),
                }
            }
        }
        let Some(gpu) = self.gpus.get(&dev_id) else {
            return;
        };
        let asked_for = self.renderer;
        let gpu = gpu.has_gpu(asked_for);
        let first = recovery::next(Event::Start {
            asked_for,
            gpu,
            warned: warned.is_some(),
        });
        let because = warned.or_else(|| {
            let asked = matches!(
                asked_for,
                RendererPreference::Software | RendererPreference::Gles
            );
            (!gpu && !asked).then(|| "no GPU here".to_string())
        });
        self.draw_from_now_on(state, dev_id, first, because);
    }

    /// Lets `draws` draw, or what stands in for it if it does not start. `because` is why it is not
    /// what was asked for. When nothing can draw, [`Self::fatal`] says why, and Poise ends.
    fn draw_from_now_on(
        &mut self,
        state: &mut PoiseState,
        dev_id: libc::dev_t,
        mut draws: Option<Draws>,
        mut because: Option<String>,
    ) {
        let Some(gpu) = self.gpus.get_mut(&dev_id) else {
            return;
        };
        while let Some(with) = draws {
            if with != Draws::Card
                && let Some(why) = &because
            {
                warn!(?with, "the card's Vulkan does not draw: {why}");
            }
            let err = match gpu.draw_with(with, self.renderer, because.as_deref()) {
                Ok(report) => {
                    state.renderer = Some(report);
                    break;
                }
                Err(err) => err,
            };
            warn!(?with, "it cannot draw: {err}");
            because = Some(match because {
                Some(before) => format!("{before}; {err}"),
                None => err,
            });
            draws = recovery::next(Event::NotStarted(with));
        }
        if draws.is_none() {
            let why = because.unwrap_or_default();
            error!("nothing can draw the screens: {why}");
            self.fatal = Some(format!("nothing can draw the screens: {why}"));
        }
        let waker = gpu.vulkan.as_ref().map(|scene| scene.renderer.waker());
        self.vulkan_waker.set(waker);
        if draws != Some(Draws::Card) {
            self.vulkan_guard = self.vulkan_guard.take().and_then(Guard::not_used);
        }
    }

    /// The card's Vulkan is not in use any more: Poise ends as it should.
    pub(super) fn vulkan_ended(&mut self) {
        if let Some(guard) = self.vulkan_guard.take() {
            guard.ended();
        }
    }

    /// Vulkan could not draw a frame: the device is lost, or out of memory. What [`recovery`] says takes
    /// over, with the buffers that the clients show now.
    pub(super) fn replace_vulkan(&mut self, state: &mut PoiseState, dev_id: libc::dev_t) {
        let Some(gpu) = self.gpus.get_mut(&dev_id) else {
            return;
        };
        let started = clock::now();
        let failed = gpu.drawing;
        let why = gpu
            .vulkan
            .take()
            .and_then(|scene| scene.failed)
            .unwrap_or_default();
        self.vulkan_waker.set(None);
        self.vulkan_failures += 1;
        let before = self.vulkan_failed_at.replace((failed, started));
        let since = before
            .filter(|(who, _)| *who == failed)
            .map(|(_, at)| started.saturating_duration_since(at));
        let next = recovery::next(Event::Failed(failed, since));
        error!(?failed, ?next, "Vulkan failed while it drew: {why}");
        // A device that comes back is what was asked for.
        let because = (next != Some(failed)).then_some(why);
        self.draw_from_now_on(state, dev_id, next, because);
        state.upload_client_buffers_again();
        let Some(gpu) = self.gpus.get_mut(&dev_id) else {
            return;
        };
        let (formats, now) = (gpu.screen_formats(), gpu.drawing);
        for presenter in gpu.outputs.values_mut() {
            presenter.renderer_changed(&gpu.card, gpu.allocator.clone(), &formats);
        }
        if now != failed && self.fatal.is_none() {
            self.offer_buffers(state, dev_id);
        }
        warn!(
            took_ms = clock::since(started).as_millis() as u64,
            ?now,
            "a new renderer draws the screens"
        );
    }

    /// Tells apps which buffers on the card they may send: those that what draws now can read.
    fn offer_buffers(&mut self, state: &mut PoiseState, dev_id: libc::dev_t) {
        let Some(gpu) = self.gpus.get(&dev_id) else {
            return;
        };
        let main_node = gpu.render_node.or(gpu.node);
        let main_dev = main_node.map_or(dev_id, |node| node.dev_id());
        let client_formats = gpu.client_formats();
        state.captures_into(main_dev, &gpu.capture_formats());
        if client_formats.iter().next().is_none() {
            state.withdraw_dmabufs();
            return;
        }

        // Collect primary-plane scanout formats across CRTCs.
        let mut scanout_formats = Vec::new();
        let planes = gpu.card.planes().filter(|p| p.kind == PlaneType::Primary);
        for fmt in planes.flat_map(|p| p.formats.iter()) {
            if client_formats.contains(fmt) && !scanout_formats.contains(fmt) {
                scanout_formats.push(*fmt);
            }
        }

        if let Err(err) = state.init_dmabuf_for_card(main_dev, &client_formats, scanout_formats) {
            warn!("failed to build dmabuf feedback ({err}); falling back to v3 dmabuf global");
            state.init_dmabuf_v3(client_formats);
        }
    }

    fn configure_primary_gpu_protocols(
        &mut self,
        state: &mut PoiseState,
        dev_id: libc::dev_t,
        own_file: Option<CardFile>,
    ) {
        self.offer_buffers(state, dev_id);

        // Enable `linux-drm-syncobj-v1` explicit sync on the primary GPU. Client timelines are
        // imported into Poise's own file, so a killed Poise leaves none on the shared one.
        if let Some(own_file) = own_file {
            let _ = state.init_drm_syncobj(own_file);
        }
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
            if let Some(other) = self.primary_gpu_id {
                self.start_renderer(state, other);
                self.offer_buffers(state, other);
            }
        }
        state.request_output_reconcile();
        self.process_output_requests(state);
        info!(?dev_id, "removed DRM GPU device");
    }
}

/// Buffers that the card's driver makes.
fn on_the_card(gbm: &GbmDevice) -> CardAllocator {
    let flags = GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT;
    CardAllocator::Gbm(GbmAllocator::new(gbm.clone(), flags))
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
