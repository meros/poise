//! The pixels of a client's buffer, read on the CPU.

use poise_buffer::Fourcc;
use poise_math::Rect;
use poise_render::RgbaFrame;
use poise_scene::BufferHandle;
use poise_types::OutputTransform;
use smithay::backend::renderer::utils::{Buffer as RendererBuffer, RendererSurfaceStateUserData};
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::compositor::with_states;
use smithay::wayland::shm::with_buffer_contents;
use smithay::wayland::single_pixel_buffer::get_single_pixel_buffer;

/// Lazily decode a surface's current `wl_shm` (or `wp_single_pixel_buffer_v1`) buffer into a
/// top-down `RgbaFrame` on demand, as it shows (used by `capture_window_rgba`).
pub(super) fn decode_surface_shm_rgba(
    surface: &WlSurface,
    turn: OutputTransform,
) -> Option<RgbaFrame> {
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
    let stored = decode_shm_buffer_rgba(&buffer)?;
    let ((width, height), data) = as_shown(turn, (stored.width, stored.height), stored.data);
    RgbaFrame::from_rgba(width, height, data).ok()
}

/// The pixels, of 4 bytes, of a picture that is stored with `turn` in the order in which they show,
/// and its size then.
pub(crate) fn as_shown(
    turn: OutputTransform,
    (width, height): (u32, u32),
    pixels: Vec<u8>,
) -> ((u32, u32), Vec<u8>) {
    if turn == OutputTransform::Normal {
        return ((width, height), pixels);
    }
    let shown = turn.transformed_size(width, height);
    let picture = BufferHandle {
        id: 0,
        width: shown.0,
        height: shown.1,
        opaque: false,
        generation: 0,
        turn,
    };
    let mut out = vec![0; pixels.len()];
    for (i, pixel) in pixels.chunks_exact(4).enumerate() {
        let (x, y) = (i as u32 % width, i as u32 / width);
        let to = picture.shown_rect(Rect::new(x as f32, y as f32, 1.0, 1.0));
        let at = (to.y as usize * shown.0 as usize + to.x as usize) * 4;
        out[at..at + 4].copy_from_slice(pixel);
    }
    (shown, out)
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
            | Fourcc::P010
    )
}

/// The buffer a surface shows, which its client gets back with the next commit.
pub(super) fn surface_buffer(surface: &WlSurface) -> Option<RendererBuffer> {
    with_states(surface, |states| {
        states
            .data_map
            .get::<RendererSurfaceStateUserData>()
            .and_then(|d| d.lock().ok())
            .and_then(|g| g.buffer().cloned())
    })
}
