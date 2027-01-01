//! A switch from an older build to this one, and back. It needs that build:
//!
//! `POISE_OLD=$HOME/.nix-profile/bin/poise cargo nextest run -p poise-harness \
//!  live_switch_old_build:: --run-ignored all`

use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use poise_harness::WaylandTestClient;
use poise_harness::capture::CaptureClient;
use poise_harness::hosted::HostedDesk;
use poise_harness::input_client::InputTestClient;
use poise_harness::raw_client::{A, RawClient, Window};
use serde_json::{Value, json};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{
    Anchor, KeyboardInteractivity,
};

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
    let until = std::time::Instant::now() + Duration::from_secs(5);
    let tree = desk.identifiers();
    assert_eq!(tree.len(), windows, "{tree:?}");
    assert!(
        tree.keys().all(|id| !id.starts_with("poise-win-")),
        "{tree:?}"
    );
    while list.listed() != tree {
        assert!(std::time::Instant::now() < until, "{:?}", list.listed());
        std::thread::sleep(Duration::from_millis(10));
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
    let wait = || std::thread::sleep(Duration::from_millis(100));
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
    std::thread::sleep(Duration::from_millis(100));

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
        let dump: Value = serde_json::from_str(&desk.inspect("dump")).expect("json");
        dump["set_at_runtime"]["look"].clone()
    };
    // Poise reports its state at most every 16 ms.
    let wait = || std::thread::sleep(Duration::from_millis(100));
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
    let until = std::time::Instant::now() + Duration::from_secs(5);
    let mut before = Vec::new();
    loop {
        let state: Value = serde_json::from_str(&desk.inspect("overview")).expect("json");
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
        std::thread::sleep(Duration::from_millis(60));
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
            let state: Value = serde_json::from_str(&desk.inspect("overview")).expect("json");
            assert_eq!(state["active"], true, "{state}");
            // Poise reports its state at most every 16 ms.
            std::thread::sleep(Duration::from_millis(100));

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

/// A build that knows no window views: the panel stays, and can show the window again when a build
/// that knows them comes back. The old view is gone then, and the window can have a new identifier,
/// so the panel asks anew.
#[test]
#[ignore = "needs an older build of Poise in POISE_OLD, without poise_window_view_v1"]
fn a_panel_with_a_window_view_outlives_a_build_without_them() {
    let args = ["--probation", "0", "--switch-limit", "20"];
    let desk = HostedDesk::start_with(&args, &["--gles"]);
    let new: Vec<String> =
        serde_json::from_value(desk.status()["command"].clone()).expect("command");
    let mut app = WaylandTestClient::connect(&desk.wayland_socket);
    app.open_toplevel("video", "video");
    app.pump_until(|s| s.configure_count > 0);
    app.commit_solid_shm_buffer(0xFFE0_1818);
    app.pump(Duration::from_millis(80));
    let id = desk.identifiers().keys().next().expect("a window").clone();
    let _ = desk.command("move container to workspace 2");
    let mut panel = WaylandTestClient::connect(&desk.wayland_socket);
    panel.open_layer_surface_configured(
        Layer::Top,
        "panel",
        Anchor::Top | Anchor::Left,
        (0, 0, 0, 0),
        (320, 200),
        0,
        KeyboardInteractivity::None,
        None,
    );
    panel.commit_solid_shm_buffer(0xFF80_8080);
    let view = panel.add_view(&id, [0.0, 0.0, 160.0, 100.0]);
    panel.commit_surface();
    let mut red_at = |panel: &mut WaylandTestClient, x: u32, y: u32| {
        let until = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < until {
            app.pump(Duration::from_millis(20));
            panel.pump(Duration::from_millis(20));
            let px = desk.picture().map(|frame| frame.pixel(x, y));
            if px.is_some_and(|px| px[0] > 200 && px[1] < 60) {
                return;
            }
        }
        panic!("no window in the panel at {x},{y}");
    };
    red_at(&mut panel, 40, 50);

    switch(&desk, &old_build(&desk));
    // It goes on to move its view, as if it had not noticed.
    view.set_destination(160.0, 100.0, 160.0, 100.0);
    panel.commit_solid_shm_buffer(0xFF80_8080);
    panel
        .queue
        .roundtrip(&mut panel.state)
        .expect("still connected");

    switch(&desk, &new);
    panel
        .queue
        .roundtrip(&mut panel.state)
        .expect("still connected");
    let id = desk.identifiers().keys().next().expect("a window").clone();
    let _again = panel.add_view(&id, [160.0, 100.0, 160.0, 100.0]);
    panel.commit_surface();
    red_at(&mut panel, 200, 150);
}

/// The app draws each window and panel in the size that it was told. The client has answered already.
fn answer(app: &mut RawClient, windows: &[&Window], (surface, panel): (u32, u32)) {
    app.roundtrip();
    for w in windows {
        let size = app.of(w.role, "configure").last();
        let Some((width, height)) = size.map(|e| (e.int(0).max(50), e.int(1).max(50))) else {
            continue;
        };
        let all = [0, 0, width, height].map(A::I).into();
        app.call(w.xdg, "set_window_geometry", all);
        app.draw(w.surface, width, height, 0xff20_8040);
    }
    if app.count(panel, "configure") > 0 {
        app.draw(surface, 300, 30, 0xff80_8080);
    }
    app.events.clear();
    app.roundtrip();
}

/// An app that has everything open: a window with a title bar by Poise, a dialog that it waits for, a
/// panel, and menus of them. All but the menus are as they were, in both directions. Menus close
/// with each switch, and new ones open.
#[test]
#[ignore = "needs an older build of Poise in POISE_OLD"]
fn windows_dialogs_panels_and_menus_go_over_it() {
    let desk = HostedDesk::start_with(&["--probation", "0", "--switch-limit", "20"], &[]);
    let new: Vec<String> =
        serde_json::from_value(desk.status()["command"].clone()).expect("command");
    let old = old_build(&desk);
    switch(&desk, &old);

    let mut app = RawClient::connect(&desk.wayland_socket);
    let main = app.window("main");
    let bars = app.global("zxdg_decoration_manager_v1");
    let bar = app.call(bars, "get_toplevel_decoration", vec![A::O(main.role)]);
    app.call(bar, "set_mode", vec![A::U(2)]);
    let dialog = {
        let shell = app.global("xdg_wm_base");
        let surface = app.surface();
        let xdg = app.call(shell, "get_xdg_surface", vec![A::O(surface)]);
        let role = app.call(xdg, "get_toplevel", vec![]);
        app.call(role, "set_title", vec![A::S("dialog")]);
        app.call(role, "set_parent", vec![A::O(main.role)]);
        app.call(role, "set_min_size", vec![A::I(120), A::I(90)]);
        let dialogs = app.global("xdg_wm_dialog_v1");
        let dialog = app.call(dialogs, "get_xdg_dialog", vec![A::O(role)]);
        app.call(dialog, "set_modal", vec![]);
        app.call(surface, "commit", vec![]);
        app.expect(xdg, "configure");
        Window { surface, xdg, role }
    };
    let panel = {
        let shell = app.global("zwlr_layer_shell_v1");
        let surface = app.surface();
        let args = vec![A::O(surface), A::O(0), A::U(2), A::S("panel")];
        let panel = app.call(shell, "get_layer_surface", args);
        app.call(panel, "set_size", vec![A::U(300), A::U(30)]);
        app.call(panel, "set_anchor", vec![A::U(1)]);
        app.call(panel, "set_exclusive_zone", vec![A::I(30)]);
        app.call(surface, "commit", vec![]);
        app.expect(panel, "configure");
        (surface, panel)
    };
    let windows = [&main, &dialog];
    answer(&mut app, &windows, panel);

    let order = [&new, &old, &new, &old, &new];
    for (round, to) in order.into_iter().enumerate() {
        for _ in 0..3 {
            answer(&mut app, &windows, panel);
        }
        let menu = app.popup(main.xdg);
        let submenu = app.popup(menu.xdg);
        let of_dialog = app.popup(dialog.xdg);
        let menus = [submenu, menu, of_dialog];
        for menu in &menus {
            assert_eq!(app.count(menu.role, "popup_done"), 0, "{round}");
        }
        let _ = desk.command("[title=^dialog$] focus");
        // Poise reports its state at most every 16 ms.
        std::thread::sleep(Duration::from_millis(100));
        let before = desk.windows();
        assert_eq!(before.len(), 2, "{before:?}");
        app.events.clear();

        switch(&desk, to);
        for menu in &menus {
            app.expect(menu.role, "popup_done");
        }
        for menu in menus {
            app.close_window(menu);
        }
        for _ in 0..3 {
            assert_eq!(app.count(main.role, "close"), 0, "{round}");
            assert_eq!(app.count(panel.1, "closed"), 0, "{round}");
            answer(&mut app, &windows, panel);
        }
        let after = desk.windows();
        let names = |all: &[(String, i64, [i64; 4], bool)]| -> Vec<_> {
            all.iter().map(|w| (w.0.clone(), w.3)).collect()
        };
        assert_eq!(names(&after), names(&before), "{round}");
        // The size that it is told now is what it has, so that it goes on to hear of others.
        let _ = desk.command("[title=^dialog$] resize set 400 300");
        app.expect(dialog.xdg, "configure");
        let told = app.of(dialog.role, "configure").last();
        let told = told.map(|e| (e.int(0), e.int(1)));
        answer(&mut app, &windows, panel);
        let _ = desk.command("[title=^dialog$] resize set 200 150");
        app.expect(dialog.xdg, "configure");
        let then = app.of(dialog.role, "configure").last();
        assert_ne!(told, then.map(|e| (e.int(0), e.int(1))), "{round}");
        answer(&mut app, &windows, panel);
    }
    // What the app asks for now is answered by the last of them.
    app.call(main.role, "set_fullscreen", vec![A::O(0)]);
    let full = |c: &RawClient| c.of(main.role, "configure").any(|e| e.list(2).contains(&2));
    assert!(app.wait(full), "{:?}", app.error);
    app.close_window(dialog);
    app.roundtrip();
    assert_eq!(desk.windows().len(), 1);
}

/// A lock screen on the one output, drawn and confirmed: the lock, its surface's role, the surface.
fn lock_the_screen(app: &mut RawClient) -> [u32; 3] {
    let manager = app.global("ext_session_lock_manager_v1");
    let output = app.global("wl_output");
    let lock = app.call(manager, "lock", vec![]);
    let surface = app.surface();
    let args = vec![A::O(surface), A::O(output)];
    let role = app.call(lock, "get_lock_surface", args);
    app.expect(role, "configure");
    draw_lock(app, [lock, role, surface]);
    app.expect(lock, "locked");
    [lock, role, surface]
}

/// A new picture of the lock screen, in the size that it was told last.
fn draw_lock(app: &mut RawClient, [_, role, surface]: [u32; 3]) {
    let size = app.of(role, "configure").last().expect("a configure");
    let (w, h) = (size.word(1) as i32, size.word(2) as i32);
    app.draw(surface, w, h, 0xffff_0000);
    app.roundtrip();
    assert!(app.error.is_none(), "{:?}", app.error);
}

/// Switch, and ask for pictures all the while: none is given of a locked screen.
fn switch_unseen(desk: &HostedDesk, to: &[String]) {
    let (over, is_over) = std::sync::mpsc::channel::<()>();
    std::thread::scope(|s| {
        let seen = s.spawn(move || {
            let mut seen = false;
            while is_over.try_recv() == Err(std::sync::mpsc::TryRecvError::Empty) {
                seen |= desk.picture().is_some();
            }
            seen
        });
        // Its end, also by a panic, ends the thread.
        let over = over;
        switch(desk, to);
        std::thread::sleep(Duration::from_millis(200));
        drop(over);
        assert!(!seen.join().expect("pictures"), "a picture while locked");
    });
    is_locked(desk, true);
}

/// Both the host and the Poise that runs say so.
fn is_locked(desk: &HostedDesk, locked: bool) {
    assert_eq!(desk.status()["locked"], locked);
    let dump: Value = serde_json::from_str(&desk.inspect("dump")).expect("json");
    assert_eq!(dump["session_locked"], locked);
}

/// Locked under one build stays locked under the other, in both directions. The lock screen goes on
/// drawing and is the one that opens; when it died, a new one takes over under either build.
#[test]
#[ignore = "needs an older build of Poise in POISE_OLD"]
fn a_locked_screen_stays_locked_over_it() {
    let args = ["--probation", "0", "--switch-limit", "20"];
    let desk = HostedDesk::start_with(&args, &["--gles"]);
    let new: Vec<String> =
        serde_json::from_value(desk.status()["command"].clone()).expect("command");
    let old = old_build(&desk);
    for [from, to] in [[&old, &new], [&new, &old]] {
        switch(&desk, from);
        let mut app = RawClient::connect(&desk.wayland_socket);
        let locker = lock_the_screen(&mut app);
        for next in [to, from, to] {
            switch_unseen(&desk, next);
            draw_lock(&mut app, locker);
            assert_eq!(app.count(locker[0], "locked"), 1);
            assert_eq!(app.count(locker[0], "finished"), 0);
        }
        app.call(locker[0], "unlock_and_destroy", vec![]);
        app.roundtrip();
        assert!(app.error.is_none(), "{:?}", app.error);
        is_locked(&desk, false);

        // The lock screen dies: before the switch, and after it.
        switch(&desk, from);
        let mut dies = RawClient::connect(&desk.wayland_socket);
        lock_the_screen(&mut dies);
        drop(dies);
        switch_unseen(&desk, to);
        let mut dies = RawClient::connect(&desk.wayland_socket);
        lock_the_screen(&mut dies);
        switch_unseen(&desk, from);
        drop(dies);
        switch_unseen(&desk, to);
        let mut app = RawClient::connect(&desk.wayland_socket);
        let [lock, ..] = lock_the_screen(&mut app);
        app.call(lock, "unlock_and_destroy", vec![]);
        app.roundtrip();
        is_locked(&desk, false);
    }
}
