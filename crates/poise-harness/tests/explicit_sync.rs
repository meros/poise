//! Tier 3: `linux-drm-syncobj-v1` explicit sync. A commit must not take effect before the client's
//! GPU has finished the buffer (the acquire point), or a window is shown blank.
//!
//! Needs a DRM render node with syncobj eventfd support; skipped without one (CI, sandboxes).

use std::fs::OpenOptions;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use poise_buffer::{Fourcc, Modifier};
use poise_config::PoiseConfig;
use poise_harness::HeadlessCompositor;
use poise_harness::common::run;
use poise_harness::raw_client::{A, RawClient};
use smithay::backend::allocator::Allocator;
use smithay::backend::allocator::dmabuf::AsDmabuf;
use smithay::backend::allocator::gbm::{GbmAllocator, GbmBufferFlags, GbmDevice};
use smithay::backend::drm::DrmDeviceFd;
use smithay::reexports::drm::control::Device as _;
use smithay::utils::DeviceFd;
use smithay::wayland::drm_syncobj::supports_syncobj_eventfd;
use wayland_client::protocol::{wl_buffer, wl_callback, wl_compositor, wl_registry, wl_surface};
use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1::{Flags, ZwpLinuxBufferParamsV1},
    zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
};
use wayland_protocols::wp::linux_drm_syncobj::v1::client::{
    wp_linux_drm_syncobj_manager_v1::WpLinuxDrmSyncobjManagerV1,
    wp_linux_drm_syncobj_surface_v1::WpLinuxDrmSyncobjSurfaceV1,
    wp_linux_drm_syncobj_timeline_v1::WpLinuxDrmSyncobjTimelineV1,
};

#[derive(Default)]
struct Client {
    compositor: Option<wl_compositor::WlCompositor>,
    dmabuf: Option<ZwpLinuxDmabufV1>,
    syncobj: Option<WpLinuxDrmSyncobjManagerV1>,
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
                "wp_linux_drm_syncobj_manager_v1" => {
                    state.syncobj = Some(registry.bind(name, 1, qh, ()));
                }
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
delegate_noop!(Client: ignore WpLinuxDrmSyncobjManagerV1);
delegate_noop!(Client: ignore WpLinuxDrmSyncobjSurfaceV1);
delegate_noop!(Client: ignore WpLinuxDrmSyncobjTimelineV1);

fn render_node() -> Option<DrmDeviceFd> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/dri/renderD128")
        .ok()?;
    let device = DrmDeviceFd::new(DeviceFd::from(OwnedFd::from(file)));
    supports_syncobj_eventfd(&device).then_some(device)
}

#[test]
fn commit_waits_for_the_acquire_point() {
    let Some(device) = render_node() else {
        eprintln!("skipping: no render node with syncobj eventfd support");
        return;
    };
    let comp = HeadlessCompositor::start_with_syncobj(device.clone());

    let conn = Connection::from_socket(UnixStream::connect(&comp.wayland_socket).unwrap()).unwrap();
    let mut queue = conn.new_event_queue::<Client>();
    let qh = queue.handle();
    let _registry = conn.display().get_registry(&qh, ());
    let mut client = Client::default();
    queue.roundtrip(&mut client).unwrap();

    // A GPU buffer whose rendering is "finished" only when the test signals point 1.
    let gbm = GbmDevice::new(device.clone()).expect("gbm");
    let dmabuf = GbmAllocator::new(gbm, GbmBufferFlags::RENDERING | GbmBufferFlags::LINEAR)
        .create_buffer(64, 64, Fourcc::Argb8888, &[Modifier::Linear])
        .expect("gbm buffer")
        .export()
        .expect("dmabuf");
    let params = client.dmabuf.as_ref().unwrap().create_params(&qh, ());
    for (idx, ((fd, offset), stride)) in dmabuf
        .handles()
        .zip(dmabuf.offsets())
        .zip(dmabuf.strides())
        .enumerate()
    {
        params.add(fd, idx as u32, offset, stride, 0, 0);
    }
    let buffer = params.create_immed(64, 64, Fourcc::Argb8888 as u32, Flags::empty(), &qh, ());

    let syncobj = device.create_syncobj(false).unwrap();
    let syncobj_fd = device.syncobj_to_fd(syncobj, false).unwrap();
    let manager = client.syncobj.as_ref().expect("syncobj manager");
    let timeline = manager.import_timeline(syncobj_fd.as_fd(), &qh, ());
    let surface = client.compositor.as_ref().unwrap().create_surface(&qh, ());
    let sync_surface = manager.get_surface(&surface, &qh, ());

    surface.attach(Some(&buffer), 0, 0);
    surface.damage_buffer(0, 0, 64, 64);
    sync_surface.set_acquire_point(&timeline, 0, 1);
    sync_surface.set_release_point(&timeline, 0, 2);
    surface.frame(&qh, ());
    surface.commit();

    // The frame callback belongs to the commit, so it fires only once the commit has applied.
    let pump = |client: &mut Client, queue: &mut wayland_client::EventQueue<Client>, ms: u64| {
        let end = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < end && client.frames == 0 {
            queue.roundtrip(client).expect("no protocol error");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    pump(&mut client, &mut queue, 300);
    assert_eq!(client.frames, 0, "commit applied before the GPU was done");

    device.syncobj_timeline_signal(&[syncobj], &[1]).unwrap();
    let mut patience = poise_harness::wait::Patience::new();
    while client.frames == 0 && !patience.exhausted() {
        pump(&mut client, &mut queue, 100);
    }
    assert_eq!(
        client.frames, 1,
        "commit never applied after the GPU was done"
    );
}

/// Mesa's Vulkan makes two timelines for each buffer of a window, and new ones at every resize.
/// The compositor imports each into its own file, and must let go of it when the app does.
#[test]
fn destroyed_timelines_leave_nothing_behind() {
    let Some(device) = render_node() else {
        eprintln!("skipping: no render node with syncobj eventfd support");
        return;
    };
    // The compositor's file is this one, and the kernel gives out the lowest free handle, so the
    // next handle tells how many objects the file holds.
    let next_handle = || -> u32 {
        let probe = device.create_syncobj(false).unwrap();
        device.destroy_syncobj(probe).unwrap();
        probe.into()
    };
    let comp = HeadlessCompositor::start_with_syncobj(device.clone());

    let conn = Connection::from_socket(UnixStream::connect(&comp.wayland_socket).unwrap()).unwrap();
    let mut queue = conn.new_event_queue::<Client>();
    let qh = queue.handle();
    let _registry = conn.display().get_registry(&qh, ());
    let mut client = Client::default();
    queue.roundtrip(&mut client).unwrap();
    let manager = client.syncobj.clone().expect("syncobj manager");
    let syncobj = device.create_syncobj(false).unwrap();
    let fd = device.syncobj_to_fd(syncobj, false).unwrap();

    let before = next_handle();
    let timelines: Vec<_> = (0..50)
        .map(|_| manager.import_timeline(fd.as_fd(), &qh, ()))
        .collect();
    queue.roundtrip(&mut client).unwrap();
    assert_eq!(next_handle(), before + 50, "the compositor imported them");
    for timeline in timelines {
        timeline.destroy();
    }
    queue.roundtrip(&mut client).unwrap();
    assert_eq!(next_handle(), before, "objects left in the compositor");
}

/// An app may take the next size while the GPU still draws its last picture. That picture is of the
/// old size, and the layout must not take it for the answer.
#[test]
fn a_picture_from_before_the_ack_does_not_answer_the_resize() {
    let Some(device) = render_node() else {
        eprintln!("skipping: no render node with syncobj eventfd support");
        return;
    };
    let config = PoiseConfig {
        xwayland: poise_config::XwaylandMode::Disable,
        ..PoiseConfig::default()
    };
    let comp = HeadlessCompositor::start_with_syncobj_and_manual_clock(device.clone(), config);
    let mut app = RawClient::connect(&comp.wayland_socket);
    let window = app.window("app");
    let mut other = RawClient::connect(&comp.wayland_socket);
    let beside = other.window("beside");
    run(
        &comp,
        "poise_engine master-stack; poise_layout master_ratio 50",
    );
    // Both answer what they were asked for so far.
    app.roundtrip();
    app.draw(window.surface, 200, 100, 0xff33_66aa);
    app.roundtrip();
    other.roundtrip();
    other.draw(beside.surface, 200, 100, 0xff33_66aa);
    other.roundtrip();
    comp.tick_ms(300.0);
    let held = || {
        let state: serde_json::Value =
            serde_json::from_str(&comp.inspect("overview")).expect("overview json");
        state["settle_held"].as_array().expect("settle_held").len()
    };
    assert_eq!(held(), 0);

    // A picture that the GPU is not done with.
    let gbm = GbmDevice::new(device.clone()).expect("gbm");
    let dmabuf = GbmAllocator::new(gbm, GbmBufferFlags::RENDERING | GbmBufferFlags::LINEAR)
        .create_buffer(64, 64, Fourcc::Argb8888, &[Modifier::Linear])
        .expect("gbm buffer")
        .export()
        .expect("dmabuf");
    let manager = app.global("zwp_linux_dmabuf_v1");
    let params = app.call(manager, "create_params", vec![]);
    let planes = dmabuf.handles().zip(dmabuf.offsets()).zip(dmabuf.strides());
    for (plane, ((fd, offset), stride)) in planes.enumerate() {
        let fd = fd.try_clone_to_owned().expect("fd");
        let layout = [plane as u32, offset, stride, 0, 0].map(A::U);
        let args = std::iter::once(A::Fd(fd)).chain(layout).collect();
        app.call(params, "add", args);
    }
    let format = A::U(Fourcc::Argb8888 as u32);
    let args = vec![A::I(64), A::I(64), format, A::U(0)];
    let buffer = app.call(params, "create_immed", args);
    let syncobj = device.create_syncobj(false).unwrap();
    let fd = device.syncobj_to_fd(syncobj, false).unwrap();
    let manager = app.global("wp_linux_drm_syncobj_manager_v1");
    let timeline = app.call(manager, "import_timeline", vec![A::Fd(fd)]);
    let sync = app.call(manager, "get_surface", vec![A::O(window.surface)]);
    let point = |n| vec![A::O(timeline), A::U(0), A::U(n)];
    app.call(sync, "set_acquire_point", point(1));
    app.call(sync, "set_release_point", point(2));
    let args = vec![A::O(buffer), A::I(0), A::I(0)];
    app.call(window.surface, "attach", args);
    app.call(window.surface, "commit", vec![]);
    app.roundtrip();

    run(&comp, "poise_layout master_ratio +10");
    // It acks at once, and draws later.
    app.roundtrip();
    app.roundtrip();
    other.roundtrip();
    other.draw(beside.surface, 200, 100, 0xff33_66aa);
    other.roundtrip();
    comp.tick_ms(1.0);
    assert_ne!(held(), 0, "the layout waits for the app");
    device
        .syncobj_timeline_signal(&[syncobj], &[1])
        .expect("signal");
    std::thread::sleep(Duration::from_millis(100));
    comp.tick_ms(1.0);
    assert_ne!(held(), 0, "the old picture was taken for the answer");
}
