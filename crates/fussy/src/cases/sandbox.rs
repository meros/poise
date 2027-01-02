//! An app in a sandbox, as Flatpak starts it: on a socket of its own, which says what it is.

use std::os::fd::OwnedFd;
use std::os::unix::net::{UnixListener, UnixStream};

use crate::case::{Case, Group, Need, Outcome, Stop};
use crate::client::A;
use crate::stage::Stage;

pub static CASE: Case = Case {
    name: "sandbox",
    group: Group::Capture,
    title: "An app in a sandbox",
    to_do: "Nothing.",
    expect: "It can show a window, and gets nothing with which it could watch or control other apps.",
    needs: &[Need::Global("wp_security_context_manager_v1", 1)],
    changes: None,
    run,
};

/// With each of them an app could see others, act for the user, or cover the screen. What takes a
/// window from a list to capture it is harmless without the list.
const TOO_MUCH: [&str; 15] = [
    "ext_data_control_manager_v1",
    "ext_foreign_toplevel_list_v1",
    "ext_image_copy_capture_manager_v1",
    "ext_session_lock_manager_v1",
    "ext_workspace_manager_v1",
    "wp_security_context_manager_v1",
    "zwlr_data_control_manager_v1",
    "zwlr_foreign_toplevel_manager_v1",
    "zwlr_gamma_control_manager_v1",
    "zwlr_layer_shell_v1",
    "zwlr_output_manager_v1",
    "zwlr_output_power_manager_v1",
    "zwlr_screencopy_manager_v1",
    "zwlr_virtual_pointer_manager_v1",
    "zwp_virtual_keyboard_manager_v1",
];

fn run(s: &mut Stage) -> Outcome {
    let no = |e: std::io::Error| Stop::Failed(format!("No socket for the sandbox: {e}"));
    let dir = tempfile::tempdir().map_err(no)?;
    let path = dir.path().join("wayland");
    let listener = UnixListener::bind(&path).map_err(no)?;
    // The sandbox is over when this end closes.
    let (open, its_end) = UnixStream::pair().map_err(no)?;

    let engine = s.app("sandbox")?;
    let manager = s.global(engine, "wp_security_context_manager_v1")?;
    let fds = [OwnedFd::from(listener), its_end.into()].map(A::Fd);
    let context = s[engine].call(manager, "create_listener", fds.into());
    s[engine].call(context, "set_sandbox_engine", vec![A::S("fussy")]);
    s[engine].call(context, "set_app_id", vec![A::S("fussy.sandboxed")]);
    s[engine].call(context, "set_instance_id", vec![A::S("1")]);
    s[engine].call(context, "commit", vec![]);
    s[engine].call(context, "destroy", vec![]);
    s.settle(engine)?;
    s.check("The compositor takes the socket of the sandbox", true)?;

    let app = s.app_on("sandboxed app", UnixStream::connect(&path).map_err(no)?)?;
    let too_much: Vec<&str> = TOO_MUCH
        .into_iter()
        .filter(|name| s[app].globals.contains_key(*name))
        .collect();
    if !too_much.is_empty() {
        s.note(format!("It is offered {}", too_much.join(", ")));
    }
    s.check(
        "It is offered nothing to watch or control others with",
        too_much.is_empty(),
    )?;
    let window = s.window(app, "In a sandbox", "")?;
    s.next_frame(app, window, "It can show a window")?;

    drop(open);
    // Once the compositor has seen that, nobody gets in.
    s.expect("Nobody gets in when the sandbox is over", |_| {
        UnixStream::connect(&path).is_err()
    })?;
    s.next_frame(app, window, "The app that is in goes on")
}
