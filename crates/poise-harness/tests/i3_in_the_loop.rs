//! The i3 shell in the loop, without a program around it: what its keys do while input is held, and
//! how the owner answers what an agent asks.

use poise_backend::PoiseState;
use poise_backend::keys::PhysicalKey;
use poise_backend::keys::emergency::EmergencyChord;
use poise_backend::runtime::{SharedRuntime, WaylandSocketSpec, shell_args};
use poise_config::PoiseConfig;
use poise_shell_i3::ShellI3;
use poise_types::input::DeviceId;
use poise_wayland::{ClientEvent, ClientHost as _, LockEvent};

fn i3(state: &mut PoiseState) -> &mut ShellI3 {
    state.shell.downcast_mut().expect("the i3 shell")
}

/// A key of a real keyboard, by the kernel's code.
fn key(state: &mut PoiseState, code: u32, pressed: bool) -> PhysicalKey {
    let keyboard = DeviceId::unique();
    state.physical_key(&mut EmergencyChord::default(), keyboard, code, pressed, 0)
}

fn make_test_session(mut config: PoiseConfig) -> (tempfile::TempDir, SharedRuntime, PoiseState) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let wl_sock = tmp.path().join("wayland-test.sock");
    let ipc_sock = tmp.path().join("sway.sock");
    let ai_sock = tmp.path().join("ai.sock");
    let runtime = SharedRuntime::new(WaylandSocketSpec::ExplicitPath(wl_sock), &ipc_sock)
        .expect("create shared runtime");
    config.appearance.animate_layout = false;
    let shell = ShellI3::factory(config, None).make(&shell_args(&ipc_sock, Some(&ai_sock)));
    let mut state = PoiseState::new(
        runtime.display.handle(),
        runtime.loop_handle.clone(),
        shell,
        runtime.wayland_label.clone(),
        "OUT-1",
        1280,
        720,
    );
    state.start_shell();
    (tmp, runtime, state)
}

#[test]
fn held_input_only_switches_the_vt() {
    const CTRL: u32 = 29;
    const ALT: u32 = 56;
    const SUPER: u32 = 125;
    const KEY_2: u32 = 3;
    const F2: u32 = 60;
    let (_tmp, _runtime, mut state) = make_test_session(PoiseConfig::default());
    let chord = |state: &mut PoiseState| {
        for (code, dir) in [(SUPER, true), (KEY_2, true), (KEY_2, false), (SUPER, false)] {
            assert_eq!(key(state, code, dir), PhysicalKey::Done);
        }
        i3(state).wm.active_workspace_id()
    };

    let first = i3(&mut state).wm.active_workspace_id();
    state.input_held = true;
    assert_eq!(chord(&mut state), first, "no other binding runs");

    let to_console_2 = |state: &mut PoiseState| {
        key(state, CTRL, true);
        key(state, ALT, true);
        key(state, F2, true)
    };
    assert_eq!(to_console_2(&mut state), PhysicalKey::SwitchVt(2));

    // Released after the screens came back: the client never saw the press.
    state.input_held = false;
    for code in [F2, ALT, CTRL] {
        key(&mut state, code, false);
    }
    let switched = to_console_2(&mut state);
    assert_eq!(switched, PhysicalKey::SwitchVt(2), "keys work again");
    for code in [F2, ALT, CTRL] {
        key(&mut state, code, false);
    }
    assert_ne!(chord(&mut state), first, "bindings work again");
}

const SUPER: u32 = 125;
const KEY_Y: u32 = 21;
const KEY_N: u32 = 49;

/// A session with `poise_approve` and `poise_reject` on Super+y and Super+n, whose agent
/// waits to go to workspace 7.
fn waiting_agent(commands: &str) -> (tempfile::TempDir, SharedRuntime, PoiseState) {
    let config = PoiseConfig::from_sway_config(
        "bindsym Mod4+y poise_approve\nbindsym Mod4+n poise_reject\n\
             bindsym --locked Mod4+Shift+y poise_approve\n",
    );
    let (tmp, runtime, mut state) = make_test_session(config);
    state.manual_clock_ms = Some(10_000);
    ask(&mut state, commands);
    (tmp, runtime, state)
}

fn ask(state: &mut PoiseState, commands: &str) {
    i3(state).ai.approval_queue.enqueue(
        "claude",
        Some("tok-1".to_string()),
        "ai.run_commands",
        serde_json::json!({ "commands": commands }).to_string(),
        format!("Run commands: {commands}"),
        None,
        Vec::new(),
        10_000,
        None,
        None,
        std::collections::BTreeMap::new(),
        None,
    );
}

/// Draw a frame, show it, and let `ms` go by.
fn show(state: &mut PoiseState, ms: u64) {
    state.sync_scene(0.0);
    state.record_frame(0, false);
    *state.manual_clock_ms.as_mut().unwrap() += ms;
}

fn press_with_super(state: &mut PoiseState, code: u32) {
    for (code, dir) in [(SUPER, true), (code, true), (code, false), (SUPER, false)] {
        key(state, code, dir);
    }
}

fn waiting(state: &mut PoiseState) -> usize {
    i3(state).ai.approval_queue.pending_count()
}

fn workspace(state: &mut PoiseState) -> String {
    let wm = &i3(state).wm;
    wm.workspaces[&wm.active_workspace_id().unwrap()]
        .name
        .clone()
}

/// The texts that the shell draws over everything.
fn labels(state: &PoiseState) -> Vec<String> {
    let nodes = state.scene.collect_paint_order();
    let text = nodes.iter().filter_map(|n| match &n.kind {
        poise_scene::SceneNodeKind::TextLabel { text, .. } => Some(text.clone()),
        _ => None,
    });
    text.collect()
}

#[test]
fn a_key_answers_the_request_that_was_on_the_screen_for_half_a_second() {
    let (_tmp, _runtime, mut state) = waiting_agent("workspace 7");
    press_with_super(&mut state, KEY_Y);
    assert_eq!(waiting(&mut state), 1, "nothing was on the screen yet");
    show(&mut state, 499);
    assert_eq!(
        labels(&state),
        [
            "claude asks: Run commands: workspace 7",
            "Super+y: yes, Super+n: no"
        ]
    );
    press_with_super(&mut state, KEY_Y);
    assert_eq!(waiting(&mut state), 1, "too soon to have read it");
    show(&mut state, 1);
    press_with_super(&mut state, KEY_Y);
    assert_eq!(waiting(&mut state), 0);
    assert_eq!(workspace(&mut state), "7");
    state.sync_scene(0.0);
    assert!(labels(&state).is_empty());

    // The next one needs its own time, however long the key stays down.
    ask(&mut state, "workspace 8");
    ask(&mut state, "workspace 9");
    show(&mut state, 600);
    press_with_super(&mut state, KEY_N);
    assert_eq!(
        (waiting(&mut state), workspace(&mut state).as_str()),
        (1, "7")
    );
    press_with_super(&mut state, KEY_Y);
    assert_eq!(waiting(&mut state), 1);
    show(&mut state, 500);
    press_with_super(&mut state, KEY_Y);
    assert_eq!(
        (waiting(&mut state), workspace(&mut state).as_str()),
        (0, "9")
    );
}

#[test]
fn a_new_request_waits_its_turn() {
    let (_tmp, _runtime, mut state) = waiting_agent("workspace 7");
    show(&mut state, 600);
    ask(&mut state, "exec evil");
    press_with_super(&mut state, KEY_Y);
    assert_eq!(
        (waiting(&mut state), workspace(&mut state).as_str()),
        (1, "7")
    );
    assert_eq!(
        i3(&mut state)
            .ai
            .approval_queue
            .pending()
            .next()
            .unwrap()
            .summary,
        "Run commands: exec evil"
    );
}

/// No socket, virtual keyboard or key repeat answers for the owner.
#[test]
fn only_a_device_answers_a_request() {
    use poise_shell::{Effects, KeyId, KeyReading, KeyReadings, Modifiers};
    let (_tmp, _runtime, mut state) = waiting_agent("workspace 7");
    show(&mut state, 600);
    for (code, down) in [(125_u32, 1), (21, 1), (21, 0), (125, 0)] {
        let done = state.handle_input_ipc_command(&format!("poise_key {code} {down}"));
        assert!(done.is_some());
    }
    assert_eq!(waiting(&mut state), 1, "a command that sends keys");

    let reading = KeyReading {
        modifiers: Modifiers::SUPER,
        key: "y".to_string(),
    };
    let readings = KeyReadings {
        binding: vec![reading.clone()],
        text: reading,
    };
    for pressed in [true, false] {
        let id = KeyId {
            source: 1,
            code: 29,
        };
        let mut fx = Effects::new();
        let _ = state.route_key(id, &readings, pressed, &mut fx);
        state.finish_key(fx);
    }
    assert_eq!(waiting(&mut state), 1, "a virtual keyboard");

    for command in ["poise_approve", "poise_reject", "nop; poise_approve"] {
        let (_, results) = i3(&mut state).wm.run_commands(command);
        assert!(results.iter().any(Result::is_err), "{command}");
    }
    assert_eq!(waiting(&mut state), 1, "a command");

    // The key is held over the answer, and the next request comes on the screen.
    ask(&mut state, "workspace 8");
    key(&mut state, SUPER, true);
    key(&mut state, KEY_Y, true);
    assert_eq!(
        (waiting(&mut state), workspace(&mut state).as_str()),
        (1, "7")
    );
    for _ in 0..5 {
        show(&mut state, 600);
        state.tick_key_repeat();
    }
    key(&mut state, KEY_Y, false);
    key(&mut state, SUPER, false);
    assert_eq!(
        (waiting(&mut state), workspace(&mut state).as_str()),
        (1, "7")
    );
}

#[test]
fn no_key_answers_a_request_behind_the_lock_or_right_after_it() {
    const SHIFT: u32 = 42;
    let (_tmp, _runtime, mut state) = waiting_agent("workspace 7");
    show(&mut state, 600);
    let lock = |state: &mut PoiseState, locked: bool| {
        state.clients.inherit_lock(locked);
        assert_eq!(state.clients.end_unclaimed_lock(), !locked);
        let event = if locked {
            LockEvent::Asked { was_open: true }
        } else {
            LockEvent::Unlocked
        };
        state.client_event(ClientEvent::Lock(event));
    };
    lock(&mut state, true);
    for _ in 0..2 {
        press_with_super(&mut state, KEY_Y);
        key(&mut state, SHIFT, true);
        press_with_super(&mut state, KEY_Y);
        key(&mut state, SHIFT, false);
        show(&mut state, 600);
    }
    assert!(labels(&state).is_empty(), "{:?}", labels(&state));
    assert_eq!(waiting(&mut state), 1);

    lock(&mut state, false);
    press_with_super(&mut state, KEY_Y);
    assert_eq!(
        waiting(&mut state),
        1,
        "read before the lock does not count"
    );
    show(&mut state, 500);
    press_with_super(&mut state, KEY_Y);
    assert_eq!(waiting(&mut state), 0);
}

#[test]
fn a_request_that_does_not_fit_is_not_approved_by_a_key() {
    let commands = format!("workspace 7; {}exec evil", "nop; ".repeat(100));
    let (_tmp, _runtime, mut state) = waiting_agent(&commands);
    show(&mut state, 600);
    assert!(labels(&state)[0].ends_with('…'));
    assert!(labels(&state)[1].starts_with("too long to show here"));
    press_with_super(&mut state, KEY_Y);
    assert_eq!(waiting(&mut state), 1);
    press_with_super(&mut state, KEY_N);
    assert_eq!(waiting(&mut state), 0);
    assert_eq!(workspace(&mut state), "1");
}

/// The agent wrote the text: nothing in it may be hidden or turn the line around.
#[test]
fn a_request_shows_what_is_hidden_in_it() {
    let (_tmp, _runtime, mut state) = waiting_agent("exec a\n\u{202e}b\u{200b}");
    show(&mut state, 0);
    assert_eq!(labels(&state)[0], "claude asks: Run commands: exec a⏎□b□");
}

/// The title is the app's: it is named, and a long one leaves the owner the yes key.
#[test]
fn a_request_for_a_picture_names_the_window() {
    let (_tmp, _runtime, mut state) = waiting_agent("exec a");
    let shell = i3(&mut state);
    let (window, _) = shell.wm.open_window("t".repeat(300), "bank");
    let queue = &mut shell.ai.approval_queue;
    queue.mark_rejected("apr-1", None, "owner", 10_000).unwrap();
    queue.enqueue(
        "claude",
        Some("tok-1".to_string()),
        "ai.capture_window",
        serde_json::json!({ "window_id": window.raw() }).to_string(),
        String::new(),
        None,
        vec![window.raw()],
        10_000,
        None,
        None,
        std::collections::BTreeMap::new(),
        None,
    );
    show(&mut state, 0);
    let labels = labels(&state);
    let line = format!("claude asks: Take a picture of bank, “{}…”", "t".repeat(60));
    assert_eq!(labels[0], line);
    assert!(labels[1].contains(": yes"), "{labels:?}");
}
