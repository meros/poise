//! The pixels of a client's buffer, read on the CPU.

use poise_math::LinearRgba;
use poise_render::RgbaFrame;
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::utils::{Buffer as RendererBuffer, RendererSurfaceStateUserData};
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::compositor::with_states;
use smithay::wayland::shm::with_buffer_contents;
use smithay::wayland::single_pixel_buffer::get_single_pixel_buffer;

/// Lazily decode a surface's current `wl_shm` (or `wp_single_pixel_buffer_v1`) buffer into a
/// top-down `RgbaFrame` on demand (used by `capture_window_rgba` and software offscreen capture).
pub(super) fn decode_surface_shm_rgba(surface: &WlSurface) -> Option<RgbaFrame> {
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
pub(super) fn sample_shm_edge_color(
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
