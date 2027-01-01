//! Draws one picture into the buffer of an app.

use poise_buffer::{Fence, Fourcc};
use poise_math::{LinearRgba, Mat4};
use poise_render::gles::DEFAULT_CLEAR_LINEAR;
use poise_render::{KmsCapabilities, RenderGraph};
use poise_scene::{SceneNodeId, SceneNodeKind, SceneOverride};
use poise_types::Privacy;
use poise_wayland::CaptureSource;
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::protocol::wl_shm;
use smithay::wayland::dmabuf::get_dmabuf;
use smithay::wayland::shm::{with_buffer_contents, with_buffer_contents_mut};

use super::size::CaptureGeometry;
use crate::renderer::{CaptureRenderer, Shot, ShotTarget};
use crate::state::PoiseState;

/// SHM formats Poise can write captures into (all 32-bit, converted on the CPU).
const SHM_FORMATS: [wl_shm::Format; 4] = [
    wl_shm::Format::Xrgb8888,
    wl_shm::Format::Argb8888,
    wl_shm::Format::Xbgr8888,
    wl_shm::Format::Abgr8888,
];
pub(super) const DMABUF_FOURCCS: [Fourcc; 4] = [
    Fourcc::Xrgb8888,
    Fourcc::Argb8888,
    Fourcc::Xbgr8888,
    Fourcc::Abgr8888,
];

pub(super) enum BufferKind {
    Shm,
    Dmabuf,
}

/// Check that `buffer` is a capture target of exactly `size` in a supported format.
pub(super) fn validate_buffer(buffer: &WlBuffer, size: (u32, u32)) -> Option<BufferKind> {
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

pub(super) struct CompiledCapture {
    pub(super) graph: RenderGraph,
    clear: LinearRgba,
    draw_wallpaper: bool,
}

pub(super) fn compile_capture(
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
    let toplevel = matches!(source, CaptureSource::Window(_));
    let cursor = (paint_cursor && !locked && !toplevel)
        .then(|| state.cursor_descriptor(geo.scale, (24, 24)));

    let transparent = LinearRgba::new(0.0, 0.0, 0.0, 0.0);
    let replacement = if locked {
        // Black backdrop only: drop the injected lock surfaces as well as the desktop.
        Some(vec![SceneOverride::HideBaseLayer {
            backdrop_color: LinearRgba::BLACK,
        }])
    } else if let CaptureSource::Window(win) = source {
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
pub(super) fn render_into_buffer(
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
