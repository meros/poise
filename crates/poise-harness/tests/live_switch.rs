//! Poise is killed, hung and replaced under running apps (see `docs/LIVE_SWITCH.md`).

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use poise_harness::WaylandTestClient;
use poise_harness::capture::CaptureClient;
use poise_harness::hosted::{HostedDesk, program, signal};
use poise_harness::input_client::InputTestClient;
use serde_json::{Value, json};

const T: Duration = Duration::from_secs(5);

/// The host's descriptors, without the connections that are still closing. Each status request is
/// a connection to the host's admin socket, which it closes only when it next sees the client
/// gone; under load that can be after the count. Such a connection only adds, so the least of
/// several counts over half a second is what the host keeps.
fn host_fds(pid: i32) -> usize {
    (0..10)
        .map(|_| {
            std::thread::sleep(Duration::from_millis(50));
            std::fs::read_dir(format!("/proc/{pid}/fd")).map_or(0, Iterator::count)
        })
        .min()
        .unwrap_or(0)
}

/// What each descriptor of `pid` points to, one per line.
fn fd_targets(pid: i32) -> String {
    let mut lines: Vec<String> = std::fs::read_dir(format!("/proc/{pid}/fd"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| {
            let target = std::fs::read_link(e.path()).map(|t| t.display().to_string());
            format!(
                "{} -> {}",
                e.file_name().to_string_lossy(),
                target.unwrap_or_default()
            )
        })
        .collect();
    lines.sort();
    lines.join("\n")
}

fn names(desk: &HostedDesk) -> Vec<String> {
    desk.windows().into_iter().map(|w| w.0).collect()
}

#[test]
fn windows_keep_their_places_over_a_crash() {
    let desk = HostedDesk::start();
    let mut apps = Vec::new();
    for (name, after) in [
        ("one", "splitv"),
        ("two", "mark two"),
        ("three", "floating enable"),
        ("four", "move scratchpad"),
        ("five", "move container to workspace 7"),
        ("six", "focus left"),
    ] {
        let mut app = InputTestClient::connect(&desk.wayland_socket);
        app.open_toplevel(name);
        app.roundtrip();
        let _ = desk.command(after);
        apps.push(app);
    }
    let before = (desk.windows(), desk.workspaces());
    assert_eq!(before.0.len(), 6);
    // Poise reports its state at most every 16 ms.
    std::thread::sleep(Duration::from_millis(50));

    for _ in 0..3 {
        desk.kill_and_wait();
        assert_eq!(desk.windows(), before.0);
        assert_eq!(
            format!("{:?}", desk.workspaces()),
            format!("{:?}", before.1)
        );
    }
    for app in &mut apps {
        app.roundtrip();
        app.commit_custom_buffer(64, 64, |_, _| [255; 4]);
    }
    let reply = desk.command("[con_mark=two] kill");
    assert!(reply.contains("true"), "the mark is gone: {reply}");
}

/// The engine's `WindowId` of each window, by title.
fn window_ids(desk: &HostedDesk) -> BTreeMap<String, u64> {
    fn walk(node: &Value, found: &mut BTreeMap<String, u64>) {
        if let (Some(id), Some(name)) = (node["window_id"].as_u64(), node["name"].as_str()) {
            found.insert(name.to_owned(), id);
        }
        for list in ["nodes", "floating_nodes"] {
            for child in node[list].as_array().into_iter().flatten() {
                walk(child, found);
            }
        }
    }
    let json = desk.ipc().get_tree_json().expect("get_tree");
    let mut found = BTreeMap::new();
    walk(&serde_json::from_str(&json).expect("tree json"), &mut found);
    found
}

/// Ids come from the engine and live in the session: they survive a kill, and a window opened
/// after it never takes the id of one that has gone. Outputs are matched by name and keep the ids
/// IPC showed.
#[test]
fn window_ids_survive_a_crash_and_are_never_given_twice() {
    let desk = HostedDesk::start();
    let outputs = |desk: &HostedDesk| {
        let json = desk.ipc().get_outputs_json().expect("get_outputs");
        let list: Value = serde_json::from_str(&json).expect("outputs json");
        let list = list.as_array().cloned().unwrap_or_default();
        list.iter()
            .map(|o| (o["id"].as_u64(), o["name"].as_str().map(str::to_owned)))
            .collect::<Vec<_>>()
    };
    let mut apps = Vec::new();
    for name in ["a", "b", "c"] {
        let mut app = InputTestClient::connect(&desk.wayland_socket);
        app.open_toplevel(name);
        app.roundtrip();
        apps.push(app);
    }
    let before = window_ids(&desk);
    let screens = outputs(&desk);
    assert_eq!(before.len(), 3, "{before:?}");
    // The newest window goes, so its id is the highest one that nobody has now.
    drop(apps.pop());
    let until = Instant::now() + T;
    while window_ids(&desk).len() != 2 {
        assert!(Instant::now() < until, "c did not close");
        std::thread::sleep(Duration::from_millis(10));
    }
    // Poise reports its state at most every 16 ms.
    std::thread::sleep(Duration::from_millis(50));

    desk.kill_and_wait();
    for app in &mut apps {
        app.roundtrip();
    }
    let mut kept = before.clone();
    kept.remove("c");
    assert_eq!(window_ids(&desk), kept);
    assert_eq!(outputs(&desk), screens);

    let mut d = InputTestClient::connect(&desk.wayland_socket);
    d.open_toplevel("d");
    d.roundtrip();
    let d_id = window_ids(&desk)["d"];
    assert!(
        before.values().all(|&id| id < d_id),
        "d got {d_id}, an id of {before:?} or below"
    );
}

#[test]
fn many_kills_leak_nothing() {
    let desk = HostedDesk::start();
    let mut a = InputTestClient::connect(&desk.wayland_socket);
    a.open_toplevel("a");
    a.bind_pointer();
    a.bind_keyboard();
    let mut b = WaylandTestClient::connect(&desk.wayland_socket);
    b.open_toplevel("b", "b");
    b.attach_child_subsurface(10, 10, 50, 50);
    let apps = |desk: &HostedDesk| desk.status()["apps"].clone();
    desk.kill_and_wait();
    a.roundtrip();
    b.pump(Duration::from_millis(20));
    let pid = desk.host_pid();
    let (fds_before, apps_before) = (host_fds(pid), apps(&desk));
    for _ in 0..15 {
        desk.kill_and_wait();
        a.roundtrip();
        b.pump(Duration::from_millis(20));
    }
    assert_eq!(apps(&desk), apps_before);
    // A leak stays and grows with each kill. Give a connection that is still closing time to go.
    let until = Instant::now() + Duration::from_secs(5);
    let mut fds_after = host_fds(pid);
    while fds_after > fds_before && Instant::now() < until {
        fds_after = host_fds(pid);
    }
    assert_eq!(
        fds_after,
        fds_before,
        "fds of the host now:\n{}",
        fd_targets(pid)
    );
    assert_eq!(names(&desk), ["a", "b"]);
}

#[test]
fn kills_at_any_moment_of_the_move_are_survived() {
    let desk = HostedDesk::start();
    let mut apps: Vec<_> = (0..4)
        .map(|i| {
            let mut app = InputTestClient::connect(&desk.wayland_socket);
            app.open_toplevel(&format!("app {i}"));
            app
        })
        .collect();
    for ms in 0..25_u64 {
        let next = desk.kill();
        // Kill the next one as soon as it has said hello, and then a bit later each time.
        let until = Instant::now() + T;
        while desk.generation() < next && Instant::now() < until {
            std::thread::yield_now();
        }
        std::thread::sleep(Duration::from_micros(ms * 400));
        desk.kill_and_wait();
    }
    for app in &mut apps {
        app.roundtrip();
    }
    assert_eq!(names(&desk), ["app 0", "app 1", "app 2", "app 3"]);
}

#[test]
fn an_app_can_start_while_poise_is_gone() {
    let desk = HostedDesk::start();
    let next = desk.kill();
    let mut app = InputTestClient::connect(&desk.wayland_socket);
    app.open_toplevel("early");
    desk.wait_for(next);
    app.roundtrip();
    assert_eq!(names(&desk), ["early"]);
}

/// GTK opens short connections at start; one that closes while Poise is gone is not moved (the
/// spike replayed it into a closed socket).
#[test]
fn an_app_that_leaves_while_poise_is_gone_is_not_moved() {
    let desk = HostedDesk::start();
    let mut stays = InputTestClient::connect(&desk.wayland_socket);
    stays.open_toplevel("stays");
    let mut leaves = InputTestClient::connect(&desk.wayland_socket);
    leaves.open_toplevel("leaves");
    leaves.roundtrip();
    let next = desk.kill();
    drop(leaves);
    let status = desk.wait_for(next);
    assert_eq!(status["apps"].as_array().map(Vec::len), Some(1));
    stays.roundtrip();
    assert_eq!(names(&desk), ["stays"]);
    assert!(!desk.log().contains("disconnected"), "{}", desk.log());
}

#[test]
fn a_hung_poise_is_replaced() {
    let desk = HostedDesk::start_with(&["--probation", "0", "--hang-limit", "1"], &[]);
    let mut app = InputTestClient::connect(&desk.wayland_socket);
    app.open_toplevel("app");
    signal(desk.poise_pid(), libc::SIGSTOP);
    desk.wait_for(2);
    app.roundtrip();
    assert_eq!(names(&desk), ["app"]);
}

#[test]
fn a_switch_moves_the_apps_and_can_go_back() {
    let desk = HostedDesk::start();
    let mut app = InputTestClient::connect(&desk.wayland_socket);
    app.open_toplevel("app");
    let other = desk.poise_command(&["--second-output"]);
    let reply = desk.ask(&json!({"cmd": "switch", "command": other}));
    assert_eq!(reply.unwrap()["ok"], true);
    assert_eq!(desk.status()["command"], json!(other));
    app.roundtrip();
    assert_eq!(names(&desk), ["app"]);
    let reply = desk.ask(&json!({"cmd": "switch", "back": true}));
    assert_eq!(reply.unwrap()["ok"], true);
    assert_ne!(desk.status()["command"], json!(other));
    app.roundtrip();
    assert_eq!(names(&desk), ["app"]);
}

#[test]
fn poise_host_ctl_reports_and_switches() {
    let desk = HostedDesk::start();
    let mut app = InputTestClient::connect(&desk.wayland_socket);
    app.open_toplevel("app");
    let (ok, status) = desk.ctl(&["status"]);
    assert!(ok);
    assert_eq!(status["generation"], 1);
    let (ok, _) = desk.ctl(&["switch"]);
    assert!(ok);
    assert_eq!(desk.status()["generation"], 2);
    let other = desk.poise_command(&["--second-output"]);
    let mut args = vec!["switch", "--"];
    args.extend(other.iter().map(String::as_str));
    assert!(desk.ctl(&args).0);
    assert_eq!(desk.status()["command"], json!(other));
    assert!(desk.ctl(&["back"]).0);
    assert_ne!(desk.status()["command"], json!(other));
    assert!(!desk.ctl(&["nonsense"]).0);
    // A build that cannot run or read the config never replaces the one that runs.
    let before = desk.generation();
    for bad in ["/does/not/exist", "false"] {
        assert!(!desk.ctl(&["switch", "--", bad]).0);
    }
    assert_eq!(desk.generation(), before);
    app.roundtrip();
    assert_eq!(names(&desk), ["app"]);
}

/// The retro look for a while: `ctl switch -- <the same command> --look retro`, then
/// `ctl back`. Tiles, a floating window and other workspaces stay, and the apps go on drawing.
#[test]
fn a_switch_to_the_31_look_and_back_keeps_the_desktop() {
    fn draw(apps: &mut [InputTestClient]) {
        for app in apps {
            app.roundtrip();
            app.commit_custom_buffer(64, 64, |_, _| [255; 4]);
            app.roundtrip();
        }
    }
    // The focused tile has the retro title bar, dark blue at the top of the screen.
    fn is_retro(desk: &HostedDesk) -> bool {
        let frame = desk.picture().expect("a picture");
        (0..frame.width).any(|x| {
            let p = frame.pixel(x, 6);
            p[2] > 100 && p[0] < 40 && p[1] < 60
        })
    }
    let desk = HostedDesk::start_with(&["--probation", "0"], &["--gles"]);
    let mut apps = Vec::new();
    for (name, after) in [
        ("one", "splitv"),
        ("two", "nop"),
        ("three", "floating enable"),
        ("four", "move container to workspace 7"),
    ] {
        let mut app = InputTestClient::connect(&desk.wayland_socket);
        app.open_with_bar_of_poise(name);
        app.roundtrip();
        let _ = desk.command(after);
        apps.push(app);
    }
    draw(&mut apps);
    let _ = desk.command("[title=one] focus");
    // Poise reports its state at most every 16 ms.
    std::thread::sleep(Duration::from_millis(50));
    let before = (desk.windows(), format!("{:?}", desk.workspaces()));
    let edge = desk.status()["command"].clone();
    assert!(!is_retro(&desk));

    // By its old name, which the host may still have in the command it runs.
    let retro = desk.poise_command(&["--gles", "--look", "win31"]);
    let mut args = vec!["switch", "--"];
    args.extend(retro.iter().map(String::as_str));
    assert!(desk.ctl(&args).0);
    draw(&mut apps);
    assert!(is_retro(&desk), "not the retro look");
    // The host restarts what ran, so a crash stays in the retro look.
    desk.kill_and_wait();
    assert_eq!(desk.status()["command"], json!(retro));

    assert!(desk.ctl(&["back"]).0);
    assert_eq!(desk.status()["command"], edge);
    draw(&mut apps);
    assert!(!is_retro(&desk));
    let after = (desk.windows(), format!("{:?}", desk.workspaces()));
    assert_eq!(after, before);
}

/// The host may still have `--look fx` in the command it runs, from before 0.9: a start, a crash
/// and a switch with it work, and draw the edge look.
#[test]
fn a_command_with_the_look_that_is_gone_still_runs() {
    let desk = HostedDesk::start_with(&["--probation", "0"], &["--look", "fx"]);
    let mut app = InputTestClient::connect(&desk.wayland_socket);
    app.open_toplevel("app");
    let mut works = |desk: &HostedDesk| {
        app.roundtrip();
        assert_eq!(names(desk), ["app"]);
        assert!(desk.log().contains("is gone: using edge"), "{}", desk.log());
    };
    works(&desk);
    desk.kill_and_wait();
    works(&desk);
    let (ok, reply) = desk.ctl(&["switch"]);
    assert!(ok, "{reply}");
    works(&desk);
}

#[test]
fn a_bad_build_falls_back() {
    let desk = HostedDesk::start_with(&["--probation", "0.2", "--switch-limit", "2"], &[]);
    let mut app = InputTestClient::connect(&desk.wayland_socket);
    app.open_toplevel("app");
    let good = desk.status()["command"].clone();
    for bad in [
        desk.poise_command(&["--crash"]),
        desk.poise_command(&["--hang"]),
        desk.poise_command(&["--protocol", "99"]),
        vec!["/does/not/exist".to_owned()],
    ] {
        let reply = desk.ask(&json!({"cmd": "switch", "command": bad})).unwrap();
        assert_eq!(reply["ok"], false, "{reply}");
        assert_eq!(reply["fell_back"], true, "{reply}");
        desk.wait_for(desk.generation());
        app.roundtrip();
        assert_eq!(names(&desk), ["app"]);
        assert_eq!(desk.status()["command"], good);
    }
}

#[test]
fn an_unknown_snapshot_format_gives_the_default_layout() {
    let desk = HostedDesk::start();
    let mut app = InputTestClient::connect(&desk.wayland_socket);
    app.open_toplevel("app");
    let _ = desk.command("move container to workspace 5");
    let other = desk.poise_command(&["--snapshot-format", "4000000"]);
    let reply = desk.ask(&json!({"cmd": "switch", "command": other}));
    assert_eq!(reply.unwrap()["ok"], true);
    app.roundtrip();
    assert_eq!(names(&desk), ["app"]);
    // Back in the old build, its own snapshot still fits.
    let reply = desk.ask(&json!({"cmd": "switch", "back": true}));
    assert_eq!(reply.unwrap()["ok"], true);
    let workspaces = desk.workspaces();
    assert!(workspaces.iter().any(|w| w.name == "5"), "{workspaces:?}");
}

#[test]
fn logging_out_ends_the_session() {
    let mut desk = HostedDesk::start();
    let mut app = InputTestClient::connect(&desk.wayland_socket);
    app.open_toplevel("app");
    let _ = desk.ipc().run_command("exit");
    assert_eq!(desk.wait_end(), Some(0));
    assert!(!desk.wayland_socket.exists());
}

#[test]
fn a_crash_loop_ends_the_session() {
    let mut desk = HostedDesk::start_with(&["--probation", "60"], &[]);
    for _ in 0..4 {
        desk.kill();
        std::thread::sleep(Duration::from_millis(100));
        let up = Instant::now() + T;
        while desk
            .ask(&json!({"cmd": "status"}))
            .is_some_and(|s| s["ready"] != true)
            && Instant::now() < up
        {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    // No Poise ran for as long as the probation: the session never worked.
    assert_eq!(desk.wait_end(), Some(3));
}

/// A window that comes back after a crash takes its old place on its initial commit. If it then
/// turns out to have no content, or goes away, it gives that place back: no empty tile stays.
#[test]
fn a_returning_window_without_content_gives_its_place_back() {
    let desk = HostedDesk::start_with(&["--probation", "0", "--hang-limit", "1"], &[]);
    let mut stays = WaylandTestClient::connect(&desk.wayland_socket);
    stays.open_toplevel("stays", "stays");
    let mut blank = WaylandTestClient::connect(&desk.wayland_socket);
    blank.open_toplevel("blank", "blank");
    let mut gone = WaylandTestClient::connect(&desk.wayland_socket);
    gone.open_toplevel("gone", "gone");
    for app in [&mut stays, &mut blank, &mut gone] {
        app.pump(Duration::from_millis(30));
    }
    let mut before = names(&desk);
    before.sort();
    assert_eq!(before, ["blank", "gone", "stays"]);
    // Poise reports its state at most every 16 ms.
    std::thread::sleep(Duration::from_millis(50));

    // Poise hangs, so what `blank` does next reaches only the host, and the next Poise.
    signal(desk.poise_pid(), libc::SIGSTOP);
    // While Poise is gone, `blank` unmaps and makes its initial commit again, without a buffer.
    if let Some(surface) = &blank.state.surface {
        surface.attach(None, 0, 0);
        surface.commit();
        surface.commit();
    }
    blank.conn.flush().expect("flush");
    desk.wait_for(2);

    // Back in the new Poise, `gone` goes away.
    if let Some(t) = gone.state.toplevel.take() {
        t.destroy();
    }
    if let Some(x) = gone.state.xdg_surface.take() {
        x.destroy();
    }
    if let Some(s) = gone.state.surface.take() {
        s.destroy();
    }
    gone.conn.flush().expect("flush");

    let until = Instant::now() + T;
    while names(&desk) != ["stays"] && Instant::now() < until {
        stays.pump(Duration::from_millis(20));
        blank.pump(Duration::from_millis(20));
    }
    assert_eq!(
        names(&desk),
        ["stays"],
        "a returning window without content or gone keeps no tile"
    );

    // `blank` draws again: it maps as a window again.
    blank.commit_solid_shm_buffer(0xFF20_C040);
    let until = Instant::now() + T;
    while names(&desk).len() < 2 && Instant::now() < until {
        stays.pump(Duration::from_millis(20));
        blank.pump(Duration::from_millis(20));
    }
    let mut after = names(&desk);
    after.sort();
    assert_eq!(after, ["blank", "stays"]);
}

/// After a restore the first settle sends configures to the returned windows, and they form one
/// transaction (the settle rule). A client that never answers holds that layout only
/// until the timeout: then every returned window is drawn at its tile.
#[test]
fn a_returning_window_that_never_answers_holds_the_layout_only_until_the_timeout() {
    let desk = HostedDesk::start();
    let mut quick = WaylandTestClient::connect(&desk.wayland_socket);
    quick.open_toplevel("quick", "quick");
    let mut frozen = WaylandTestClient::connect(&desk.wayland_socket);
    frozen.open_toplevel("frozen", "frozen");
    for app in [&mut quick, &mut frozen] {
        app.pump(Duration::from_millis(30));
    }
    // Poise reports its state at most every 16 ms.
    std::thread::sleep(Duration::from_millis(50));
    let before = desk.windows();
    assert_eq!(before.len(), 2);

    desk.kill_and_wait();
    let inspect =
        || -> Value { serde_json::from_str(&desk.inspect("overview")).expect("overview json") };
    // Only `quick` answers from here on.
    let until = Instant::now() + T;
    let mut state = inspect();
    let settled = |s: &Value| {
        s["settle_held"].as_array().is_some_and(Vec::is_empty)
            && s["windows"].as_array().is_some_and(|w| w.len() == 2)
    };
    while !settled(&state) && Instant::now() < until {
        quick.pump(Duration::from_millis(20));
        state = inspect();
    }
    assert!(settled(&state), "the returned layout applies: {state}");
    assert_eq!(desk.windows(), before, "every window keeps its place");
    for w in state["windows"].as_array().unwrap() {
        let r = w["drawn"].as_array().unwrap();
        assert!(
            r[2].as_f64().unwrap() > 100.0 && r[3].as_f64().unwrap() > 100.0,
            "every returned window is drawn at its tile: {state}"
        );
    }
}

/// A client that holds the toplevel list over a switch hears that its handles closed, and gets
/// new ones with the same identifiers on the same list.
#[test]
fn window_identifiers_survive_a_crash() {
    let desk = HostedDesk::start();
    let mut apps = Vec::new();
    for name in ["a", "b"] {
        let mut app = InputTestClient::connect(&desk.wayland_socket);
        app.open_toplevel(name);
        app.roundtrip();
        apps.push(app);
    }
    let mut list = CaptureClient::connect(&desk.wayland_socket);
    let before = desk.identifiers();
    assert_eq!(before.len(), 2, "{before:?}");
    assert_eq!(list.listed(), before);
    let old: Vec<_> = list
        .state
        .identifiers
        .iter()
        .map(|(h, _)| h.clone())
        .collect();
    std::thread::sleep(Duration::from_millis(50));

    desk.kill_and_wait();
    for app in &mut apps {
        app.roundtrip();
    }
    assert_eq!(desk.identifiers(), before);
    let until = Instant::now() + T;
    while list.listed() != before || list.state.identifiers.iter().any(|(h, _)| old.contains(h)) {
        assert!(Instant::now() < until, "{:?}", list.listed());
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(list.state.list_finished, 0, "the list goes on");

    let mut c = InputTestClient::connect(&desk.wayland_socket);
    c.open_toplevel("c");
    c.roundtrip();
    let after = desk.identifiers();
    assert_eq!(after.len(), 3, "{after:?}");
    assert_eq!(list.listed(), after);
}

/// `poise-host ctl status | grep -q x` printed a panic when grep ended first.
#[test]
fn ctl_ends_quietly_when_nobody_reads_its_answer() {
    let desk = HostedDesk::start();
    let out = desk.ctl_unread(&["status"]);
    assert!(out.status.success(), "{out:?}");
    assert!(out.stderr.is_empty(), "{out:?}");
    // The answer still decides the exit code.
    let out = desk.ctl_unread(&["vt", "99"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
}

/// Discord, Steam and others run under `bwrap --die-with-parent`: the kernel kills them when the
/// process that started them ends. That must not be Poise.
#[test]
fn an_app_that_ends_with_its_parent_stays() {
    let desk = HostedDesk::start();
    let dir = tempfile::tempdir().expect("temp dir");
    let (script, pid_file) = (dir.path().join("app"), dir.path().join("pid"));
    // The window ends with its stdin, and a pipe that it holds open itself never ends.
    let text = format!(
        "echo $$ > {0}\nmkfifo {1}\nexec {2} {3} <> {1}\n",
        pid_file.display(),
        dir.path().join("stdin").display(),
        program("ends-with-parent").display(),
        program("busy-window").display(),
    );
    std::fs::write(&script, text).expect("script");
    let _ = desk.command(&format!("exec sh {}", script.display()));
    let until = Instant::now() + T;
    while names(&desk) != ["busy"] {
        assert!(Instant::now() < until, "the app opened no window");
        std::thread::sleep(Duration::from_millis(10));
    }
    desk.wait_until_saved();
    let pid = std::fs::read_to_string(&pid_file).expect("pid");
    let runs = || std::path::Path::new("/proc").join(pid.trim()).exists();

    let (ok, answer) = desk.ctl(&["switch"]);
    assert!(ok, "{answer}");
    assert!(runs(), "the switch ended the app");
    assert_eq!(names(&desk), ["busy"]);
    desk.kill_and_wait();
    assert!(runs(), "the crash ended the app");
    assert_eq!(names(&desk), ["busy"]);
}
