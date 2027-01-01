//! Tier 3: the Sway desktop ecosystem against a headless Poise.
//!
//! A minimal "desktop client" plays the parts of waybar's `wlr/taskbar`
//! (`zwlr_foreign_toplevel_management_v1`), cliphist / `wl-paste --watch`
//! (`zwlr_data_control_v1`) and a video player (`wp_presentation`), next to real `xdg_toplevel`
//! clients from `poise-harness`. Sway IPC parity is checked the way waybar's `sway/*` modules and
//! i3ipc libraries use it.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use poise_harness::common::{find_app, run};
use poise_harness::raw_client::{A, RawClient};
use poise_harness::shm::{shm_buffer, solid};
use poise_harness::{HeadlessCompositor, WaylandTestClient, wait};
use poise_ipc::{EventType, IpcTreeNode, MessageType};
use wayland_client::backend::ObjectId;
use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_registry, wl_seat, wl_shm, wl_shm_pool, wl_surface,
};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop, event_created_child,
};
use wayland_protocols::wp::presentation_time::client::{wp_presentation, wp_presentation_feedback};
use wayland_protocols_wlr::data_control::v1::client::{
    zwlr_data_control_device_v1::{self, ZwlrDataControlDeviceV1},
    zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
    zwlr_data_control_offer_v1::{self, ZwlrDataControlOfferV1},
    zwlr_data_control_source_v1::{self, ZwlrDataControlSourceV1},
};
use wayland_protocols_wlr::foreign_toplevel::v1::client::{
    zwlr_foreign_toplevel_handle_v1::{self, ZwlrForeignToplevelHandleV1},
    zwlr_foreign_toplevel_manager_v1::{self, ZwlrForeignToplevelManagerV1},
};

const TEXT_MIME: &str = "text/plain;charset=utf-8";

#[derive(Debug, Default, Clone)]
struct Toplevel {
    /// Title in the first `done` batch the taskbar saw.
    first_title: Option<String>,
    title: String,
    app_id: String,
    activated: bool,
    fullscreen: bool,
    minimised: bool,
    maximised: bool,
    done: u32,
    closed: bool,
}

#[derive(Default)]
struct DesktopState {
    globals: Vec<String>,
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    seat: Option<wl_seat::WlSeat>,
    toplevel_mgr: Option<ZwlrForeignToplevelManagerV1>,
    presentation: Option<wp_presentation::WpPresentation>,
    data_control: Option<ZwlrDataControlManagerV1>,

    handles: Vec<ZwlrForeignToplevelHandleV1>,
    toplevels: HashMap<ObjectId, Toplevel>,

    offers: HashMap<ObjectId, Vec<String>>,
    selection: Option<ZwlrDataControlOfferV1>,
    selection_events: u32,
    source_payload: Vec<u8>,
    source_sends: u32,

    presented: u32,
    discarded: u32,
}

struct DesktopClient {
    conn: Connection,
    queue: EventQueue<DesktopState>,
    state: DesktopState,
}

impl DesktopClient {
    fn connect(socket: &Path) -> Self {
        let stream = UnixStream::connect(socket).expect("connect wayland socket");
        let conn = Connection::from_socket(stream).expect("wayland connection");
        let mut queue = conn.new_event_queue();
        let qh = queue.handle();
        let _registry = conn.display().get_registry(&qh, ());
        let mut state = DesktopState::default();
        queue.roundtrip(&mut state).expect("registry roundtrip");
        // Second roundtrip delivers toplevels advertised on manager bind.
        queue.roundtrip(&mut state).expect("bind roundtrip");
        Self { conn, queue, state }
    }

    fn pump(&mut self, duration: Duration) {
        let deadline = Instant::now() + duration;
        let mut left = wait::min_roundtrips(duration);
        while left > 0 || Instant::now() < deadline {
            left = left.saturating_sub(1);
            self.queue.roundtrip(&mut self.state).expect("roundtrip");
            std::thread::sleep(Duration::from_millis(8));
        }
    }

    /// Roundtrip until `done` holds; false once the hang guard runs out.
    fn pump_until(&mut self, mut done: impl FnMut(&DesktopState) -> bool) -> bool {
        wait::poll_for(|| {
            self.queue.roundtrip(&mut self.state).expect("roundtrip");
            done(&self.state).then_some(())
        })
        .is_some()
    }

    fn toplevel_by_title(&self, title: &str) -> Option<(ZwlrForeignToplevelHandleV1, Toplevel)> {
        self.state.handles.iter().find_map(|h| {
            let t = self.state.toplevels.get(&h.id())?;
            (t.title == title && !t.closed).then(|| (h.clone(), t.clone()))
        })
    }

    /// Commit a 4x4 shm buffer on a fresh `wl_surface` and return it.
    fn committed_surface(&mut self) -> wl_surface::WlSurface {
        let qh = self.queue.handle();
        let (w, h) = (4i32, 4i32);
        let shm = self.state.shm.as_ref().expect("wl_shm");
        let buffer = shm_buffer(shm, &qh, (w, h), &solid(0xFFFF_FFFF, (w, h)));
        let surface = self
            .state
            .compositor
            .as_ref()
            .expect("wl_compositor")
            .create_surface(&qh, ());
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, w, h);
        surface.commit();
        self.queue.roundtrip(&mut self.state).expect("roundtrip");
        surface
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for DesktopState {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => {
                    state.compositor = Some(registry.bind(name, version.min(4), qh, ()))
                }
                "wl_shm" => state.shm = Some(registry.bind(name, 1, qh, ())),
                "wl_seat" => state.seat = Some(registry.bind(name, 1, qh, ())),
                "zwlr_foreign_toplevel_manager_v1" => {
                    state.toplevel_mgr = Some(registry.bind(name, version.min(3), qh, ()));
                }
                "wp_presentation" => state.presentation = Some(registry.bind(name, 1, qh, ())),
                "zwlr_data_control_manager_v1" => {
                    state.data_control = Some(registry.bind(name, version.min(2), qh, ()));
                }
                _ => {}
            }
            state.globals.push(interface);
        }
    }
}

delegate_noop!(DesktopState: ignore wl_compositor::WlCompositor);
delegate_noop!(DesktopState: ignore wl_shm::WlShm);
delegate_noop!(DesktopState: ignore wl_shm_pool::WlShmPool);
delegate_noop!(DesktopState: ignore wl_buffer::WlBuffer);
delegate_noop!(DesktopState: ignore wl_surface::WlSurface);
delegate_noop!(DesktopState: ignore wl_seat::WlSeat);
delegate_noop!(DesktopState: ignore wp_presentation::WpPresentation);
delegate_noop!(DesktopState: ignore ZwlrDataControlManagerV1);

impl Dispatch<ZwlrForeignToplevelManagerV1, ()> for DesktopState {
    fn event(
        state: &mut Self,
        _: &ZwlrForeignToplevelManagerV1,
        event: zwlr_foreign_toplevel_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwlr_foreign_toplevel_manager_v1::Event::Toplevel { toplevel } = event {
            state.toplevels.insert(toplevel.id(), Toplevel::default());
            state.handles.push(toplevel);
        }
    }

    event_created_child!(DesktopState, ZwlrForeignToplevelManagerV1, [
        zwlr_foreign_toplevel_manager_v1::EVT_TOPLEVEL_OPCODE => (ZwlrForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ZwlrForeignToplevelHandleV1, ()> for DesktopState {
    fn event(
        state: &mut Self,
        handle: &ZwlrForeignToplevelHandleV1,
        event: zwlr_foreign_toplevel_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(t) = state.toplevels.get_mut(&handle.id()) else {
            return;
        };
        match event {
            zwlr_foreign_toplevel_handle_v1::Event::Title { title } => t.title = title,
            zwlr_foreign_toplevel_handle_v1::Event::AppId { app_id } => t.app_id = app_id,
            zwlr_foreign_toplevel_handle_v1::Event::State { state: raw } => {
                let states: Vec<u32> = raw
                    .chunks_exact(4)
                    .map(|c| u32::from_ne_bytes([c[0], c[1], c[2], c[3]]))
                    .collect();
                t.activated =
                    states.contains(&(zwlr_foreign_toplevel_handle_v1::State::Activated as u32));
                t.minimised =
                    states.contains(&(zwlr_foreign_toplevel_handle_v1::State::Minimized as u32));
                t.maximised =
                    states.contains(&(zwlr_foreign_toplevel_handle_v1::State::Maximized as u32));
                t.fullscreen =
                    states.contains(&(zwlr_foreign_toplevel_handle_v1::State::Fullscreen as u32));
            }
            zwlr_foreign_toplevel_handle_v1::Event::Done => {
                t.done += 1;
                t.first_title.get_or_insert_with(|| t.title.clone());
            }
            zwlr_foreign_toplevel_handle_v1::Event::Closed => t.closed = true,
            _ => {}
        }
    }
}

impl Dispatch<ZwlrDataControlDeviceV1, ()> for DesktopState {
    fn event(
        state: &mut Self,
        _: &ZwlrDataControlDeviceV1,
        event: zwlr_data_control_device_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_data_control_device_v1::Event::DataOffer { id } => {
                state.offers.insert(id.id(), Vec::new());
            }
            zwlr_data_control_device_v1::Event::Selection { id } => {
                state.selection = id;
                state.selection_events += 1;
            }
            _ => {}
        }
    }

    event_created_child!(DesktopState, ZwlrDataControlDeviceV1, [
        zwlr_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ZwlrDataControlOfferV1, ()),
    ]);
}

impl Dispatch<ZwlrDataControlOfferV1, ()> for DesktopState {
    fn event(
        state: &mut Self,
        offer: &ZwlrDataControlOfferV1,
        event: zwlr_data_control_offer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwlr_data_control_offer_v1::Event::Offer { mime_type } = event {
            state.offers.entry(offer.id()).or_default().push(mime_type);
        }
    }
}

impl Dispatch<ZwlrDataControlSourceV1, ()> for DesktopState {
    fn event(
        state: &mut Self,
        _: &ZwlrDataControlSourceV1,
        event: zwlr_data_control_source_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwlr_data_control_source_v1::Event::Send { fd, .. } = event {
            let mut file = std::fs::File::from(fd);
            let _ = file.write_all(&state.source_payload);
            state.source_sends += 1;
        }
    }
}

impl Dispatch<wp_presentation_feedback::WpPresentationFeedback, ()> for DesktopState {
    fn event(
        state: &mut Self,
        _: &wp_presentation_feedback::WpPresentationFeedback,
        event: wp_presentation_feedback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wp_presentation_feedback::Event::Presented { .. } => state.presented += 1,
            wp_presentation_feedback::Event::Discarded => state.discarded += 1,
            _ => {}
        }
    }
}

#[test]
fn desktop_ecosystem_globals_are_advertised() {
    let comp = HeadlessCompositor::start(1280, 720);
    let client = WaylandTestClient::connect(&comp.wayland_socket);
    for required in [
        "zwlr_foreign_toplevel_manager_v1",
        "wp_presentation",
        "wp_tearing_control_manager_v1",
        "wp_content_type_manager_v1",
        "wp_color_manager_v1",
        "zwlr_data_control_manager_v1",
        "ext_data_control_manager_v1",
        "wp_security_context_manager_v1",
        "xdg_wm_dialog_v1",
        // Already present before; listed so this test is the desktop-compat checklist.
        "zwlr_layer_shell_v1",
        "ext_session_lock_manager_v1",
        "ext_idle_notifier_v1",
        "zwp_idle_inhibit_manager_v1",
        "zwp_primary_selection_device_manager_v1",
        "wl_data_device_manager",
        "zxdg_output_manager_v1",
    ] {
        assert!(
            client
                .state
                .advertised_globals
                .iter()
                .any(|g| g == required),
            "missing Wayland global `{required}`; advertised: {:?}",
            client.state.advertised_globals
        );
    }
    // With Smithay 0.7.1 this protocol disconnects Chrome at startup; see `DesktopCompatState`.
    assert!(
        !client
            .state
            .advertised_globals
            .iter()
            .any(|g| g == "xdg_toplevel_icon_manager_v1")
    );
}

#[test]
fn wlr_foreign_toplevel_taskbar_lists_activates_and_sees_close() {
    let comp = HeadlessCompositor::start(1280, 720);
    // The taskbar starts first (waybar from poise-session.target), then apps map.
    let mut bar = DesktopClient::connect(&comp.wayland_socket);
    assert!(
        bar.state.toplevel_mgr.is_some(),
        "taskbar must bind the manager"
    );
    let mut alpha = WaylandTestClient::connect(&comp.wayland_socket);
    alpha.open_toplevel("Alpha", "org.poise.alpha");
    let mut beta = WaylandTestClient::connect(&comp.wayland_socket);
    beta.open_toplevel("Beta", "org.poise.beta");

    assert!(
        bar.pump_until(|s| { s.toplevels.values().filter(|t| t.done > 0).count() == 2 }),
        "taskbar must see both toplevels: {:?}",
        bar.state.toplevels
    );
    assert!(
        bar.state
            .toplevels
            .values()
            .all(|t| t.first_title.as_deref() != Some("Untitled")),
        "toplevels must be advertised only once mapped: {:?}",
        bar.state.toplevels
    );
    let (alpha_handle, alpha_info) = bar.toplevel_by_title("Alpha").expect("Alpha listed");
    let (_, beta_info) = bar.toplevel_by_title("Beta").expect("Beta listed");
    assert_eq!(alpha_info.app_id, "org.poise.alpha");
    assert!(beta_info.activated, "newest window is focused");
    assert!(!alpha_info.activated);

    // Click Alpha in the taskbar.
    alpha_handle.activate(bar.state.seat.as_ref().expect("wl_seat"));
    assert!(
        bar.pump_until(|s| {
            s.toplevels
                .values()
                .any(|t| t.title == "Alpha" && t.activated)
                && s.toplevels
                    .values()
                    .any(|t| t.title == "Beta" && !t.activated)
        }),
        "activate must move focus to Alpha: {:?}",
        bar.state.toplevels
    );
    let tree = serde_json::to_value(comp.get_tree()).expect("tree json");
    let focused = find_focused(&tree).expect("a focused node");
    assert_eq!(focused["app_id"], "org.poise.alpha");

    // Taskbar "close" reaches the client as xdg_toplevel.close.
    let (beta_handle, _) = bar.toplevel_by_title("Beta").expect("Beta listed");
    beta_handle.close();
    bar.pump(Duration::from_millis(50));
    beta.pump(Duration::from_millis(100));
    assert!(beta.state.close_requested, "close must reach the client");

    // The client goes away: the taskbar sees `closed`.
    drop(beta);
    assert!(
        bar.pump_until(|s| { s.toplevels.values().any(|t| t.title == "Beta" && t.closed) }),
        "taskbar must see Beta closed"
    );
    alpha.pump(Duration::from_millis(20));
}

/// A taskbar minimises and maximises what floats, and sees it.
#[test]
fn a_taskbar_minimises_and_maximises_a_floating_window() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut bar = DesktopClient::connect(&comp.wayland_socket);
    let mut alpha = WaylandTestClient::connect(&comp.wayland_socket);
    alpha.open_toplevel("Alpha", "org.poise.alpha");
    assert!(bar.pump_until(|s| s.toplevels.values().any(|t| t.done > 0)));
    let (handle, _) = bar.toplevel_by_title("Alpha").expect("Alpha listed");
    // The tile stays.
    handle.set_minimized();
    handle.set_maximized();
    bar.pump(Duration::from_millis(50));
    let (_, info) = bar.toplevel_by_title("Alpha").expect("Alpha listed");
    assert!(!info.minimised && !info.maximised);

    run(&comp, "floating enable");
    for (maximised, minimised) in [(false, true), (false, false), (true, false), (false, false)] {
        match (maximised, minimised) {
            (true, _) => handle.set_maximized(),
            (_, true) => handle.set_minimized(),
            _ => {
                handle.unset_minimized();
                handle.unset_maximized();
            }
        }
        let seen = bar.pump_until(|s| {
            let mut all = s.toplevels.values();
            all.any(|t| (t.maximised, t.minimised) == (maximised, minimised))
        });
        assert!(seen, "{maximised} {minimised}: {:?}", bar.state.toplevels);
        alpha.pump(Duration::from_millis(20));
    }
}

/// As in sway: a click shows a window hidden in the scratchpad, also one inside a container there,
/// and raises a floating window that shows already.
#[test]
fn a_taskbar_click_brings_a_hidden_or_covered_window_forward() {
    const ALPHA: &str = "org.poise.alpha";
    for (what, arrange) in [
        ("hidden", "[app_id=org.poise.alpha] move scratchpad"),
        (
            "hidden in a container",
            "[app_id=org.poise.alpha] focus; splitv; focus parent; move scratchpad; [app_id=org.poise.beta] focus",
        ),
        (
            "covered",
            "[app_id=org.poise.alpha] floating enable; [app_id=org.poise.beta] floating enable; [app_id=org.poise.beta] focus",
        ),
    ] {
        let comp = HeadlessCompositor::start(1280, 720);
        let mut bar = DesktopClient::connect(&comp.wayland_socket);
        let mut alpha = WaylandTestClient::connect(&comp.wayland_socket);
        alpha.open_toplevel("Alpha", ALPHA);
        let mut beta = WaylandTestClient::connect(&comp.wayland_socket);
        beta.open_toplevel("Beta", "org.poise.beta");
        assert!(
            bar.pump_until(|s| s.toplevels.values().filter(|t| t.done > 0).count() == 2),
            "{what}"
        );
        run(&comp, arrange);
        let tree = serde_json::to_value(comp.get_tree()).expect("tree json");
        assert_ne!(
            find_focused(&tree).expect("focus")["app_id"],
            ALPHA,
            "{what}"
        );

        let (handle, _) = bar.toplevel_by_title("Alpha").expect("Alpha listed");
        handle.activate(bar.state.seat.as_ref().expect("wl_seat"));
        assert!(
            bar.pump_until(|s| s
                .toplevels
                .values()
                .any(|t| t.title == "Alpha" && t.activated)),
            "{what}: the click gives the focus"
        );
        let tree = comp.get_tree();
        let json = serde_json::to_value(&tree).expect("tree json");
        assert_eq!(
            find_focused(&json).expect("focus")["app_id"],
            ALPHA,
            "{what}"
        );
        // The last floating container is the topmost one.
        let workspace = shown_workspace(&tree).expect("workspace 1");
        let top = workspace
            .floating_nodes
            .last()
            .expect("a floating container");
        assert!(find_app(top, ALPHA).is_some(), "{what}: on top");
    }
}

fn shown_workspace(node: &IpcTreeNode) -> Option<&IpcTreeNode> {
    if node.node_type == "workspace" && node.name.as_deref() == Some("1") {
        return Some(node);
    }
    node.nodes.iter().find_map(shown_workspace)
}

#[test]
fn wlr_data_control_clipboard_manager_watches_and_reads_selection() {
    let comp = HeadlessCompositor::start(1280, 720);

    // cliphist / `wl-paste --watch`: a data-control device that never has focus.
    let mut watcher = DesktopClient::connect(&comp.wayland_socket);
    let qh = watcher.queue.handle();
    let seat = watcher.state.seat.clone().expect("wl_seat");
    let _watch_device = watcher
        .state
        .data_control
        .as_ref()
        .expect("zwlr_data_control_manager_v1")
        .get_data_device(&seat, &qh, ());
    watcher.pump(Duration::from_millis(30));
    let initial_events = watcher.state.selection_events;

    // `wl-copy`: sets the selection through data-control, without a surface.
    let mut copier = DesktopClient::connect(&comp.wayland_socket);
    copier.state.source_payload = b"hello from poise".to_vec();
    let cqh = copier.queue.handle();
    let manager = copier.state.data_control.clone().expect("data control");
    let source = manager.create_data_source(&cqh, ());
    source.offer(TEXT_MIME.to_string());
    let device = manager.get_data_device(copier.state.seat.as_ref().expect("seat"), &cqh, ());
    device.set_selection(Some(&source));
    copier.pump(Duration::from_millis(30));

    assert!(
        watcher.pump_until(|s| { s.selection_events > initial_events && s.selection.is_some() }),
        "watcher must be told about the new selection"
    );
    let offer = watcher.state.selection.clone().expect("selection offer");
    let mimes = watcher
        .state
        .offers
        .get(&offer.id())
        .cloned()
        .unwrap_or_default();
    assert!(
        mimes.iter().any(|m| m == TEXT_MIME),
        "offer mimes: {mimes:?}"
    );

    // `wl-paste`: receive through a pipe-like socket pair.
    let (mut read_end, write_end) = UnixStream::pair().expect("socket pair");
    offer.receive(TEXT_MIME.to_string(), write_end.as_fd());
    watcher.conn.flush().expect("flush");
    drop(write_end);
    assert!(
        copier.pump_until(|s| s.source_sends > 0),
        "source must be asked to send"
    );
    read_end
        .set_read_timeout(Some(wait::guard()))
        .expect("timeout");
    let mut got = Vec::new();
    read_end.read_to_end(&mut got).expect("read clipboard");
    assert_eq!(got, b"hello from poise");
}

#[test]
fn wp_presentation_feedback_is_presented() {
    let comp = HeadlessCompositor::start(640, 360);
    let mut client = DesktopClient::connect(&comp.wayland_socket);
    let qh = client.queue.handle();
    let surface = client.committed_surface();
    let presentation = client.state.presentation.clone().expect("wp_presentation");
    let _feedback = presentation.feedback(&surface, &qh, ());
    surface.damage_buffer(0, 0, 4, 4);
    surface.commit();
    assert!(
        client.pump_until(|s| s.presented > 0),
        "feedback must be presented (discarded: {})",
        client.state.discarded
    );
}

/// An app that knows the screens hears on which one it was shown.
#[test]
fn a_shown_picture_names_its_screen() {
    let comp = HeadlessCompositor::start(640, 360);
    let mut app = RawClient::connect(&comp.wayland_socket);
    let screen = app.global("wl_output");
    let window = app.window("player");
    let presentation = app.global("wp_presentation");
    let object = app.call(presentation, "feedback", vec![A::O(window.surface)]);
    app.draw(window.surface, 64, 64, 0xffff_0000);
    app.expect(object, "presented");
    assert_eq!(app.expect(object, "sync_output").word(0), screen);
}

#[test]
fn sway_ipc_parity_for_waybar_modules_and_i3ipc_clients() {
    let comp = HeadlessCompositor::start(1280, 720);

    // One socket that subscribes and keeps sending requests (i3ipc, `swaymsg -m`).
    let mut sub = comp.ipc();
    let reply = sub.subscribe(&["window", "workspace"]).expect("subscribe");
    assert!(reply.contains("\"success\": true"), "{reply}");
    let version = sub
        .send(MessageType::GetVersion, &[])
        .expect("request after subscribe");
    assert_eq!(version.msg_type, MessageType::GetVersion as u32);

    // `window new` carries the full container (swayr, i3ipc, waybar sway/window).
    let mut app = WaylandTestClient::connect(&comp.wayland_socket);
    app.open_toplevel("First title", "org.poise.ipc");
    let new_ev = next_event_of(&mut sub, EventType::Window, "new");
    assert!(new_ev["container"]["id"].as_u64().is_some(), "{new_ev}");
    assert_eq!(new_ev["container"]["type"], "con");

    // Title changes emit `window title` (waybar sway/window refreshes on it).
    app.state
        .toplevel
        .as_ref()
        .expect("toplevel")
        .set_title("Second title".to_string());
    // Without a commit: the picture is the same.
    app.conn.flush().expect("flush");
    // The first `title` event (Untitled -> "First title") came with the initial commit.
    let title_ev = next_event_where(&mut sub, EventType::Window, "title", |ev| {
        ev["container"]["name"] == "Second title"
    });
    assert_eq!(title_ev["container"]["app_id"], "org.poise.ipc");

    // `workspace focus` carries the full workspace node with num/output.
    let _ = comp.run_command("workspace 3");
    let ws_ev = next_event_of(&mut sub, EventType::Workspace, "focus");
    assert_eq!(ws_ev["current"]["name"], "3");
    assert_eq!(ws_ev["current"]["num"], 3);
    assert_eq!(ws_ev["current"]["type"], "workspace");
    assert_eq!(ws_ev["current"]["output"], "HEADLESS-1");

    // What is gone still comes with its full node: swayipc clients reconnect without an `id`.
    drop(app);
    let close_ev = next_event_of(&mut sub, EventType::Window, "close");
    assert_eq!(close_ev["container"]["id"], new_ev["container"]["id"]);
    assert_eq!(close_ev["container"]["app_id"], "org.poise.ipc");
    let _ = comp.run_command("workspace 4");
    let empty_ev = next_event_where(&mut sub, EventType::Workspace, "empty", |ev| {
        ev["current"]["name"] == "3"
    });
    assert_eq!(empty_ev["current"]["id"], ws_ev["current"]["id"]);
    assert_eq!(empty_ev["current"]["output"], "HEADLESS-1");

    // waybar sway/workspaces parses GET_TREE workspace nodes.
    let tree = serde_json::to_value(comp.get_tree()).expect("tree");
    let ws_nodes: Vec<&serde_json::Value> = tree["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|o| o["name"] != "__i3")
        .flat_map(|o| o["nodes"].as_array().unwrap())
        .collect();
    assert!(
        ws_nodes
            .iter()
            .all(|w| w["num"].is_i64() && w["output"].is_string())
    );

    // waybar sway/language reads real XKB layout descriptions.
    let inputs = comp
        .ipc()
        .send(MessageType::GetInputs, &[])
        .expect("get_inputs");
    let inputs: serde_json::Value = serde_json::from_slice(&inputs.payload).expect("json");
    let kbd = inputs
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["type"] == "keyboard")
        .expect("keyboard input");
    assert_eq!(kbd["xkb_layout_names"][0], "English (US)");
    assert_eq!(kbd["xkb_active_layout_name"], "English (US)");
    assert_eq!(kbd["xkb_active_layout_index"], 0);

    // waybar sway/mode: binding modes are unique.
    let modes = comp
        .ipc()
        .send(MessageType::GetBindingModes, &[])
        .expect("modes");
    let modes: Vec<String> = serde_json::from_slice(&modes.payload).expect("json");
    let mut dedup = modes.clone();
    dedup.dedup();
    assert_eq!(modes, dedup);
    assert_eq!(modes[0], "default");
}

fn next_event_of(sub: &mut poise_ipc::IpcClient, ty: EventType, change: &str) -> serde_json::Value {
    next_event_where(sub, ty, change, |_| true)
}

fn next_event_where(
    sub: &mut poise_ipc::IpcClient,
    ty: EventType,
    change: &str,
    accept: impl Fn(&serde_json::Value) -> bool,
) -> serde_json::Value {
    for _ in 0..32 {
        let ev = sub.next_event().expect("ipc event");
        if ev.msg_type != ty as u32 {
            continue;
        }
        let body: serde_json::Value = serde_json::from_slice(&ev.payload).expect("event json");
        if body["change"] == change && accept(&body) {
            return body;
        }
    }
    panic!("no {ty:?} `{change}` event");
}

fn find_focused(node: &serde_json::Value) -> Option<&serde_json::Value> {
    if node["focused"] == true {
        return Some(node);
    }
    for key in ["nodes", "floating_nodes"] {
        if let Some(children) = node[key].as_array() {
            for child in children {
                if let Some(found) = find_focused(child) {
                    return Some(found);
                }
            }
        }
    }
    None
}

#[test]
fn sway_seat_cursor_move_and_set_move_the_pointer() {
    let comp = HeadlessCompositor::start(1280, 720);
    let pointer = || -> (f64, f64) {
        let input: serde_json::Value =
            serde_json::from_str(&comp.inspect("input")).expect("inspect json");
        (
            input["pointer"]["x"].as_f64().expect("x"),
            input["pointer"]["y"].as_f64().expect("y"),
        )
    };

    let reply = comp.run_command("seat - cursor set 100 200");
    assert!(reply.contains("\"success\": true"), "{reply}");
    assert_eq!(pointer(), (100.0, 200.0));

    let reply = comp.run_command("seat seat0 cursor move 15 -20");
    assert!(reply.contains("\"success\": true"), "{reply}");
    assert_eq!(pointer(), (115.0, 180.0));

    // Clamped to the output layout, like real motion.
    let _ = comp.run_command("seat - cursor move 100000 0");
    let (x, y) = pointer();
    assert!(x < 1280.0 && y == 180.0, "({x}, {y})");
}

/// `mouse_warping container`: as in sway, the pointer goes to the window that a click in a taskbar
/// gives the focus.
#[test]
fn the_pointer_follows_a_taskbar_click() {
    let mut config = HeadlessCompositor::plain_config();
    config.mouse_warping = poise_config::MouseWarping::Container;
    let comp = HeadlessCompositor::start_with_config(1280, 720, config);
    let mut bar = DesktopClient::connect(&comp.wayland_socket);
    let mut alpha = WaylandTestClient::connect(&comp.wayland_socket);
    alpha.open_toplevel("Alpha", "org.poise.alpha");
    let mut beta = WaylandTestClient::connect(&comp.wayland_socket);
    beta.open_toplevel("Beta", "org.poise.beta");
    assert!(bar.pump_until(|s| s.toplevels.values().filter(|t| t.done > 0).count() == 2));
    let pointer = || {
        let input: serde_json::Value = serde_json::from_str(&comp.inspect("input")).expect("json");
        (
            input["pointer"]["x"].as_f64(),
            input["pointer"]["y"].as_f64(),
        )
    };
    run(&comp, "seat - cursor set 1000 100");
    assert_eq!(pointer(), (Some(1000.0), Some(100.0)));

    let (handle, _) = bar.toplevel_by_title("Alpha").expect("Alpha listed");
    handle.activate(bar.state.seat.as_ref().expect("wl_seat"));
    assert!(
        bar.pump_until(|s| { (s.toplevels.values()).any(|t| t.title == "Alpha" && t.activated) })
    );
    wait::wait_for("the pointer on Alpha", || {
        pointer() == (Some(320.0), Some(360.0))
    });
}
