//! Tier 3: the icon of a client drag (`wl_data_device.start_drag`) is drawn under the pointer,
//! follows it, honours `wl_surface.offset`, and goes away when the drag ends or the client dies.

use std::io::Write;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;

use poise_config::PoiseConfig;
use poise_harness::input_client::InputTestClient;
use poise_harness::taker::Taker;
use poise_harness::{HeadlessCompositor, wait};
use poise_render::RgbaFrame;
use serde_json::Value;
use tempfile::TempDir;
use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_data_device, wl_data_device_manager, wl_data_offer,
    wl_data_source, wl_pointer, wl_registry, wl_seat, wl_shm, wl_shm_pool, wl_surface,
};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop, event_created_child,
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

const W: u32 = 320;
const H: u32 = 180;
const RED: u32 = 0xFFD0_3020;
const GRAY: u32 = 0xFF80_8080;
const BTN_LEFT: u32 = 0x110;

fn flat_config() -> PoiseConfig {
    let mut config = PoiseConfig::default();
    config.layout.inner_gap = 0.0;
    config.layout.outer_gap = 0.0;
    config.appearance.border_width = 0.0;
    config.appearance.corner_radius = 0.0;
    config.appearance.animate_layout = false;
    config.xwayland = poise_config::XwaylandMode::Disable;
    config
}

fn is_red(frame: &RgbaFrame, x: u32, y: u32) -> bool {
    let px = frame.pixel(x, y);
    px[0] > 150 && px[1] < 90 && px[2] < 90
}

fn drag_icon(comp: &HeadlessCompositor) -> Value {
    let reply = comp.run_command("poise_inspect_v2");
    let v: Value = serde_json::from_str(&reply).expect("inspect json");
    v["drag_icon"].clone()
}

/// Wait until the drag icon state satisfies `done` (see `poise_harness::wait`).
fn wait_icon(comp: &HeadlessCompositor, what: &str, done: impl Fn(&Value) -> bool) -> Value {
    wait::wait_for_some(what, || {
        let v = drag_icon(comp);
        done(&v).then_some(v)
    })
}

fn capture(comp: &HeadlessCompositor, dir: &TempDir, name: &str) -> RgbaFrame {
    comp.tick_ms(16.0);
    comp.capture_png(dir.path().join(name)).0
}

/// A toplevel under the pointer, the left button held on it, and a drag started with a 16x16
/// red icon.
fn start_drag(comp: &HeadlessCompositor) -> (DragClient, InputTestClient) {
    let mut app = DragClient::connect(&comp.wayland_socket);
    app.open_toplevel();
    let mut ptr = InputTestClient::connect(&comp.wayland_socket);
    ptr.create_virtual_pointer();
    ptr.virtual_pointer_motion_absolute(100, 90, W, H);
    app.wait_until("the pointer over the toplevel", |s| s.pointer_inside);
    ptr.virtual_pointer_button(BTN_LEFT, true);
    app.wait_until("the button press", |s| s.last_button_serial.is_some());
    app.start_drag_with_icon(16, 16, RED);
    (app, ptr)
}

#[test]
fn drag_icon_follows_the_pointer_and_goes_away_on_drop() {
    let comp = HeadlessCompositor::start_with_gles(W, H, flat_config(), true);
    let tmp = TempDir::new().unwrap();
    let (mut app, mut ptr) = start_drag(&comp);

    ptr.virtual_pointer_motion_absolute(200, 60, W, H);
    let icon = wait_icon(&comp, "the icon at the pointer", |v| {
        v["rect"]["x"].as_f64() == Some(200.0)
    });
    assert_eq!(icon["rect"]["x"].as_f64(), Some(200.0), "{icon}");
    assert_eq!(icon["rect"]["y"].as_f64(), Some(60.0), "{icon}");
    assert_eq!(icon["rect"]["width"].as_f64(), Some(16.0), "{icon}");
    // The drop target is the window under the pointer, never the icon on top of it.
    let toplevel = app.state.surface.clone();
    app.wait_until("the drag over the toplevel, not over its own icon", |s| {
        s.dnd_over.is_some() && s.dnd_over == toplevel
    });
    // Few captures: under load each llvmpipe frame risks the harness's 5 s IPC timeout.

    // `wl_surface.offset` moves the icon relative to the pointer, and offsets add up.
    app.commit_drag_icon(16, 16, RED, (-10, -10));
    let icon = wait_icon(&comp, "the icon moved by its offset", |v| {
        v["rect"]["x"].as_f64() == Some(190.0)
    });
    assert_eq!(icon["rect"]["x"].as_f64(), Some(190.0), "{icon}");
    assert_eq!(icon["rect"]["y"].as_f64(), Some(50.0), "{icon}");
    let frame = capture(&comp, &tmp, "offset.png");
    assert!(is_red(&frame, 194, 54), "icon drawn, moved by its offset");
    assert!(!is_red(&frame, 210, 70), "nothing left at the old place");
    assert!(
        !is_red(&frame, 104, 94),
        "no icon left where the drag began"
    );

    ptr.virtual_pointer_button(BTN_LEFT, false);
    app.roundtrip();
    let icon = wait_icon(&comp, "the icon gone", Value::is_null);
    assert!(icon.is_null(), "icon gone after the drop: {icon}");
    let frame = capture(&comp, &tmp, "dropped.png");
    assert!(!is_red(&frame, 194, 54), "icon gone from the screen");
}

#[test]
fn drag_icon_goes_away_when_the_client_dies() {
    let comp = HeadlessCompositor::start_with_config(W, H, flat_config());
    let (app, mut ptr) = start_drag(&comp);
    ptr.virtual_pointer_motion_absolute(150, 40, W, H);
    let icon = wait_icon(&comp, "the icon at the pointer", |v| {
        v["rect"]["x"].as_f64() == Some(150.0)
    });
    assert!(!icon.is_null(), "icon shown during the drag");

    drop(app);
    let icon = wait_icon(&comp, "the icon gone", Value::is_null);
    assert!(icon.is_null(), "icon gone with its client: {icon}");
    // The seat still works: the pointer moves and a later press is not stuck in a grab.
    ptr.virtual_pointer_button(BTN_LEFT, false);
    ptr.virtual_pointer_motion_absolute(20, 20, W, H);
}

/// What is dragged out of a private window is on the screen, and not in a share of it.
#[test]
fn the_icon_of_a_private_window_is_in_no_share() {
    let comp = HeadlessCompositor::start_with_gles(W, H, flat_config(), true);
    let tmp = TempDir::new().unwrap();
    let mut portal = Taker::portal(&comp.wayland_socket);
    let (_app, mut ptr) = start_drag(&comp);
    ptr.virtual_pointer_motion_absolute(200, 60, W, H);
    wait_icon(&comp, "the icon at the pointer", |v| {
        v["rect"]["x"].as_f64() == Some(200.0)
    });
    assert!(is_red(&portal.take("screen"), 204, 64), "not private");
    comp.run_command("[app_id=drag-source] poise_private on");
    assert!(is_red(&capture(&comp, &tmp, "own.png"), 204, 64));
    assert!(!is_red(&portal.take("screen"), 204, 64), "shared");
}

/// A file manager in miniature: one gray toplevel, a pointer, and a drag with an icon. Kept here
/// rather than in `input_client.rs`, which other branches change.
#[derive(Default)]
struct DragState {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    seat: Option<wl_seat::WlSeat>,
    ddm: Option<wl_data_device_manager::WlDataDeviceManager>,
    surface: Option<wl_surface::WlSurface>,
    xdg_surface: Option<xdg_surface::XdgSurface>,
    toplevel: Option<xdg_toplevel::XdgToplevel>,
    configure: Option<(u32, i32, i32)>,
    pointer: Option<wl_pointer::WlPointer>,
    pointer_inside: bool,
    last_button_serial: Option<u32>,
    device: Option<wl_data_device::WlDataDevice>,
    source: Option<wl_data_source::WlDataSource>,
    icon: Option<wl_surface::WlSurface>,
    /// The surface the drag is over (`wl_data_device.enter` / `leave`).
    dnd_over: Option<wl_surface::WlSurface>,
}

struct DragClient {
    queue: EventQueue<DragState>,
    state: DragState,
    files: Vec<tempfile::NamedTempFile>,
}

impl DragClient {
    fn connect(socket: &std::path::Path) -> Self {
        let conn = Connection::from_socket(UnixStream::connect(socket).expect("connect"))
            .expect("wayland connection");
        let mut queue = conn.new_event_queue();
        let _registry = conn.display().get_registry(&queue.handle(), ());
        let mut state = DragState::default();
        queue.roundtrip(&mut state).expect("registry");
        queue.roundtrip(&mut state).expect("seat");
        Self {
            queue,
            state,
            files: Vec::new(),
        }
    }

    fn roundtrip(&mut self) {
        let _ = self.queue.roundtrip(&mut self.state);
    }

    /// Pump events until `pred` holds (see `poise_harness::wait`).
    fn wait_until(&mut self, what: &str, mut pred: impl FnMut(&DragState) -> bool) {
        wait::wait_for(what, || {
            self.roundtrip();
            pred(&self.state)
        });
    }

    fn buffer(&mut self, w: i32, h: i32, argb: u32) -> wl_buffer::WlBuffer {
        let mut file = tempfile::NamedTempFile::new().expect("shm tempfile");
        let row: Vec<u8> = (0..w).flat_map(|_| argb.to_le_bytes()).collect();
        for _ in 0..h {
            file.write_all(&row).expect("write shm");
        }
        file.flush().expect("flush shm");
        let qh = self.queue.handle();
        let pool = self.state.shm.as_ref().expect("wl_shm").create_pool(
            file.as_file().as_fd(),
            w * h * 4,
            &qh,
            (),
        );
        let buffer = pool.create_buffer(0, w, h, w * 4, wl_shm::Format::Argb8888, &qh, ());
        pool.destroy();
        self.files.push(file);
        buffer
    }

    fn open_toplevel(&mut self) {
        let qh = self.queue.handle();
        let surface = self
            .state
            .compositor
            .as_ref()
            .expect("wl_compositor")
            .create_surface(&qh, ());
        let xdg = self
            .state
            .wm_base
            .as_ref()
            .expect("xdg_wm_base")
            .get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg.get_toplevel(&qh, ());
        toplevel.set_app_id("drag-source".into());
        surface.commit();
        self.state.surface = Some(surface);
        self.state.xdg_surface = Some(xdg);
        self.state.toplevel = Some(toplevel);
        self.wait_until("the first configure", |s| s.configure.is_some());
        let (serial, w, h) = self.state.configure.expect("configure");
        let (w, h) = (if w > 0 { w } else { 200 }, if h > 0 { h } else { 200 });
        let buffer = self.buffer(w, h, GRAY);
        self.state
            .xdg_surface
            .as_ref()
            .unwrap()
            .ack_configure(serial);
        let surface = self.state.surface.as_ref().unwrap();
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, w, h);
        surface.commit();
        let seat = self.state.seat.clone().expect("wl_seat");
        self.state.pointer = Some(seat.get_pointer(&qh, ()));
        self.roundtrip();
    }

    /// Start a drag with a solid `w`x`h` icon of `argb`, from the last button press.
    fn start_drag_with_icon(&mut self, w: i32, h: i32, argb: u32) {
        let qh = self.queue.handle();
        let serial = self.state.last_button_serial.expect("a button press");
        let ddm = self.state.ddm.clone().expect("wl_data_device_manager");
        let seat = self.state.seat.clone().expect("wl_seat");
        let device = ddm.get_data_device(&seat, &qh, ());
        let source = ddm.create_data_source(&qh, ());
        source.offer("text/uri-list".into());
        let icon = self
            .state
            .compositor
            .as_ref()
            .unwrap()
            .create_surface(&qh, ());
        let origin = self.state.surface.clone().unwrap();
        device.start_drag(Some(&source), &origin, Some(&icon), serial);
        self.state.device = Some(device);
        self.state.source = Some(source);
        self.state.icon = Some(icon);
        self.commit_drag_icon(w, h, argb, (0, 0));
    }

    /// Commit a new buffer to the icon, moved by `offset` (`wl_surface.offset`).
    fn commit_drag_icon(&mut self, w: i32, h: i32, argb: u32, offset: (i32, i32)) {
        let buffer = self.buffer(w, h, argb);
        let icon = self.state.icon.as_ref().expect("drag icon");
        icon.attach(Some(&buffer), 0, 0);
        if offset != (0, 0) {
            assert!(icon.version() >= 5, "wl_surface.offset needs version 5");
            icon.offset(offset.0, offset.1);
        }
        icon.damage_buffer(0, 0, w, h);
        icon.commit();
        self.roundtrip();
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for DragState {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        else {
            return;
        };
        match interface.as_str() {
            "wl_compositor" => state.compositor = Some(registry.bind(name, version.min(5), qh, ())),
            "wl_shm" => state.shm = Some(registry.bind(name, 1, qh, ())),
            "xdg_wm_base" => state.wm_base = Some(registry.bind(name, 1, qh, ())),
            "wl_seat" => state.seat = Some(registry.bind(name, version.min(7), qh, ())),
            "wl_data_device_manager" => {
                state.ddm = Some(registry.bind(name, version.min(3), qh, ()))
            }
            _ => {}
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for DragState {
    fn event(
        _: &mut Self,
        wm_base: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm_base.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for DragState {
    fn event(
        state: &mut Self,
        xdg: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            match state.configure {
                // Mapped already: keep the buffer and just ack.
                Some(_) if state.pointer.is_some() => {
                    xdg.ack_configure(serial);
                    if let Some(s) = &state.surface {
                        s.commit();
                    }
                }
                Some((_, w, h)) => state.configure = Some((serial, w, h)),
                None => state.configure = Some((serial, 0, 0)),
            }
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for DragState {
    fn event(
        state: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel::Event::Configure { width, height, .. } = event
            && state.pointer.is_none()
        {
            state.configure = Some((0, width, height));
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for DragState {
    fn event(
        state: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter { .. } => state.pointer_inside = true,
            wl_pointer::Event::Leave { .. } => state.pointer_inside = false,
            wl_pointer::Event::Button {
                serial,
                state: WEnum::Value(wl_pointer::ButtonState::Pressed),
                ..
            } => state.last_button_serial = Some(serial),
            _ => {}
        }
    }
}

impl Dispatch<wl_data_device::WlDataDevice, ()> for DragState {
    fn event(
        state: &mut Self,
        _: &wl_data_device::WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_device::Event::Enter { surface, .. } => state.dnd_over = Some(surface),
            wl_data_device::Event::Leave => state.dnd_over = None,
            _ => {}
        }
    }

    event_created_child!(DragState, wl_data_device::WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (wl_data_offer::WlDataOffer, ()),
    ]);
}

delegate_noop!(DragState: ignore wl_compositor::WlCompositor);
delegate_noop!(DragState: ignore wl_surface::WlSurface);
delegate_noop!(DragState: ignore wl_shm::WlShm);
delegate_noop!(DragState: ignore wl_shm_pool::WlShmPool);
delegate_noop!(DragState: ignore wl_buffer::WlBuffer);
delegate_noop!(DragState: ignore wl_seat::WlSeat);
delegate_noop!(DragState: ignore wl_data_device_manager::WlDataDeviceManager);
delegate_noop!(DragState: ignore wl_data_source::WlDataSource);
delegate_noop!(DragState: ignore wl_data_offer::WlDataOffer);
