//! What commands changed since the config was read is still so after a live switch, a crash and a
//! fallback (see `docs/LIVE_SWITCH.md`, "What survives").

use std::time::{Duration, Instant};

use poise_harness::hosted::{HostedDesk, signal};
use poise_harness::input_client::InputTestClient;
use poise_harness::raw_client::RawClient;
use poise_ipc::IpcTreeNode;
use serde_json::{Value, json};

const T: Duration = Duration::from_secs(10);
const KEY_CAPSLOCK: u32 = 58;
const KEY_NUMLOCK: u32 = 69;

fn run(desk: &HostedDesk, command: &str) {
    let reply = desk.command(command);
    assert!(
        reply.contains("true") && !reply.contains("false"),
        "{command}: {reply}"
    );
}

fn ask(desk: &HostedDesk, what: &str) -> Value {
    serde_json::from_str(&desk.inspect(what)).expect("json")
}

/// Poise reports its state at most every 16 ms.
fn let_it_report() {
    std::thread::sleep(Duration::from_millis(50));
}

/// Everything that the commands of these tests change, as Poise has it now.
fn facts(desk: &HostedDesk) -> Value {
    let dump = ask(desk, "dump");
    let mut outputs = dump["outputs"].clone();
    for output in outputs.as_array_mut().expect("outputs") {
        // Belongs to one process.
        output["id"].take();
    }
    json!({
        "set_at_runtime": dump["set_at_runtime"],
        "caps_lock": dump["keyboard_leds"]["caps_lock"],
        "num_lock": dump["keyboard_leds"]["num_lock"],
        "outputs": outputs,
        "layer_effects": ask(desk, "glass")["layer_effects"],
        "windows": desk.windows(),
    })
}

fn output(facts: &Value, name: &str) -> Value {
    let outputs = facts["outputs"].as_array().expect("outputs");
    let found = outputs.iter().find(|o| o["name"] == name);
    found.unwrap_or_else(|| panic!("no {name}")).clone()
}

/// Output commands take effect a moment after their reply.
fn wait_facts(desk: &HostedDesk, what: &str, done: impl Fn(&Value) -> bool) -> Value {
    let until = Instant::now() + T;
    loop {
        let now = facts(desk);
        if done(&now) {
            return now;
        }
        assert!(Instant::now() < until, "{what}: {now:#}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn switch(desk: &HostedDesk) {
    let (ok, reply) = desk.ctl(&["switch"]);
    assert!(ok, "{reply}");
}

/// Whether the window called `title` floats.
fn floats(node: &Value, title: &str) -> bool {
    let children = |list: &str| node[list].as_array().cloned().unwrap_or_default();
    children("floating_nodes")
        .iter()
        .any(|n| n["name"] == title || floats(n, title))
        || children("nodes").iter().any(|n| floats(n, title))
}

#[test]
fn what_commands_set_outlives_switch_crash_and_fallback() {
    let desk = HostedDesk::start_with(
        &["--probation", "0.2", "--switch-limit", "2"],
        &["--second-output", "--binding-mode", "resize"],
    );
    let untouched = facts(&desk);
    let mut apps = Vec::new();
    for name in ["one", "two", "three"] {
        let mut app = InputTestClient::connect(&desk.wayland_socket);
        app.open_toplevel(name);
        app.roundtrip();
        apps.push(app);
    }
    // Keys first: they would wake the output that is off.
    for key in [KEY_CAPSLOCK, KEY_NUMLOCK] {
        run(&desk, &format!("poise_key {key} 1"));
        run(&desk, &format!("poise_key {key} 0"));
    }
    for command in [
        "output * bg #204060 solid_color",
        "output HEADLESS-1 mode 1000x600@75Hz scale 1.25 pos 600 40",
        "output HEADLESS-2 transform 90 pos 0 0",
        "output HEADLESS-2 power off",
        "gaps inner all set 6",
        "gaps outer all set 10",
        "gaps top all set 3",
        "gaps inner current plus 2",
        "workspace 7 gaps inner 1",
        "corner_radius 8",
        "default_dim_inactive 0.25",
        "poise_edge lines off",
        "poise_reduced_motion on",
        "poise_edge animation move 120",
        "font pango:Sans Medium 11",
        r#"[title="one"] border pixel 5"#,
        "floating_snap toggle",
        "hide_lone_tab toggle",
        // Its name until 0.9.0.
        "poise_look win31",
        "client.focused #cfe3d0 #cfe3d0 #282828 #2f5d3a #2f5d3a",
        "client.unfocused #ebdbb2 #ebdbb2 #665c54 #d5c4a1 #d5c4a1",
        r#"for_window [title="late"] floating enable"#,
        r#"layer_effects "bar" "liquid_glass enable; liquid_glass_frost 0.35""#,
        r##"poise_style card "fill #204060; radius 24""##,
        "poise_engine master-stack",
        "mode resize",
    ] {
        run(&desk, command);
    }
    let before = wait_facts(&desk, "the settings", |f| {
        output(f, "HEADLESS-1")["scale"] == 1.25
            && output(f, "HEADLESS-2")["transform"] == "90"
            && output(f, "HEADLESS-2")["power"] == false
    });

    // Each command did something, so that the comparison below says something.
    let first = output(&before, "HEADLESS-1");
    assert_eq!(first["rect"]["x"], 600);
    assert_eq!(first["rect"]["y"], 40);
    assert_eq!(first["rect"]["width"], 800);
    assert_eq!(first["current_mode"]["refresh"], 75_000);
    let set = &before["set_at_runtime"];
    assert_eq!(set["wallpaper"], json!(["#204060", "solid_color"]));
    assert_eq!(set["inner_gap"], 6.0);
    assert_eq!(set["outer_gap"], 10.0);
    assert_eq!(set["side_gaps"], json!({ "top": 3.0 }));
    assert_eq!(set["workspace_gaps"], json!({ "7": { "inner": 1.0 } }));
    assert_eq!(
        set["settings"],
        json!([
            "corner_radius 8",
            "default_dim_inactive 0.25",
            "poise_edge lines off",
            "poise_reduced_motion on",
            "poise_edge animation move 120",
            "font Sans Medium 11",
            "floating_snap off",
            "hide_lone_tab on",
        ])
    );
    assert_eq!(set["look"], "retro");
    let colors = set["title_colors"].as_array().expect("colours");
    let of: Vec<&Value> = colors.iter().map(|c| &c[0]).collect();
    assert_eq!(of, ["focused", "unfocused"], "{set}");
    assert_eq!(set["window_rules"].as_array().map(Vec::len), Some(1));
    assert!(set["parts"]["card"].is_string(), "{set}");
    assert_eq!(set["binding_mode"], "resize");
    assert!(before["layer_effects"]["bar"].is_object(), "{before}");
    for lock in ["caps_lock", "num_lock"] {
        assert_ne!(before[lock], untouched[lock], "{lock}");
    }

    let_it_report();
    let bad = json!({"cmd": "switch", "command": desk.poise_command(&["--crash"])});
    for how in ["switch", "crash", "fallback", "switch again"] {
        match how {
            "crash" => drop(desk.kill_and_wait()),
            "fallback" => {
                let reply = desk.ask(&bad).expect("a reply");
                assert_eq!(reply["fell_back"], true, "{reply}");
                desk.wait_for(desk.generation());
            }
            _ => switch(&desk),
        }
        for app in &mut apps {
            app.roundtrip();
        }
        assert_eq!(facts(&desk), before, "after the {how}");
        let_it_report();
    }

    // The rule still works, not only its text.
    let mut late = InputTestClient::connect(&desk.wayland_socket);
    late.open_toplevel("late");
    late.roundtrip();
    let tree = ask(&desk, "dump")["tree"].clone();
    assert!(floats(&tree, "late"), "{tree:#}");
    assert!(!floats(&tree, "one"), "{tree:#}");
}

/// A hang that comes after HDR has worked may be a loaded computer: HDR stays. The second one soon
/// after turns it off, as a crash does, and the log says so.
#[test]
fn hdr_outlives_one_hang() {
    let desk = HostedDesk::start_with(&["--probation", "0", "--hang-limit", "1"], &[]);
    let hdr = || facts(&desk)["set_at_runtime"]["outputs"]["*"]["hdr"].clone();
    run(&desk, "output * hdr on");
    wait_facts(&desk, "HDR on", |f| {
        f["set_at_runtime"]["outputs"]["HEADLESS-1"]["hdr"] == true
    });
    // A virtual output has no connector: this gives it the colours.
    run(&desk, "poise_set_output_hdr * on");
    // HDR counts as working after 10 s, and Poise looks when something happens.
    let until = Instant::now() + Duration::from_secs(11);
    while Instant::now() < until {
        run(&desk, "nop");
        std::thread::sleep(Duration::from_millis(500));
    }
    signal(desk.poise_pid(), libc::SIGSTOP);
    desk.wait_for(2);
    assert_eq!(hdr(), Value::Null, "after a hang");
    assert!(!desk.log().contains("HDR starts off"));
    signal(desk.poise_pid(), libc::SIGSTOP);
    desk.wait_for(3);
    assert_eq!(hdr(), json!(false), "after another one");
    assert!(desk.log().contains("HDR starts off"));
}

/// HDR goes on over a switch. After a crash, and on the way back from a build that crashes or
/// hangs, it is off until it is asked for: it may be what brought Poise down.
#[test]
fn hdr_outlives_a_switch_but_no_crash() {
    let desk = HostedDesk::start_with(&["--probation", "0.2", "--switch-limit", "2"], &[]);
    let hdr = |desk: &HostedDesk| {
        let set = ask(desk, "dump")["set_at_runtime"]["outputs"].clone();
        (set["HEADLESS-1"]["hdr"].clone(), set["*"]["hdr"].clone())
    };
    let turn_on = |desk: &HostedDesk| {
        run(desk, "output * hdr on");
        wait_facts(desk, "HDR on", |f| {
            f["set_at_runtime"]["outputs"]["HEADLESS-1"]["hdr"] == true
        });
        let_it_report();
    };
    let off = (Value::Null, json!(false));
    turn_on(&desk);
    switch(&desk);
    assert_eq!(hdr(&desk), (json!(true), Value::Null), "after a switch");

    let_it_report();
    desk.kill_and_wait();
    assert_eq!(hdr(&desk), off, "after a crash");
    for how in ["--crash", "--hang"] {
        turn_on(&desk);
        let bad = json!({"cmd": "switch", "command": desk.poise_command(&[how])});
        let reply = desk.ask(&bad).expect("a reply");
        assert_eq!(reply["fell_back"], true, "{reply}");
        desk.wait_for(desk.generation());
        assert_eq!(hdr(&desk), off, "back from {how}");
    }
}

/// An output that a command turned off stays off, and one comes back when it is asked for.
#[test]
fn a_disabled_output_stays_disabled() {
    let desk = HostedDesk::start_with(&["--probation", "0"], &["--second-output"]);
    let is = |on: bool| move |f: &Value| output(f, "HEADLESS-2")["active"] == on;
    wait_facts(&desk, "both on", is(true));
    run(&desk, "output HEADLESS-2 disable");
    let before = wait_facts(&desk, "disabled", is(false));
    let_it_report();
    switch(&desk);
    assert_eq!(facts(&desk), before);
    desk.kill_and_wait();
    assert_eq!(facts(&desk), before);
    run(&desk, "output HEADLESS-2 enable");
    wait_facts(&desk, "enabled", is(true));
}

/// Output commands wait for the backend. One that comes while another waits adds to it: it does not
/// take back what the other sets.
#[test]
fn output_commands_that_wait_together_all_count() {
    let desk = HostedDesk::start_with(&["--probation", "0"], &["--second-output"]);
    run(
        &desk,
        "output HEADLESS-1 pos 600 40; output HEADLESS-2 pos 0 0; output HEADLESS-1 scale 1.25",
    );
    let now = wait_facts(&desk, "all three", |f| {
        output(f, "HEADLESS-1")["scale"] == 1.25 && output(f, "HEADLESS-2")["rect"]["x"] == 0
    });
    let first = &output(&now, "HEADLESS-1")["rect"];
    assert_eq!((&first["x"], &first["y"]), (&json!(600), &json!(40)));
    let set = &now["set_at_runtime"]["outputs"];
    assert_eq!(set["HEADLESS-1"]["position"], json!([600, 40]), "{set}");
    assert_eq!(set["HEADLESS-2"]["position"], json!([0, 0]), "{set}");
}

/// The next build reads its config: only what was set by command goes before it. A reload means the
/// same after a switch as before one: all goes back to the config.
#[test]
fn the_config_counts_for_what_nobody_set() {
    let desk = HostedDesk::start();
    run(&desk, "gaps outer all set 10");
    run(&desk, "output HEADLESS-1 pos 500 0");
    let x = |f: &Value| output(f, "HEADLESS-1")["rect"]["x"].clone();
    wait_facts(&desk, "moved", |f| x(f) == 500);
    let_it_report();

    let command = desk.poise_command(&["--inner-gap", "8"]);
    let reply = desk.ask(&json!({"cmd": "switch", "command": command}));
    assert_eq!(reply.expect("a reply")["ok"], true);
    let mut apps = Vec::new();
    for name in ["one", "two"] {
        let mut app = InputTestClient::connect(&desk.wayland_socket);
        app.open_toplevel(name);
        app.roundtrip();
        apps.push(app);
    }
    let now = facts(&desk);
    assert_eq!(now["set_at_runtime"]["inner_gap"], Value::Null);
    assert_eq!(now["set_at_runtime"]["outer_gap"], 10.0);
    assert_eq!(x(&now), 500);
    let windows = desk.windows();
    let [(_, _, one, _), (_, _, two, _)] = &windows[..] else {
        panic!("{windows:?}");
    };
    assert_eq!(two[0] - (one[0] + one[2]), 8, "the inner gap: {windows:?}");

    run(&desk, "reload");
    let now = wait_facts(&desk, "back at the origin", |f| x(f) == 0);
    assert_eq!(now["set_at_runtime"]["outputs"], json!({}));
    assert_eq!(now["set_at_runtime"]["outer_gap"], Value::Null);
}

/// The wallpaper is not only remembered but shown.
#[test]
fn the_wallpaper_is_on_the_screen_again() {
    let desk = HostedDesk::start_with(&["--probation", "0"], &["--gles"]);
    run(&desk, "output * bg #c02040 solid_color");
    let_it_report();
    let shown = |desk: &HostedDesk| {
        let p = desk.picture().expect("a picture").pixel(100, 100);
        // Effects and colour conversion may round.
        p[0] > 180 && p[1] < 45 && p[2] < 80
    };
    assert!(shown(&desk), "before");
    switch(&desk);
    assert!(shown(&desk), "after a switch");
    desk.kill_and_wait();
    assert!(shown(&desk), "after a crash");
}

/// The windows that come back are no new ones: who had the focus has it, and the rule is there for
/// the next one.
#[test]
fn a_window_that_opened_without_the_focus_is_as_it_was_after_a_switch() {
    let file = tempfile::NamedTempFile::new().expect("config");
    let rule = "xwayland disable\nno_focus [app_id=\"^quiet$\"]\n";
    std::fs::write(file.path(), rule).expect("config");
    let path = file.path().to_str().expect("a path");
    let desk = HostedDesk::start_with(&["--probation", "0"], &["--config", path]);
    let focused = |desk: &HostedDesk| {
        let node = find_focused(&desk.tree()).expect("a focus");
        node.app_id.expect("a window")
    };
    let mut app = RawClient::connect(&desk.wayland_socket);
    app.window("editor");
    app.window("quiet");
    assert_eq!(focused(&desk), "editor");
    desk.kill_and_wait();
    app.roundtrip();
    assert_eq!(focused(&desk), "editor");

    run(&desk, "[app_id=\"^quiet$\"] focus");
    let_it_report();
    switch(&desk);
    app.roundtrip();
    assert_eq!(focused(&desk), "quiet");
    run(&desk, "[app_id=\"^editor$\"] focus");
    app.window("quiet");
    assert_eq!(focused(&desk), "editor");
}

fn find_focused(node: &IpcTreeNode) -> Option<IpcTreeNode> {
    if node.focused {
        return Some(node.clone());
    }
    let mut below = node.nodes.iter().chain(&node.floating_nodes);
    below.find_map(find_focused)
}
