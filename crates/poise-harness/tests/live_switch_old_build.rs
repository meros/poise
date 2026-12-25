//! A switch from an older build to this one, and back. It needs that build:
//!
//! `POISE_OLD=$HOME/.nix-profile/bin/poise cargo nextest run -p poise-harness \
//!  --test live_switch_old_build --run-ignored all`

use std::os::unix::fs::PermissionsExt;

use poise_harness::capture::CaptureClient;
use poise_harness::hosted::HostedDesk;
use poise_harness::input_client::InputTestClient;
use serde_json::{Value, json};

fn switch(desk: &HostedDesk, command: &[String]) {
    let mut args = vec!["switch", "--"];
    args.extend(command.iter().map(String::as_str));
    let (ok, reply) = desk.ctl(&args);
    assert!(ok, "{reply}");
}

/// Each window by its title and the workspace it is on.
fn places(desk: &HostedDesk) -> Vec<(String, String)> {
    let json = desk.ipc().get_tree_json().expect("get_tree");
    let mut found = Vec::new();
    collect(&serde_json::from_str(&json).expect("tree"), "", &mut found);
    found.sort();
    found
}

fn collect(node: &Value, workspace: &str, found: &mut Vec<(String, String)>) {
    let name = node["name"].as_str().unwrap_or_default();
    let workspace = if node["type"] == "workspace" {
        name
    } else {
        workspace
    };
    if node["pid"].is_number() {
        found.push((name.to_owned(), workspace.to_owned()));
    }
    for list in ["nodes", "floating_nodes"] {
        for child in node[list].as_array().into_iter().flatten() {
            collect(child, workspace, found);
        }
    }
}

/// The owner can go to every window: it takes the focus on a workspace that a screen shows.
fn all_in_reach(desk: &HostedDesk, apps: &mut [(&str, InputTestClient)]) {
    for (name, app) in apps {
        app.roundtrip();
        let reply = desk.command(&format!("[title=^{name}$] focus"));
        assert!(reply.contains("true"), "{name}: {reply}");
        let window = desk.windows().into_iter().find(|w| w.0 == *name);
        let (_, _, [_, _, w, h], focused) = window.unwrap_or_else(|| panic!("{name} is gone"));
        assert!(focused && w > 0 && h > 0, "{name}: {focused} {w}x{h}");
        let shown = desk.workspaces().into_iter().find(|w| w.focused).unwrap();
        assert!(
            shown.visible && !shown.output.is_empty(),
            "{name}: {shown:?}"
        );
        let place = places(desk).into_iter().find(|(title, _)| title == name);
        assert_eq!(place.unwrap().1, shown.name, "{name}");
    }
}

/// The command of the older build, for `desk`.
fn old_build(desk: &HostedDesk) -> Vec<String> {
    let old = std::env::var("POISE_OLD").expect("POISE_OLD, the program of an older build");
    // The build itself: the owner can install another one meanwhile.
    let old = std::fs::canonicalize(old).expect("POISE_OLD");
    let old = old.to_string_lossy().into_owned();
    let config = desk.dir().join("config");
    std::fs::write(&config, "xwayland disable\n").expect("config");
    let path = |p: &std::path::Path| p.to_string_lossy().into_owned();
    // A script, since the host takes the path of the program itself.
    let script = desk.dir().join("old-poise");
    let dir = path(desk.dir());
    let text = format!(
        "#!/bin/sh\nHOME={dir} XDG_STATE_HOME={dir} POISE_LOG_JOURNAL=0 exec {old} --headless \"$@\"\n"
    );
    std::fs::write(&script, text).expect("script");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("script");
    vec![
        path(&script),
        "--config".into(),
        path(&config),
        "--ipc-socket".into(),
        path(&desk.ipc_socket),
        "--ai-socket".into(),
        path(&desk.ai_socket),
    ]
}

/// Builds up to 0.9.0 gave `poise-win-N` in the tree and another identifier in the list. A client
/// that was there before the switch gets new ones, the same in both.
fn new_identifiers(desk: &HostedDesk, list: &mut CaptureClient, windows: usize) {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let tree = desk.identifiers();
    assert_eq!(tree.len(), windows, "{tree:?}");
    assert!(
        tree.keys().all(|id| !id.starts_with("poise-win-")),
        "{tree:?}"
    );
    while list.listed() != tree {
        assert!(std::time::Instant::now() < until, "{:?}", list.listed());
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[test]
#[ignore = "needs an older build of Poise in POISE_OLD"]
fn a_window_on_a_hidden_workspace_stays_in_reach() {
    let desk = HostedDesk::start_with(&["--probation", "0", "--switch-limit", "20"], &[]);
    let new: Vec<String> =
        serde_json::from_value(desk.status()["command"].clone()).expect("command");
    let old = old_build(&desk);
    switch(&desk, &old);

    let mut apps = Vec::new();
    for name in ["mine", "floats", "hidden"] {
        let mut app = InputTestClient::connect(&desk.wayland_socket);
        app.open_toplevel(name);
        app.roundtrip();
        apps.push((name, app));
    }
    let _ = desk.command("[title=^floats$] floating enable");
    let mut ai = desk.ai();
    // Poise 0.9 has no agents' workspaces any more: from there on it is an ordinary one.
    let made = ai.call_raw(
        "ai.create_agent_workspace",
        json!({ "name": "agent:x", "owner": "x", "width": 800.0, "height": 600.0 }),
    );
    let hidden_on = match made {
        Ok(_) => {
            let windows = ai.get_desktop().expect("desktop").windows;
            let hidden = windows.iter().find(|w| w.title == "hidden");
            ai.call_raw(
                "ai.move_window_to_workspace",
                json!({ "window_id": hidden.expect("hidden").id, "workspace": "agent:x" }),
            )
            .expect("move");
            "agent:x"
        }
        Err(e) => {
            assert!(e.to_string().contains("was removed"), "{e}");
            let reply = desk.command("[title=^hidden$] move container to workspace 5");
            assert!(reply.contains("true"), "{reply}");
            "5"
        }
    };
    let _ = desk.command("[title=^mine$] focus");
    // Poise reports its state at most every 16 ms.
    let wait = || std::thread::sleep(std::time::Duration::from_millis(100));
    wait();
    eprintln!("in the older build: {:?}", places(&desk));

    let expected: Vec<(String, String)> = [("floats", "1"), ("hidden", hidden_on), ("mine", "1")]
        .map(|(name, ws)| (name.to_owned(), ws.to_owned()))
        .into();
    switch(&desk, &new);
    assert_eq!(places(&desk), expected);
    let focused: Vec<_> = desk.windows().into_iter().filter(|w| w.3).collect();
    assert_eq!(focused.len(), 1, "{focused:?}");
    assert_eq!(focused[0].0, "mine", "the switch moved the focus");
    all_in_reach(&desk, &mut apps);
    let mut app = InputTestClient::connect(&desk.wayland_socket);
    app.open_toplevel("later");
    app.roundtrip();
    apps.push(("later", app));
    let _ = desk.command("[title=^later$] move container to workspace 7");
    let before = places(&desk);
    wait();

    let (ok, reply) = desk.ctl(&["back"]);
    assert!(ok, "{reply}");
    assert_eq!(desk.status()["command"], json!(old));
    assert_eq!(places(&desk), before);
    all_in_reach(&desk, &mut apps);
    wait();

    switch(&desk, &new);
    assert_eq!(places(&desk), before);
    all_in_reach(&desk, &mut apps);
}

#[test]
#[ignore = "needs an older build of Poise in POISE_OLD"]
fn windows_of_an_older_build_get_new_identifiers() {
    let desk = HostedDesk::start_with(&["--probation", "0", "--switch-limit", "20"], &[]);
    let new: Vec<String> =
        serde_json::from_value(desk.status()["command"].clone()).expect("command");
    switch(&desk, &old_build(&desk));
    let mut apps = Vec::new();
    for name in ["a", "b"] {
        let mut app = InputTestClient::connect(&desk.wayland_socket);
        app.open_toplevel(name);
        app.roundtrip();
        apps.push(app);
    }
    let mut list = CaptureClient::connect(&desk.wayland_socket);
    assert_eq!(list.listed().len(), 2);
    // Poise reports its state at most every 16 ms.
    std::thread::sleep(std::time::Duration::from_millis(100));

    switch(&desk, &new);
    for app in &mut apps {
        app.roundtrip();
    }
    new_identifiers(&desk, &mut list, 2);
    let mut app = InputTestClient::connect(&desk.wayland_socket);
    app.open_toplevel("later");
    app.roundtrip();
    new_identifiers(&desk, &mut list, 3);
}

/// `poise_look` as a command goes over a switch in both directions, also when the older build
/// knows the retro look only as `win31`.
#[test]
#[ignore = "needs an older build of Poise in POISE_OLD"]
fn the_retro_look_goes_to_an_older_build_and_back() {
    let desk = HostedDesk::start_with(&["--probation", "0", "--switch-limit", "20"], &[]);
    let new: Vec<String> =
        serde_json::from_value(desk.status()["command"].clone()).expect("command");
    let old = old_build(&desk);
    let look = || {
        let dump: Value = serde_json::from_str(&desk.command("poise_debug_dump")).expect("json");
        dump["set_at_runtime"]["look"].clone()
    };
    // Poise reports its state at most every 16 ms.
    let wait = || std::thread::sleep(std::time::Duration::from_millis(100));
    let reply = desk.command("poise_look retro");
    assert!(reply.contains("true"), "{reply}");
    assert_eq!(look(), "retro");
    wait();
    switch(&desk, &old);
    let there = look();
    assert!(there == "win31" || there == "retro", "{there}");
    wait();
    switch(&desk, &new);
    assert_eq!(look(), "retro");
}

/// The sizes of the windows on the screen, when the overview is closed and nothing moves.
fn sizes_at_rest(desk: &HostedDesk) -> Vec<[i64; 2]> {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut before = Vec::new();
    loop {
        let state: Value =
            serde_json::from_str(&desk.command("poise_inspect_overview")).expect("json");
        #[expect(clippy::cast_possible_truncation, reason = "pixels")]
        let size = |w: &Value| [2, 3].map(|i| w["drawn"][i].as_f64().expect("size").round() as i64);
        let windows = state["windows"].as_array().expect("windows");
        let mut now: Vec<_> = windows.iter().map(size).collect();
        now.sort_unstable();
        if state["active"] == false && now == before {
            return now;
        }
        assert!(std::time::Instant::now() < until, "not at rest: {state}");
        before = now;
        std::thread::sleep(std::time::Duration::from_millis(60));
    }
}

/// A switch while the overview is open, or half open under four fingers, ends it: the windows are
/// back at their full size, and in reach.
#[test]
#[ignore = "needs an older build of Poise in POISE_OLD"]
fn a_switch_from_an_open_or_half_open_overview_ends_it() {
    let desk = HostedDesk::start_with(&["--probation", "0", "--switch-limit", "20"], &[]);
    let new: Vec<String> =
        serde_json::from_value(desk.status()["command"].clone()).expect("command");
    let old = old_build(&desk);
    let mut apps = Vec::new();
    for name in ["a", "b", "c"] {
        let mut app = InputTestClient::connect(&desk.wayland_socket);
        app.open_toplevel(name);
        app.roundtrip();
        apps.push((name, app));
    }
    let _ = desk.command("[title=^c$] move container to workspace 2");
    let there = places(&desk);
    // Each build has its own gaps here: what an ordinary switch to it gives.
    let ordinary = [&old, &new].map(|to| {
        switch(&desk, to);
        (to, sizes_at_rest(&desk))
    });
    let open: &[&str] = &["poise_overview"];
    let half: &[&str] = &["poise_gesture_begin swipe 4", "poise_gesture_update 0 -150"];
    for opening in [open, half] {
        for (to, full) in &ordinary {
            for command in opening {
                let reply = desk.command(command);
                assert!(reply.contains("true"), "{command}: {reply}");
            }
            let state: Value =
                serde_json::from_str(&desk.command("poise_inspect_overview")).expect("json");
            assert_eq!(state["active"], true, "{state}");
            // Poise reports its state at most every 16 ms.
            std::thread::sleep(std::time::Duration::from_millis(100));

            switch(&desk, to);
            for (_, app) in &mut apps {
                app.roundtrip();
            }
            assert_eq!(places(&desk), there, "{opening:?}");
            assert_eq!(sizes_at_rest(&desk), *full, "{opening:?}");
            all_in_reach(&desk, &mut apps);
        }
    }
}
