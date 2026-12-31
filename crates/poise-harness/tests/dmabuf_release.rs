//! Tier 3: a DMA-BUF that a surface replaced goes back to its client (`wl_buffer.release`).
//!
//! Chrome's GPU compositor acknowledges a frame only once the buffer it replaced is released.
//! A buffer held forever stalls it after a couple of frames: its menus (plain `xdg_popup`s on
//! DMA-BUFs) stayed on the first frames of their fade-in, grey translucent boxes.
//!
//! The first test needs a DRM render node to allocate DMA-BUFs, and is skipped without one (CI,
//! sandboxes). The others only look at who holds the buffers: memory files stand in for them.

use std::os::fd::{AsFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use poise_buffer::{Allocator, Dmabuf, Fourcc, GbmAllocator, GbmBufferFlags, GbmDevice, Modifier};
use poise_config::{LookKind, PoiseConfig, XwaylandMode};
use poise_harness::HeadlessCompositor;
use poise_harness::common::render_node;
use poise_harness::raw_client::{A, RawClient};
use poise_render::{RendererPreference, VulkanDevicePreference, VulkanRenderBackend};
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

fn wl_dmabuf(
    client: &Client,
    qh: &QueueHandle<Client>,
    dmabuf: &Dmabuf,
    idx: usize,
) -> wl_buffer::WlBuffer {
    let params = client.dmabuf.as_ref().unwrap().create_params(qh, ());
    for (idx, plane) in dmabuf.planes().iter().enumerate() {
        params.add(
            plane.fd.as_fd(),
            idx as u32,
            plane.offset,
            plane.stride,
            0,
            0,
        );
    }
    let (width, height) = dmabuf.size();
    params.create_immed(
        width as i32,
        height as i32,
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
                .create_buffer((64, 64), Fourcc::Argb8888, &[Modifier::Linear])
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

/// The fade of a resize shows the old picture for half a second. Its buffer goes back long before:
/// Chrome has none left to draw with when its window changes its size again.
#[test]
fn the_old_picture_of_a_resize_comes_back_while_it_fades() {
    for renderer in [RendererPreference::Gles, RendererPreference::Vulkan] {
        let Some(device) = render_node() else {
            eprintln!("skipping: no render node");
            return;
        };
        let Ok(gbm) = GbmDevice::new(device) else {
            eprintln!("skipping: no GBM on the render node");
            return;
        };
        let mut alloc = GbmAllocator::new(gbm, GbmBufferFlags::RENDERING);
        let modifiers = if renderer == RendererPreference::Vulkan {
            // Not every card offers a plain layout there.
            let Ok(vk) = VulkanRenderBackend::new(VulkanDevicePreference::Auto) else {
                eprintln!("skipping: no Vulkan");
                return;
            };
            let formats = vk.dmabuf_formats();
            let argb = formats.iter().filter(|f| f.code == Fourcc::Argb8888);
            argb.map(|f| f.modifier).collect()
        } else {
            vec![Modifier::Linear]
        };
        let comp =
            HeadlessCompositor::start_drawing_on_the_gpu_with_manual_clock(640, 480, renderer);
        let mut client = RawClient::connect(&comp.wayland_socket);
        let window = client.window("app");
        comp.run_command("floating enable, resize set 200 100");
        client.roundtrip();
        let mut draw = |client: &mut RawClient, w: u32, h: u32| {
            let made = alloc.create_buffer((w, h), Fourcc::Argb8888, &modifiers);
            let dmabuf = made.expect("gbm buffer").export().expect("dmabuf");
            let buffer = raw_dmabuf(client, &dmabuf);
            client.call(
                window.surface,
                "attach",
                vec![A::O(buffer), A::I(0), A::I(0)],
            );
            let all = vec![A::I(0), A::I(0), A::I(w as i32), A::I(h as i32)];
            client.call(window.surface, "damage_buffer", all);
            client.call(window.surface, "commit", vec![]);
            client.roundtrip();
            buffer
        };
        let old = draw(&mut client, 200, 100);
        comp.tick_ms(2000.0);
        client.roundtrip();
        assert_eq!(client.count(old, "release"), 0, "on the screen");
        comp.run_command("resize set 400 300");
        client.roundtrip();
        let new = draw(&mut client, 400, 300);
        // The clock stands still while this waits, so the fade is not over.
        comp.tick_ms(16.0);
        assert!(
            client.wait(|c| c.count(old, "release") == 1),
            "{renderer:?}: the old buffer waits for the end of the fade"
        );
        assert_eq!(client.count(new, "release"), 0, "on the screen");
    }
}

/// `dmabuf` as a `wl_buffer` of `client`.
fn raw_dmabuf(client: &mut RawClient, dmabuf: &Dmabuf) -> u32 {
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

const SIDE: i32 = 64;

/// A buffer of the dmabuf protocol. Nothing draws it here, so a memory file will do.
fn stand_in_dmabuf(client: &mut RawClient) -> u32 {
    let len = i64::from(SIDE * SIDE * 4);
    // SAFETY: the name is a C string, and the new descriptor belongs to nobody else.
    let fd = unsafe {
        let fd = libc::memfd_create(c"dmabuf".as_ptr(), libc::MFD_CLOEXEC);
        assert!(fd >= 0, "no memory file");
        assert_eq!(libc::ftruncate(fd, len), 0);
        OwnedFd::from_raw_fd(fd)
    };
    let dmabuf = client.global("zwp_linux_dmabuf_v1");
    let params = client.call(dmabuf, "create_params", vec![]);
    let plane = vec![
        A::Fd(fd),
        A::U(0),
        A::U(0),
        A::U(SIDE as u32 * 4),
        A::U(0),
        A::U(0),
    ];
    client.call(params, "add", plane);
    let format = A::U(Fourcc::Argb8888 as u32);
    let args = vec![A::I(SIDE), A::I(SIDE), format, A::U(0)];
    let buffer = client.call(params, "create_immed", args);
    client.call(params, "destroy", vec![]);
    buffer
}

fn show(client: &mut RawClient, surface: u32, buffer: u32) {
    client.call(surface, "attach", vec![A::O(buffer), A::I(0), A::I(0)]);
    let all = vec![A::I(0), A::I(0), A::I(SIDE), A::I(SIDE)];
    client.call(surface, "damage_buffer", all);
    client.call(surface, "commit", vec![]);
    client.roundtrip();
}

fn with_look(look: LookKind) -> PoiseConfig {
    let mut config = PoiseConfig {
        xwayland: XwaylandMode::Disable,
        ..PoiseConfig::default()
    };
    config.appearance.look = look;
    config
}

/// A client with three buffers, as Chrome: `resize` gives its window another size, it has two
/// frames of the old size under way, and draws no more until it has its buffers back. Nothing
/// else commits or changes. Poise must give back the two that were replaced, also the one that it
/// kept on the screen while it waited for the new size.
fn replaced_buffers_come_back(look: LookKind, animate: bool, before: &[&str], resize: &str) {
    let mut config = with_look(look);
    config.appearance.animate_layout = animate;
    let comp = HeadlessCompositor::start_with_manual_clock(1280, 800, config);
    let run = |command: &str| {
        let reply = comp.run_command(command);
        assert!(reply.contains("\"success\": true"), "{command}: {reply}");
    };
    // It draws once.
    let mut other = RawClient::connect(&comp.wayland_socket);
    other.window("beside");
    let mut client = RawClient::connect(&comp.wayland_socket);
    let window = client.window("three-buffers");
    for command in before {
        run(command);
    }
    client.roundtrip();
    let buffers = [(); 3].map(|()| stand_in_dmabuf(&mut client));
    show(&mut client, window.surface, buffers[0]);
    comp.tick_ms(2000.0);
    client.roundtrip();
    assert_eq!(
        client.count(buffers[0], "release"),
        0,
        "it is on the screen"
    );

    // From here on it does not answer a configure: it cannot draw the new size.
    client.polite = false;
    let told = client.count(window.xdg, "configure");
    run(resize);
    client.roundtrip();
    let now = client.count(window.xdg, "configure");
    assert!(now > told, "{resize} gives the window another size");
    show(&mut client, window.surface, buffers[1]);
    show(&mut client, window.surface, buffers[2]);

    // Past the wait for the client and every animation.
    for _ in 0..40 {
        comp.tick_ms(100.0);
    }
    client.roundtrip();
    let released = buffers.map(|b| client.count(b, "release"));
    assert_eq!(
        released,
        [1, 1, 0],
        "{look:?}, {resize}: releases of the frame at the resize, the next, and the shown one"
    );
}

#[test]
fn the_frame_held_for_another_look_is_released_without_a_commit() {
    replaced_buffers_come_back(LookKind::Edge, true, &[], "poise_look retro");
    replaced_buffers_come_back(LookKind::Retro, true, &[], "poise_look edge");
}

#[test]
fn the_frame_held_for_a_resize_is_released_without_a_commit() {
    for (look, animate) in [
        (LookKind::Retro, true),
        (LookKind::Edge, true),
        (LookKind::Edge, false),
    ] {
        let floating = ["floating enable", "resize set 300 200"];
        replaced_buffers_come_back(look, animate, &floating, "resize set 500 400");
    }
}

#[test]
fn the_frame_held_for_the_stack_zoom_or_a_promotion_is_released_without_a_commit() {
    for (look, animate) in [(LookKind::Retro, true), (LookKind::Edge, false)] {
        let stack = ["poise_engine master-stack"];
        for change in ["poise_layout stack_zoom toggle", "poise_layout promote"] {
            replaced_buffers_come_back(look, animate, &stack, change);
        }
        let zoomed = [
            "poise_engine master-stack",
            "poise_layout stack_zoom toggle",
        ];
        replaced_buffers_come_back(look, animate, &zoomed, "poise_layout promote");
    }
}

/// A client that no layout waits for any more, as it answers too late: its first commit after
/// another resize gives back the frame from before, also where nobody sees the window.
#[test]
fn the_frame_a_slow_hidden_window_held_is_released_by_its_commit() {
    let comp = HeadlessCompositor::start_with_manual_clock(1280, 800, with_look(LookKind::Retro));
    let run = |command: &str| {
        let reply = comp.run_command(command);
        assert!(reply.contains("\"success\": true"), "{command}: {reply}");
    };
    let mut client = RawClient::connect(&comp.wayland_socket);
    let window = client.window("slow");
    run("floating enable");
    run("resize set 300 200");
    client.roundtrip();
    let buffers = [(); 2].map(|()| stand_in_dmabuf(&mut client));
    show(&mut client, window.surface, buffers[0]);
    comp.tick_ms(2000.0);

    client.polite = false;
    run("resize set 400 300");
    for _ in 0..40 {
        comp.tick_ms(100.0);
    }
    run("[app_id=slow] move container to workspace 9");
    comp.tick_ms(1000.0);
    run("[app_id=slow] resize set 500 400");
    comp.tick_ms(1000.0);
    show(&mut client, window.surface, buffers[1]);
    client.roundtrip();
    let released = buffers.map(|b| client.count(b, "release"));
    assert_eq!(released, [1, 0]);
}
