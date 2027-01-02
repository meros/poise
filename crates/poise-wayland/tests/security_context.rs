//! `wp_security_context_v1`. What an app in a sandbox sees of Poise, and over a switch, is tested in
//! `live_switch_hostile.rs` of the harness.

use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::{UnixListener, UnixStream};

use fussy::client::{A, RawClient};
use poise_wayland::{ClientEvent, Handed, Sandbox, SandboxEvent};

use crate::support::{Desk, orders};

const NO_LISTENER: &str = "wp_security_context_manager_v1 error 1";
const USED: &str = "wp_security_context_v1 error 1";
const SAID: &str = "wp_security_context_v1 error 2";

/// A socket that listens, with its path, and a folder that goes with it.
fn listener() -> (tempfile::TempDir, std::path::PathBuf, UnixListener) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("socket");
    let listener = UnixListener::bind(&path).unwrap();
    (dir, path, listener)
}

fn create(app: &mut RawClient, listener: OwnedFd, end: OwnedFd) -> u32 {
    let manager = app.global("wp_security_context_manager_v1");
    app.call(
        manager,
        "create_listener",
        vec![A::Fd(listener), A::Fd(end)],
    )
}

fn context(app: &mut RawClient) -> u32 {
    let (ours, _) = UnixStream::pair().unwrap();
    create(app, listener().2.into(), ours.into())
}

#[test]
fn the_host_gets_the_sockets_and_what_was_said() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let (_dir, path, socket) = listener();
    let (mut keep, end) = UnixStream::pair().unwrap();
    let context = create(&mut app, socket.into(), end.into());
    app.call(context, "set_instance_id", vec![A::S("7")]);
    app.call(context, "set_sandbox_engine", vec![A::S("org.flatpak")]);
    app.call(context, "set_app_id", vec![A::S("org.example.App")]);
    desk.roundtrip(&mut app);
    assert_eq!(desk.heard(), [], "before the commit");
    app.call(context, "commit", vec![]);
    app.call(context, "destroy", vec![]);
    desk.roundtrip(&mut app);
    let heard = <[_; 1]>::try_from(desk.heard());
    let Ok(
        [
            ClientEvent::Sandbox(SandboxEvent::Opened {
                listener: Handed(listener),
                end: Handed(end),
                sandbox,
            }),
        ],
    ) = heard
    else {
        panic!("{heard:?}");
    };
    let said = Sandbox {
        engine: Some("org.flatpak".into()),
        app_id: Some("org.example.App".into()),
        instance_id: Some("7".into()),
    };
    assert_eq!(sandbox, said);

    let mut inside = UnixStream::connect(path).unwrap();
    let (mut taken, _) = UnixListener::from(listener).accept().unwrap();
    inside.write_all(b"a").unwrap();
    keep.write_all(b"b").unwrap();
    let mut got = [0; 2];
    taken.read_exact(&mut got[..1]).unwrap();
    UnixStream::from(end).read_exact(&mut got[1..]).unwrap();
    assert_eq!(&got, b"ab");
    desk.is_as_new();
}

#[test]
fn nothing_has_to_be_said() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let context = context(&mut app);
    app.call(context, "commit", vec![]);
    desk.roundtrip(&mut app);
    let [ClientEvent::Sandbox(SandboxEvent::Opened { sandbox, .. })] = &desk.heard()[..] else {
        panic!("no sandbox");
    };
    assert_eq!(*sandbox, Sandbox::default());
}

#[test]
fn only_a_socket_that_listens_is_one() {
    let mut desk = Desk::new();
    let (_dir, path, _listener) = listener();
    let connected = UnixStream::connect(&path).unwrap();
    for wrong in [
        OwnedFd::from(std::fs::File::open("/dev/null").unwrap()),
        connected.into(),
    ] {
        let mut app = desk.app();
        let (end, _) = UnixStream::pair().unwrap();
        create(&mut app, wrong, end.into());
        desk.refuses(&mut app, NO_LISTENER);
    }
    assert_eq!(desk.heard(), []);
    desk.is_as_new();
}

#[test]
fn each_thing_is_said_once_and_before_the_commit() {
    let mut desk = Desk::new();
    for request in ["set_sandbox_engine", "set_app_id", "set_instance_id"] {
        let mut app = desk.app();
        let object = context(&mut app);
        app.call(object, request, vec![A::S("one")]);
        app.call(object, request, vec![A::S("other")]);
        desk.refuses(&mut app, SAID);

        let mut app = desk.app();
        let object = context(&mut app);
        app.call(object, "commit", vec![]);
        app.call(object, request, vec![A::S("late")]);
        desk.refuses(&mut app, USED);
    }
    let mut app = desk.app();
    let object = context(&mut app);
    app.call(object, "commit", vec![]);
    app.call(object, "commit", vec![]);
    desk.refuses(&mut app, USED);
    assert_eq!(desk.heard().len(), 4, "one for each that was committed");
    desk.is_as_new();
}

#[test]
fn an_app_in_a_sandbox_misses_just_these() {
    let hidden = [
        "ext_data_control_manager_v1",
        "ext_foreign_toplevel_image_capture_source_manager_v1",
        "ext_foreign_toplevel_list_v1",
        "ext_image_copy_capture_manager_v1",
        "ext_output_image_capture_source_manager_v1",
        "ext_session_lock_manager_v1",
        "poise_global_shortcuts_manager_v1",
        "poise_window_view_manager_v1",
        "wp_security_context_manager_v1",
        "zwlr_data_control_manager_v1",
        "zwlr_foreign_toplevel_manager_v1",
        "zwlr_gamma_control_manager_v1",
        "zwlr_layer_shell_v1",
        "zwlr_output_manager_v1",
        "zwlr_output_power_manager_v1",
        "zwlr_screencopy_manager_v1",
        "zwlr_virtual_pointer_manager_v1",
        "zwp_input_method_manager_v2",
        "zwp_virtual_keyboard_manager_v1",
    ];
    let mut desk = Desk::new();
    let (outside, inside) = (desk.app(), desk.sandboxed_app());
    let missed = outside.globals.keys();
    let missed: Vec<_> = missed
        .filter(|g| !inside.globals.contains_key(*g))
        .collect();
    assert_eq!(missed, hidden);
}

#[test]
fn the_objects_go_in_any_order() {
    let mut desk = Desk::new();
    // There are two: the third is another app.
    for order in orders() {
        let mut app = desk.app();
        let object = context(&mut app);
        let manager = app.global("wp_security_context_manager_v1");
        desk.roundtrip(&mut app);
        let mut other = Some(desk.app());
        for at in order {
            match other.take_if(|_| at == 2) {
                Some(other) => desk.crash(other),
                None => {
                    app.call([manager, object][at], "destroy", vec![]);
                }
            }
            desk.roundtrip(&mut app);
        }
        assert_eq!(desk.heard(), [], "it was not committed");
        desk.is_as_new();
    }
    let mut app = desk.app();
    context(&mut app);
    desk.roundtrip(&mut app);
    desk.crash(app);
    assert_eq!(desk.heard(), []);
    desk.is_as_new();
}
