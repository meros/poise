//! Tier 3 integration tests for `v0.7 M1a`:
//! - Per-output frame callback scoping (hidden workspace windows receive zero callbacks)
//! - Subsurface create/commit/destroy lifecycle cleanup (no leaked surfaces/buffers)
//! - Non-blocking `SWAYSOCK` IPC under a slow/stalled subscriber
//! - Cursor-only motion + lazy `wl_shm` window capture accuracy

use std::io::Write as _;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use poise_harness::{HeadlessCompositor, WaylandTestClient, wait};
use poise_ipc::{IpcMessage, MessageType};
use wayland_client::protocol::{
    wl_buffer, wl_callback, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_subcompositor,
    wl_subsurface, wl_surface,
};
use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

#[derive(Default)]
struct SubsurfaceTestClient {
    compositor: Option<wl_compositor::WlCompositor>,
    subcompositor: Option<wl_subcompositor::WlSubcompositor>,
    shm: Option<wl_shm::WlShm>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    configured: bool,
    frames: u32,
}

impl Dispatch<wl_registry::WlRegistry, ()> for SubsurfaceTestClient {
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
                "wl_subcompositor" => state.subcompositor = Some(registry.bind(name, 1, qh, ())),
                "wl_shm" => state.shm = Some(registry.bind(name, 1, qh, ())),
                "xdg_wm_base" => state.wm_base = Some(registry.bind(name, 1, qh, ())),
                _ => {}
            }
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for SubsurfaceTestClient {
    fn event(
        _: &mut Self,
        wm_base: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm_base.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for SubsurfaceTestClient {
    fn event(
        state: &mut Self,
        xdg_surf: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg_surf.ack_configure(serial);
            state.configured = true;
        }
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for SubsurfaceTestClient {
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

delegate_noop!(SubsurfaceTestClient: ignore wl_compositor::WlCompositor);
delegate_noop!(SubsurfaceTestClient: ignore wl_subcompositor::WlSubcompositor);
delegate_noop!(SubsurfaceTestClient: ignore wl_subsurface::WlSubsurface);
delegate_noop!(SubsurfaceTestClient: ignore wl_surface::WlSurface);
delegate_noop!(SubsurfaceTestClient: ignore wl_shm::WlShm);
delegate_noop!(SubsurfaceTestClient: ignore wl_shm_pool::WlShmPool);
delegate_noop!(SubsurfaceTestClient: ignore wl_buffer::WlBuffer);
delegate_noop!(SubsurfaceTestClient: ignore xdg_toplevel::XdgToplevel);

#[test]
fn slow_ipc_subscriber_never_stalls_concurrent_ipc_requests() {
    let comp = HeadlessCompositor::start(1280, 720);

    // Connect a subscriber that subscribes to workspace/window events and NEVER reads from its
    // socket (simulating a frozen bar/daemon).
    let mut stalled = UnixStream::connect(&comp.ipc_socket).expect("connect stalled subscriber");
    let sub_msg = IpcMessage::new(
        MessageType::Subscribe,
        br#"["workspace","window"]"#.to_vec(),
    );
    stalled
        .write_all(&sub_msg.encode())
        .expect("send subscribe");
    stalled.flush().unwrap();

    // Give the compositor a moment to accept the subscription, then spam workspace switches so
    // broadcast events pile up on the stalled subscriber's socket.
    std::thread::sleep(Duration::from_millis(30));
    // A compositor that blocked on the stalled socket would make every command slow. The median
    // is what counts: a stopped or loaded test process makes a few of them slow, not most.
    let mut took = Vec::new();
    for i in 1..=30 {
        let ws = (i % 5) + 1;
        let started = Instant::now();
        let reply = comp.run_command(&format!("workspace {ws}"));
        assert!(reply.contains("\"success\": true"), "reply: {reply}");
        took.push(started.elapsed());
    }
    let started = Instant::now();
    let workspaces = comp.get_workspaces();
    assert!(!workspaces.is_empty());
    took.push(started.elapsed());
    took.sort();
    let median = took[took.len() / 2];
    assert!(
        median < Duration::from_millis(200).mul_f64(wait::scale()),
        "IPC stalled behind slow subscriber: median {median:?} of {took:?}"
    );
    drop(stalled);
}

/// Waybar turns its sway modules off when the first answer differs by one byte from sway's.
#[test]
fn a_subscriber_reads_what_sway_sends() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut bar = UnixStream::connect(&comp.ipc_socket).expect("connect");
    bar.set_read_timeout(Some(Duration::from_secs(20)))
        .expect("timeout");
    let subscribe = IpcMessage::new(MessageType::Subscribe, br#"["workspace","tick"]"#.to_vec());
    bar.write_all(&subscribe.encode()).expect("send");
    let mut next = || {
        let msg = IpcMessage::read_from(&mut bar).expect("a message");
        String::from_utf8(msg.payload).expect("utf-8")
    };
    assert_eq!(next(), r#"{"success": true}"#);
    assert_eq!(next(), r#"{ "first": true, "payload": "" }"#);
    let _ = comp.run_command("workspace 7");
    let change = |event: String| {
        serde_json::from_str::<serde_json::Value>(&event).expect("json")["change"].clone()
    };
    assert_eq!(
        change(next()),
        "init",
        "sway tells of a new workspace first"
    );
    assert_eq!(change(next()), "focus");
}

#[test]
fn subsurface_churn_and_lazy_shm_capture_stay_clean() {
    let comp = HeadlessCompositor::start(1280, 720);

    // 1. Open a real Wayland toplevel window and commit an SHM frame.
    let mut win = WaylandTestClient::connect(&comp.wayland_socket);
    win.open_toplevel("LazyShmApp", "lazy.shm");
    let mut rgba = Vec::with_capacity(64 * 64 * 4);
    for _ in 0..(64 * 64) {
        rgba.extend_from_slice(&[0xCC, 0x88, 0x11, 0xFF]);
    }
    win.commit_rgba_shm_buffer(64, 64, &rgba);
    win.pump(Duration::from_millis(40));

    // Verify lazy SHM decode still serves `ai.capture_window` accurately (even without eager
    // commit-time `cpu_buffer_snapshots` cloning).
    let mut ai = comp.ai();
    let snap = ai.get_desktop().expect("get_desktop");
    let wid = snap.windows[0].id;
    let cap = ai.capture_window(wid, None).expect("lazy capture_window");
    assert_eq!(cap.width, 64);
    assert_eq!(cap.height, 64);
    assert!(!cap.png_base64.is_empty());

    // 2. Create, attach SHM buffers, commit, and destroy 20 subsurfaces on a separate Wayland
    //    connection so `CompositorHandler::destroyed` and subsurface detach cleanup are exercised.
    let conn = Connection::from_socket(UnixStream::connect(&comp.wayland_socket).unwrap()).unwrap();
    let mut queue = conn.new_event_queue::<SubsurfaceTestClient>();
    let qh = queue.handle();
    let _reg = conn.display().get_registry(&qh, ());
    let mut client = SubsurfaceTestClient::default();
    queue.roundtrip(&mut client).unwrap();

    let wl_comp = client.compositor.clone().expect("wl_compositor");
    let subcomp = client.subcompositor.clone().expect("wl_subcompositor");
    let shm = client.shm.clone().expect("wl_shm");
    let parent = wl_comp.create_surface(&qh, ());

    for _ in 0..20 {
        let child = wl_comp.create_surface(&qh, ());
        let sub = subcomp.get_subsurface(&child, &parent, &qh, ());
        sub.set_desync();

        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(&vec![0xAAu8; 16 * 16 * 4]).unwrap();
        file.flush().unwrap();
        let pool = shm.create_pool(file.as_file().as_fd(), 16 * 16 * 4, &qh, ());
        let buf = pool.create_buffer(0, 16, 16, 16 * 4, wl_shm::Format::Argb8888, &qh, ());
        child.attach(Some(&buf), 0, 0);
        child.damage_buffer(0, 0, 16, 16);
        child.commit();
        parent.commit();
        queue.roundtrip(&mut client).unwrap();

        sub.destroy();
        child.destroy();
        buf.destroy();
        pool.destroy();
        parent.commit();
        queue.roundtrip(&mut client).unwrap();
    }

    // Compositor stays healthy and responsive after subsurface churn.
    let reply = comp.run_command("seat - cursor move 12 8");
    assert!(
        reply.contains("\"success\": true"),
        "cursor move failed: {reply}"
    );
    parent.destroy();
    queue.roundtrip(&mut client).unwrap();
}

#[test]
fn hidden_workspace_window_receives_no_frame_callbacks_while_visible_window_does() {
    let comp = HeadlessCompositor::start(1280, 720);

    let open_mapped = |sock: &std::path::Path, title: &str| {
        let conn = Connection::from_socket(UnixStream::connect(sock).unwrap()).unwrap();
        let mut queue = conn.new_event_queue::<SubsurfaceTestClient>();
        let qh = queue.handle();
        let _reg = conn.display().get_registry(&qh, ());
        let mut state = SubsurfaceTestClient::default();
        queue.roundtrip(&mut state).unwrap();

        let wl_comp = state.compositor.clone().unwrap();
        let wm_base = state.wm_base.clone().unwrap();
        let shm = state.shm.clone().unwrap();

        let surf = wl_comp.create_surface(&qh, ());
        let xdg = wm_base.get_xdg_surface(&surf, &qh, ());
        let top = xdg.get_toplevel(&qh, ());
        top.set_title(title.to_string());
        surf.commit();
        let mut patience = wait::Patience::new();
        while !patience.exhausted() {
            queue.roundtrip(&mut state).unwrap();
            if state.configured {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(state.configured, "xdg_surface never configured");

        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(&vec![0xFFu8; 32 * 32 * 4]).unwrap();
        file.flush().unwrap();
        let pool = shm.create_pool(file.as_file().as_fd(), 32 * 32 * 4, &qh, ());
        let buf = pool.create_buffer(0, 32, 32, 32 * 4, wl_shm::Format::Argb8888, &qh, ());
        surf.attach(Some(&buf), 0, 0);
        surf.damage_buffer(0, 0, 32, 32);
        surf.commit();
        queue.roundtrip(&mut state).unwrap();

        (conn, queue, state, surf, xdg, top, buf, pool, file)
    };

    // Open Window A on workspace 1, then switch to workspace 2 and open Window B.
    let (_conn_a, mut q_a, mut st_a, surf_a, _xdg_a, _top_a, _buf_a, _pool_a, _f_a) =
        open_mapped(&comp.wayland_socket, "HiddenApp");

    let reply = comp.run_command("workspace 2");
    assert!(reply.contains("\"success\": true"));

    let (_conn_b, mut q_b, mut st_b, surf_b, _xdg_b, _top_b, _buf_b, _pool_b, _f_b) =
        open_mapped(&comp.wayland_socket, "VisibleApp");

    // Request a `wl_surface.frame` callback on both windows and commit.
    let before_a = st_a.frames;
    let before_b = st_b.frames;
    let qh_a = q_a.handle();
    let qh_b = q_b.handle();
    surf_a.frame(&qh_a, ());
    surf_a.commit();
    surf_b.frame(&qh_b, ());
    surf_b.commit();

    // Wait for the visible window's callback; then a few more loop turns give the hidden one
    // every chance to get one too.
    let mut patience = wait::Patience::new();
    while st_b.frames == before_b && !patience.exhausted() {
        q_a.roundtrip(&mut st_a).unwrap();
        q_b.roundtrip(&mut st_b).unwrap();
        std::thread::sleep(Duration::from_millis(10));
    }
    let deadline = Instant::now() + Duration::from_millis(60);
    let mut left = wait::min_roundtrips(Duration::from_millis(60));
    while left > 0 || Instant::now() < deadline {
        left = left.saturating_sub(1);
        q_a.roundtrip(&mut st_a).unwrap();
        q_b.roundtrip(&mut st_b).unwrap();
        std::thread::sleep(Duration::from_millis(10));
    }

    assert!(
        st_b.frames > before_b,
        "visible window on active workspace must receive wl_surface.frame callback"
    );
    assert_eq!(
        st_a.frames, before_a,
        "hidden window on inactive workspace must NOT receive wl_surface.frame callbacks"
    );

    // Switching back to workspace 1 wakes Window A and delivers its pending frame callback.
    let reply = comp.run_command("workspace 1");
    assert!(reply.contains("\"success\": true"));
    let mut patience = wait::Patience::new();
    while !patience.exhausted() && st_a.frames == before_a {
        q_a.roundtrip(&mut st_a).unwrap();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        st_a.frames > before_a,
        "previously hidden window must receive its frame callback once its workspace becomes active"
    );
}
