//! An app may send any number where a protocol lists values, and sizes below zero. A newer toolkit
//! does the first without being wrong: GTK 4.23 sends content hints that are newer than the version
//! it binds. Poise may ignore the value or disconnect that app, but every other app must go on.

use std::io::Write;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::time::Duration;

use poise_harness::HeadlessCompositor;
use poise_harness::raw_client::{A, RawClient, Window};

/// No protocol has this value.
const UNKNOWN: u32 = 0x7fff_fff0;

type Fault = fn(&mut RawClient, Window);

fn text_input(app: &mut RawClient, request: &str, args: Vec<A<'_>>) {
    let seat = app.global("wl_seat");
    let manager = app.global("zwp_text_input_manager_v3");
    let input = app.call(manager, "get_text_input", vec![A::O(seat)]);
    app.expect(input, "enter");
    app.call(input, "enable", vec![]);
    app.call(input, request, args);
    app.call(input, "commit", vec![]);
}

fn region(app: &mut RawClient, w: Window, request: &str) {
    let compositor = app.global("wl_compositor");
    let region = app.call(compositor, "create_region", vec![]);
    let all = vec![A::I(0), A::I(0), A::I(-5), A::I(-5)];
    app.call(region, request, all);
    app.call(w.surface, "set_input_region", vec![A::O(region)]);
    app.call(w.surface, "commit", vec![]);
}

fn positioner(app: &mut RawClient, request: &str, args: Vec<A<'_>>) {
    let shell = app.global("xdg_wm_base");
    let positioner = app.call(shell, "create_positioner", vec![]);
    app.call(positioner, request, args);
}

const FAULTS: &[(&str, Fault)] = &[
    ("text input: change cause", |app, _| {
        text_input(app, "set_text_change_cause", vec![A::U(UNKNOWN)]);
    }),
    ("text input: content hint", |app, _| {
        text_input(app, "set_content_type", vec![A::U(UNKNOWN), A::U(0)]);
    }),
    ("text input: content purpose", |app, _| {
        text_input(app, "set_content_type", vec![A::U(0), A::U(UNKNOWN)]);
    }),
    ("text input: cursor rectangle below zero", |app, _| {
        let all = vec![A::I(0), A::I(0), A::I(-5), A::I(-5)];
        text_input(app, "set_cursor_rectangle", all);
    }),
    ("region: add below zero", |app, w| region(app, w, "add")),
    ("region: subtract below zero", |app, w| {
        region(app, w, "subtract");
    }),
    ("surface: damage below zero", |app, w| {
        let all = vec![A::I(0), A::I(0), A::I(-5), A::I(-5)];
        app.call(w.surface, "damage", all);
        app.call(w.surface, "commit", vec![]);
    }),
    ("surface: buffer damage below zero", |app, w| {
        let all = vec![A::I(0), A::I(0), A::I(-5), A::I(-5)];
        app.call(w.surface, "damage_buffer", all);
        app.call(w.surface, "commit", vec![]);
    }),
    ("surface: transform", |app, w| {
        app.call(w.surface, "set_buffer_transform", vec![A::I(99)]);
        app.call(w.surface, "commit", vec![]);
    }),
    ("surface: scale of zero", |app, w| {
        app.call(w.surface, "set_buffer_scale", vec![A::I(0)]);
        app.call(w.surface, "commit", vec![]);
    }),
    ("window: geometry below zero", |app, w| {
        let all = vec![A::I(0), A::I(0), A::I(-5), A::I(-5)];
        app.call(w.xdg, "set_window_geometry", all);
        app.call(w.surface, "commit", vec![]);
    }),
    ("window: smallest size below zero", |app, w| {
        app.call(w.role, "set_min_size", vec![A::I(-5), A::I(-5)]);
        app.call(w.surface, "commit", vec![]);
    }),
    ("window: largest size below zero", |app, w| {
        app.call(w.role, "set_max_size", vec![A::I(-5), A::I(-5)]);
        app.call(w.surface, "commit", vec![]);
    }),
    ("window: edge to resize", |app, w| {
        let seat = app.global("wl_seat");
        app.call(w.role, "resize", vec![A::O(seat), A::U(1), A::U(UNKNOWN)]);
    }),
    ("window: decoration mode", |app, w| {
        let manager = app.global("zxdg_decoration_manager_v1");
        let decoration = app.call(manager, "get_toplevel_decoration", vec![A::O(w.role)]);
        app.call(decoration, "set_mode", vec![A::U(UNKNOWN)]);
    }),
    ("popup: anchor", |app, _| {
        positioner(app, "set_anchor", vec![A::U(UNKNOWN)]);
    }),
    ("popup: gravity", |app, _| {
        positioner(app, "set_gravity", vec![A::U(UNKNOWN)]);
    }),
    ("popup: constraint adjustment", |app, _| {
        let all = vec![A::U(UNKNOWN)];
        positioner(app, "set_constraint_adjustment", all);
    }),
    ("popup: size of its parent below zero", |app, _| {
        let all = vec![A::I(-5), A::I(-5)];
        positioner(app, "set_parent_size", all);
    }),
    ("shared memory: format", |app, _| {
        let file = tempfile::tempfile().expect("shm file");
        file.set_len(256).expect("shm size");
        let shm = app.global("wl_shm");
        let pool = app.call(shm, "create_pool", vec![A::Fd(file.into()), A::I(256)]);
        let args = vec![A::I(0), A::I(8), A::I(8), A::I(32), A::U(UNKNOWN)];
        app.call(pool, "create_buffer", args);
    }),
    ("drag: actions", |app, _| {
        let manager = app.global("wl_data_device_manager");
        let source = app.call(manager, "create_data_source", vec![]);
        app.call(source, "set_actions", vec![A::U(UNKNOWN)]);
    }),
    ("pointer: lifetime of a lock", |app, w| {
        let seat = app.global("wl_seat");
        let pointer = app.call(seat, "get_pointer", vec![]);
        let manager = app.global("zwp_pointer_constraints_v1");
        let args = vec![A::O(w.surface), A::O(pointer), A::O(0), A::U(UNKNOWN)];
        app.call(manager, "lock_pointer", args);
    }),
    ("sandbox: a socket that does not listen", |app, _| {
        let (socket, mut other) = UnixStream::pair().expect("socket pair");
        let (close, _open) = UnixStream::pair().expect("socket pair");
        other.write_all(b"x").expect("write");
        let manager = app.global("wp_security_context_manager_v1");
        let args = vec![A::Fd(OwnedFd::from(socket)), A::Fd(OwnedFd::from(close))];
        let context = app.call(manager, "create_listener", args);
        app.call(context, "commit", vec![]);
        app.try_roundtrip();
        // The socket is looked at in a later turn of the loop, while both ends are still open.
        std::thread::sleep(Duration::from_millis(100));
    }),
];

#[test]
fn no_value_from_an_app_ends_the_session() {
    let mut deadly = Vec::new();
    for (name, fault) in FAULTS {
        let comp = HeadlessCompositor::start(1280, 720);
        // Also the input method: without one, text input requests are not read.
        let mut other = RawClient::connect(&comp.wayland_socket);
        let seat = other.global("wl_seat");
        let manager = other.global("zwp_input_method_manager_v2");
        other.call(manager, "get_input_method", vec![A::O(seat)]);
        other.roundtrip();

        let mut app = RawClient::connect(&comp.wayland_socket);
        let window = app.window("app");
        fault(&mut app, window);
        app.try_roundtrip();
        if !other.try_roundtrip() {
            deadly.push(*name);
        }
    }
    assert!(deadly.is_empty(), "these ended the session: {deadly:#?}");
}
