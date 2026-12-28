//! The buffers in shared memory that the test clients draw in.

use std::io::Write;
use std::os::fd::AsFd;

use wayland_client::protocol::wl_buffer::{self, WlBuffer};
use wayland_client::protocol::{wl_shm, wl_shm_pool::WlShmPool};
use wayland_client::{Dispatch, QueueHandle};

/// A buffer of `(w, h)` pixels with `argb` in it: `[B, G, R, A]` for each.
///
/// The file has no name and is closed here, so its memory goes with the last of the client's
/// buffer and the compositor's view of it.
pub fn shm_buffer<D>(
    shm: &wl_shm::WlShm,
    qh: &QueueHandle<D>,
    (w, h): (i32, i32),
    argb: &[u8],
) -> WlBuffer
where
    D: Dispatch<WlShmPool, ()> + Dispatch<WlBuffer, ()> + 'static,
{
    assert_eq!(argb.len(), (w * h * 4) as usize, "a buffer of {w}x{h}");
    let mut file = tempfile::tempfile().expect("shm tempfile");
    file.write_all(argb).expect("write shm");
    let pool = shm.create_pool(file.as_fd(), w * h * 4, qh, ());
    let buffer = pool.create_buffer(0, w, h, w * 4, wl_shm::Format::Argb8888, qh, ());
    pool.destroy();
    buffer
}

/// The pixels of a buffer in one colour.
#[must_use]
pub fn solid(argb: u32, (w, h): (i32, i32)) -> Vec<u8> {
    argb.to_le_bytes().repeat((w * h) as usize)
}

/// Destroys a buffer that the compositor gives back: the clients draw each frame in a new one. A
/// test that draws for seconds would else hold hundreds of MB.
pub(crate) fn destroy_released(buffer: &WlBuffer, event: &wl_buffer::Event) {
    if matches!(event, wl_buffer::Event::Release) {
        buffer.destroy();
    }
}
