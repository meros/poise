//! Tier 3: a DMA-BUF that a surface replaced goes back to its client (`wl_buffer.release`).
//!
//! Chrome's GPU compositor acknowledges a frame only once the buffer it replaced is released.
//! A buffer held forever stalls it after a couple of frames: its menus (plain `xdg_popup`s on
//! DMA-BUFs) stayed on the first frames of their fade-in, grey translucent boxes.
//!
//! Needs a DRM render node to allocate DMA-BUFs; skipped without one (CI, sandboxes).

use std::fs::OpenOptions;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::time::Duration;

use poise_harness::HeadlessCompositor;
use smithay::backend::allocator::dmabuf::{AsDmabuf, Dmabuf};
use smithay::backend::allocator::gbm::{GbmAllocator, GbmBufferFlags, GbmDevice};
use smithay::backend::allocator::{Allocator, Buffer as _, Fourcc, Modifier};
use smithay::backend::drm::DrmDeviceFd;
use smithay::utils::DeviceFd;
use wayland_client::protocol::{wl_buffer, wl_compositor, wl_registry, wl_surface};
use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1::{Flags, ZwpLinuxBufferParamsV1},
    zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
};

#[derive(Default)]
struct Client {
    compositor: Option<wl_compositor::WlCompositor>,
    dmabuf: Option<ZwpLinuxDmabufV1>,
    /// Releases seen, by the buffer's index.
    released: Vec<usize>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for Client {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name, interface, ..
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => state.compositor = Some(registry.bind(name, 4, qh, ())),
                "zwp_linux_dmabuf_v1" => state.dmabuf = Some(registry.bind(name, 3, qh, ())),
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_buffer::WlBuffer, usize> for Client {
    fn event(
        state: &mut Self,
        _: &wl_buffer::WlBuffer,
        event: wl_buffer::Event,
        idx: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event {
            state.released.push(*idx);
        }
    }
}

delegate_noop!(Client: ignore wl_compositor::WlCompositor);
delegate_noop!(Client: ignore wl_surface::WlSurface);
delegate_noop!(Client: ignore ZwpLinuxDmabufV1);
delegate_noop!(Client: ignore ZwpLinuxBufferParamsV1);

fn render_node() -> Option<DrmDeviceFd> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/dri/renderD128")
        .ok()?;
    Some(DrmDeviceFd::new(DeviceFd::from(OwnedFd::from(file))))
}

fn wl_dmabuf(
    client: &Client,
    qh: &QueueHandle<Client>,
    dmabuf: &Dmabuf,
    idx: usize,
) -> wl_buffer::WlBuffer {
    let params = client.dmabuf.as_ref().unwrap().create_params(qh, ());
    for (plane, ((fd, offset), stride)) in dmabuf
        .handles()
        .zip(dmabuf.offsets())
        .zip(dmabuf.strides())
        .enumerate()
    {
        params.add(fd, plane as u32, offset, stride, 0, 0);
    }
    let size = dmabuf.size();
    params.create_immed(
        size.w,
        size.h,
        Fourcc::Argb8888 as u32,
        Flags::empty(),
        qh,
        idx,
    )
}

#[test]
fn a_replaced_dmabuf_of_a_surface_without_a_window_is_released() {
    let Some(device) = render_node() else {
        eprintln!("skipping: no render node");
        return;
    };
    let Ok(gbm) = GbmDevice::new(device) else {
        eprintln!("skipping: no GBM on the render node");
        return;
    };
    let mut alloc = GbmAllocator::new(gbm, GbmBufferFlags::RENDERING | GbmBufferFlags::LINEAR);
    let mut dmabufs = Vec::new();
    for _ in 0..3 {
        dmabufs.push(
            alloc
                .create_buffer(64, 64, Fourcc::Argb8888, &[Modifier::Linear])
                .expect("gbm buffer")
                .export()
                .expect("dmabuf"),
        );
    }

    let comp = HeadlessCompositor::start(1280, 800);
    let conn = Connection::from_socket(UnixStream::connect(&comp.wayland_socket).unwrap()).unwrap();
    let mut queue = conn.new_event_queue::<Client>();
    let qh = queue.handle();
    let _registry = conn.display().get_registry(&qh, ());
    let mut client = Client::default();
    queue.roundtrip(&mut client).unwrap();

    let buffers: Vec<_> = dmabufs
        .iter()
        .enumerate()
        .map(|(idx, d)| wl_dmabuf(&client, &qh, d, idx))
        .collect();
    // No role, like the content of a popup or a subsurface: nothing configures it as a window.
    let surface = client.compositor.as_ref().unwrap().create_surface(&qh, ());
    for buffer in &buffers {
        surface.attach(Some(buffer), 0, 0);
        surface.damage_buffer(0, 0, 64, 64);
        surface.commit();
        queue.roundtrip(&mut client).expect("no protocol error");
    }

    let mut patience = poise_harness::wait::Patience::new();
    while !(client.released.contains(&0) && client.released.contains(&1)) && !patience.exhausted() {
        queue.roundtrip(&mut client).expect("no protocol error");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        client.released.contains(&0),
        "the first buffer was never released (released: {:?})",
        client.released
    );
    assert!(
        client.released.contains(&1),
        "the second buffer was never released (released: {:?})",
        client.released
    );
    assert!(
        !client.released.contains(&2),
        "the buffer on screen was released"
    );
}
