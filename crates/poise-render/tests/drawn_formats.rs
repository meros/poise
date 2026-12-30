//! What a driver can only read is not among what the renderer can draw into: a screen's buffers are
//! chosen from that (`poise_buffer::Layouts`).

#![cfg(feature = "gles")]

use poise_buffer::Fourcc;
use poise_render::gles::OffscreenGlesRenderer;
use smithay::backend::renderer::ImportDma;

#[test]
fn a_video_format_is_read_and_never_drawn_into() {
    let gl = OffscreenGlesRenderer::new_auto_sized(64, 64).expect("GLES");
    let video = |f: &&poise_buffer::Format| matches!(f.code, Fourcc::Nv12 | Fourcc::P010);
    let reads = gl.renderer.dmabuf_formats();
    if !reads.iter().any(|f| video(&f)) {
        eprintln!("skipping: this driver reads no video buffers");
        return;
    }
    // No driver of Mesa draws into them, also not with a layout that it chooses itself.
    let draws = gl.renderer.egl_context().dmabuf_render_formats();
    let wrong: Vec<_> = draws.iter().filter(video).collect();
    assert!(wrong.is_empty(), "{wrong:?}");
    assert!(draws.iter().any(|f| f.code == Fourcc::Xrgb8888));
}
