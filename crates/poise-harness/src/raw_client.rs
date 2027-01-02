//! The client without a toolkit that `fussy` acts with. The tests use the same one.

pub use fussy::client::{A, Event, RawClient, Window};

/// `dmabuf` as a `wl_buffer` of `client`.
///
/// # Panics
///
/// The process has too many open files.
pub fn dmabuf(client: &mut RawClient, dmabuf: &poise_buffer::Dmabuf) -> u32 {
    let global = client.global("zwp_linux_dmabuf_v1");
    let params = client.call(global, "create_params", vec![]);
    let modifier = u64::from(dmabuf.format().modifier);
    for (n, plane) in dmabuf.planes().iter().enumerate() {
        let args = vec![
            A::Fd(plane.fd.try_clone().expect("a copy of the descriptor")),
            A::U(n as u32),
            A::U(plane.offset),
            A::U(plane.stride),
            A::U((modifier >> 32) as u32),
            A::U(modifier as u32),
        ];
        client.call(params, "add", args);
    }
    let (w, h) = dmabuf.size();
    let format = A::U(dmabuf.format().code as u32);
    let args = vec![A::I(w as i32), A::I(h as i32), format, A::U(0)];
    let buffer = client.call(params, "create_immed", args);
    client.call(params, "destroy", vec![]);
    buffer
}
