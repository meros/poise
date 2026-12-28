//! Tier 3: the owner's sway key bindings, pressed as real keycodes on a Swedish layout, and the
//! IPC commands their workspace scripts send, against a real headless Poise.

use std::io::Write;
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::time::Duration;

use poise_config::sway::parse_sway_config;
use poise_harness::HeadlessCompositor;
use poise_harness::input_client::InputTestClient;
use poise_harness::wait;
use poise_ipc::MessageType;
use smithay::input::keyboard::xkb;
use tempfile::TempDir;
use wayland_client::protocol::{wl_keyboard, wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
    zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
};

// evdev codes, named after what a Swedish keyboard prints on the key.
const K1: u32 = 2;
const K2: u32 = 3;
const K3: u32 = 4;
const K4: u32 = 5;
const K7: u32 = 8;
const Q: u32 = 16;
const A: u32 = 30;
const Z: u32 = 44;
const X: u32 = 45;
const PAGE_UP: u32 = 104;
const LEFT: u32 = 105;
const RIGHT: u32 = 106;
const UP: u32 = 103;
const DOWN: u32 = 108;
const CTRL: u32 = 29;
const SHIFT: u32 = 42;
const ALTGR: u32 = 100;
const SUPER: u32 = 125;

/// The workspace part of the owner's config. `@LOG@` takes the place of the task scripts, which
/// record how they were called. A press is two IPC calls, which a loaded machine can take longer
/// than a repeat delay to make: keys repeat only in the test that asks for it.
const CONFIG: &str = r#"
xwayland disable
input "type:keyboard" {
  xkb_layout se
  xkb_numlock enabled
  repeat_delay 3600000
}
bindsym Mod4+1 exec echo switch 1:t1a >> @LOG@
bindsym Mod4+2 exec echo switch 2:t1b >> @LOG@
bindsym Mod4+3 workspace number 17:w3
bindsym Mod4+4 workspace number 18:w4
bindsym Mod4+Ctrl+1 exec echo swap 1 >> @LOG@
bindsym Mod4+Ctrl+q exec echo swap 2 >> @LOG@
bindsym Mod4+Ctrl+a exec echo swap 3 >> @LOG@
bindsym Mod4+Ctrl+z exec echo swap 4 >> @LOG@
bindsym Mod4+Ctrl+Left move workspace to output left
bindsym Mod4+Ctrl+Right move workspace to output right
bindsym Mod4+Ctrl+Up move workspace to output up
bindsym Mod4+Ctrl+Down move workspace to output down
bindsym Mod4+Shift+1 move container to workspace number 1:t1a
bindsym Mod4+Shift+2 move container to workspace number 2:t1b
bindsym Mod4+Shift+3 move container to workspace number 17:w3
bindsym Mod4+Shift+4 move container to workspace number 18:w4
bindsym Mod4+Shift+q move container to workspace number 5:t2a
workspace "38:wy" output "NON 28H2U 0000000000000"
workspace "33:wp" output "HEADLESS-1"
"#;

struct Session {
    comp: HeadlessCompositor,
    log: PathBuf,
    _dir: TempDir,
}

impl Session {
    fn start(extra: &str) -> Self {
        let dir = TempDir::new().expect("temp dir");
        let log = dir.path().join("log");
        let src = format!("{CONFIG}\n{extra}").replace("@LOG@", &log.display().to_string());
        let comp = HeadlessCompositor::start_with_config(1280, 720, parse_sway_config(&src));
        Self {
            comp,
            log,
            _dir: dir,
        }
    }

    fn key(&self, code: u32, down: bool) {
        self.ok(&format!("poise_key {code} {}", u8::from(down)));
    }

    fn press(&self, keys: &[u32]) {
        for k in keys {
            self.key(*k, true);
        }
        for k in keys.iter().rev() {
            self.key(*k, false);
        }
    }

    fn ok(&self, command: &str) {
        let reply = self.comp.run_command(command);
        assert!(!reply.contains("\"success\": false"), "{command}: {reply}");
    }

    fn error(&self, command: &str) -> String {
        let reply = self.comp.run_command(command);
        let json: serde_json::Value = serde_json::from_str(&reply).expect("reply json");
        assert_eq!(json[0]["success"], false, "{command}: {reply}");
        json[0]["error"].as_str().expect("error").to_string()
    }

    /// `name@output`, the focused workspace marked with `*`.
    fn workspaces(&self) -> Vec<String> {
        let mut list: Vec<String> = self
            .comp
            .get_workspaces()
            .iter()
            .map(|w| {
                let mark = if w.focused { "*" } else { "" };
                format!("{mark}{}@{}", w.name, w.output)
            })
            .collect();
        list.sort();
        list
    }

    fn focused(&self) -> String {
        let list = self.comp.get_workspaces();
        let ws = list.iter().find(|w| w.focused).expect("focused workspace");
        ws.name.clone()
    }

    fn workspace_of(&self, title: &str) -> String {
        let tree = serde_json::to_value(self.comp.get_tree()).expect("tree");
        workspace_with(&tree, title, "").unwrap_or_else(|| panic!("no window {title}"))
    }

    fn log(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    fn wait_log(&self, line: &str) {
        wait(&format!("log line `{line}`"), || {
            self.log().lines().any(|l| l == line)
        });
    }

    fn window(&self, title: &str) -> InputTestClient {
        let mut client = InputTestClient::connect(&self.comp.wayland_socket);
        client.open_toplevel(title);
        client
    }
}

fn wait(what: &str, done: impl FnMut() -> bool) {
    wait::wait_for(what, done);
}

fn workspace_with(node: &serde_json::Value, title: &str, workspace: &str) -> Option<String> {
    let workspace = if node["type"] == "workspace" {
        node["name"].as_str().unwrap_or_default()
    } else {
        workspace
    };
    if node["name"] == title && node["type"] != "workspace" {
        return Some(workspace.to_string());
    }
    ["nodes", "floating_nodes"]
        .iter()
        .filter_map(|k| node[k].as_array())
        .flatten()
        .find_map(|n| workspace_with(n, title, workspace))
}

#[test]
fn super_number_row_works_on_a_swedish_layout() {
    let s = Session::start("");
    // Sway names the first workspace after the assignment to this output, not "1".
    assert_eq!(s.workspaces(), ["*33:wp@HEADLESS-1"]);

    s.press(&[SUPER, K1]);
    s.wait_log("switch 1:t1a");
    s.press(&[SUPER, K2]);
    s.wait_log("switch 2:t1b");
    s.press(&[SUPER, K3]);
    assert_eq!(s.focused(), "17:w3");
    s.press(&[SUPER, K4]);
    assert_eq!(s.focused(), "18:w4");

    // Shift+2 is `"` and Shift+4 is the currency sign on this layout.
    let _win = s.window("mover");
    for (key, workspace) in [
        (K1, "1:t1a"),
        (K2, "2:t1b"),
        (K3, "17:w3"),
        (K4, "18:w4"),
        (Q, "5:t2a"),
    ] {
        s.press(&[SUPER, SHIFT, key]);
        assert_eq!(s.workspace_of("mover"), workspace);
        s.ok(&format!("workspace number {workspace}"));
    }
}

#[test]
fn super_ctrl_bindings_run_the_task_swap() {
    let s = Session::start("");
    for (key, line) in [(K1, "swap 1"), (Q, "swap 2"), (A, "swap 3"), (Z, "swap 4")] {
        s.press(&[SUPER, CTRL, key]);
        s.wait_log(line);
        // The order in which the modifiers go down does not matter.
        s.press(&[CTRL, SUPER, key]);
    }
    wait("both orders", || s.log().lines().count() == 8);
}

/// What `task-swap 2` sends while on task 1, with windows on 1:t1a, 2:t1b and 5:t2a.
#[test]
fn task_swap_rename_sequence_exchanges_the_workspaces() {
    let s = Session::start("");
    s.ok("workspace number 2:t1b");
    let _b = s.window("one-b");
    s.ok("workspace number 5:t2a");
    let _c = s.window("two-a");
    s.ok("workspace number 1:t1a");
    let _a = s.window("one-a");
    assert_eq!(s.focused(), "1:t1a");

    // Screen a: both exist, so a three-way rename. Screen b: only the source exists.
    s.ok(r#"rename workspace "1:t1a" to "99:_swap_a""#);
    s.ok(r#"rename workspace "5:t2a" to "1:t1a""#);
    s.ok(r#"rename workspace "99:_swap_a" to "5:t2a""#);
    s.ok(r#"rename workspace "2:t1b" to "6:t2b""#);
    s.ok("workspace number 5:t2a");

    assert_eq!(s.focused(), "5:t2a");
    assert_eq!(s.workspace_of("one-a"), "5:t2a");
    assert_eq!(s.workspace_of("one-b"), "6:t2b");
    assert_eq!(s.workspace_of("two-a"), "1:t1a");
    assert_eq!(
        s.workspaces(),
        ["*5:t2a@HEADLESS-1", "1:t1a@HEADLESS-1", "6:t2b@HEADLESS-1"]
    );
}

#[test]
fn super_ctrl_arrows_move_the_workspace_between_outputs() {
    let s = Session::start("");
    s.ok("workspace number 1:t1a");
    let _win = s.window("traveller");
    s.press(&[SUPER, CTRL, RIGHT]);
    assert_eq!(s.workspaces(), ["*1:t1a@HEADLESS-1"], "no output there");

    s.ok("poise_add_virtual_output DP-1 1920 1080");
    wait("second output", || s.comp.get_outputs().len() == 2);
    // 17:w3 is the first workspace a binding switches to that is not assigned elsewhere.
    assert_eq!(s.workspaces(), ["*1:t1a@HEADLESS-1", "17:w3@DP-1"]);

    // The other output is to the right, also where its center is lower than ours.
    for key in [UP, DOWN] {
        s.press(&[SUPER, CTRL, key]);
        assert_eq!(s.workspaces(), ["*1:t1a@HEADLESS-1", "17:w3@DP-1"]);
    }
    s.press(&[SUPER, CTRL, RIGHT]);
    assert_eq!(s.workspaces(), ["*1:t1a@DP-1", "33:wp@HEADLESS-1"]);
    assert_eq!(s.workspace_of("traveller"), "1:t1a");
    s.press(&[SUPER, CTRL, LEFT]);
    assert_eq!(s.workspaces(), ["*1:t1a@HEADLESS-1", "17:w3@DP-1"]);
    // Nothing is further left: it stays. In sway it goes on from the other end.
    s.press(&[SUPER, CTRL, LEFT]);
    assert_eq!(s.workspaces(), ["*1:t1a@HEADLESS-1", "17:w3@DP-1"]);
}

/// A key that is held a little long runs its binding again, and a script that it starts can send
/// the same move twice. The workspace stays where the first one brought it.
#[test]
fn the_same_move_again_does_not_bring_a_workspace_back() {
    let s = Session::start("");
    s.ok("workspace number 1:t1a");
    let _win = s.window("traveller");
    s.ok("poise_add_virtual_output DP-1 1920 1080");
    wait("second output", || s.comp.get_outputs().len() == 2);
    let there = ["*1:t1a@DP-1", "33:wp@HEADLESS-1"];
    s.ok("move workspace to output right");
    assert_eq!(s.workspaces(), there);
    for _ in 0..3 {
        s.error("move workspace to output right");
        assert_eq!(s.workspaces(), there);
    }
}

/// The pointer stays on the screen that the workspace left, and another window comes up below it.
/// The mouse did not go to that window, so a nudge does not take the focus back.
#[test]
fn a_nudge_of_the_mouse_does_not_take_the_focus_from_a_moved_workspace() {
    let s = Session::start("focus_follows_mouse yes");
    s.ok("workspace number 17:w3");
    let _stays = s.window("stays");
    s.ok("workspace number 1:t1a");
    let _win = s.window("traveller");
    s.ok("poise_add_virtual_output DP-1 1920 1080");
    wait("second output", || s.comp.get_outputs().len() == 2);
    s.ok("poise_motion_abs 640 360");
    assert_eq!(s.focused(), "1:t1a");

    s.ok("move workspace to output right");
    s.comp.tick_ms(3000.0);
    for _ in 0..3 {
        s.ok("poise_motion_rel 1 0");
        assert_eq!(s.focused(), "1:t1a");
    }
    // The mouse goes to the other screen and comes back: now it does enter that window.
    s.ok("poise_motion_abs 1900 360");
    assert_eq!(s.focused(), "1:t1a");
    s.ok("poise_motion_abs 640 360");
    assert_eq!(s.focused(), "17:w3");
}

#[test]
fn impossible_workspace_commands_fail_like_in_sway() {
    let s = Session::start("");
    s.ok("workspace number 1:t1a");
    let _win = s.window("stay");
    s.ok("workspace number 5:t2a");
    for (command, error) in [
        (
            r#"rename workspace "nope" to "99:x""#,
            "There is no workspace with that name",
        ),
        ("rename workspace to 1:t1a", "Workspace already exists"),
        (
            "rename workspace to next",
            "Cannot use special workspace name 'next'",
        ),
        ("workspace number foo", "Invalid workspace number 'foo'"),
        (
            "move workspace to output nope",
            "Can't find output with name/direction 'nope'",
        ),
        (
            "move workspace to output right",
            "Can't find output with name/direction 'right'",
        ),
        ("focus output nope", "There is no output with that name."),
    ] {
        assert_eq!(s.error(command), error, "{command}");
    }
    assert_eq!(s.workspaces(), ["*5:t2a@HEADLESS-1", "1:t1a@HEADLESS-1"]);

    // An invalid command ends the list, one that merely fails does not.
    let reply = s
        .comp
        .run_command("rename workspace zzz to y; workspace number 7");
    assert_eq!(reply.matches("success").count(), 1, "{reply}");
    assert_eq!(s.focused(), "5:t2a");
    let reply = s
        .comp
        .run_command("move workspace to output nope; workspace number 7");
    assert_eq!(reply.matches("success").count(), 2, "{reply}");
    // The empty workspace that was left is gone.
    assert_eq!(s.workspaces(), ["*7@HEADLESS-1", "1:t1a@HEADLESS-1"]);

    s.ok("workspace next");
    assert_eq!(s.focused(), "1:t1a");
    s.ok("workspace back_and_forth");
    assert_eq!(s.focused(), "7");
    s.ok("rename workspace number 7 to 8:eight");
    assert_eq!(s.focused(), "8:eight");
}

#[test]
fn keys_match_by_symbol_code_and_alias() {
    let s = Session::start(
        r#"
bindsym Mod4+quotedbl exec echo translated >> @LOG@
bindsym Mod4+slash exec echo slash >> @LOG@
bindcode Mod4+45 exec echo first >> @LOG@
bindcode Mod4+53 exec echo code >> @LOG@
bindsym Mod4+Page_Up exec echo alias >> @LOG@
bindsym --to-code Mod4+Mod1+z exec echo to-code >> @LOG@
bindsym Mod4+a exec echo first-a >> @LOG@
bindsym Mod4+a exec echo plain-a >> @LOG@
bindsym --release Super_L exec echo tapped >> @LOG@
"#,
    );
    // `Mod4+Shift+2` is bound too, and the raw keysym wins over the translated one.
    s.press(&[SUPER, SHIFT, K7]);
    s.wait_log("slash");
    s.press(&[SUPER, X]);
    s.wait_log("code");
    s.press(&[SUPER, PAGE_UP]);
    s.wait_log("alias");
    s.press(&[SUPER, 56, Z]);
    s.wait_log("to-code");
    // Of two bindings for one press the last counts, and Shift or AltGr make it another press.
    s.press(&[SUPER, SHIFT, A]);
    s.press(&[SUPER, ALTGR, A]);
    s.press(&[SUPER, A]);
    s.wait_log("plain-a");
    // A modifier on its own fires on release only when no other key came in between.
    s.press(&[SUPER]);
    s.wait_log("tapped");
    assert_eq!(s.log(), "slash\ncode\nalias\nto-code\nplain-a\ntapped\n");
}

#[test]
fn clients_see_the_release_of_every_key_they_saw_pressed() {
    let s = Session::start("bindsym --release Mod4+x exec echo released >> @LOG@");
    let mut win = s.window("keys");
    win.bind_keyboard();
    win.wait_until(|c| c.keyboard_focused);
    s.press(&[SUPER, X]);
    s.wait_log("released");
    s.press(&[SUPER, K3]);
    win.roundtrip();
    let count = |code: u32, down: bool| {
        win.state
            .keys
            .iter()
            .filter(|k| **k == (code, down))
            .count()
    };
    assert_eq!((count(X, true), count(X, false)), (1, 1));
    assert_eq!((count(K3, true), count(K3, false)), (0, 0));
    assert_eq!(count(SUPER, true), 2);
}

/// Counted in compositor time: a `nop` binding shows up as an IPC `binding` event when the
/// compositor runs it, and a `SEND_TICK` marks a moment on the same event stream. A stopped or
/// slow test process can neither miss a repeat nor see one late.
#[test]
fn a_held_binding_repeats_unless_told_not_to() {
    let s = Session::start(
        "input type:keyboard repeat_delay 200\n\
         bindsym Mod4+x nop again\n\
         bindsym --no-repeat Mod4+Shift+x nop once",
    );
    let mut events = s.comp.ipc();
    events.subscribe(&["binding", "tick"]).expect("subscribe");
    // The next `nop` payload, or `tick:<payload>`.
    let mut next = || {
        let event = events.next_event().expect("ipc event");
        let body: serde_json::Value = serde_json::from_slice(&event.payload).expect("json");
        match body["binding"]["command"].as_str() {
            Some(command) => command.trim_start_matches("nop ").to_string(),
            None => format!("tick:{}", body["payload"].as_str().unwrap_or_default()),
        }
    };
    assert_eq!(
        next(),
        "tick:",
        "the first tick comes with the subscription"
    );
    s.key(SUPER, true);
    s.key(X, true);
    let mut again = 0;
    while again < 3 {
        assert_eq!(next(), "again");
        again += 1;
    }
    s.key(X, false);
    s.key(SHIFT, true);
    s.key(X, true);
    while next() != "once" {}
    // Several repeat intervals (200 ms delay, 40 per second) of compositor time, then a mark.
    std::thread::sleep(Duration::from_millis(600));
    let mut tick = s.comp.ipc();
    tick.send(MessageType::SendTick, b"held")
        .expect("send_tick");
    let mut after = Vec::new();
    loop {
        let run = next();
        if run == "tick:held" {
            break;
        }
        after.push(run);
    }
    assert!(
        after.is_empty(),
        "ran while held after --no-repeat: {after:?}"
    );
}

/// Ctrl+Alt+F1 leaves the session with all three keys down, and their releases never arrive.
#[test]
fn bindings_still_work_after_a_vt_switch() {
    const ALT: u32 = 56;
    const F1: u32 = 59;
    let s = Session::start("");
    for key in [CTRL, ALT, F1] {
        s.key(key, true);
    }
    s.ok("poise_release_keys");
    s.press(&[SUPER, K3]);
    assert_eq!(s.focused(), "17:w3");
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

/// The Swedish keymap, as text.
pub fn keymap() -> String {
    xkb::Keymap::new_from_names(
        &xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
        "",
        "",
        "se",
        "",
        None,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
    .expect("keymap")
    .get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1)
}

/// Types on a virtual keyboard like `wtype -M logo <key>` does.
pub fn type_virtually(socket: &Path, keymap: &str, modifiers: u32, keys: &[u32]) {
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
        .expect("manager")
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

#[test]
fn virtual_keyboards_trigger_bindings() {
    const LOGO: u32 = 64;
    let s = Session::start("");
    let mut win = s.window("typed-into");
    win.bind_keyboard();
    win.wait_until(|c| c.keyboard_focused);
    let keymap = keymap();

    type_virtually(&s.comp.wayland_socket, &keymap, LOGO, &[K1, X]);
    s.wait_log("switch 1:t1a");
    type_virtually(&s.comp.wayland_socket, &keymap, 0, &[Q]);
    win.roundtrip();
    // The bound key stays with the compositor, the others reach the window.
    assert_eq!(
        win.state.keys,
        [(X, true), (X, false), (Q, true), (Q, false)]
    );
}

/// Poise was away (VT switch) and comes back to a black screen while its GPU memory is restored.
#[test]
fn held_input_never_reaches_clients_or_sticks() {
    const LEFT_BUTTON: u32 = 0x110;
    const RIGHT_BUTTON: u32 = 0x111;
    let s = Session::start("");
    let mut win = s.window("typed-into");
    win.bind_keyboard();
    win.bind_pointer();
    win.wait_until(|c| c.keyboard_focused);
    // Two moves: the pointer may already be at the second point, and then nothing happens.
    s.ok("poise_motion_abs 600 300");
    s.ok("poise_motion_abs 640 360");
    assert!(win.wait_until(|c| c.pointer_inside));
    let button = |code: u32, down: bool| s.ok(&format!("poise_button {code} {}", u8::from(down)));

    // Down when the session goes away: the client sees them come up at once, and only once.
    s.key(X, true);
    button(LEFT_BUTTON, true);
    s.ok("poise_hold_input 1");
    win.roundtrip();
    assert_eq!(win.state.keys, [(X, true), (X, false)]);
    assert_eq!(
        win.state.buttons,
        [(LEFT_BUTTON, true), (LEFT_BUTTON, false)]
    );
    win.state.keys.clear();
    win.state.buttons.clear();
    s.key(X, false);
    button(LEFT_BUTTON, false);

    // Typed and clicked blindly, some of it still down when the screen comes back.
    s.press(&[Q]);
    button(LEFT_BUTTON, true);
    button(LEFT_BUTTON, false);
    for code in [SUPER, SHIFT, A] {
        s.key(code, true);
    }
    button(RIGHT_BUTTON, true);
    s.ok("poise_hold_input 0");
    button(RIGHT_BUTTON, false);
    for code in [A, SHIFT, SUPER] {
        s.key(code, false);
    }
    win.roundtrip();
    assert_eq!(win.state.keys, [], "no blind key arrives");
    assert_eq!(win.state.buttons, [], "no blind click arrives");

    // Nothing is stuck: plain keys are plain again, and bindings match.
    s.press(&[Q]);
    button(LEFT_BUTTON, true);
    button(LEFT_BUTTON, false);
    s.press(&[SUPER, K1]);
    s.wait_log("switch 1:t1a");
    win.roundtrip();
    let typed: Vec<_> = win.state.keys.iter().filter(|k| k.0 == Q).collect();
    assert_eq!(typed, [&(Q, true), &(Q, false)]);
    assert_eq!(
        win.state.buttons,
        [(LEFT_BUTTON, true), (LEFT_BUTTON, false)]
    );
}
