//! What a driver can only read is not among what the renderer can draw into: a screen's buffers are
//! chosen from that (`poise_buffer::Layouts`).

#![cfg(feature = "gles")]

use poise_buffer::Fourcc;
use poise_buffer::dmabuf::{Dmabuf, DmabufFlags, Plane};
use poise_render::gles::GlDevice;

#[test]
fn a_video_format_is_read_and_never_drawn_into() {
    let gl = GlDevice::auto().expect("GLES");
    let video = |f: &&poise_buffer::Format| matches!(f.code, Fourcc::Nv12 | Fourcc::P010);
    let reads = gl.dmabuf_formats();
    if !reads.iter().any(|f| video(&f)) {
        eprintln!("skipping: this driver reads no video buffers");
        return;
    }
    // No driver of Mesa draws into them, also not with a layout that it chooses itself.
    let draws = gl.dmabuf_render_formats();
    let wrong: Vec<_> = draws.iter().filter(video).collect();
    assert!(wrong.is_empty(), "{wrong:?}");
    assert!(draws.iter().any(|f| f.code == Fourcc::Xrgb8888));
}

#[test]
fn a_buffer_that_is_only_read_is_refused_as_a_target() {
    let mut gl = GlDevice::auto().expect("GLES");
    let draws = gl.dmabuf_render_formats();
    let reads = gl.dmabuf_formats();
    let Some(format) = reads.iter().copied().find(|f| !draws.contains(f)) else {
        eprintln!("skipping: this driver draws into all that it reads");
        return;
    };
    let plane = Plane {
        fd: std::fs::File::open("/dev/zero").expect("a file").into(),
        offset: 0,
        stride: 256,
    };
    let mut buffer =
        Dmabuf::new(vec![plane], (64, 64), format, DmabufFlags::empty(), None).expect("planes");
    let refused = gl.target_in(&mut buffer).err().expect("no target");
    assert!(refused.to_string().contains("only reads"), "{refused}");
}
