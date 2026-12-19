//! Windows that ask for fullscreen themselves (a video in a browser, F11, games), and what their
//! clients are told when the fullscreen state changes for any other reason.

use std::time::{Duration, Instant};

use poise_ai::ArrangeWorkspaceSpec;
use poise_harness::HeadlessCompositor;
use poise_harness::input_client::InputTestClient;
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
    assert!(!reply.contains("\"success\":false"), "{command}: {reply}");
}

fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < deadline, "timed out: {what}");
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
fn maximize_and_minimize_are_answered_and_change_nothing() {
    let comp = start();
    let mut a = open(&comp, "a");
    let before = (node(&comp, "a"), a.state.configure_size);
    assert_eq!(a.request(|t| t.set_maximized()), 1);
    assert_eq!(a.request(|t| t.unset_maximized()), 1);
    assert_eq!(a.request(|t| t.set_minimized()), 1);
    assert_eq!((node(&comp, "a"), a.state.configure_size), before);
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
    ai.arrange_workspace(&ArrangeWorkspaceSpec {
        layout: Some("splitv".to_string()),
        ..ArrangeWorkspaceSpec::default()
    })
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

#[test]
fn a_window_of_an_agent_never_covers_the_output_of_the_user() {
    let comp = start();
    let _user = open(&comp, "user");
    let mut agent = open(&comp, "agent");
    let mut ai = comp.ai();
    ai.create_agent_workspace("agent:a", "a", 800.0, 600.0)
        .expect("agent workspace");
    let windows = ai.list_windows(None, Some("agent")).expect("windows");
    ai.move_window_to_workspace(windows[0].id, "agent:a")
        .expect("move");

    let output = comp.get_outputs()[0].name.clone();
    let output = agent.output(&output);
    for named in [None, Some(&output)] {
        assert!(agent.request(|t| t.set_fullscreen(named)) > 0);
        told(&mut agent, true);
        assert_eq!(agent.state.configure_size, Some((800, 600)));
        let user = node(&comp, "user");
        assert_eq!(user["visible"], true);
        assert_eq!(user["focused"], true);
    }
    assert!(agent.request(|t| t.unset_fullscreen()) > 0);
    told(&mut agent, false);
}
