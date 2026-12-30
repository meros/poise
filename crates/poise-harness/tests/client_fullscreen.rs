//! Windows that ask for fullscreen themselves (a video in a browser, F11, games), and what their
//! clients are told when the fullscreen state changes for any other reason.

use std::time::Duration;

use poise_harness::HeadlessCompositor;
use poise_harness::input_client::InputTestClient;
use poise_harness::wait;
use serde_json::Value;

const FULL: (i32, i32) = (1200, 800);

fn start() -> HeadlessCompositor {
    HeadlessCompositor::start(FULL.0 as u32, FULL.1 as u32)
}

fn start_with_second_output() -> HeadlessCompositor {
    let comp = start();
    ok(&comp, "poise_add_virtual_output DP-1 1920 1080");
    wait("second output", || comp.get_outputs().len() == 2);
    comp
}

fn connect(comp: &HeadlessCompositor) -> InputTestClient {
    InputTestClient::connect(&comp.wayland_socket)
}

fn open(comp: &HeadlessCompositor, name: &str) -> InputTestClient {
    let mut client = connect(comp);
    client.open_toplevel(name);
    wait(name, || find(comp, name).is_some());
    client
}

fn ok(comp: &HeadlessCompositor, command: &str) {
    let reply = comp.run_command(command);
    assert!(!reply.contains("\"success\": false"), "{command}: {reply}");
}

fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let mut patience = wait::Patience::new();
    while !done() {
        assert!(!patience.exhausted(), "timed out: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The node called `name`, with the workspace and the output that it is on.
fn search(node: &Value, name: &str, at: (&str, &str)) -> Option<(Value, String, String)> {
    let own = node["name"].as_str().unwrap_or_default();
    let at = match node["type"].as_str() {
        Some("output") => (own, at.1),
        Some("workspace") => (at.0, own),
        _ => at,
    };
    if node["app_id"] == name {
        return Some((node.clone(), at.0.to_string(), at.1.to_string()));
    }
    ["nodes", "floating_nodes"]
        .iter()
        .filter_map(|key| node[key].as_array())
        .flatten()
        .find_map(|n| search(n, name, at))
}

fn find(comp: &HeadlessCompositor, name: &str) -> Option<(Value, String, String)> {
    let tree = serde_json::to_value(comp.get_tree()).expect("tree");
    search(&tree, name, ("", ""))
}

fn node(comp: &HeadlessCompositor, name: &str) -> Value {
    find(comp, name).unwrap_or_else(|| panic!("no {name}")).0
}

fn output_of(comp: &HeadlessCompositor, name: &str) -> String {
    find(comp, name).unwrap_or_else(|| panic!("no {name}")).1
}

/// The client was told that it is fullscreen, or not.
fn told(client: &mut InputTestClient, fullscreen: bool) {
    client.roundtrip();
    assert_eq!(client.state.fullscreen, fullscreen);
}

#[test]
fn a_client_gets_fullscreen_and_gives_it_back() {
    let comp = start();
    let _a = open(&comp, "a");
    let mut b = open(&comp, "b");
    let tiled = b.state.configure_size.expect("size");
    told(&mut b, false);

    assert!(b.request(|t| t.set_fullscreen(None)) > 0);
    told(&mut b, true);
    assert_eq!(b.state.configure_size, Some(FULL));
    assert_eq!(node(&comp, "b")["fullscreen_mode"], 1);
    assert_eq!(node(&comp, "a")["visible"], false);

    // Asking for what it has is answered too.
    assert_eq!(b.request(|t| t.set_fullscreen(None)), 1);
    told(&mut b, true);

    assert!(b.request(|t| t.unset_fullscreen()) > 0);
    told(&mut b, false);
    assert_eq!(b.state.configure_size, Some(tiled));
    assert_eq!(node(&comp, "b")["fullscreen_mode"], 0);
    assert_eq!(b.request(|t| t.unset_fullscreen()), 1);
}

#[test]
fn a_tile_that_asks_to_be_maximized_or_minimized_is_answered_and_stays() {
    let comp = start();
    let mut a = open(&comp, "a");
    let before = (node(&comp, "a"), a.state.configure_size);
    assert_eq!(a.request(|t| t.set_maximized()), 1);
    assert_eq!(a.request(|t| t.unset_maximized()), 1);
    assert_eq!(a.request(|t| t.set_minimized()), 1);
    assert_eq!((node(&comp, "a"), a.state.configure_size), before);
}

fn workspace_of(comp: &HeadlessCompositor, name: &str) -> String {
    find(comp, name).unwrap_or_else(|| panic!("no {name}")).2
}

#[test]
fn an_app_puts_its_floating_window_away_while_it_has_the_focus() {
    let comp = start();
    let _a = open(&comp, "a");
    let mut b = open(&comp, "b");
    ok(&comp, "[app_id=b] floating enable");
    let place = node(&comp, "b")["rect"].clone();

    // Some games do this when they lose the focus.
    ok(&comp, "[app_id=a] focus");
    assert!(b.request(|t| t.set_minimized()) > 0);
    assert_ne!(workspace_of(&comp, "b"), "__i3_scratch");

    ok(&comp, "[app_id=b] focus");
    assert!(b.request(|t| t.set_minimized()) > 0);
    assert_eq!(workspace_of(&comp, "b"), "__i3_scratch");
    assert_eq!(node(&comp, "a")["focused"], true);

    ok(&comp, "scratchpad show");
    assert_eq!(node(&comp, "b")["focused"], true);
    assert_eq!(node(&comp, "b")["rect"], place);
}

/// Only where it floats. A tile that asks before it opens has the size of the tile at once.
#[test]
fn a_floating_window_can_open_maximized() {
    for floats in [false, true] {
        let comp = start();
        if floats {
            ok(&comp, "for_window [app_id=b] floating enable");
        }
        let _a = open(&comp, "a");
        let mut b = connect(&comp);
        b.open_with("b", |t| t.set_maximized());
        b.roundtrip();
        let (width, height) = b.state.configure_size.expect("size");
        let node = node(&comp, "b");
        let fills = width > FULL.0 - 20 && height > FULL.1 - 60;
        assert_eq!(fills, floats, "{width}x{height}");
        assert_eq!(node["type"] == "floating_con", floats);
        b.request(|t| t.unset_maximized());
        let own = b.state.configure_size.expect("size");
        assert_eq!(own == (width, height), !floats, "{own:?}");
    }
}

#[test]
fn a_window_can_open_fullscreen() {
    let comp = start();
    let _a = open(&comp, "a");
    let mut b = connect(&comp);
    b.open_fullscreen("b", None);
    told(&mut b, true);
    assert_eq!(b.state.configure_size, Some(FULL));
    let b_node = node(&comp, "b");
    assert_eq!(b_node["fullscreen_mode"], 1);
    assert_eq!(b_node["focused"], true);

    // One that changes its mind before its first commit opens as usual.
    let mut c = connect(&comp);
    c.open_with("c", |t| {
        t.set_fullscreen(None);
        t.unset_fullscreen();
        t.set_maximized();
    });
    told(&mut c, false);
    assert_eq!(node(&comp, "c")["fullscreen_mode"], 0);
}

#[test]
fn a_named_output_is_where_it_goes() {
    let comp = start_with_second_output();
    let first = comp.get_outputs()[0].name.clone();
    let other = if first == "DP-1" {
        comp.get_outputs()[1].name.clone()
    } else {
        first
    };
    ok(&comp, &format!("focus output {other}"));
    let _a = open(&comp, "a");
    let mut b = open(&comp, "b");
    assert_eq!(output_of(&comp, "b"), other);

    // The focused window takes the focus along, as in sway.
    let dp = b.output("DP-1");
    b.request(|t| t.set_fullscreen(Some(&dp)));
    told(&mut b, true);
    assert_eq!(b.state.configure_size, Some((1920, 1080)));
    assert_eq!(output_of(&comp, "b"), "DP-1");
    assert_eq!(node(&comp, "b")["focused"], true);
    assert_eq!(node(&comp, "a")["visible"], true);

    // One that opens there does not take it, and covers what was fullscreen.
    ok(&comp, "[app_id=a] focus");
    let mut c = connect(&comp);
    c.open_fullscreen("c", Some("DP-1"));
    told(&mut c, true);
    assert_eq!(c.state.configure_size, Some((1920, 1080)));
    assert_eq!(output_of(&comp, "c"), "DP-1");
    assert_eq!(node(&comp, "a")["focused"], true);
    told(&mut b, false);

    // Neither does one without focus.
    let target = c.output(&other);
    c.request(|t| t.set_fullscreen(Some(&target)));
    assert_eq!(output_of(&comp, "c"), other);
    told(&mut c, true);
    assert_eq!(c.state.configure_size, Some(FULL));
}

#[test]
fn the_client_is_told_whatever_made_the_change() {
    let comp = start();
    let mut a = open(&comp, "a");
    let mut b = open(&comp, "b");

    ok(&comp, "fullscreen enable");
    told(&mut b, true);
    // Another window becomes fullscreen.
    ok(&comp, "[app_id=a] fullscreen enable");
    told(&mut a, true);
    told(&mut b, false);
    ok(&comp, "[app_id=a] fullscreen disable");
    told(&mut a, false);

    // The scratchpad ends it.
    ok(&comp, "[app_id=b] focus, fullscreen enable");
    told(&mut b, true);
    ok(&comp, "move scratchpad");
    told(&mut b, false);
    // A hidden window is answered and stays hidden.
    assert_eq!(b.request(|t| t.set_fullscreen(None)), 1);
    told(&mut b, false);
    assert_eq!(node(&comp, "b")["fullscreen_mode"], 0);

    // Undo goes back to when it was fullscreen, and redo to when it was not.
    ok(&comp, "[app_id=a] focus, fullscreen enable");
    let mut ai = comp.ai();
    ai.run_commands("layout splitv", None, false)
        .expect("checkpoint");
    ok(&comp, "fullscreen disable");
    told(&mut a, false);
    assert!(ai.undo().expect("undo").applied);
    told(&mut a, true);
    assert!(ai.redo().expect("redo").applied);
    told(&mut a, false);
}

#[test]
fn the_state_is_sent_when_the_size_stays_the_same() {
    let comp = start();
    ok(&comp, "gaps inner all set 0; gaps outer all set 0");
    let mut a = open(&comp, "a");
    assert_eq!(a.state.configure_size, Some(FULL));
    assert!(a.request(|t| t.set_fullscreen(None)) > 0);
    told(&mut a, true);
    assert!(a.request(|t| t.unset_fullscreen()) > 0);
    told(&mut a, false);
}
