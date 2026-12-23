//! The second shell on the engine (step 8, `poise --shell float`): windows open, take the focus,
//! cycle, move by their title bars and close, the lock keeps every key from the shell, and a live
//! switch keeps the windows where they were. Nothing here speaks IPC: the float shell has none,
//! so the tests drive it as a person does, with a virtual keyboard and pointer.

use std::io::Write;
use std::os::fd::AsFd;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::Duration;

use poise_backend::counters::SHELL_KEYS;
use poise_config::PoiseConfig;
use poise_harness::hosted::HostedDesk;
use poise_harness::input_client::InputTestClient;
use poise_harness::{
    HeadlessCompositor, RecordedKeyboardEvent, RecordedPointerEvent, WaylandTestClient,
};
use poise_shell_float::{BORDER, FloatShell, TITLE_HEIGHT};
use smithay::input::keyboard::xkb;
use wayland_client::protocol::{wl_keyboard, wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
    zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
};

const WIDTH: u32 = 1280;
const HEIGHT: u32 = 720;
const BTN_LEFT: u32 = 0x110;
// evdev codes.
const TAB: u32 = 15;
const Q: u32 = 16;
const X: u32 = 45;
// XKB modifier masks.
const ALT: u32 = 8;
const LOGO: u32 = 64;
/// Where the float shell opens its first window (its cascade step), and where the content of
/// that window starts.
const FIRST: f32 = 32.0;
const CONTENT_X: f32 = FIRST + BORDER;
const CONTENT_Y: f32 = FIRST + BORDER + TITLE_HEIGHT;

fn start() -> HeadlessCompositor {
    let mut config = PoiseConfig::default();
    config.appearance.look = poise_config::LookKind::Fx;
    config.xwayland = poise_config::XwaylandMode::Disable;
    let shell = FloatShell::factory(config.engine_config(), "true");
    HeadlessCompositor::start_with_shell(WIDTH, HEIGHT, shell)
}

fn open(socket: &Path, title: &str) -> WaylandTestClient {
    let mut app = WaylandTestClient::connect(socket);
    app.open_toplevel(title, "float-test");
    app
}

/// The last keyboard enter or leave of `app`: whether it has the keyboard.
fn focused(app: &WaylandTestClient) -> bool {
    app.state
        .keyboard_events
        .iter()
        .rev()
        .find_map(|e| match e {
            RecordedKeyboardEvent::Enter => Some(true),
            RecordedKeyboardEvent::Leave => Some(false),
            _ => None,
        })
        .unwrap_or(false)
}

fn wait_focused(app: &mut WaylandTestClient, want: bool) {
    let reached = app.pump_until(|s| {
        s.keyboard_events
            .iter()
            .rev()
            .find_map(|e| match e {
                RecordedKeyboardEvent::Enter => Some(true),
                RecordedKeyboardEvent::Leave => Some(false),
                _ => None,
            })
            .unwrap_or(false)
            == want
    });
    assert!(reached, "keyboard focus must become {want}");
}

/// Where the pointer is in `app`'s surface, after the last enter or motion.
fn pointer_in(app: &WaylandTestClient) -> Option<(f64, f64)> {
    app.state
        .pointer_events
        .iter()
        .rev()
        .find_map(|e| match *e {
            RecordedPointerEvent::Enter { x, y } | RecordedPointerEvent::Motion { x, y } => {
                Some((x, y))
            }
            RecordedPointerEvent::Leave => Some((f64::NAN, f64::NAN)),
            _ => None,
        })
        .filter(|(x, _)| !x.is_nan())
}

struct Pointer(InputTestClient);

impl Pointer {
    fn new(socket: &Path) -> Self {
        let mut client = InputTestClient::connect(socket);
        client.create_virtual_pointer();
        Self(client)
    }

    fn to(&mut self, x: f32, y: f32) {
        self.0
            .virtual_pointer_motion_absolute(x as u32, y as u32, WIDTH, HEIGHT);
    }

    fn button(&mut self, pressed: bool) {
        self.0.virtual_pointer_button(BTN_LEFT, pressed);
    }
}

#[derive(Default)]
struct Globals {
    seat: Option<wl_seat::WlSeat>,
    manager: Option<ZwpVirtualKeyboardManagerV1>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for Globals {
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
                "wl_seat" => state.seat = Some(registry.bind(name, 1, qh, ())),
                "zwp_virtual_keyboard_manager_v1" => {
                    state.manager = Some(registry.bind(name, 1, qh, ()));
                }
                _ => {}
            }
        }
    }
}

delegate_noop!(Globals: ignore wl_seat::WlSeat);
delegate_noop!(Globals: ZwpVirtualKeyboardManagerV1);
delegate_noop!(Globals: ZwpVirtualKeyboardV1);

/// Press `keys` with `modifiers` held on a virtual keyboard, as `wtype` does.
fn type_keys(socket: &Path, modifiers: u32, keys: &[u32]) {
    let keymap = xkb::Keymap::new_from_names(
        &xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
        "",
        "",
        "us",
        "",
        None,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
    .expect("keymap")
    .get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1);
    let stream = std::os::unix::net::UnixStream::connect(socket).expect("connect");
    let conn = Connection::from_socket(stream).expect("connection");
    let mut queue = conn.new_event_queue::<Globals>();
    let qh = queue.handle();
    conn.display().get_registry(&qh, ());
    let mut globals = Globals::default();
    queue.roundtrip(&mut globals).expect("roundtrip");
    let keyboard = globals
        .manager
        .as_ref()
        .expect("virtual keyboard manager")
        .create_virtual_keyboard(globals.seat.as_ref().expect("seat"), &qh, ());
    let mut file = tempfile::tempfile().expect("keymap file");
    file.write_all(keymap.as_bytes()).expect("write keymap");
    file.write_all(&[0]).expect("terminate keymap");
    let size = u32::try_from(keymap.len() + 1).expect("size");
    keyboard.keymap(wl_keyboard::KeymapFormat::XkbV1.into(), file.as_fd(), size);
    keyboard.modifiers(modifiers, 0, 0, 0);
    for key in keys {
        keyboard.key(0, *key, 1);
        keyboard.key(1, *key, 0);
    }
    keyboard.modifiers(0, 0, 0, 0);
    queue.roundtrip(&mut globals).expect("roundtrip");
}

/// Lock the session with a drawn lock surface and wait for `locked`.
fn lock(socket: &Path) -> WaylandTestClient {
    let mut locker = WaylandTestClient::connect(socket);
    let qh = locker.queue.handle();
    let state = &mut locker.state;
    let lock = state.session_lock_mgr.as_ref().unwrap().lock(&qh, ());
    let surface = state.compositor.as_ref().unwrap().create_surface(&qh, ());
    let lock_surface = lock.get_lock_surface(&surface, state.output.as_ref().unwrap(), &qh, ());
    state.surface = Some(surface);
    state.session_lock = Some(lock);
    state.lock_surface = Some(lock_surface);
    assert!(
        locker.pump_until(|s| s.session_locked_event && s.pending_lock_configure.is_some()),
        "session must lock"
    );
    let (serial, _, _) = locker.state.pending_lock_configure.take().unwrap();
    locker
        .state
        .lock_surface
        .as_ref()
        .unwrap()
        .ack_configure(serial);
    locker.commit_solid_shm_buffer(0xFF10_1014);
    locker
}

fn unlock(locker: &mut WaylandTestClient) {
    locker
        .state
        .session_lock
        .take()
        .unwrap()
        .unlock_and_destroy();
    locker.pump(Duration::from_millis(60));
}

#[test]
fn windows_open_take_the_focus_cycle_and_close() {
    let comp = start();
    let mut a = open(&comp.wayland_socket, "a");
    wait_focused(&mut a, true);
    let mut b = open(&comp.wayland_socket, "b");
    wait_focused(&mut b, true);
    wait_focused(&mut a, false);

    // Alt+Tab raises the bottom window and gives it the keyboard.
    type_keys(&comp.wayland_socket, ALT, &[TAB]);
    wait_focused(&mut a, true);
    wait_focused(&mut b, false);
    // The shell kept the keys of its binding.
    assert!(
        !a.state
            .keyboard_events
            .iter()
            .any(|e| matches!(e, RecordedKeyboardEvent::Key { key: TAB, .. }))
    );

    // Super+Q asks the focused window to close.
    type_keys(&comp.wayland_socket, LOGO, &[Q]);
    assert!(
        a.pump_until(|s| s.close_requested),
        "a must be asked to close"
    );
    b.pump(Duration::from_millis(30));
    assert!(!b.state.close_requested);
    drop(a);
    // The window below gets the keyboard back.
    wait_focused(&mut b, true);
}

#[test]
fn a_title_bar_drags_its_window() {
    let comp = start();
    let mut app = open(&comp.wayland_socket, "drag-me");
    let mut pointer = Pointer::new(&comp.wayland_socket);

    pointer.to(CONTENT_X + 5.0, CONTENT_Y + 5.0);
    app.pump(Duration::from_millis(30));
    assert_eq!(
        pointer_in(&app),
        Some((5.0, 5.0)),
        "the first window opens at the cascade"
    );

    // Press on the title bar, move by (200, 120) and let go.
    let title = (FIRST + 60.0, FIRST + BORDER + TITLE_HEIGHT / 2.0);
    pointer.to(title.0, title.1);
    pointer.button(true);
    pointer.to(title.0 + 200.0, title.1 + 120.0);
    pointer.button(false);
    app.pump(Duration::from_millis(30));
    // The client saw neither the press nor the drag: the title bar is the shell's.
    assert!(
        !app.state
            .pointer_events
            .iter()
            .any(|e| matches!(e, RecordedPointerEvent::Button { .. }))
    );

    pointer.to(CONTENT_X + 205.0, CONTENT_Y + 125.0);
    app.pump(Duration::from_millis(30));
    assert_eq!(
        pointer_in(&app),
        Some((5.0, 5.0)),
        "the window moved with the pointer"
    );
}

#[test]
fn the_lock_keeps_every_key_from_the_shell() {
    let comp = start();
    let mut app = open(&comp.wayland_socket, "behind-the-lock");
    wait_focused(&mut app, true);
    let mut locker = lock(&comp.wayland_socket);
    app.pump(Duration::from_millis(40));
    app.state.keyboard_events.clear();
    let keys_before = SHELL_KEYS.load(Ordering::Relaxed);

    // Super+Q would close the window if the shell heard it.
    type_keys(&comp.wayland_socket, LOGO, &[Q, X]);
    locker.pump(Duration::from_millis(40));
    app.pump(Duration::from_millis(40));
    assert!(
        !app.state.close_requested,
        "no binding of the shell runs behind the lock"
    );
    assert!(
        !app.state
            .keyboard_events
            .iter()
            .any(|e| matches!(e, RecordedKeyboardEvent::Key { .. })),
        "the window behind the lock gets no key"
    );
    assert!(
        locker
            .state
            .keyboard_events
            .iter()
            .any(|e| matches!(e, RecordedKeyboardEvent::Key { key: X, .. })),
        "the lock screen gets the keys"
    );
    // The counter is per process: exact under nextest, which runs each test alone.
    if std::env::var_os("NEXTEST").is_some() {
        assert_eq!(
            SHELL_KEYS.load(Ordering::Relaxed),
            keys_before,
            "the shell got no key"
        );
    }

    unlock(&mut locker);
    wait_focused(&mut app, true);
    type_keys(&comp.wayland_socket, LOGO, &[Q]);
    assert!(
        app.pump_until(|s| s.close_requested),
        "after the unlock the shell's bindings run again"
    );
}

#[test]
fn a_live_switch_keeps_the_windows_where_they_were() {
    let desk = HostedDesk::start_with(&["--probation", "0"], &["--shell-float"]);
    let mut app = open(&desk.wayland_socket, "survivor");
    let mut pointer = Pointer::new(&desk.wayland_socket);
    let title = (FIRST + 60.0, FIRST + BORDER + TITLE_HEIGHT / 2.0);
    pointer.to(title.0, title.1);
    pointer.button(true);
    pointer.to(title.0 + 150.0, title.1 + 90.0);
    pointer.button(false);
    // Poise reports its state at most every 16 ms.
    std::thread::sleep(Duration::from_millis(50));

    desk.kill_and_wait();
    app.pump(Duration::from_millis(60));
    let mut pointer = Pointer::new(&desk.wayland_socket);
    pointer.to(CONTENT_X + 155.0, CONTENT_Y + 95.0);
    app.pump(Duration::from_millis(60));
    assert_eq!(
        pointer_in(&app),
        Some((5.0, 5.0)),
        "the window is where it was moved before the switch"
    );
    assert!(focused(&app), "the window has the keyboard again");
}
