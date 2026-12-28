//! Tree commands through a real `SWAYSOCK`, with real windows: what a script sees in the replies,
//! in `get_tree` and in the events.

use std::time::Duration;

use poise_harness::HeadlessCompositor;
use poise_harness::input_client::InputTestClient;
use poise_harness::wait;
use poise_ipc::{EventType, IpcClient};
use serde_json::Value;

struct Session {
    comp: HeadlessCompositor,
    clients: Vec<InputTestClient>,
}

impl Session {
    fn new(windows: &[&str]) -> Self {
        let mut session = Self {
            comp: HeadlessCompositor::start(1200, 800),
            clients: Vec::new(),
        };
        for name in windows {
            session.open(name);
        }
        session
    }

    fn open(&mut self, name: &str) {
        let mut client = InputTestClient::connect(&self.comp.wayland_socket);
        client.open_toplevel(name);
        self.clients.push(client);
        let mut patience = wait::Patience::new();
        while find(&self.tree(), name).is_none() {
            assert!(!patience.exhausted(), "{name} did not open");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn tree(&self) -> Value {
        serde_json::to_value(self.comp.get_tree()).expect("tree")
    }

    fn node(&self, name: &str) -> Value {
        find(&self.tree(), name).unwrap_or_else(|| panic!("no {name}"))
    }

    fn reply(&self, command: &str) -> Vec<(bool, String)> {
        let reply = self.comp.run_command(command);
        let reply: Vec<Value> = serde_json::from_str(&reply).expect("reply");
        reply
            .iter()
            .map(|r| {
                let error = r["error"].as_str().unwrap_or_default().to_string();
                (r["success"] == true, error)
            })
            .collect()
    }

    fn ok(&self, command: &str) {
        let reply = self.reply(command);
        assert!(reply.iter().all(|(ok, _)| *ok), "{command}: {reply:?}");
    }

    /// The command fails, says why, and changes nothing.
    fn fails(&self, command: &str) {
        let before = self.shape();
        let reply = self.reply(command);
        assert!(
            reply.iter().all(|(ok, why)| !ok && !why.is_empty()),
            "{command}: {reply:?}"
        );
        assert_eq!(self.shape(), before, "{command}");
    }

    /// The focused workspace as text: `H[a V[b c*]] ~ d`, floating containers after `~`.
    fn shape(&self) -> String {
        let tree = self.tree();
        let ws = first(&tree, &|n| {
            n["type"] == "workspace" && first(n, &|c| c["focused"] == true).is_some()
        })
        .expect("focused workspace");
        let floating = children(&ws, "floating_nodes");
        let mut text = shape(&ws);
        if !floating.is_empty() {
            let floating: Vec<String> = floating.iter().map(shape).collect();
            text += &format!(" ~ {}", floating.join(" "));
        }
        text
    }
}

fn children(node: &Value, key: &str) -> Vec<Value> {
    node[key].as_array().cloned().unwrap_or_default()
}

fn first(node: &Value, want: &dyn Fn(&Value) -> bool) -> Option<Value> {
    if want(node) {
        return Some(node.clone());
    }
    ["nodes", "floating_nodes"]
        .iter()
        .flat_map(|key| children(node, key))
        .find_map(|n| first(&n, want))
}

fn find(tree: &Value, name: &str) -> Option<Value> {
    first(tree, &|n| n["app_id"] == name)
}

fn shape(node: &Value) -> String {
    let mark = if node["focused"] == true { "*" } else { "" };
    if let Some(name) = node["app_id"].as_str() {
        return format!("{name}{mark}");
    }
    let layout = match node["layout"].as_str().expect("layout") {
        "splith" => "H",
        "splitv" => "V",
        "tabbed" => "T",
        "stacked" => "S",
        other => other,
    };
    let inner: Vec<String> = children(node, "nodes").iter().map(shape).collect();
    format!("{layout}[{}]{mark}", inner.join(" "))
}

fn next_window_event(events: &mut IpcClient, change: &str) -> Value {
    for _ in 0..32 {
        let event = events.next_event().expect("event");
        if event.msg_type == EventType::Window as u32 {
            let body: Value = serde_json::from_slice(&event.payload).expect("json");
            if body["change"] == change {
                return body;
            }
        }
    }
    panic!("no window event `{change}`");
}

#[test]
fn a_window_moves_up_and_down_out_of_and_into_splits() {
    let mut s = Session::new(&["a", "b"]);
    s.ok("splitv");
    s.open("c");
    assert_eq!(s.shape(), "H[a V[b c*]]");
    s.ok("move up");
    assert_eq!(s.shape(), "H[a V[c* b]]");
    s.ok("move up");
    assert_eq!(s.shape(), "V[c* H[a V[b]]]");
    s.ok("move down");
    assert_eq!(s.shape(), "V[H[a V[c* b]]]");
    s.ok("move down");
    assert_eq!(s.shape(), "V[H[a V[b c*]]]");

    // The screen agrees with the tree.
    let (b, c) = (s.node("b")["rect"].clone(), s.node("c")["rect"].clone());
    assert_eq!(b["x"], c["x"]);
    assert!(c["y"].as_i64() > b["y"].as_i64(), "{b} {c}");
}

#[test]
fn commands_work_on_a_whole_container() {
    let mut s = Session::new(&["a", "b"]);
    s.ok("splitv");
    s.open("c");
    s.ok("focus parent, mark pair, move left");
    assert_eq!(s.shape(), "H[V[b c]* a]");
    s.ok("layout toggle splith tabbed; [con_mark=pair] focus");
    s.ok("floating enable");
    assert_eq!(children(&s.tree(), "nodes").len(), 2, "__i3 and one output");
    assert!(s.shape().contains(" ~ V[b c]*"), "{}", s.shape());
    s.ok("floating disable");
    assert!(!s.shape().contains('~'), "{}", s.shape());
    s.ok("[con_mark=pair] move scratchpad");
    let pad = first(&s.tree(), &|n| n["name"] == "__i3_scratch").expect("scratchpad");
    assert_eq!(children(&pad, "floating_nodes").len(), 1);
    s.ok("scratchpad show");
    assert!(s.shape().contains("V[b"), "{}", s.shape());
}

#[test]
fn criteria_pick_every_match_and_commas_keep_them() {
    let s = Session::new(&["a", "b", "c"]);
    let reply = s.reply("[app_id=\"^[ab]$\"] mark --add picked, floating enable; mark last");
    assert!(reply.iter().all(|(ok, _)| *ok), "{reply:?}");
    assert_eq!(s.shape(), "H[c*] ~ a b");
    assert_eq!(s.node("b")["marks"][0], "picked");
    assert_eq!(s.node("c")["marks"][0], "last");

    let id = s.node("a")["id"].clone();
    s.ok(&format!("[con_id={id}] focus"));
    assert_eq!(s.node("a")["focused"], true);
    s.ok("swap container with mark last");
    assert_eq!(s.shape(), "H[a*] ~ b c");
}

#[test]
fn what_cannot_be_done_says_why_and_changes_nothing() {
    let s = Session::new(&["a", "b"]);
    for command in [
        "focus sideways",
        "move container to mark nowhere",
        "move container to output NOWHERE",
        "swap container with mark nowhere",
        "swap container with con_id 1",
        "resize grow up 10 px",
        "layout spiral",
        "split diagonal",
        "move position 10 10",
        "workspace",
        "[con_mark=nowhere] focus",
        "[bogus=1] focus",
        "no_such_command",
    ] {
        s.fails(command);
    }
    // An unknown command ends the list, one that fails does not.
    assert_eq!(s.reply("no_such_command; focus left").len(), 1);
    let reply = s.reply("move container to mark nowhere; focus left");
    assert_eq!((reply[0].0, reply[1].0), (false, true), "{reply:?}");
}

#[test]
fn changes_are_announced() {
    let s = Session::new(&["a", "b"]);
    let mut events = s.comp.ipc();
    events.subscribe(&["window"]).expect("subscribe");
    for (command, change) in [
        ("move left", "move"),
        ("mark m", "mark"),
        ("floating enable", "floating"),
        ("fullscreen enable", "fullscreen_mode"),
        ("[app_id=a] urgent enable", "urgent"),
        ("[app_id=a] focus", "focus"),
        ("nop", "urgent"),
    ] {
        s.ok(command);
        let event = next_window_event(&mut events, change);
        let who = if ["focus", "urgent"].contains(&change) {
            "a"
        } else {
            "b"
        };
        assert_eq!(event["container"]["app_id"], who, "{command}: {event}");
    }
}

#[test]
fn a_dialog_opens_above_its_fullscreen_window() {
    let mut s = Session::new(&["a", "b"]);
    s.ok("fullscreen enable");
    let client = s.clients.last_mut().expect("client");
    client.open_dialog("dialog");
    let mut patience = wait::Patience::new();
    while find(&s.tree(), "dialog").is_none_or(|d| d["focused"] != true) {
        assert!(!patience.exhausted(), "{}", s.shape());
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(s.node("dialog")["visible"], true);
    assert_eq!(s.node("b")["fullscreen_mode"], 1);
    assert_eq!(s.node("a")["visible"], false);
}
