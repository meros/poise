//! Screen capture protocols: `zwlr_screencopy_manager_v1` (v3), `ext-image-capture-source-v1`
//! (output + foreign-toplevel sources) and `ext-image-copy-capture-v1`.
//!
//! Clients (`grim`, `xdg-desktop-portal-wlr`, OBS) attach a `wl_shm` or DMA-BUF `wl_buffer` and
//! ask for a copy. Dispatch only validates and queues the copy; every backend's render loop
//! then calls [`service_captures`] with its `GlesRenderer`, which renders the queued copies
//! through the regular Plane 4 `RenderGraph` + `GlesRenderBackend` pipeline:
//!
//! * SHM buffers: render into an offscreen texture, read back, convert into the client's format.
//! * DMA-BUF buffers: bind the client's buffer as the render target (zero-copy for PipeWire).
//!
//! While the session is locked (`ext-session-lock-v1`) every capture yields an opaque black
//! frame: neither desktop content nor lock surfaces leave the compositor.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Mutex;

use calloop::generic::Generic;
use calloop::{Interest, Mode as CalloopMode, PostAction};
use poise_math::{LinearRgba, Mat4, Point, Rect};
use poise_render::gles::{CaptureParams, DEFAULT_CLEAR_LINEAR, GlesRenderBackend, ImportedTexture};
use poise_render::{KmsCapabilities, RenderGraph};
use poise_scene::{SceneNodeId, SceneNodeKind, SceneOverride};
use poise_types::{OutputId, WindowId};
use smithay::backend::allocator::{Buffer as AllocatorBuffer, Fourcc};
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};
use smithay::backend::renderer::sync::SyncPoint;
use smithay::backend::renderer::{Bind, Offscreen};
use smithay::reexports::wayland_protocols::ext::foreign_toplevel_list::v1::server::ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1;
use smithay::reexports::wayland_protocols::ext::image_capture_source::v1::server::{
    ext_foreign_toplevel_image_capture_source_manager_v1::{
        self as toplevel_source_mgr, ExtForeignToplevelImageCaptureSourceManagerV1,
    },
    ext_image_capture_source_v1::{self as capture_source, ExtImageCaptureSourceV1},
    ext_output_image_capture_source_manager_v1::{
        self as output_source_mgr, ExtOutputImageCaptureSourceManagerV1,
    },
};
use smithay::reexports::wayland_protocols::ext::image_copy_capture::v1::server::{
    ext_image_copy_capture_cursor_session_v1::{self as cursor_session, ExtImageCopyCaptureCursorSessionV1},
    ext_image_copy_capture_frame_v1::{self as ext_frame, ExtImageCopyCaptureFrameV1},
    ext_image_copy_capture_manager_v1::{self as copy_mgr, ExtImageCopyCaptureManagerV1},
    ext_image_copy_capture_session_v1::{self as ext_session, ExtImageCopyCaptureSessionV1},
};
use smithay::reexports::wayland_protocols_wlr::screencopy::v1::server::{
    zwlr_screencopy_frame_v1::{self as wlr_frame, ZwlrScreencopyFrameV1},
    zwlr_screencopy_manager_v1::{self as wlr_mgr, ZwlrScreencopyManagerV1},
};
use smithay::reexports::wayland_server::backend::{ClientId, GlobalId};
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::protocol::wl_output::{self, WlOutput};
use smithay::reexports::wayland_server::protocol::wl_shm;
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum,
};
use smithay::utils::{Physical, Size, Transform};
use smithay::wayland::dmabuf::get_dmabuf;
use smithay::wayland::foreign_toplevel_list::ForeignToplevelHandle;
use smithay::wayland::shm::{with_buffer_contents, with_buffer_contents_mut};
use tracing::{debug, warn};

use crate::desktop_compat::is_unsandboxed;
use crate::state::PoiseState;

const WLR_SCREENCOPY_VERSION: u32 = 3;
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
const ADVERTISED_SHM_FORMATS: [wl_shm::Format; 2] =
    [wl_shm::Format::Xrgb8888, wl_shm::Format::Argb8888];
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

/// Size and placement of one capture in global logical compositor space.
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
    /// Damage accumulated since `copy_with_damage` (wlr only; ext keeps it on the session).
    damage: Vec<Rect>,
}

impl PendingCapture {
    fn alive(&self) -> bool {
        match &self.target {
            PendingTarget::Wlr { frame, .. } => frame.is_alive(),
            PendingTarget::Ext { frame, .. } => frame.is_alive(),
        }
    }
}

/// Globals and queued copies for all capture protocols.
///
/// All four globals are hidden from `wp_security_context_v1` (Flatpak) clients. Those capture the
/// screen through xdg-desktop-portal, whose `wlr` backend is an ordinary host client.
pub struct ScreencopyState {
    _globals: Vec<GlobalId>,
    pending: Vec<PendingCapture>,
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
            sessions: Vec::new(),
            dmabuf: None,
            last_cursor: None,
        }
    }

    /// Advertise DMA-BUF capture targets for `device` using `renderer`'s renderable formats.
    pub fn set_dmabuf_device(&mut self, device: libc::dev_t, renderer: &GlesRenderer) {
        let render_formats = renderer.egl_context().dmabuf_render_formats();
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

    #[must_use]
    pub fn dmabuf_info(&self) -> Option<&CaptureDmabufInfo> {
        self.dmabuf.as_ref()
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
            let rect = state.shell.wm.window_rect(win)?;
            if rect.w < 1.0 || rect.h < 1.0 {
                return None;
            }
            let buffer = state
                .shell
                .look
                .surface_for_window(win)
                .and_then(|sid| state.scene.surfaces.get(sid))
                .and_then(|s| s.effective_buffer(false));
            let size = buffer.map_or(
                (
                    rect.w.round().max(1.0) as u32,
                    rect.h.round().max(1.0) as u32,
                ),
                |b| (b.width.max(1), b.height.max(1)),
            );
            Some(CaptureGeometry {
                logical: rect,
                size,
                scale: size.0 as f32 / rect.w,
            })
        }
    }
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
    let sz = dmabuf.size();
    (sz.w as u32 == size.0
        && sz.h as u32 == size.1
        && DMABUF_FOURCCS.contains(&dmabuf.format().code))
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
    let cursor = (paint_cursor && !locked && !toplevel).then(|| state.cursor_descriptor((24, 24)));

    let transparent = LinearRgba::new(0.0, 0.0, 0.0, 0.0);
    let replacement = if locked {
        // Black backdrop only: drop the injected lock surfaces as well as the desktop.
        Some(vec![SceneOverride::HideBaseLayer {
            backdrop_color: LinearRgba::BLACK,
        }])
    } else if let CaptureSource::Toplevel(win) = source {
        let sid = state.shell.look.surface_for_window(win);
        let mut overrides = vec![SceneOverride::HideBaseLayer {
            backdrop_color: transparent,
        }];
        if let Some(sid) = sid {
            overrides.push(SceneOverride::InjectNode {
                id: SceneNodeId(u64::MAX - 90_000),
                kind: SceneNodeKind::SurfaceInstance {
                    surface: sid,
                    window: None,
                    use_frozen_snapshot: false,
                },
                local_rect: geo.logical,
                transform: Mat4::IDENTITY,
                opacity: 1.0,
                clip: None,
                z_index: 10_000,
            });
        }
        Some(overrides)
    } else {
        None
    };

    // Swap overrides via `replace_overrides` (not `set_overrides`) so captures update the paint
    // cache cleanly without adding scene damage.
    let saved = replacement.map(|r| state.scene.replace_overrides(r));
    let graph =
        RenderGraph::compile_for_output(&state.scene, geo.logical, vec![geo.logical], caps, cursor);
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

enum RenderCaptureOutcome {
    /// Pixel readback is complete (SHM) and `ready` can be sent immediately.
    Ready,
    /// GPU render into a client DMA-BUF is in flight; `ready` fires once `SyncPoint` signals.
    PendingFence(SyncPoint),
}

fn render_into_buffer(
    renderer: &mut GlesRenderer,
    gles: &mut GlesRenderBackend,
    textures: &HashMap<u64, ImportedTexture>,
    compiled: &CompiledCapture,
    geo: &CaptureGeometry,
    buffer: &WlBuffer,
    kind: &BufferKind,
) -> Result<RenderCaptureOutcome, String> {
    let physical_size = Size::<i32, Physical>::from((geo.size.0 as i32, geo.size.1 as i32));
    match kind {
        BufferKind::Shm => {
            let mut tex: GlesTexture = renderer
                .create_buffer(
                    Fourcc::Abgr8888,
                    Size::from((geo.size.0 as i32, geo.size.1 as i32)),
                )
                .map_err(|e| format!("capture target alloc failed: {e}"))?;
            let mut target = renderer
                .bind(&mut tex)
                .map_err(|e| format!("capture target bind failed: {e}"))?;
            let mut rgba = Vec::new();
            // Readback already happened inside the GL context, so the fence is complete.
            let (_stats, _sync) = gles
                .render_capture(
                    renderer,
                    &mut target,
                    &compiled.graph,
                    textures,
                    CaptureParams {
                        physical_size,
                        scale: geo.scale,
                        transform: Transform::Flipped180,
                        clear_color: compiled.clear,
                        draw_wallpaper: compiled.draw_wallpaper,
                    },
                    Some(&mut rgba),
                )
                .map_err(|e| format!("capture render failed: {e}"))?;
            drop(target);
            write_shm(buffer, geo.size, &rgba)?;
            Ok(RenderCaptureOutcome::Ready)
        }
        BufferKind::Dmabuf => {
            let mut dmabuf = get_dmabuf(buffer)
                .map_err(|_| "buffer is not a dmabuf".to_string())?
                .clone();
            let mut target = renderer
                .bind(&mut dmabuf)
                .map_err(|e| format!("dmabuf capture bind failed: {e}"))?;
            let (_, sync) = gles
                .render_capture(
                    renderer,
                    &mut target,
                    &compiled.graph,
                    textures,
                    CaptureParams {
                        physical_size,
                        scale: geo.scale,
                        transform: Transform::Normal,
                        clear_color: compiled.clear,
                        draw_wallpaper: compiled.draw_wallpaper,
                    },
                    None,
                )
                .map_err(|e| format!("dmabuf capture render failed: {e}"))?;
            Ok(RenderCaptureOutcome::PendingFence(sync))
        }
    }
}

// ── Servicing (called from backend render loops) ───────────────────────────

pub(crate) fn record_damage(state: &mut PoiseState) {
    let mut rects = Vec::new();
    if state.scene.damage.is_dirty() {
        for managed in state.outputs.values() {
            if let Some(out) = state.output_rect_for(managed.id) {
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
    for session in &state.screencopy.sessions {
        if let Some(data) = session.data::<ExtSessionData>()
            && let Ok(mut inner) = data.inner.lock()
        {
            push_damage(&mut inner.damage, &rects);
            if inner.paint_cursors {
                push_damage(&mut inner.damage, &cursor_rects);
            }
        }
    }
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

/// Render every queued capture whose content is ready, using `renderer` + `gles`.
pub fn service_captures(
    state: &mut PoiseState,
    renderer: &mut GlesRenderer,
    gles: &mut GlesRenderBackend,
    textures: CaptureTextures<'_>,
) {
    record_damage(state);
    refresh_sessions(state);
    if state.screencopy.pending.is_empty() {
        return;
    }
    let pending = std::mem::take(&mut state.screencopy.pending);
    let mut keep = Vec::new();
    for p in pending {
        if !p.alive() {
            continue;
        }
        let Some(geo) = source_geometry(state, p.source, p.region) else {
            fail_capture(&p, ext_frame::FailureReason::Stopped);
            continue;
        };
        let ready = match &p.target {
            PendingTarget::Wlr { with_damage, .. } => !with_damage || damage_hits(&geo, &p.damage),
            PendingTarget::Ext { session, .. } => session
                .data::<ExtSessionData>()
                .and_then(|d| {
                    d.inner
                        .lock()
                        .ok()
                        .map(|i| i.needs_full || damage_hits(&geo, &i.damage))
                })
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
                        dmg
                    })
                })
                .unwrap_or_default(),
        };

        let compiled = compile_capture(state, p.source, &geo, p.paint_cursor);
        if matches!(textures, CaptureTextures::State) {
            crate::nested::ensure_graph_dmabufs_imported(renderer, state, &compiled.graph);
        }
        let sampled_buffers = crate::nested::collect_graph_buffers(&compiled.graph, state);
        let tex_map = match &textures {
            CaptureTextures::State => &state.gles_textures,
            CaptureTextures::External(map) => *map,
        };
        match render_into_buffer(renderer, gles, tex_map, &compiled, &geo, &p.buffer, &kind) {
            Ok(RenderCaptureOutcome::Ready) => {
                drop(sampled_buffers);
                send_ready(&p, &geo, &damage);
            }
            Ok(RenderCaptureOutcome::PendingFence(sync)) => {
                if sync.is_reached() {
                    drop(sampled_buffers);
                    send_ready(&p, &geo, &damage);
                } else if let Some(fence_fd) = sync.export() {
                    let pending_item =
                        Rc::new(RefCell::new(Some((p, geo, damage, sampled_buffers))));
                    let item_cb = Rc::clone(&pending_item);
                    let inserted = state.loop_handle.insert_source(
                        Generic::new(fence_fd, Interest::READ, CalloopMode::OneShot),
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
                        let _ = sync.wait();
                        if let Some((cap, geo, dmg, bufs)) = pending_item.borrow_mut().take() {
                            if cap.alive() {
                                send_ready(&cap, &geo, &dmg);
                            }
                            drop(bufs);
                        }
                    }
                } else {
                    if sync.wait().is_err() {
                        warn!("dmabuf capture fence wait interrupted");
                        fail_capture(&p, ext_frame::FailureReason::Unknown);
                    } else {
                        send_ready(&p, &geo, &damage);
                    }
                    drop(sampled_buffers);
                }
            }
            Err(err) => {
                drop(sampled_buffers);
                warn!("screen capture failed: {err}");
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

pub struct WlrFrameData {
    inner: Mutex<WlrFrameInner>,
}

struct WlrFrameInner {
    source: Option<CaptureSource>,
    region: Option<Rect>,
    size: (u32, u32),
    overlay_cursor: bool,
    used: bool,
}

impl GlobalDispatch<ZwlrScreencopyManagerV1, ()> for PoiseState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrScreencopyManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        is_unsandboxed(&client)
    }
}

impl Dispatch<ZwlrScreencopyManagerV1, ()> for PoiseState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ZwlrScreencopyManagerV1,
        request: wlr_mgr::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let (frame, overlay_cursor, output, region) = match request {
            wlr_mgr::Request::CaptureOutput {
                frame,
                overlay_cursor,
                output,
            } => (frame, overlay_cursor, output, None),
            wlr_mgr::Request::CaptureOutputRegion {
                frame,
                overlay_cursor,
                output,
                x,
                y,
                width,
                height,
            } => {
                // Normalize negative extents as wlroots does.
                let (x, w) = if width < 0 {
                    (x + width, -width)
                } else {
                    (x, width)
                };
                let (y, h) = if height < 0 {
                    (y + height, -height)
                } else {
                    (y, height)
                };
                (
                    frame,
                    overlay_cursor,
                    output,
                    Some(Rect::new(x as f32, y as f32, w as f32, h as f32)),
                )
            }
            wlr_mgr::Request::Destroy => return,
            _ => return,
        };
        start_wlr_frame(
            state,
            frame,
            overlay_cursor != 0,
            &output,
            region,
            data_init,
        );
    }
}

fn start_wlr_frame(
    state: &mut PoiseState,
    frame: New<ZwlrScreencopyFrameV1>,
    overlay_cursor: bool,
    output: &WlOutput,
    local_region: Option<Rect>,
    data_init: &mut DataInit<'_, PoiseState>,
) {
    let output_id = state.output_id_for_wl_output(output);
    let region = match (output_id, local_region) {
        (Some(id), Some(r)) => state
            .output_rect_for(id)
            .map(|out| Rect::new(out.x + r.x, out.y + r.y, r.w, r.h)),
        _ => None,
    };
    let source = output_id.map(CaptureSource::Output);
    let geo = source.and_then(|src| source_geometry(state, src, region));
    let frame = data_init.init(
        frame,
        WlrFrameData {
            inner: Mutex::new(WlrFrameInner {
                source,
                region,
                size: geo.map_or((0, 0), |g| g.size),
                overlay_cursor,
                used: false,
            }),
        },
    );
    let Some(geo) = geo else {
        frame.failed();
        return;
    };
    let (w, h) = geo.size;
    frame.buffer(wl_shm::Format::Xrgb8888, w, h, w * 4);
    if frame.version() >= 3 {
        if let Some(info) = &state.screencopy.dmabuf {
            let code = info
                .formats
                .iter()
                .map(|(c, _)| *c)
                .find(|c| *c == Fourcc::Xrgb8888)
                .or_else(|| info.formats.first().map(|(c, _)| *c));
            if let Some(code) = code {
                frame.linux_dmabuf(code as u32, w, h);
            }
        }
        frame.buffer_done();
    }
}

impl Dispatch<ZwlrScreencopyFrameV1, WlrFrameData> for PoiseState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ZwlrScreencopyFrameV1,
        request: wlr_frame::Request,
        data: &WlrFrameData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let (buffer, with_damage) = match request {
            wlr_frame::Request::Copy { buffer } => (buffer, false),
            wlr_frame::Request::CopyWithDamage { buffer } => (buffer, true),
            _ => return,
        };
        let Ok(mut inner) = data.inner.lock() else {
            return;
        };
        if inner.used {
            resource.post_error(wlr_frame::Error::AlreadyUsed, "frame already used");
            return;
        }
        inner.used = true;
        let Some(source) = inner.source else {
            resource.failed();
            return;
        };
        if validate_buffer(&buffer, inner.size).is_none() {
            resource.post_error(
                wlr_frame::Error::InvalidBuffer,
                "buffer does not match the advertised size or format",
            );
            return;
        }
        state.screencopy.pending.push(PendingCapture {
            target: PendingTarget::Wlr {
                frame: resource.clone(),
                with_damage,
            },
            source,
            region: inner.region,
            paint_cursor: inner.overlay_cursor,
            buffer,
            damage: Vec::new(),
        });
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ZwlrScreencopyFrameV1,
        _data: &WlrFrameData,
    ) {
        state.screencopy.pending.retain(
            |p| !matches!(&p.target, PendingTarget::Wlr { frame, .. } if frame == resource),
        );
    }
}

// ── ext-image-capture-source-v1 ─────────────────────────────────────────────

/// User data of an `ext_image_capture_source_v1`: `None` when the output/toplevel was unknown.
pub struct CaptureSourceData(pub Option<CaptureSource>);

impl GlobalDispatch<ExtOutputImageCaptureSourceManagerV1, ()> for PoiseState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ExtOutputImageCaptureSourceManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        is_unsandboxed(&client)
    }
}

impl Dispatch<ExtOutputImageCaptureSourceManagerV1, ()> for PoiseState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ExtOutputImageCaptureSourceManagerV1,
        request: output_source_mgr::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let output_source_mgr::Request::CreateSource { source, output } = request {
            let id = state.output_id_for_wl_output(&output);
            data_init.init(source, CaptureSourceData(id.map(CaptureSource::Output)));
        }
    }
}

impl GlobalDispatch<ExtForeignToplevelImageCaptureSourceManagerV1, ()> for PoiseState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ExtForeignToplevelImageCaptureSourceManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        is_unsandboxed(&client)
    }
}

fn window_for_foreign_handle(
    state: &PoiseState,
    handle: &ExtForeignToplevelHandleV1,
) -> Option<WindowId> {
    let handle = ForeignToplevelHandle::from_resource(handle)?;
    let ident = handle.identifier();
    state
        .window_foreign_handles
        .iter()
        .find(|(_, h)| h.identifier() == ident)
        .map(|(win, _)| *win)
}

impl Dispatch<ExtForeignToplevelImageCaptureSourceManagerV1, ()> for PoiseState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ExtForeignToplevelImageCaptureSourceManagerV1,
        request: toplevel_source_mgr::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let toplevel_source_mgr::Request::CreateSource {
            source,
            toplevel_handle,
        } = request
        {
            let win = window_for_foreign_handle(state, &toplevel_handle);
            data_init.init(source, CaptureSourceData(win.map(CaptureSource::Toplevel)));
        }
    }
}

impl Dispatch<ExtImageCaptureSourceV1, CaptureSourceData> for PoiseState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ExtImageCaptureSourceV1,
        _request: capture_source::Request,
        _data: &CaptureSourceData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

// ── ext-image-copy-capture-v1 ───────────────────────────────────────────────

pub struct ExtSessionData {
    inner: Mutex<ExtSessionInner>,
}

struct ExtSessionInner {
    source: Option<CaptureSource>,
    paint_cursors: bool,
    size: (u32, u32),
    /// Global logical damage since the last successful capture.
    damage: Vec<Rect>,
    /// The next capture must be full (first frame, resize).
    needs_full: bool,
    frame_active: bool,
    stopped: bool,
}

impl ExtSessionData {
    fn new(source: Option<CaptureSource>, paint_cursors: bool, size: (u32, u32)) -> Self {
        Self {
            inner: Mutex::new(ExtSessionInner {
                source,
                paint_cursors,
                size,
                damage: Vec::new(),
                needs_full: true,
                frame_active: false,
                stopped: source.is_none(),
            }),
        }
    }
}

pub struct ExtFrameData {
    session: ExtImageCopyCaptureSessionV1,
    inner: Mutex<ExtFrameInner>,
}

struct ExtFrameInner {
    buffer: Option<WlBuffer>,
    captured: bool,
}

pub struct CursorSessionData {
    got_session: Mutex<bool>,
}

fn send_ext_constraints(
    session: &ExtImageCopyCaptureSessionV1,
    size: (u32, u32),
    dmabuf: Option<&CaptureDmabufInfo>,
) {
    session.buffer_size(size.0, size.1);
    // Only what `wl_shm` itself advertises: other formats cannot be allocated by clients.
    for fmt in ADVERTISED_SHM_FORMATS {
        session.shm_format(fmt);
    }
    if let Some(info) = dmabuf {
        session.dmabuf_device(info.device.to_ne_bytes().to_vec());
        for (code, modifiers) in &info.formats {
            let bytes: Vec<u8> = modifiers.iter().flat_map(|m| m.to_ne_bytes()).collect();
            session.dmabuf_format(*code as u32, bytes);
        }
    }
    session.done();
}

impl GlobalDispatch<ExtImageCopyCaptureManagerV1, ()> for PoiseState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ExtImageCopyCaptureManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        is_unsandboxed(&client)
    }
}

impl Dispatch<ExtImageCopyCaptureManagerV1, ()> for PoiseState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ExtImageCopyCaptureManagerV1,
        request: copy_mgr::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            copy_mgr::Request::CreateSession {
                session,
                source,
                options,
            } => {
                let paint_cursors = match options {
                    WEnum::Value(opts) => opts.contains(copy_mgr::Options::PaintCursors),
                    WEnum::Unknown(_) => {
                        resource.post_error(copy_mgr::Error::InvalidOption, "unknown option bits");
                        return;
                    }
                };
                let src = source.data::<CaptureSourceData>().and_then(|d| d.0);
                let geo = src.and_then(|s| source_geometry(state, s, None));
                let src = geo.and(src);
                let size = geo.map_or((0, 0), |g| g.size);
                let session =
                    data_init.init(session, ExtSessionData::new(src, paint_cursors, size));
                match geo {
                    Some(g) => {
                        send_ext_constraints(&session, g.size, state.screencopy.dmabuf.as_ref())
                    }
                    None => session.stopped(),
                }
                state.screencopy.sessions.push(session);
            }
            copy_mgr::Request::CreatePointerCursorSession { session, .. } => {
                data_init.init(
                    session,
                    CursorSessionData {
                        got_session: Mutex::new(false),
                    },
                );
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureCursorSessionV1, CursorSessionData> for PoiseState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        resource: &ExtImageCopyCaptureCursorSessionV1,
        request: cursor_session::Request,
        data: &CursorSessionData,
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let cursor_session::Request::GetCaptureSession { session } = request {
            let Ok(mut got) = data.got_session.lock() else {
                return;
            };
            if *got {
                resource.post_error(
                    cursor_session::Error::DuplicateSession,
                    "get_capture_session already sent",
                );
                return;
            }
            *got = true;
            // Cursor-only capture is not supported yet: hand out a stopped session.
            let session = data_init.init(session, ExtSessionData::new(None, false, (0, 0)));
            session.stopped();
        }
    }
}

impl Dispatch<ExtImageCopyCaptureSessionV1, ExtSessionData> for PoiseState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        resource: &ExtImageCopyCaptureSessionV1,
        request: ext_session::Request,
        data: &ExtSessionData,
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let ext_session::Request::CreateFrame { frame } = request {
            let Ok(mut inner) = data.inner.lock() else {
                return;
            };
            if inner.frame_active {
                resource.post_error(
                    ext_session::Error::DuplicateFrame,
                    "session already has a frame",
                );
                return;
            }
            inner.frame_active = true;
            data_init.init(
                frame,
                ExtFrameData {
                    session: resource.clone(),
                    inner: Mutex::new(ExtFrameInner {
                        buffer: None,
                        captured: false,
                    }),
                },
            );
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ExtImageCopyCaptureSessionV1,
        _data: &ExtSessionData,
    ) {
        state.screencopy.sessions.retain(|s| s != resource);
        state.screencopy.pending.retain(
            |p| !matches!(&p.target, PendingTarget::Ext { session, .. } if session == resource),
        );
    }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, ExtFrameData> for PoiseState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ExtImageCopyCaptureFrameV1,
        request: ext_frame::Request,
        data: &ExtFrameData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let Ok(mut inner) = data.inner.lock() else {
            return;
        };
        match request {
            ext_frame::Request::AttachBuffer { buffer } => {
                if inner.captured {
                    resource
                        .post_error(ext_frame::Error::AlreadyCaptured, "frame already captured");
                    return;
                }
                inner.buffer = Some(buffer);
            }
            ext_frame::Request::DamageBuffer {
                x,
                y,
                width,
                height,
            } => {
                if inner.captured {
                    resource
                        .post_error(ext_frame::Error::AlreadyCaptured, "frame already captured");
                    return;
                }
                if x < 0 || y < 0 || width <= 0 || height <= 0 {
                    resource.post_error(
                        ext_frame::Error::InvalidBufferDamage,
                        "invalid buffer damage rectangle",
                    );
                }
                // Poise always rewrites the whole buffer, so client damage needs no tracking.
            }
            ext_frame::Request::Capture => {
                if inner.captured {
                    resource
                        .post_error(ext_frame::Error::AlreadyCaptured, "frame already captured");
                    return;
                }
                let Some(buffer) = inner.buffer.clone() else {
                    resource.post_error(ext_frame::Error::NoBuffer, "no buffer attached");
                    return;
                };
                inner.captured = true;
                let Some(session_data) = data.session.data::<ExtSessionData>() else {
                    resource.failed(ext_frame::FailureReason::Stopped);
                    return;
                };
                let (source, paint_cursor, size) = {
                    let Ok(s) = session_data.inner.lock() else {
                        return;
                    };
                    if s.stopped || !data.session.is_alive() {
                        resource.failed(ext_frame::FailureReason::Stopped);
                        return;
                    }
                    (s.source, s.paint_cursors, s.size)
                };
                let Some(source) = source else {
                    resource.failed(ext_frame::FailureReason::Stopped);
                    return;
                };
                if validate_buffer(&buffer, size).is_none() {
                    resource.failed(ext_frame::FailureReason::BufferConstraints);
                    return;
                }
                state.screencopy.pending.push(PendingCapture {
                    target: PendingTarget::Ext {
                        frame: resource.clone(),
                        session: data.session.clone(),
                    },
                    source,
                    region: None,
                    paint_cursor,
                    buffer,
                    damage: Vec::new(),
                });
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ExtImageCopyCaptureFrameV1,
        data: &ExtFrameData,
    ) {
        if let Some(sd) = data.session.data::<ExtSessionData>()
            && let Ok(mut inner) = sd.inner.lock()
        {
            inner.frame_active = false;
        }
        state.screencopy.pending.retain(
            |p| !matches!(&p.target, PendingTarget::Ext { frame, .. } if frame == resource),
        );
    }
}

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
