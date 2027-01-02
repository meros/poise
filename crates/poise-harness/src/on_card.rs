//! A whole Poise on a fake card ([`poise_backend::drm::stage`]), with screens, in a time that the
//! test moves. Without a card at all Poise has no screens: that is [`HeadlessCompositor`].

use std::collections::HashSet;
use std::ops::Deref;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use poise_backend::drm::stage::Stage;
use poise_backend::drm::{DrmConfig, run_on_stage};
use poise_buffer::fake::{Memory, write};
use poise_buffer::{Dmabuf, Fence, Format, FormatSet, Fourcc, Modifier};
use poise_config::PoiseConfig;
use poise_kms::fake::{FakeCard, Model, Seen};
use poise_math::{LinearRgba, YuvCoding};
use poise_render::{
    ActiveRendererKind, CaptureLook, FrameStats, PixelRect, Pixels, RecordingBackend,
    RenderBackend, RenderError, RenderGraph, Renderer, RendererMemory, RgbaFrame,
};
use rustix::event::{EventfdFlags, eventfd};

use crate::raw_client::{A, Event, RawClient, dmabuf};
use crate::{HeadlessCompositor, WaylandTestClient};

/// One refresh of the fake card's monitors, and a bit: the next one is over for sure.
pub const REFRESH: Duration = Duration::from_micros(16_700);

/// Poise with its stage.
pub struct OnCard {
    poise: HeadlessCompositor,
    pub stage: Stage,
    pub drawn: Notes,
}

impl Deref for OnCard {
    type Target = HeadlessCompositor;

    fn deref(&self) -> &HeadlessCompositor {
        &self.poise
    }
}

impl OnCard {
    /// Two screens of 1024x768 with 60 Hz, `DP-1` and `DP-2`, and nothing that moves by itself.
    #[must_use]
    pub fn start() -> Self {
        Self::start_with(
            FakeCard::new(Model::Full),
            HeadlessCompositor::plain_config(),
        )
    }

    /// # Panics
    ///
    /// Poise does not start.
    #[must_use]
    pub fn start_with(card: FakeCard, config: PoiseConfig) -> Self {
        let drawn = Notes::default();
        let notes = drawn.clone();
        let stage = Stage::new(card, Memory::default(), move || NotesOnly {
            notes: notes.clone(),
            record: RecordingBackend::with_history_limit(0),
        });
        let on = stage.clone();
        let stop = stage.clone();
        let poise = HeadlessCompositor::start_thread(
            move |place, ready| {
                let cfg = DrmConfig {
                    ipc_socket: place.ipc_socket,
                    ai_socket: Some(place.ai_socket),
                    shell: poise_shell_i3::ShellI3::factory(config, None),
                    ..DrmConfig::default()
                };
                run_on_stage(&on, place.wayland_socket, &cfg, ready)
            },
            move || stop.stop(),
            true,
        );
        let this = Self {
            poise,
            stage,
            drawn,
        };
        // The first frames are on their screens.
        this.refresh(2);
        this
    }

    /// Lets so many refreshes go by.
    pub fn refresh(&self, times: u32) {
        for _ in 0..times {
            self.stage.advance(REFRESH);
        }
    }

    /// Lets refreshes go by until `done`, which may also talk to Poise as its apps.
    ///
    /// # Panics
    ///
    /// It is not so after ten seconds of the test's time.
    #[track_caller]
    pub fn until(&self, what: &str, mut done: impl FnMut() -> bool) {
        for _ in 0..600 {
            if done() {
                return;
            }
            self.stage.advance(REFRESH);
        }
        panic!("not so after ten seconds: {what}");
    }

    /// What somebody in front of the monitor on `port` sees.
    #[must_use]
    pub fn seen(&self, port: &str) -> Option<Seen> {
        let card = self.stage.card();
        card.seen(card.screen_of(card.connector(port))?)
    }

    /// A window of a new app, drawn and on the screen.
    #[must_use]
    pub fn window(&self, name: &str) -> WaylandTestClient {
        let mut app = WaylandTestClient::connect(&self.wayland_socket);
        app.open_toplevel(name, name);
        self.until("the app is told its size", || {
            app.turn();
            app.state.last_configure_size.is_some()
        });
        app.draw(0xffcc_8844);
        self.until("its first picture is shown", || {
            app.turn();
            app.state.frames_done > 0
        });
        app
    }

    /// The app draws once more, and is asked for the next picture within `refreshes`.
    #[track_caller]
    pub fn draws_again(&self, app: &mut WaylandTestClient, refreshes: u32) {
        let before = app.state.frames_done;
        app.draw(0xff44_88cc);
        app.turn();
        for _ in 0..refreshes {
            self.stage.advance(REFRESH);
            app.turn();
            if app.state.frames_done > before {
                return;
            }
        }
        panic!("the app drew and was not asked for another picture in {refreshes} refreshes");
    }

    /// Locks the session with a new lock screen, which has a picture on `DP-1` and `DP-2`.
    #[must_use]
    pub fn lock(&self) -> Lock {
        let mut app = RawClient::connect(&self.wayland_socket);
        let manager = app.global("ext_session_lock_manager_v1");
        let lock = app.call(manager, "lock", vec![]);
        app.roundtrip();
        let screens = app.globals["wl_output"].clone();
        for (name, version) in screens {
            let screen = app.bind("wl_output", name, version);
            let surface = app.surface();
            let args = vec![A::O(surface), A::O(screen)];
            let role = app.call(lock, "get_lock_surface", args);
            let size = app.expect(role, "configure");
            app.draw(surface, size.int(1), size.int(2), 0xff10_1014);
        }
        self.until("the session is locked", || {
            app.roundtrip();
            app.count(lock, "locked") > 0
        });
        Lock { app, lock }
    }
}

/// An app that draws as Chrome does: into three buffers of the graphics card, and the next picture
/// only once it is asked for one. It counts in order: a picture was shown when the buffer of the one
/// before it is back, and no more than two may wait for that. So one buffer that never comes back
/// stops it for good, also when later ones do.
pub struct ThreeBuffers {
    app: RawClient,
    surface: u32,
    size: (u32, u32),
    buffers: Vec<u32>,
    /// Those that are not back, oldest first. The last one is the newest.
    out: Vec<u32>,
    asked: Option<u32>,
    pub drawn: u32,
    /// From now on only the rows change that nobody sees.
    pub only_unseen: bool,
}

/// So many rows at the end of its buffers are cut off.
const CUT_OFF: u32 = 8;

impl ThreeBuffers {
    /// # Panics
    ///
    /// Poise refuses the app.
    #[must_use]
    pub fn open(on: &OnCard, name: &str, size: (u32, u32)) -> Self {
        let mut app = RawClient::connect(&on.wayland_socket);
        let window = app.window(name);
        Self::on_surface(app, window.surface, size, Fourcc::Xrgb8888)
    }

    /// A black window of `whole` with a video in its middle, on a surface of its own, as players do it.
    ///
    /// # Panics
    ///
    /// Poise refuses the app.
    #[must_use]
    pub fn open_video(on: &OnCard, name: &str, whole: (u32, u32), size: (u32, u32)) -> Self {
        let mut app = RawClient::connect(&on.wayland_socket);
        let window = app.window(name);
        let video = app.surface();
        let sub = app.global("wl_subcompositor");
        let args = vec![A::O(video), A::O(window.surface)];
        let role = app.call(sub, "get_subsurface", args);
        let at = [(whole.0 - size.0) / 2, (whole.1 - size.1) / 2];
        app.call(role, "set_position", at.map(|n| A::I(n as i32)).into());
        app.call(role, "set_desync", vec![]);
        app.draw(window.surface, whole.0 as i32, whole.1 as i32, 0xff00_0000);
        Self::on_surface(app, video, size, Fourcc::Nv12)
    }

    fn on_surface(mut app: RawClient, surface: u32, size: (u32, u32), code: Fourcc) -> Self {
        let modifier = Modifier::Linear;
        let format = Format { code, modifier };
        let whole = (size.0, size.1 + CUT_OFF);
        let buffers = (0..3).map(|_| {
            let buffer = poise_buffer::fake::buffer(whole, format).expect("a buffer in memory");
            dmabuf(&mut app, &buffer)
        });
        let buffers = buffers.collect();
        let viewporter = app.global("wp_viewporter");
        let view = app.call(viewporter, "get_viewport", vec![A::O(surface)]);
        let (w, h) = (size.0 as i32, size.1 as i32);
        let source = [0, 0, w * 256, h * 256];
        app.call(view, "set_source", source.map(A::I).into());
        app.call(view, "set_destination", vec![A::I(w), A::I(h)]);
        Self {
            surface,
            app,
            size,
            buffers,
            out: Vec::new(),
            asked: None,
            drawn: 0,
            only_unseen: false,
        }
    }

    /// Draws the next picture if it may.
    pub fn turn(&mut self) {
        self.app.roundtrip();
        while self.out.len() > 1 && self.app.count(self.out[0], "release") > 0 {
            self.out.remove(0);
        }
        let asked = (self.asked).is_none_or(|asked| self.app.count(asked, "done") > 0);
        let free = self.buffers.iter().find(|b| !self.out.contains(b));
        let Some(buffer) = free.copied().filter(|_| asked) else {
            return;
        };
        let back = |e: &Event| e.object == buffer && e.name == "release";
        self.app.events.retain(|e| !back(e));
        self.out.push(buffer);
        let (w, h) = self.size;
        let (top, rows) = if self.only_unseen {
            (h, CUT_OFF)
        } else {
            (0, h)
        };
        let changed = [0, top, w, rows].map(|n| A::I(n as i32));
        let attach = vec![A::O(buffer), A::I(0), A::I(0)];
        self.app.call(self.surface, "attach", attach);
        self.app.call(self.surface, "damage_buffer", changed.into());
        self.asked = Some(self.app.call(self.surface, "frame", vec![]));
        self.app.call(self.surface, "commit", vec![]);
        self.app.roundtrip();
        self.drawn += 1;
    }

    /// How many pictures it draws in so many refreshes.
    pub fn draws_in(&mut self, on: &OnCard, refreshes: u32) -> u32 {
        let before = self.drawn;
        for _ in 0..refreshes {
            self.turn();
            on.refresh(1);
        }
        self.drawn - before
    }
}

/// A lock screen that holds.
pub struct Lock {
    app: RawClient,
    lock: u32,
}

impl Lock {
    pub fn unlock(mut self) {
        self.app.call(self.lock, "unlock_and_destroy", vec![]);
        self.app.roundtrip();
    }
}

/// What the renderer was asked to do.
#[derive(Debug, Clone, Default)]
pub struct Notes(Arc<Mutex<Noted>>);

#[derive(Debug, Clone, Default)]
pub struct Noted {
    /// Frames for screens.
    pub frames: u32,
    /// How often a frame had a window without its picture.
    pub without_picture: u32,
    /// How often it gave up all memory that the next frame can make again.
    pub released: u32,
    /// The pictures of apps that it has.
    pub pictures: HashSet<u64>,
    /// Those in the last frame.
    pub last: Vec<u64>,
}

impl Notes {
    fn inner(&self) -> MutexGuard<'_, Noted> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[must_use]
    pub fn now(&self) -> Noted {
        self.inner().clone()
    }
}

/// Draws nothing, but writes the number of the frame into its buffer.
struct NotesOnly {
    notes: Notes,
    record: RecordingBackend,
}

impl NotesOnly {
    fn formats(codes: &[Fourcc]) -> FormatSet {
        // Those of the fake card: any bytes do, since nothing is drawn.
        let layouts = [Modifier::I915_y_tiled_gen12_rc_ccs, Modifier::Linear];
        let of = |&code| layouts.map(move |modifier| Format { code, modifier });
        codes.iter().flat_map(of).collect()
    }

    fn record(&mut self, graph: &RenderGraph) -> Result<FrameStats, RenderError> {
        let mut stats = self.record.execute(graph)?;
        let mut shown = Vec::new();
        graph.collect_buffer_ids(&mut shown);
        let mut notes = self.notes.inner();
        stats.missing_textures = shown
            .iter()
            .filter(|id| !notes.pictures.contains(id))
            .count();
        notes.without_picture += u32::from(stats.missing_textures > 0);
        notes.last = shown;
        Ok(stats)
    }

    fn blank(graph: &RenderGraph) -> Result<RgbaFrame, RenderError> {
        let (w, h) = (graph.output_rect.w as u32, graph.output_rect.h as u32);
        RgbaFrame::from_rgba(w, h, vec![0; (w * h * 4) as usize])
            .map_err(|err| RenderError::Backend(err.to_string()))
    }
}

const RGB: [Fourcc; 6] = [
    Fourcc::Xrgb8888,
    Fourcc::Argb8888,
    Fourcc::Xrgb2101010,
    Fourcc::Argb2101010,
    Fourcc::Xbgr2101010,
    Fourcc::Abgr2101010,
];

impl Renderer for NotesOnly {
    fn kind(&self) -> ActiveRendererKind {
        ActiveRendererKind::Recording
    }

    fn device_name(&self) -> &str {
        "notes of a test"
    }

    fn render_node(&self) -> Option<u64> {
        None
    }

    fn dmabuf_formats(&self) -> FormatSet {
        Self::formats(&[&RGB[..], &[Fourcc::Nv12, Fourcc::P010]].concat())
    }

    fn dmabuf_render_formats(&self) -> FormatSet {
        Self::formats(&RGB)
    }

    fn import(&mut self, id: u64, _: &Dmabuf, _: YuvCoding, _: bool) -> Result<(), RenderError> {
        self.notes.inner().pictures.insert(id);
        Ok(())
    }

    fn upload(
        &mut self,
        id: u64,
        _: &Pixels<'_>,
        _: &[PixelRect],
        _: bool,
    ) -> Result<(), RenderError> {
        self.notes.inner().pictures.insert(id);
        Ok(())
    }

    fn take_over(&mut self, _: u64) -> Result<bool, RenderError> {
        Ok(true)
    }

    fn retain(&mut self, keep: &dyn Fn(u64) -> bool) {
        self.notes.inner().pictures.retain(|id| keep(*id));
    }

    fn picture_count(&self) -> usize {
        self.notes.inner().pictures.len()
    }

    fn set_wallpaper(&mut self, _: Option<&Pixels<'_>>) -> Result<(), RenderError> {
        Ok(())
    }

    fn set_cursor(&mut self, _: Option<&Pixels<'_>>) -> Result<(), RenderError> {
        Ok(())
    }

    fn draw(
        &mut self,
        graph: &RenderGraph,
        buffer: &Dmabuf,
        _: u8,
        _: LinearRgba,
    ) -> Result<(FrameStats, Option<Fence>), RenderError> {
        let stats = self.record(graph)?;
        let number = {
            let mut notes = self.notes.inner();
            notes.frames += 1;
            notes.frames
        };
        write(buffer, 0, &number.to_ne_bytes())
            .map_err(|err| RenderError::Backend(err.to_string()))?;
        // It is done at once, but Poise asks first, as with a real one.
        let done = eventfd(1, EventfdFlags::CLOEXEC)
            .map_err(|err| RenderError::Backend(err.to_string()))?;
        Ok((stats, Some(Fence::from(done))))
    }

    fn draw_pixels(&mut self, graph: &RenderGraph) -> Result<(FrameStats, RgbaFrame), RenderError> {
        Ok((self.record(graph)?, Self::blank(graph)?))
    }

    fn draw_unread(&mut self, graph: &RenderGraph) -> Result<FrameStats, RenderError> {
        self.record(graph)
    }

    fn capture(
        &mut self,
        graph: &RenderGraph,
        _: CaptureLook,
    ) -> Result<(FrameStats, RgbaFrame), RenderError> {
        self.draw_pixels(graph)
    }

    fn capture_into(
        &mut self,
        graph: &RenderGraph,
        _: CaptureLook,
        _: &Dmabuf,
    ) -> Result<Option<Fence>, RenderError> {
        self.record(graph).map(|_| None)
    }

    fn release_uploads(&mut self) -> Result<(), RenderError> {
        Ok(())
    }

    fn release_rebuildable(&mut self) -> Result<(), RenderError> {
        self.notes.inner().released += 1;
        Ok(())
    }

    fn trim(&mut self, _: Duration) -> Result<(), RenderError> {
        Ok(())
    }

    fn memory(&self) -> RendererMemory {
        RendererMemory::default()
    }

    fn is_lost(&self) -> bool {
        false
    }
}
