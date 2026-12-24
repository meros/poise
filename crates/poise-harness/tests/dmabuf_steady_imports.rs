//! Tier 3: a window cycling through its DMA-BUFs costs one GLES import per buffer, then none.
//!
//! Every commit gets a new buffer id in Poise, and each frame asks the renderer for the
//! buffer's texture; the renderer keeps one texture per DMA-BUF, so only a buffer it has not
//! seen is imported (`dmabuf_imports` in the debug dump). Each import binds the buffer into
//! the GPU's address space, which every later submit locks (docs/history/efficiency.md, the
//! freezes), so a steady window must add none. Buffers the client destroys must also leave the set
//! the count is kept with.
//!
//! Draws on the GPU's render node at 60 Hz, as the DRM backend does; skipped without one.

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
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

const SIZE: i32 = 256;

#[derive(Default)]
struct Client {
    compositor: Option<wl_compositor::WlCompositor>,
    dmabuf: Option<ZwpLinuxDmabufV1>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    configured: Option<u32>,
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
                "xdg_wm_base" => state.wm_base = Some(registry.bind(name, 1, qh, ())),
                _ => {}
            }
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for Client {
    fn event(
        _: &mut Self,
        base: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            base.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for Client {
    fn event(
        state: &mut Self,
        _: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            state.configured = Some(serial);
        }
    }
}

delegate_noop!(Client: ignore wl_compositor::WlCompositor);
delegate_noop!(Client: ignore wl_surface::WlSurface);
delegate_noop!(Client: ignore wl_buffer::WlBuffer);
delegate_noop!(Client: ignore ZwpLinuxDmabufV1);
delegate_noop!(Client: ignore ZwpLinuxBufferParamsV1);
delegate_noop!(Client: ignore xdg_toplevel::XdgToplevel);

fn render_node() -> Option<DrmDeviceFd> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/dri/renderD128")
        .ok()?;
    Some(DrmDeviceFd::new(DeviceFd::from(OwnedFd::from(file))))
}

fn wl_dmabuf(client: &Client, qh: &QueueHandle<Client>, dmabuf: &Dmabuf) -> wl_buffer::WlBuffer {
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
        (),
    )
}

fn imports(comp: &HeadlessCompositor) -> (u64, u64) {
    let dump: serde_json::Value =
        serde_json::from_str(&comp.run_command("poise_debug_dump")).expect("debug dump json");
    let backend = &dump["backend"];
    (
        backend["dmabuf_imports"].as_u64().expect("dmabuf_imports"),
        backend["dmabufs_known"].as_u64().expect("dmabufs_known"),
    )
}

#[test]
fn a_window_cycling_its_dmabufs_imports_each_once() {
    let Some(device) = render_node() else {
        eprintln!("skipping: no render node");
        return;
    };
    let Ok(gbm) = GbmDevice::new(device) else {
        eprintln!("skipping: no GBM on the render node");
        return;
    };
    let mut alloc = GbmAllocator::new(gbm, GbmBufferFlags::RENDERING | GbmBufferFlags::LINEAR);
    let mut make = || -> Dmabuf {
        alloc
            .create_buffer(
                SIZE as u32,
                SIZE as u32,
                Fourcc::Argb8888,
                &[Modifier::Linear],
            )
            .expect("gbm buffer")
            .export()
            .expect("dmabuf")
    };

    let comp = HeadlessCompositor::start_drawing_on_the_gpu(1280, 800);
    let conn = Connection::from_socket(UnixStream::connect(&comp.wayland_socket).unwrap()).unwrap();
    let mut queue = conn.new_event_queue::<Client>();
    let qh = queue.handle();
    let _registry = conn.display().get_registry(&qh, ());
    let mut client = Client::default();
    queue.roundtrip(&mut client).unwrap();

    let surface = client.compositor.as_ref().unwrap().create_surface(&qh, ());
    let xdg = client
        .wm_base
        .as_ref()
        .expect("xdg_wm_base")
        .get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg.get_toplevel(&qh, ());
    toplevel.set_app_id("dmabuf-steady".into());
    surface.commit();
    let mut patience = poise_harness::wait::Patience::new();
    while client.configured.is_none() && !patience.exhausted() {
        queue.roundtrip(&mut client).expect("no protocol error");
    }
    xdg.ack_configure(client.configured.expect("the window was configured"));

    // Three buffers, as a GL client double- or triple-buffers, shown in turn on every frame.
    let mut cycle = |client: &mut Client, buffers: &[wl_buffer::WlBuffer], frames: usize| {
        for i in 0..frames {
            surface.attach(Some(&buffers[i % buffers.len()]), 0, 0);
            surface.damage_buffer(0, 0, SIZE, SIZE);
            surface.commit();
            queue.roundtrip(client).expect("no protocol error");
            // A frame is drawn at most once per 60 Hz refresh: let each commit be drawn.
            std::thread::sleep(Duration::from_millis(20));
        }
    };

    let first: Vec<Dmabuf> = (0..3).map(|_| make()).collect();
    let buffers: Vec<_> = first.iter().map(|d| wl_dmabuf(&client, &qh, d)).collect();
    cycle(&mut client, &buffers, 6);
    let (warm, known) = imports(&comp);
    assert_eq!(
        warm, 3,
        "each of the three buffers imported once while warming up"
    );
    assert_eq!(known, 3);

    cycle(&mut client, &buffers, 60);
    let (steady, _) = imports(&comp);
    assert_eq!(steady, warm, "60 steady frames imported again");

    // The client replaces its buffers (a resize does): the new ones are imported once each,
    // and the destroyed ones leave the set.
    for buffer in &buffers {
        buffer.destroy();
    }
    drop(first);
    let second: Vec<Dmabuf> = (0..3).map(|_| make()).collect();
    let buffers: Vec<_> = second.iter().map(|d| wl_dmabuf(&client, &qh, d)).collect();
    cycle(&mut client, &buffers, 30);
    let (after, known) = imports(&comp);
    assert_eq!(after, 6, "the three new buffers imported once each");
    assert!(
        known <= 3 + 1,
        "destroyed buffers left the set (it holds {known})"
    );
}

/// A window that drew on the GPU fades out from its last DMA-BUF, though the client destroyed that
/// first, and then nothing holds it.
#[test]
fn the_dmabuf_of_a_window_that_closed_goes_after_its_fade() {
    let Some(gbm) = render_node().and_then(|d| GbmDevice::new(d).ok()) else {
        eprintln!("skipping: no GBM on a render node");
        return;
    };
    let mut alloc = GbmAllocator::new(gbm, GbmBufferFlags::RENDERING | GbmBufferFlags::LINEAR);
    let size = SIZE as u32;
    let dmabuf = alloc
        .create_buffer(size, size, Fourcc::Argb8888, &[Modifier::Linear])
        .expect("gbm buffer")
        .export()
        .expect("dmabuf");

    let comp = HeadlessCompositor::start_drawing_on_the_gpu_with(1280, 800, |config| {
        config.appearance.animate_layout = true;
        config.appearance.animation_duration_ms = 3000.0;
    });
    let held = || {
        let dump: serde_json::Value =
            serde_json::from_str(&comp.run_command("poise_debug_dump")).expect("debug dump json");
        ["closing_pictures", "client_textures", "client_buffers"]
            .map(|what| dump["backend"][what].as_u64().expect(what))
    };
    let conn = Connection::from_socket(UnixStream::connect(&comp.wayland_socket).unwrap()).unwrap();
    let mut queue = conn.new_event_queue::<Client>();
    let qh = queue.handle();
    let _registry = conn.display().get_registry(&qh, ());
    let mut client = Client::default();
    queue.roundtrip(&mut client).unwrap();
    let surface = client.compositor.as_ref().unwrap().create_surface(&qh, ());
    let wm_base = client.wm_base.as_ref().expect("xdg_wm_base");
    let xdg = wm_base.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg.get_toplevel(&qh, ());
    surface.commit();
    let mut patience = poise_harness::wait::Patience::new();
    while client.configured.is_none() && !patience.exhausted() {
        queue.roundtrip(&mut client).expect("no protocol error");
    }
    xdg.ack_configure(client.configured.expect("the window was configured"));
    let buffer = wl_dmabuf(&client, &qh, &dmabuf);
    surface.attach(Some(&buffer), 0, 0);
    surface.damage_buffer(0, 0, SIZE, SIZE);
    surface.commit();
    let mut wait_for = |client: &mut Client, what: &str, ok: &dyn Fn([u64; 3]) -> bool| {
        let mut patience = poise_harness::wait::Patience::new();
        while !ok(held()) {
            assert!(!patience.exhausted(), "{what}: {:?}", held());
            queue.roundtrip(client).expect("no protocol error");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    wait_for(&mut client, "drawn", &|h| h == [0, 1, 1]);
    buffer.destroy();
    toplevel.destroy();
    xdg.destroy();
    surface.destroy();
    wait_for(&mut client, "fades", &|h| h[0] == 1 && h[1] == 1);
    wait_for(&mut client, "gone", &|h| h == [0, 0, 0]);
}
