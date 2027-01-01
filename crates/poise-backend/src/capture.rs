//! Pictures of screens and windows for apps (`grim`, OBS, a portal): what is in each, and when there
//! is a new one. `poise-wayland` speaks with the apps.
//!
//! An app hands over a buffer and waits. Every backend's render loop then calls
//! [`service_captures`] with its renderer, GLES or Vulkan, which draws the pictures that are due
//! through the regular `RenderGraph`:
//!
//! * Shared memory: drawn elsewhere, read back, and converted into the app's format.
//! * A DMA-BUF: drawn into it directly, without a copy for PipeWire.
//!
//! A window is captured from its own surfaces, not from the screen: on a hidden workspace or
//! under other windows it gives the same picture, a new one is due when the window itself draws
//! (a pin on top of it does not count), and while an app waits for one, or takes one after the
//! other, the window gets its frame callbacks also out of sight.
//!
//! While the session is locked (`ext-session-lock-v1`) every picture is black, and a window that an
//! app has a picture of already gives none until the unlock: neither desktop content nor lock
//! surfaces leave the compositor.
//!
//! What of private windows an app gets is decided in [`crate::privacy`].

mod draw;
mod size;

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

use calloop::generic::Generic;
use calloop::{Interest, Mode as CalloopMode, PostAction};
use poise_buffer::{FormatSet, Fourcc};
use poise_math::{Point, Rect};
use poise_render::gles::ImportedTexture;
use poise_types::WindowId;
use poise_wayland::{
    CaptureEvent, CaptureFormats, CaptureId, CaptureSource, PictureDone, PictureFailure, PictureId,
    PictureWhen,
};
use smithay::reexports::wayland_server::Client;
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use tracing::{debug, warn};

use crate::desktop_compat::monotonic_now;
use crate::renderer::CaptureRenderer;
use crate::state::PoiseState;
use draw::{DMABUF_FOURCCS, compile_capture, render_into_buffer, validate_buffer};
use size::{
    CaptureGeometry, damage_hits, damage_to_buffer, push_damage, source_geometry, window_content,
};

/// Cursor box used to damage captures that paint the pointer when it moves.
const CURSOR_DAMAGE_SIZE: f32 = 64.0;

/// Something that an app takes pictures of.
struct Capture {
    client: Client,
    source: CaptureSource,
    /// Only this part of the screen, in the space of all screens.
    region: Option<Rect>,
    paint_cursor: bool,
    /// What the app was told.
    size: (u32, u32),
    /// Of a session, which takes one picture after the other.
    follows: Option<Follows>,
}

/// What a session has shown its app.
struct Follows {
    /// What changed on the screen since its last picture.
    damage: Vec<Rect>,
    /// The [`window_content`] the app has a picture of; `None` before the first one, and after a
    /// black one.
    given: Option<u64>,
    /// The next picture is a whole one (the first, or after a resize).
    needs_full: bool,
}

impl Follows {
    fn new() -> Self {
        Self {
            damage: Vec::new(),
            given: None,
            needs_full: true,
        }
    }

    /// Whether the app gets a new picture now. `content` is what a captured window shows.
    fn is_due(
        &self,
        source: CaptureSource,
        geo: &CaptureGeometry,
        content: Option<u64>,
        locked: bool,
    ) -> bool {
        match source {
            // Under a lock only an app without a picture gets one, and it is black.
            CaptureSource::Window(_) if locked => self.needs_full,
            CaptureSource::Window(_) => {
                content.is_some() && (self.needs_full || self.given != content)
            }
            CaptureSource::Screen(_) => self.needs_full || damage_hits(geo, &self.damage),
        }
    }

    /// The app gets a picture of `content` now. Returns what changed since the last one; nothing
    /// is everything.
    fn give(&mut self, content: Option<u64>) -> Vec<Rect> {
        let damage = std::mem::take(&mut self.damage);
        self.given = content;
        if std::mem::take(&mut self.needs_full) {
            return Vec::new();
        }
        damage
    }
}

/// A picture that an app waits for.
struct Waiting {
    picture: PictureId,
    capture: CaptureId,
    buffer: WlBuffer,
    /// It asked for the next change of the screen, as only a recorder does. A session has that in
    /// [`Follows`].
    is_stream: bool,
    /// For a stream: what has changed since the app's last picture.
    damage: Vec<Rect>,
}

/// What has changed since an app got its last picture outside of a session. Nothing else tells a
/// recorder's next `copy_with_damage` what it has missed while it handled that picture.
struct SincePicture {
    client: Client,
    source: CaptureSource,
    region: Option<Rect>,
    paint_cursor: bool,
    damage: Vec<Rect>,
    /// [`DamageTracker::additions`](poise_scene::DamageTracker::additions) at the picture: what
    /// the scene had until then is in it, and may be counted once more.
    seen: u64,
}

impl SincePicture {
    fn is_of(&self, c: &Capture) -> bool {
        self.client.id() == c.client.id()
            && self.source == c.source
            && self.region == c.region
            && self.paint_cursor == c.paint_cursor
    }
}

/// The captures of all apps, and the pictures they wait for.
#[derive(Default)]
pub struct Captures {
    open: BTreeMap<CaptureId, Capture>,
    waiting: Vec<Waiting>,
    since_picture: Vec<SincePicture>,
    last_cursor: Option<Point>,
}

impl Captures {
    /// Of a stream: from now on count what changes for its app, which has missed `damage` so far.
    fn count_since(&mut self, capture: CaptureId, damage: Vec<Rect>, seen: u64) {
        let Some(c) = self.open.get(&capture) else {
            return;
        };
        if c.follows.is_some() {
            return;
        }
        self.since_picture.retain(|s| !s.is_of(c));
        self.since_picture.push(SincePicture {
            client: c.client.clone(),
            source: c.source,
            region: c.region,
            paint_cursor: c.paint_cursor,
            damage,
            seen,
        });
    }

    /// The windows that an app waits for a new picture of.
    pub(crate) fn awaited_windows(&self) -> impl Iterator<Item = WindowId> + '_ {
        let captures = self
            .waiting
            .iter()
            .filter_map(|w| self.open.get(&w.capture));
        captures.filter_map(|c| c.window())
    }

    /// How many pictures wait for the render loop.
    #[must_use]
    pub fn waiting_count(&self) -> usize {
        self.waiting.len()
    }

    fn take_waiting(&mut self, of: impl Fn(&Waiting) -> bool) -> Vec<Waiting> {
        let all = std::mem::take(&mut self.waiting);
        let (taken, kept) = all.into_iter().partition(of);
        self.waiting = kept;
        taken
    }
}

impl Capture {
    fn window(&self) -> Option<WindowId> {
        match self.source {
            CaptureSource::Window(window) => Some(window),
            CaptureSource::Screen(_) => None,
        }
    }

    /// How large a picture is now. `None`: there is none for this app.
    fn geometry(&self, state: &PoiseState) -> Option<CaptureGeometry> {
        let may = (self.window()).is_none_or(|w| state.may_picture(Some(&self.client), w));
        may.then(|| source_geometry(state, self.source, self.region))?
    }
}

/// Which texture cache the capture render reads client buffers from.
pub enum CaptureTextures<'a> {
    /// `PoiseState::gles_textures` (nested, offscreen GLES, DRM/KMS).
    State,
    /// A backend-owned cache (headless llvmpipe renderer).
    External(&'a HashMap<u64, ImportedTexture>),
}

// ── What the apps do ────────────────────────────────────────────────────────

impl PoiseState {
    /// Apps may hand over buffers of `device` for their pictures, in the formats that the renderer can
    /// draw into.
    pub(crate) fn captures_into(&mut self, device: libc::dev_t, render_formats: &FormatSet) {
        let mut by_code: HashMap<Fourcc, Vec<u64>> = HashMap::new();
        for fmt in render_formats.iter() {
            let modifiers = by_code.entry(fmt.code).or_default();
            modifiers.push(u64::from(fmt.modifier));
        }
        let known = DMABUF_FOURCCS.iter();
        let formats: Vec<(u32, Vec<u64>)> = known
            .filter_map(|code| Some((*code as u32, by_code.remove(code)?)))
            .collect();
        if formats.is_empty() {
            debug!("renderer cannot render into any capture dmabuf format; shm capture only");
        }
        let formats = (!formats.is_empty()).then_some(CaptureFormats { device, formats });
        self.clients.set_capture_formats(formats);
    }

    pub(crate) fn capture_event(&mut self, event: CaptureEvent) {
        match event {
            CaptureEvent::Started {
                capture,
                client,
                source,
                part,
                pointer,
                follows,
            } => {
                let region = match source {
                    CaptureSource::Screen(id) => part
                        .zip(self.output_rect_for(id))
                        .map(|(p, at)| Rect::new(at.x + p.x, at.y + p.y, p.w, p.h)),
                    CaptureSource::Window(_) => None,
                };
                let mut new = Capture {
                    client,
                    source,
                    region,
                    paint_cursor: pointer,
                    size: (0, 0),
                    follows: follows.then(Follows::new),
                };
                let Some(geo) = new.geometry(self) else {
                    self.clients.end_capture(capture);
                    return;
                };
                new.size = geo.size;
                self.captures.open.insert(capture, new);
                self.clients.set_capture_size(capture, geo.size);
            }
            CaptureEvent::PictureAsked {
                capture,
                picture,
                buffer,
                when,
            } => self.picture_asked(capture, picture, buffer, when),
            CaptureEvent::PictureGivenUp { picture } => {
                let gone = self.captures.take_waiting(|w| w.picture == picture);
                self.pictures_given_up(&gone);
            }
            CaptureEvent::Ended { capture } => {
                let gone = self.captures.take_waiting(|w| w.capture == capture);
                self.pictures_given_up(&gone);
                for w in gone {
                    self.clients
                        .picture_failed(w.picture, PictureFailure::Ended);
                    // What the app has not seen counts for its next picture.
                    if w.is_stream {
                        self.captures.count_since(capture, w.damage, 0);
                    }
                }
                self.captures.open.remove(&capture);
            }
        }
    }

    fn picture_asked(
        &mut self,
        capture: CaptureId,
        picture: PictureId,
        buffer: WlBuffer,
        when: PictureWhen,
    ) {
        let Some(c) = self.captures.open.get(&capture) else {
            self.clients.picture_failed(picture, PictureFailure::Ended);
            return;
        };
        if validate_buffer(&buffer, c.size).is_none() {
            let why = PictureFailure::WrongBuffer;
            self.clients.picture_failed(picture, why);
            return;
        }
        let window = c.window();
        let is_stream = when == PictureWhen::Changed && c.follows.is_none();
        let since = &mut self.captures.since_picture;
        let missed = (since.iter().position(|s| is_stream && s.is_of(c)))
            .map_or_else(Vec::new, |i| since.swap_remove(i).damage);
        self.captures.waiting.push(Waiting {
            picture,
            capture,
            buffer,
            is_stream,
            damage: missed,
        });
        if let Some(window) = window {
            // Out of sight it may wait for a callback that nothing answered so far.
            self.frame_callbacks_waiting = true;
            self.window_in_use(window);
        }
    }

    /// A window that nobody waits for any more may soon be told so.
    fn pictures_given_up(&mut self, gone: &[Waiting]) {
        for w in gone {
            let capture = self.captures.open.get(&w.capture);
            if let Some(window) = capture.and_then(Capture::window) {
                self.window_in_use(window);
            }
        }
    }
}

// ── When there is a picture (called from backend render loops) ─────────────

pub(crate) fn record_damage(state: &mut PoiseState) {
    let mut rects = Vec::new();
    if state.scene.damage.is_dirty() {
        for managed in state.outputs.values() {
            if let Some(out) = state.output_rect_for(managed.info.id) {
                rects.extend(state.scene.damage.clipped(out));
            }
        }
    }
    let pos = state.pointer_pos;
    let cursor_box = |p: Point| {
        Rect::new(
            p.x - CURSOR_DAMAGE_SIZE * 0.5,
            p.y - CURSOR_DAMAGE_SIZE * 0.5,
            CURSOR_DAMAGE_SIZE * 1.5,
            CURSOR_DAMAGE_SIZE * 1.5,
        )
    };
    let mut cursor_rects = Vec::new();
    match state.captures.last_cursor {
        Some(last) if last != pos => {
            cursor_rects.push(cursor_box(last));
            cursor_rects.push(cursor_box(pos));
        }
        _ if state.cursor_dirty => cursor_rects.push(cursor_box(pos)),
        _ => {}
    }
    state.captures.last_cursor = Some(pos);
    if rects.is_empty() && cursor_rects.is_empty() {
        return;
    }

    let captures = &mut state.captures;
    for waiting in captures.waiting.iter_mut().filter(|w| w.is_stream) {
        push_damage(&mut waiting.damage, &rects);
        if captures
            .open
            .get(&waiting.capture)
            .is_some_and(|c| c.paint_cursor)
        {
            push_damage(&mut waiting.damage, &cursor_rects);
        }
    }
    let additions = state.scene.damage.additions();
    for since in &mut captures.since_picture {
        if additions != since.seen {
            push_damage(&mut since.damage, &rects);
        }
        if since.paint_cursor {
            push_damage(&mut since.damage, &cursor_rects);
        }
    }
    for capture in captures.open.values_mut() {
        if let (CaptureSource::Screen(_), Some(follows)) = (capture.source, &mut capture.follows) {
            push_damage(&mut follows.damage, &rects);
            if capture.paint_cursor {
                push_damage(&mut follows.damage, &cursor_rects);
            }
        }
    }
}

/// Forget what apps that are gone have not seen.
fn forget_clients(state: &mut PoiseState) {
    let display = state.display_handle.backend_handle();
    let since = &mut state.captures.since_picture;
    since.retain(|s| display.get_client_data(s.client.id()).is_ok());
}

/// End the sessions whose source is gone, and tell the others when their size changed.
fn refresh_sessions(state: &mut PoiseState) {
    let sessions = state.captures.open.iter();
    let different: Vec<_> = sessions
        .filter(|(_, c)| c.follows.is_some())
        .map(|(id, c)| (*id, c.size, c.geometry(state).map(|geo| geo.size)))
        .filter(|(_, was, is)| *is != Some(*was))
        .collect();
    for (id, _, size) in different {
        let Some(size) = size else {
            state.clients.end_capture(id);
            for w in state.captures.take_waiting(|w| w.capture == id) {
                let why = PictureFailure::Ended;
                state.clients.picture_failed(w.picture, why);
            }
            state.captures.open.remove(&id);
            continue;
        };
        if let Some(c) = state.captures.open.get_mut(&id) {
            c.size = size;
            if let Some(follows) = &mut c.follows {
                follows.needs_full = true;
            }
        }
        state.clients.set_capture_size(id, size);
    }
}

/// Give the apps every picture that is due, drawn with `renderer`.
pub fn service_captures(state: &mut PoiseState, renderer: &mut impl CaptureRenderer) {
    record_damage(state);
    refresh_sessions(state);
    if state.captures.waiting.is_empty() {
        return;
    }
    forget_clients(state);
    for waiting in std::mem::take(&mut state.captures.waiting) {
        if let Some(waiting) = give_picture(state, renderer, waiting) {
            state.captures.waiting.push(waiting);
        }
    }
}

/// Give the picture, or return it when it is not due yet.
fn give_picture(
    state: &mut PoiseState,
    renderer: &mut impl CaptureRenderer,
    waiting: Waiting,
) -> Option<Waiting> {
    let Waiting {
        picture, capture, ..
    } = waiting;
    let c = state.captures.open.get(&capture)?;
    let Some(geo) = c.geometry(state) else {
        state.clients.picture_failed(picture, PictureFailure::Ended);
        return None;
    };
    let locked = state.is_session_locked();
    let content = c.window().and_then(|w| window_content(state, w));
    let due = match &c.follows {
        Some(follows) => follows.is_due(c.source, &geo, content, locked),
        None => !waiting.is_stream || damage_hits(&geo, &waiting.damage),
    };
    if !due {
        return Some(waiting);
    }
    let Some(kind) = validate_buffer(&waiting.buffer, geo.size) else {
        state
            .clients
            .picture_failed(picture, PictureFailure::OldSize);
        return None;
    };
    let (client, source, paint_cursor) = (c.client.clone(), c.source, c.paint_cursor);
    let window = c.window();

    let c = state.captures.open.get_mut(&capture)?;
    let damage = match &mut c.follows {
        Some(follows) => follows.give(content.filter(|_| !locked)),
        None => waiting.damage,
    };
    let without = state.screen_privacy(Some(&client), source, waiting.is_stream);
    let compiled = compile_capture(state, source, &geo, paint_cursor, without);
    if !locked {
        state.gave_picture(Some(&client), source, without);
    }
    if let Some(window) = window {
        state.window_in_use(window);
    }
    renderer.import_dmabufs(state, &compiled.graph);
    let sampled = crate::nested::collect_graph_buffers(&compiled.graph, state);
    let drawn = match render_into_buffer(state, renderer, &compiled, &geo, &waiting.buffer, &kind) {
        Ok(drawn) => drawn,
        Err(err) => {
            warn!("screen capture failed: {err}");
            // Nothing was given: the next try is not to wait for the window to draw.
            let c = state.captures.open.get_mut(&capture);
            if let Some(follows) = c.and_then(|c| c.follows.as_mut()) {
                follows.needs_full = true;
            }
            state
                .clients
                .picture_failed(picture, PictureFailure::Unknown);
            return None;
        }
    };
    let seen = state.scene.damage.additions();
    state.captures.count_since(capture, Vec::new(), seen);
    if let Some(window) = window.filter(|_| !locked) {
        state.gave_new_picture(window);
    }
    let changed = damage_to_buffer(&geo, &damage);
    let Some(done) = drawn.filter(|done| !done.is_signaled()) else {
        tell_ready(state, picture, changed);
        return None;
    };
    // The card still draws. Until then it needs the buffers that it draws from and into.
    let until = Rc::new(RefCell::new(Some((changed, sampled, waiting.buffer))));
    let then = Rc::clone(&until);
    let inserted = state.loop_handle.insert_source(
        Generic::new(done, Interest::READ, CalloopMode::OneShot),
        move |_, _, state| {
            if let Some((changed, ..)) = then.borrow_mut().take() {
                tell_ready(state, picture, changed);
            }
            Ok(PostAction::Remove)
        },
    );
    if let Err(err) = inserted {
        warn!("failed to watch dmabuf capture fence ({err}); falling back to wait");
        let _ = err.inserted.get_ref().wait();
        if let Some((changed, ..)) = until.borrow_mut().take() {
            tell_ready(state, picture, changed);
        }
    }
    None
}

fn tell_ready(state: &mut PoiseState, picture: PictureId, changed: Vec<(i32, i32, i32, i32)>) {
    let at = monotonic_now();
    let done = PictureDone { changed, at };
    state.clients.picture_ready(picture, &done);
}

/// Nobody gets a picture (backends without a renderer).
pub fn fail_all_captures(state: &mut PoiseState) {
    record_damage(state);
    refresh_sessions(state);
    for w in std::mem::take(&mut state.captures.waiting) {
        let why = PictureFailure::Unknown;
        state.clients.picture_failed(w.picture, why);
    }
}

#[cfg(test)]
mod tests {
    use poise_types::OutputId;

    use super::*;

    const SCREEN: CaptureSource = CaptureSource::Screen(OutputId(1));
    const WINDOW: CaptureSource = CaptureSource::Window(WindowId(1));

    fn geo() -> CaptureGeometry {
        CaptureGeometry {
            logical: Rect::new(0.0, 0.0, 100.0, 100.0),
            size: (100, 100),
            scale: 1.0,
        }
    }

    #[test]
    fn a_session_of_a_screen_waits_for_a_change_on_it() {
        let mut session = Follows::new();
        assert!(session.is_due(SCREEN, &geo(), None, false), "the first");
        assert!(session.give(None).is_empty(), "all of it is new");
        assert!(!session.is_due(SCREEN, &geo(), None, false));
        session.damage.push(Rect::new(200.0, 0.0, 10.0, 10.0));
        assert!(!session.is_due(SCREEN, &geo(), None, false), "elsewhere");
        let on_it = Rect::new(50.0, 0.0, 10.0, 10.0);
        session.damage.push(on_it);
        assert!(session.is_due(SCREEN, &geo(), None, false));
        assert!(session.give(None).contains(&on_it));
        assert!(!session.is_due(SCREEN, &geo(), None, false), "it has that");
    }

    #[test]
    fn a_session_of_a_window_waits_until_it_draws() {
        let mut session = Follows::new();
        assert!(!session.is_due(WINDOW, &geo(), None, false), "not drawn");
        assert!(session.is_due(WINDOW, &geo(), Some(1), false));
        session.give(Some(1));
        assert!(!session.is_due(WINDOW, &geo(), Some(1), false));
        assert!(session.is_due(WINDOW, &geo(), Some(2), false));
    }

    #[test]
    fn a_lock_gives_one_black_picture_to_who_has_none() {
        let mut had_one = Follows::new();
        had_one.give(Some(1));
        assert!(!had_one.is_due(WINDOW, &geo(), Some(2), true));

        let mut has_none = Follows::new();
        assert!(has_none.is_due(WINDOW, &geo(), None, true));
        has_none.give(None); // The black one.
        assert!(!has_none.is_due(WINDOW, &geo(), Some(1), true));
        assert!(has_none.is_due(WINDOW, &geo(), Some(1), false), "unlocked");
    }
}
