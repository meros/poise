//! Screen capture protocols: `zwlr_screencopy_manager_v1` (v3), `ext-image-capture-source-v1`
//! (output + foreign-toplevel sources) and `ext-image-copy-capture-v1`.
//!
//! Clients (`grim`, `xdg-desktop-portal-wlr`, OBS) attach a `wl_shm` or DMA-BUF `wl_buffer` and
//! ask for a copy. Dispatch only validates and queues the copy; every backend's render loop
//! then calls [`service_captures`] with its renderer, GLES or Vulkan, which renders the queued
//! copies through the regular `RenderGraph` pipeline:
//!
//! * SHM buffers: render into an offscreen texture, read back, convert into the client's format.
//! * DMA-BUF buffers: bind the client's buffer as the render target (zero-copy for PipeWire).
//!
//! A window is captured from its own surfaces, not from the screen: on a hidden workspace or
//! under other windows it gives the same picture, a new one is due when the window itself draws
//! (a pin on top of it does not count), and while a client waits for one, or takes one after the
//! other, the window gets its frame callbacks also out of sight.
//!
//! While the session is locked (`ext-session-lock-v1`) every capture yields an opaque black
//! frame, and a window that a client has a picture of already gives none until the unlock: neither
//! desktop content nor lock surfaces leave the compositor.
//!
//! What of private windows a client gets is decided in [`crate::privacy`].

mod ext;
mod wlr;

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use calloop::generic::Generic;
use calloop::{Interest, Mode as CalloopMode, PostAction};
use poise_buffer::{Fence, FormatSet, Fourcc};
use poise_math::{LinearRgba, Mat4, Point, Rect};
use poise_render::gles::{DEFAULT_CLEAR_LINEAR, ImportedTexture};
use poise_render::{KmsCapabilities, RenderGraph};
use poise_scene::{SceneNodeId, SceneNodeKind, SceneOverride};
use poise_types::{OutputId, Privacy, WindowId};
use smithay::reexports::wayland_protocols::ext::image_copy_capture::v1::server::{
    ext_image_copy_capture_frame_v1::{self as ext_frame, ExtImageCopyCaptureFrameV1},
    ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1,
    ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1,
};
use smithay::reexports::wayland_protocols_wlr::screencopy::v1::server::{
    zwlr_screencopy_frame_v1::{self as wlr_frame, ZwlrScreencopyFrameV1},
    zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
};
use smithay::reexports::wayland_server::backend::{ClientId, GlobalId};
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::protocol::{wl_output, wl_shm};
use smithay::reexports::wayland_server::{Client, DisplayHandle, Resource};
use smithay::wayland::dmabuf::get_dmabuf;
use smithay::wayland::shm::{with_buffer_contents, with_buffer_contents_mut};
use tracing::{debug, warn};

use smithay::reexports::wayland_protocols::ext::image_capture_source::v1::server::{
    ext_foreign_toplevel_image_capture_source_manager_v1::ExtForeignToplevelImageCaptureSourceManagerV1,
    ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1,
};

use crate::renderer::{CaptureRenderer, Shot, ShotTarget};
use crate::state::PoiseState;
use ext::send_ext_constraints;
use wlr::WLR_SCREENCOPY_VERSION;

pub use ext::{CaptureSourceData, CursorSessionData, ExtFrameData, ExtSessionData};
pub use wlr::WlrFrameData;

/// Cursor box used to damage captures that paint the pointer when it moves.
const CURSOR_DAMAGE_SIZE: f32 = 64.0;
/// Accumulated damage lists are collapsed into one bounding box past this length.
const MAX_DAMAGE_RECTS: usize = 32;

/// SHM formats Poise can write captures into (all 32-bit, converted on the CPU).
const SHM_FORMATS: [wl_shm::Format; 4] = [
    wl_shm::Format::Xrgb8888,
    wl_shm::Format::Argb8888,
    wl_shm::Format::Xbgr8888,
    wl_shm::Format::Abgr8888,
];
const DMABUF_FOURCCS: [Fourcc; 4] = [
    Fourcc::Xrgb8888,
    Fourcc::Argb8888,
    Fourcc::Xbgr8888,
    Fourcc::Abgr8888,
];

/// What a capture shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureSource {
    Output(OutputId),
    Toplevel(WindowId),
}

/// DMA-BUF capture target support advertised to clients (render node + renderable formats).
#[derive(Debug, Clone)]
pub struct CaptureDmabufInfo {
    pub device: libc::dev_t,
    pub formats: Vec<(Fourcc, Vec<u64>)>,
}

/// Size and placement of one capture in global logical compositor space (of a window: in its own,
/// from (0, 0)).
#[derive(Debug, Clone, Copy, PartialEq)]
struct CaptureGeometry {
    logical: Rect,
    size: (u32, u32),
    scale: f32,
}

enum PendingTarget {
    Wlr {
        frame: ZwlrScreencopyFrameV1,
        with_damage: bool,
    },
    Ext {
        frame: ExtImageCopyCaptureFrameV1,
        session: ExtImageCopyCaptureSessionV1,
    },
}

struct PendingCapture {
    target: PendingTarget,
    source: CaptureSource,
    /// Explicit global logical region (`capture_output_region`).
    region: Option<Rect>,
    paint_cursor: bool,
    buffer: WlBuffer,
    /// What has changed since the client's last picture (wlr only; ext keeps it on the session).
    damage: Vec<Rect>,
}

/// What has changed since a client got its last picture through `zwlr_screencopy_manager_v1`. The
/// protocol has no session, so nothing else tells a recorder's next `copy_with_damage` what it has
/// missed while it handled that picture.
struct SincePicture {
    client: ClientId,
    source: CaptureSource,
    region: Option<Rect>,
    paint_cursor: bool,
    damage: Vec<Rect>,
    /// [`DamageTracker::additions`](poise_scene::DamageTracker::additions) at the picture: what
    /// the scene had until then is in it, and may be counted once more.
    seen: u64,
}

impl SincePicture {
    fn is_of(&self, client: &ClientId, p: &PendingCapture) -> bool {
        self.client == *client
            && self.source == p.source
            && self.region == p.region
            && self.paint_cursor == p.paint_cursor
    }
}

impl PendingCapture {
    fn alive(&self) -> bool {
        match &self.target {
            PendingTarget::Wlr { frame, .. } => frame.is_alive(),
            PendingTarget::Ext { frame, .. } => frame.is_alive(),
        }
    }

    fn client(&self) -> Option<Client> {
        match &self.target {
            PendingTarget::Wlr { frame, .. } => frame.client(),
            PendingTarget::Ext { frame, .. } => frame.client(),
        }
    }

    /// It asked for the next change of the screen, as only a recorder does.
    fn is_stream(&self) -> bool {
        matches!(
            self.target,
            PendingTarget::Wlr {
                with_damage: true,
                ..
            }
        )
    }
}

/// Globals and queued copies for all capture protocols.
///
/// All four globals are hidden from `wp_security_context_v1` (Flatpak) clients. Those capture the
/// screen through xdg-desktop-portal, whose `wlr` backend is an ordinary host client.
pub struct ScreencopyState {
    _globals: Vec<GlobalId>,
    pending: Vec<PendingCapture>,
    since_picture: Vec<SincePicture>,
    sessions: Vec<ExtImageCopyCaptureSessionV1>,
    dmabuf: Option<CaptureDmabufInfo>,
    last_cursor: Option<Point>,
}

impl ScreencopyState {
    pub fn new(display: &DisplayHandle) -> Self {
        let globals = vec![
            display.create_global::<PoiseState, ZwlrScreencopyManagerV1, _>(
                WLR_SCREENCOPY_VERSION,
                (),
            ),
            display.create_global::<PoiseState, ExtOutputImageCaptureSourceManagerV1, _>(1, ()),
            display.create_global::<PoiseState, ExtForeignToplevelImageCaptureSourceManagerV1, _>(
                1,
                (),
            ),
            display.create_global::<PoiseState, ExtImageCopyCaptureManagerV1, _>(1, ()),
        ];
        Self {
            _globals: globals,
            pending: Vec::new(),
            since_picture: Vec::new(),
            sessions: Vec::new(),
            dmabuf: None,
            last_cursor: None,
        }
    }

    /// Advertise DMA-BUF capture targets for `device` from the formats the renderer can draw into.
    pub fn set_dmabuf_device(&mut self, device: libc::dev_t, render_formats: &FormatSet) {
        let mut by_code: HashMap<Fourcc, Vec<u64>> = HashMap::new();
        for fmt in render_formats.iter() {
            if DMABUF_FOURCCS.contains(&fmt.code) {
                by_code
                    .entry(fmt.code)
                    .or_default()
                    .push(u64::from(fmt.modifier));
            }
        }
        let formats: Vec<(Fourcc, Vec<u64>)> = DMABUF_FOURCCS
            .iter()
            .filter_map(|code| by_code.remove(code).map(|mods| (*code, mods)))
            .collect();
        if formats.is_empty() {
            debug!("renderer cannot render into any capture dmabuf format; shm capture only");
            self.dmabuf = None;
        } else {
            self.dmabuf = Some(CaptureDmabufInfo { device, formats });
        }
    }

    /// Queue a copy. One that waits for a change has what changed since the client's last picture.
    fn ask(&mut self, mut p: PendingCapture) {
        if p.is_stream()
            && let Some(client) = p.client().map(|c| c.id())
            && let Some(i) = self.since_picture.iter().position(|s| s.is_of(&client, &p))
        {
            p.damage = self.since_picture.swap_remove(i).damage;
        }
        self.pending.push(p);
    }

    /// From now on count what changes for the client of `p`: it has got its picture.
    fn count_since(&mut self, p: &PendingCapture, damage: Vec<Rect>, seen: u64) {
        let PendingTarget::Wlr { .. } = p.target else {
            return;
        };
        let Some(client) = p.client().map(|c| c.id()) else {
            return;
        };
        self.since_picture.retain(|s| !s.is_of(&client, p));
        self.since_picture.push(SincePicture {
            client,
            source: p.source,
            region: p.region,
            paint_cursor: p.paint_cursor,
            damage,
            seen,
        });
    }

    /// The windows that a client waits for a new picture of.
    pub(crate) fn awaited_windows(&self) -> impl Iterator<Item = WindowId> + '_ {
        self.pending.iter().filter_map(|p| match p.source {
            CaptureSource::Toplevel(window) => Some(window),
            CaptureSource::Output(_) => None,
        })
    }

    /// Number of copies waiting for the render loop (tests / IPC introspection).
    #[must_use]
    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }
}

/// Which texture cache the capture render reads client buffers from.
pub enum CaptureTextures<'a> {
    /// `PoiseState::gles_textures` (nested, offscreen GLES, DRM/KMS).
    State,
    /// A backend-owned cache (headless llvmpipe renderer).
    External(&'a HashMap<u64, ImportedTexture>),
}

// ── Geometry ────────────────────────────────────────────────────────────────

fn source_geometry(
    state: &PoiseState,
    source: CaptureSource,
    region: Option<Rect>,
) -> Option<CaptureGeometry> {
    match source {
        CaptureSource::Output(id) => {
            let out = state.output_rect_for(id)?;
            let logical = match region {
                Some(r) => r.intersection(out)?,
                None => out,
            };
            let scale = state.output_scale(id).max(0.25);
            let size = (
                (logical.w * scale).round().max(1.0) as u32,
                (logical.h * scale).round().max(1.0) as u32,
            );
            Some(CaptureGeometry {
                logical,
                size,
                scale,
            })
        }
        CaptureSource::Toplevel(win) => {
            let sid = state.window_surface_id(win)?;
            let plan = state.window_plan(win);
            let output_scale = plan
                .and_then(|p| p.output)
                .map_or(1.0, |o| state.output_scale(o));
            let shown = state.scene.surfaces.get(sid).and_then(|s| s.shown(false));
            let (w, h, scale) = match shown {
                // The window without the shadow its client draws, in the pixels it drew.
                Some((buffer, placement)) => {
                    let content = placement.content_bounds(buffer);
                    let drawn = (placement.sample_rect(buffer))
                        .map_or(buffer.width as f32, |sample| sample.w);
                    // One pixel stretched over the window: what shows is in the subsurfaces.
                    let flat = buffer.width == 1 || buffer.height == 1;
                    let scale = if flat || content.w <= 0.0 {
                        output_scale
                    } else {
                        drawn / content.w
                    };
                    (content.w, content.h, scale)
                }
                // Back after a live switch and not drawn yet: `window_content` holds the capture.
                None => {
                    let frame = plan?.frame;
                    (frame.w, frame.h, output_scale)
                }
            };
            if w < 1.0 || h < 1.0 || scale <= 0.0 {
                return None;
            }
            Some(CaptureGeometry {
                logical: Rect::new(0.0, 0.0, w, h),
                size: (
                    (w * scale).round().max(1.0) as u32,
                    (h * scale).round().max(1.0) as u32,
                ),
                scale,
            })
        }
    }
}

/// A number that changes when the picture of `window` does; `None` before it has drawn.
fn window_content(state: &PoiseState, window: WindowId) -> Option<u64> {
    let surfaces = state.window_surfaces(window);
    if surfaces.is_empty() {
        return None;
    }
    let mut hash = DefaultHasher::new();
    for (sid, at) in surfaces {
        let bits = |r: Rect| [r.x, r.y, r.w, r.h].map(f32::to_bits);
        (sid, bits(at)).hash(&mut hash);
        // Not the store's revision of the surface: Poise's own notes on it, such as a frame kept
        // for a resize, change that too.
        if let Some(surface) = state.scene.surfaces.get(sid) {
            (surface.commit_count, surface.alpha_multiplier.to_bits()).hash(&mut hash);
            if let Some((buffer, placement)) = surface.shown(false) {
                (buffer.id, placement.sample_rect(buffer).map(bits)).hash(&mut hash);
            }
        }
    }
    Some(hash.finish())
}

/// Global logical damage rects → buffer-local physical rects of `geo`.
fn damage_to_buffer(geo: &CaptureGeometry, damage: &[Rect]) -> Vec<(i32, i32, i32, i32)> {
    let full = vec![(0, 0, geo.size.0 as i32, geo.size.1 as i32)];
    if damage.is_empty() {
        return full;
    }
    let mut out = Vec::new();
    for d in damage {
        let Some(hit) = d.intersection(geo.logical) else {
            continue;
        };
        let x0 = ((hit.x - geo.logical.x) * geo.scale).floor().max(0.0) as i32;
        let y0 = ((hit.y - geo.logical.y) * geo.scale).floor().max(0.0) as i32;
        let x1 =
            (((hit.x + hit.w - geo.logical.x) * geo.scale).ceil() as i32).min(geo.size.0 as i32);
        let y1 =
            (((hit.y + hit.h - geo.logical.y) * geo.scale).ceil() as i32).min(geo.size.1 as i32);
        if x1 > x0 && y1 > y0 {
            out.push((x0, y0, x1 - x0, y1 - y0));
        }
    }
    if out.is_empty() { full } else { out }
}

fn damage_hits(geo: &CaptureGeometry, damage: &[Rect]) -> bool {
    damage.iter().any(|d| d.intersects(geo.logical))
}

fn push_damage(list: &mut Vec<Rect>, rects: &[Rect]) {
    list.extend_from_slice(rects);
    if list.len() > MAX_DAMAGE_RECTS {
        let union = list.iter().copied().reduce(Rect::union);
        list.clear();
        list.extend(union);
    }
}

fn monotonic_now() -> (u32, u32, u32) {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid, writable timespec and CLOCK_MONOTONIC is always available.
    unsafe {
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts);
    }
    let secs = ts.tv_sec as u64;
    ((secs >> 32) as u32, secs as u32, ts.tv_nsec as u32)
}

// ── Buffer validation ───────────────────────────────────────────────────────

enum BufferKind {
    Shm,
    Dmabuf,
}

/// Check that `buffer` is a capture target of exactly `size` in a supported format.
fn validate_buffer(buffer: &WlBuffer, size: (u32, u32)) -> Option<BufferKind> {
    if let Ok(ok) = with_buffer_contents(buffer, |_, len, data| {
        data.width as u32 == size.0
            && data.height as u32 == size.1
            && data.stride >= data.width * 4
            && SHM_FORMATS.contains(&data.format)
            && (data.offset as usize) + (data.stride as usize) * (data.height as usize) <= len
    }) {
        return ok.then_some(BufferKind::Shm);
    }
    let dmabuf = get_dmabuf(buffer).ok()?;
    (dmabuf.size() == size && DMABUF_FOURCCS.contains(&dmabuf.format().code))
        .then_some(BufferKind::Dmabuf)
}

/// Copy top-down sRGB RGBA8 `rgba` into the SHM `buffer`, converting to its format.
fn write_shm(buffer: &WlBuffer, size: (u32, u32), rgba: &[u8]) -> Result<(), String> {
    let (w, h) = (size.0 as usize, size.1 as usize);
    if rgba.len() < w * h * 4 {
        return Err("readback smaller than capture size".into());
    }
    with_buffer_contents_mut(buffer, |ptr, len, data| {
        let stride = data.stride as usize;
        let offset = data.offset as usize;
        if data.width as usize != w || data.height as usize != h || stride < w * 4 {
            return Err("shm buffer does not match capture size".to_string());
        }
        if offset + stride * h > len {
            return Err("shm buffer exceeds its pool".to_string());
        }
        // SAFETY: `ptr` points at a mapped pool of `len` bytes and the range
        // `offset..offset + stride * h` was checked to lie inside it.
        let dst = unsafe { std::slice::from_raw_parts_mut(ptr.add(offset), stride * h) };
        let (swap_rb, opaque) = match data.format {
            wl_shm::Format::Argb8888 => (true, false),
            wl_shm::Format::Xrgb8888 => (true, true),
            wl_shm::Format::Abgr8888 => (false, false),
            _ => (false, true),
        };
        for y in 0..h {
            let src_row = &rgba[y * w * 4..(y + 1) * w * 4];
            let dst_row = &mut dst[y * stride..y * stride + w * 4];
            for (s, d) in src_row.chunks_exact(4).zip(dst_row.chunks_exact_mut(4)) {
                let a = if opaque { 255 } else { s[3] };
                if swap_rb {
                    d.copy_from_slice(&[s[2], s[1], s[0], a]);
                } else {
                    d.copy_from_slice(&[s[0], s[1], s[2], a]);
                }
            }
        }
        Ok(())
    })
    .map_err(|e| format!("shm access failed: {e}"))?
}

// ── Rendering ───────────────────────────────────────────────────────────────

struct CompiledCapture {
    graph: RenderGraph,
    clear: LinearRgba,
    draw_wallpaper: bool,
}

fn compile_capture(
    state: &mut PoiseState,
    source: CaptureSource,
    geo: &CaptureGeometry,
    paint_cursor: bool,
    without: Privacy,
) -> CompiledCapture {
    let locked = state.is_session_locked();
    let caps = KmsCapabilities {
        atomic: false,
        direct_scanout_enabled: false,
        hardware_cursor_enabled: false,
        cursor_max_size: (64, 64),
        scale: geo.scale,
        session_locked: locked,
        ..KmsCapabilities::default()
    };
    let toplevel = matches!(source, CaptureSource::Toplevel(_));
    let cursor = (paint_cursor && !locked && !toplevel)
        .then(|| state.cursor_descriptor(geo.scale, (24, 24)));

    let transparent = LinearRgba::new(0.0, 0.0, 0.0, 0.0);
    let replacement = if locked {
        // Black backdrop only: drop the injected lock surfaces as well as the desktop.
        Some(vec![SceneOverride::HideBaseLayer {
            backdrop_color: LinearRgba::BLACK,
        }])
    } else if let CaptureSource::Toplevel(win) = source {
        let mut overrides = vec![SceneOverride::HideBaseLayer {
            backdrop_color: transparent,
        }];
        for (i, (sid, rect)) in state.window_surfaces(win).into_iter().enumerate() {
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 90_000 - i as u64),
                kind: SceneNodeKind::SurfaceInstance {
                    surface: sid,
                    window: None,
                    use_frozen_snapshot: false,
                },
                local_rect: rect,
                transform: Mat4::IDENTITY,
                opacity: 1.0,
                clip: None,
                z_index: 10_000 + i as i32,
            });
        }
        Some(overrides)
    } else {
        None
    };

    // Swap overrides via `replace_overrides` (not `set_overrides`) so captures update the paint
    // cache cleanly without adding scene damage.
    let saved = replacement.map(|r| state.scene.replace_overrides(r));
    let covers = if locked || toplevel {
        None
    } else {
        state.covers(without)
    };
    let graph = match &covers {
        Some(covers) => {
            RenderGraph::compile_covered(&state.scene, covers, geo.logical, caps, cursor)
        }
        None => RenderGraph::compile_for_output(
            &state.scene,
            geo.logical,
            vec![geo.logical],
            caps,
            cursor,
        ),
    };
    if let Some(saved) = saved {
        let _ = state.scene.replace_overrides(saved);
    }

    let clear = if locked {
        LinearRgba::BLACK
    } else if toplevel {
        transparent
    } else {
        DEFAULT_CLEAR_LINEAR
    };
    CompiledCapture {
        graph,
        clear,
        draw_wallpaper: !toplevel && !locked,
    }
}

/// Draws the capture into the client's buffer, which holds it once the answer has signalled, or
/// already for `None`.
fn render_into_buffer(
    state: &PoiseState,
    renderer: &mut impl CaptureRenderer,
    compiled: &CompiledCapture,
    geo: &CaptureGeometry,
    buffer: &WlBuffer,
    kind: &BufferKind,
) -> Result<Option<Fence>, String> {
    let shot = Shot {
        graph: &compiled.graph,
        clear: compiled.clear,
        wallpaper: compiled.draw_wallpaper,
        size: geo.size,
        scale: geo.scale,
    };
    match kind {
        BufferKind::Shm => {
            let mut rgba = Vec::new();
            let done = renderer.capture(state, &shot, ShotTarget::Pixels(&mut rgba))?;
            write_shm(buffer, geo.size, &rgba)?;
            Ok(done)
        }
        BufferKind::Dmabuf => {
            let dmabuf = get_dmabuf(buffer)
                .map_err(|_| "buffer is not a dmabuf".to_string())?
                .clone();
            renderer.capture(state, &shot, ShotTarget::Dmabuf(dmabuf))
        }
    }
}

// ── Servicing (called from backend render loops) ───────────────────────────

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
    match state.screencopy.last_cursor {
        Some(last) if last != pos => {
            cursor_rects.push(cursor_box(last));
            cursor_rects.push(cursor_box(pos));
        }
        _ if state.cursor_dirty => cursor_rects.push(cursor_box(pos)),
        _ => {}
    }
    state.screencopy.last_cursor = Some(pos);
    if rects.is_empty() && cursor_rects.is_empty() {
        return;
    }

    for p in &mut state.screencopy.pending {
        push_damage(&mut p.damage, &rects);
        if p.paint_cursor {
            push_damage(&mut p.damage, &cursor_rects);
        }
    }
    let additions = state.scene.damage.additions();
    for since in &mut state.screencopy.since_picture {
        if additions != since.seen {
            push_damage(&mut since.damage, &rects);
        }
        if since.paint_cursor {
            push_damage(&mut since.damage, &cursor_rects);
        }
    }
    for session in &state.screencopy.sessions {
        if let Some(data) = session.data::<ExtSessionData>()
            && let Ok(mut inner) = data.inner.lock()
            && !matches!(inner.source, Some(CaptureSource::Toplevel(_)))
        {
            push_damage(&mut inner.damage, &rects);
            if inner.paint_cursors {
                push_damage(&mut inner.damage, &cursor_rects);
            }
        }
    }
}

/// Forget what clients that are gone have not seen.
fn forget_clients(state: &mut PoiseState) {
    let display = &state.display_handle;
    let since = &mut state.screencopy.since_picture;
    since.retain(|s| {
        display
            .backend_handle()
            .get_client_data(s.client.clone())
            .is_ok()
    });
}

/// Stop ext sessions whose source vanished and re-advertise constraints when the size changed.
fn refresh_sessions(state: &mut PoiseState) {
    state.screencopy.sessions.retain(Resource::is_alive);
    let sessions = state.screencopy.sessions.clone();
    for session in sessions {
        let Some(data) = session.data::<ExtSessionData>() else {
            continue;
        };
        let Ok(mut inner) = data.inner.lock() else {
            continue;
        };
        if inner.stopped {
            continue;
        }
        let geo = inner
            .source
            .filter(|src| may_have(state, session.client().as_ref(), *src))
            .and_then(|src| source_geometry(state, src, None));
        match geo {
            None => {
                inner.stopped = true;
                session.stopped();
            }
            Some(g) if g.size != inner.size => {
                inner.size = g.size;
                inner.needs_full = true;
                send_ext_constraints(&session, g.size, state.screencopy.dmabuf.as_ref());
            }
            Some(_) => {}
        }
    }
}

/// Whether `client` may have pictures of `source` at all.
fn may_have(state: &PoiseState, client: Option<&Client>, source: CaptureSource) -> bool {
    match source {
        CaptureSource::Output(_) => true,
        CaptureSource::Toplevel(window) => state.may_picture(client, window),
    }
}

/// Render every queued capture whose content is ready, using `renderer`.
pub fn service_captures(state: &mut PoiseState, renderer: &mut impl CaptureRenderer) {
    record_damage(state);
    refresh_sessions(state);
    if state.screencopy.pending.is_empty() {
        return;
    }
    forget_clients(state);
    let locked = state.is_session_locked();
    let pending = std::mem::take(&mut state.screencopy.pending);
    let mut keep = Vec::new();
    for p in pending {
        if !p.alive() {
            continue;
        }
        let client = p.client();
        let geo = (may_have(state, client.as_ref(), p.source))
            .then(|| source_geometry(state, p.source, p.region));
        let Some(geo) = geo.flatten() else {
            fail_capture(&p, ext_frame::FailureReason::Stopped);
            continue;
        };
        let content = match p.source {
            CaptureSource::Toplevel(window) => window_content(state, window),
            CaptureSource::Output(_) => None,
        };
        let ready = match &p.target {
            PendingTarget::Wlr { with_damage, .. } => !with_damage || damage_hits(&geo, &p.damage),
            PendingTarget::Ext { session, .. } => session
                .data::<ExtSessionData>()
                .and_then(|d| d.inner.lock().ok().map(|i| i.is_due(&geo, content, locked)))
                .unwrap_or(false),
        };
        if !ready {
            keep.push(p);
            continue;
        }
        let Some(kind) = validate_buffer(&p.buffer, geo.size) else {
            fail_capture(&p, ext_frame::FailureReason::BufferConstraints);
            continue;
        };

        let damage = match &p.target {
            PendingTarget::Wlr { .. } => p.damage.clone(),
            PendingTarget::Ext { session, .. } => session
                .data::<ExtSessionData>()
                .and_then(|d| {
                    d.inner.lock().ok().map(|mut i| {
                        let dmg = if i.needs_full {
                            Vec::new()
                        } else {
                            i.damage.clone()
                        };
                        i.damage.clear();
                        i.needs_full = false;
                        i.given = content.filter(|_| !locked);
                        dmg
                    })
                })
                .unwrap_or_default(),
        };

        let without = state.screen_privacy(client.as_ref(), p.source, p.is_stream());
        let compiled = compile_capture(state, p.source, &geo, p.paint_cursor, without);
        if !locked {
            state.gave_picture(client.as_ref(), p.source, without);
        }
        if let CaptureSource::Toplevel(window) = p.source {
            state.window_in_use(window);
        }
        renderer.import_dmabufs(state, &compiled.graph);
        let sampled_buffers = crate::nested::collect_graph_buffers(&compiled.graph, state);
        match render_into_buffer(state, renderer, &compiled, &geo, &p.buffer, &kind) {
            Ok(done) => {
                let seen = state.scene.damage.additions();
                state.screencopy.count_since(&p, Vec::new(), seen);
                if let CaptureSource::Toplevel(window) = p.source
                    && !locked
                {
                    state.gave_new_picture(window);
                }
                if let Some(done) = done.filter(|done| !done.is_signaled()) {
                    let pending_item =
                        Rc::new(RefCell::new(Some((p, geo, damage, sampled_buffers))));
                    let item_cb = Rc::clone(&pending_item);
                    let inserted = state.loop_handle.insert_source(
                        Generic::new(done, Interest::READ, CalloopMode::OneShot),
                        move |_, _, _state| {
                            if let Some((cap, geo, dmg, bufs)) = item_cb.borrow_mut().take() {
                                if cap.alive() {
                                    send_ready(&cap, &geo, &dmg);
                                }
                                drop(bufs);
                            }
                            Ok(PostAction::Remove)
                        },
                    );
                    if let Err(err) = inserted {
                        warn!("failed to watch dmabuf capture fence ({err}); falling back to wait");
                        let _ = err.inserted.get_ref().wait();
                        if let Some((cap, geo, dmg, bufs)) = pending_item.borrow_mut().take() {
                            if cap.alive() {
                                send_ready(&cap, &geo, &dmg);
                            }
                            drop(bufs);
                        }
                    }
                } else {
                    send_ready(&p, &geo, &damage);
                    drop(sampled_buffers);
                }
            }
            Err(err) => {
                drop(sampled_buffers);
                warn!("screen capture failed: {err}");
                // Nothing was given: the next try is not to wait for the window to draw.
                if let PendingTarget::Ext { session, .. } = &p.target
                    && let Some(data) = session.data::<ExtSessionData>()
                    && let Ok(mut inner) = data.inner.lock()
                {
                    inner.needs_full = true;
                }
                fail_capture(&p, ext_frame::FailureReason::Unknown);
            }
        }
    }
    keep.append(&mut state.screencopy.pending);
    state.screencopy.pending = keep;
}

/// Fail every queued capture (backends without a GLES renderer).
pub fn fail_all_captures(state: &mut PoiseState) {
    record_damage(state);
    refresh_sessions(state);
    for p in std::mem::take(&mut state.screencopy.pending) {
        if p.alive() {
            fail_capture(&p, ext_frame::FailureReason::Unknown);
        }
    }
}

fn send_ready(p: &PendingCapture, geo: &CaptureGeometry, damage: &[Rect]) {
    let (hi, lo, nsec) = monotonic_now();
    let rects = damage_to_buffer(geo, damage);
    match &p.target {
        PendingTarget::Wlr { frame, with_damage } => {
            frame.flags(wlr_frame::Flags::empty());
            if *with_damage && frame.version() >= 2 {
                for (x, y, w, h) in rects {
                    frame.damage(x as u32, y as u32, w as u32, h as u32);
                }
            }
            frame.ready(hi, lo, nsec);
        }
        PendingTarget::Ext { frame, .. } => {
            frame.transform(wl_output::Transform::Normal);
            for (x, y, w, h) in rects {
                frame.damage(x, y, w, h);
            }
            frame.presentation_time(hi, lo, nsec);
            frame.ready();
        }
    }
}

fn fail_capture(p: &PendingCapture, reason: ext_frame::FailureReason) {
    match &p.target {
        PendingTarget::Wlr { frame, .. } => frame.failed(),
        PendingTarget::Ext { frame, .. } => frame.failed(reason),
    }
}

// ── zwlr_screencopy_manager_v1 ──────────────────────────────────────────────

// ── ext-image-capture-source-v1 ─────────────────────────────────────────────

// ── ext-image-copy-capture-v1 ───────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn geo() -> CaptureGeometry {
        CaptureGeometry {
            logical: Rect::new(100.0, 0.0, 200.0, 100.0),
            size: (400, 200),
            scale: 2.0,
        }
    }

    #[test]
    fn empty_damage_reports_full_buffer() {
        assert_eq!(damage_to_buffer(&geo(), &[]), vec![(0, 0, 400, 200)]);
    }

    #[test]
    fn damage_is_translated_scaled_and_clipped() {
        let d = [Rect::new(90.0, 10.0, 20.0, 10.0)];
        assert_eq!(damage_to_buffer(&geo(), &d), vec![(0, 20, 20, 20)]);
        assert!(damage_hits(&geo(), &d));
        assert!(!damage_hits(&geo(), &[Rect::new(0.0, 0.0, 50.0, 50.0)]));
    }

    #[test]
    fn damage_lists_collapse_when_long() {
        let mut list = Vec::new();
        for i in 0..(MAX_DAMAGE_RECTS + 1) {
            push_damage(&mut list, &[Rect::new(i as f32, 0.0, 1.0, 1.0)]);
        }
        assert_eq!(list.len(), 1);
        assert_eq!(
            list[0],
            Rect::new(0.0, 0.0, (MAX_DAMAGE_RECTS + 1) as f32, 1.0)
        );
    }
}
