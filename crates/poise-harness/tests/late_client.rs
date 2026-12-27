//! Tier 3: a client that commits a dmabuf its GPU work still writes, without explicit sync. The
//! picture must wait for that work: taken at once, the whole screen's next frame would wait for it.
//!
//! Needs a GPU with Vulkan and a DRM render node; skipped without one (CI, sandboxes).

use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;

use poise_harness::HeadlessCompositor;
use poise_harness::common::render_node;
use poise_math::Rect;
use poise_render::{
    DmabufDesc, DmabufPlane, RenderGraph, VulkanDevicePreference, VulkanRenderBackend,
};
use poise_scene::SceneGraph;
use smithay::backend::allocator::gbm::{GbmAllocator, GbmBuffer, GbmBufferFlags, GbmDevice};
use smithay::backend::allocator::{Allocator, Buffer as _, Fourcc, Modifier};
use wayland_client::protocol::{wl_buffer, wl_callback, wl_compositor, wl_registry, wl_surface};
use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1::{Flags, ZwpLinuxBufferParamsV1},
    zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
};

const SIZE: (u32, u32) = (3840, 2160);

#[derive(Default)]
struct Client {
    compositor: Option<wl_compositor::WlCompositor>,
    dmabuf: Option<ZwpLinuxDmabufV1>,
    frames: u32,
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

impl Dispatch<wl_callback::WlCallback, ()> for Client {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.frames += 1;
    }
}

delegate_noop!(Client: ignore wl_compositor::WlCompositor);
delegate_noop!(Client: ignore wl_surface::WlSurface);
delegate_noop!(Client: ignore wl_buffer::WlBuffer);
delegate_noop!(Client: ignore ZwpLinuxDmabufV1);
delegate_noop!(Client: ignore ZwpLinuxBufferParamsV1);

fn desc<'a>(buffer: &GbmBuffer, fds: &'a [OwnedFd]) -> DmabufDesc<'a> {
    DmabufDesc {
        width: buffer.size().w as u32,
        height: buffer.size().h as u32,
        fourcc: buffer.format().code as u32,
        modifier: buffer.format().modifier.into(),
        planes: fds
            .iter()
            .enumerate()
            .map(|(i, fd)| DmabufPlane {
                fd: fd.as_fd(),
                offset: buffer.offset(i as i32),
                stride: buffer.stride_for_plane(i as i32),
            })
            .collect(),
        y_inverted: false,
    }
}

/// Whether nobody writes the dmabuf any more.
fn is_drawn(dmabuf: BorrowedFd<'_>) -> bool {
    let mut poll = libc::pollfd {
        fd: dmabuf.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one valid pollfd.
    unsafe { libc::poll(&raw mut poll, 1, 0) > 0 }
}

#[test]
fn a_picture_waits_for_the_client_that_still_draws_it() {
    let (Some(device), Ok(mut vk)) = (
        render_node(),
        VulkanRenderBackend::new(VulkanDevicePreference::HardwareOnly),
    ) else {
        eprintln!("skipping: no render node or no GPU with Vulkan");
        return;
    };
    let gbm = GbmDevice::new(device).expect("gbm");
    let buffer = GbmAllocator::new(gbm, GbmBufferFlags::RENDERING | GbmBufferFlags::LINEAR)
        .create_buffer(SIZE.0, SIZE.1, Fourcc::Xrgb8888, &[Modifier::Linear])
        .expect("gbm buffer");
    let fds: Vec<_> = (0..buffer.plane_count() as i32)
        .map(|i| buffer.fd_for_plane(i).unwrap())
        .collect();

    let comp = HeadlessCompositor::start(1280, 800);
    let conn = Connection::from_socket(UnixStream::connect(&comp.wayland_socket).unwrap()).unwrap();
    let mut queue = conn.new_event_queue::<Client>();
    let qh = queue.handle();
    let _registry = conn.display().get_registry(&qh, ());
    let mut client = Client::default();
    queue.roundtrip(&mut client).unwrap();
    let params = client.dmabuf.as_ref().unwrap().create_params(&qh, ());
    for (i, fd) in fds.iter().enumerate() {
        let (offset, stride) = (buffer.offset(i as i32), buffer.stride_for_plane(i as i32));
        params.add(fd.as_fd(), i as u32, offset, stride, 0, 0);
    }
    let wl_buffer = params.create_immed(
        SIZE.0 as i32,
        SIZE.1 as i32,
        Fourcc::Xrgb8888 as u32,
        Flags::empty(),
        &qh,
        (),
    );
    let surface = client.compositor.as_ref().unwrap().create_surface(&qh, ());

    // Frames on top of each other: each is submitted at once and drawn when the one before is done.
    let output = Rect::new(0.0, 0.0, SIZE.0 as f32, SIZE.1 as f32);
    let graph = RenderGraph::compile(&SceneGraph::new(), output, vec![output]);
    let mut unfinished_commits = 0;
    for frame in 1..=10 {
        for _ in 0..6 {
            vk.render_to_dmabuf(&graph, &desc(&buffer, &fds), 0, Vec::new())
                .expect("a frame");
        }
        surface.attach(Some(&wl_buffer), 0, 0);
        surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
        // This callback belongs to the commit, so it comes only once the commit has been taken.
        surface.frame(&qh, ());
        surface.commit();
        conn.flush().unwrap();
        unfinished_commits += u32::from(!is_drawn(fds[0].as_fd()));
        while client.frames < frame {
            queue.blocking_dispatch(&mut client).unwrap();
        }
        assert!(
            is_drawn(fds[0].as_fd()),
            "commit {frame} was taken before the client's GPU was done"
        );
    }
    if unfinished_commits == 0 {
        eprintln!("nothing was tested: the GPU was done before each commit");
    }
}
