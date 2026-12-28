//! Tier 3: `bindsym` for mouse buttons and the wheel with a real client: it gets nothing of what
//! runs a command, and everything else.

use poise_config::sway::parse_sway_config;
use poise_harness::HeadlessCompositor;
use poise_harness::input_client::InputTestClient;
use serde_json::Value;

const MIDDLE: u32 = 0x112;
const SUPER: u32 = 125;

const CONFIG: &str = "xwayland disable\n\
    bindsym --whole-window Mod4+button2 nop press\n\
    bindsym --whole-window Mod4+button5 nop wheel\n\
    bindsym --whole-window --release Mod4+button8 nop release\n";

#[test]
fn the_app_gets_only_what_runs_no_command() {
    let comp = HeadlessCompositor::start_with_manual_clock(1280, 720, parse_sway_config(CONFIG));
    let ok = |command: &str| {
        let reply = comp.run_command(command);
        assert!(!reply.contains("\"success\": false"), "{command}: {reply}");
    };
    let mut app = InputTestClient::connect(&comp.wayland_socket);
    app.bind_pointer();
    app.create_virtual_pointer();
    app.open_toplevel("app");
    comp.tick_ms(400.0);
    app.virtual_pointer_motion_absolute(300, 300, 1280, 720);
    assert!(app.wait_until(|s| s.pointer_inside));

    let mut events = comp.ipc();
    events.subscribe(&["binding"]).expect("subscribe");
    let mut next = || -> (String, String, String) {
        let event = events.next_event().expect("a binding event");
        let body: Value = serde_json::from_slice(&event.payload).expect("json");
        let word = |name: &str| {
            body["binding"][name]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        };
        (word("command"), word("symbol"), word("input_type"))
    };
    let is = |command: &str, symbol: &str| (command.into(), symbol.into(), "mouse".into());

    ok(&format!("poise_key {SUPER} 1"));
    ok(&format!("poise_button {MIDDLE} 1"));
    assert_eq!(next(), is("nop press", "button2"));
    ok(&format!("poise_button {MIDDLE} 0"));
    ok("poise_button 275 1");
    ok("poise_button 275 0");
    assert_eq!(next(), is("nop release", "button8"));
    app.virtual_pointer_scroll(15.0);
    assert_eq!(next(), is("nop wheel", "button5"));
    ok(&format!("poise_button {MIDDLE} 1"));
    assert_eq!(next(), is("nop press", "button2"));
    // The key first: the release still belongs to the press.
    ok(&format!("poise_key {SUPER} 0"));
    ok(&format!("poise_button {MIDDLE} 0"));
    app.roundtrip();
    assert_eq!((app.state.buttons.len(), app.state.axis_events), (0, 0));

    ok(&format!("poise_button {MIDDLE} 1"));
    ok(&format!("poise_button {MIDDLE} 0"));
    app.virtual_pointer_scroll(15.0);
    assert!(app.wait_until(|s| s.axis_events == 1));
    assert_eq!(app.state.buttons, [(MIDDLE, true), (MIDDLE, false)]);
}
