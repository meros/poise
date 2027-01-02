//! Sandboxed and hostile apps under `poise-host`, and random use of a real Poise that is killed.

use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use poise_harness::HeadlessCompositor;
use poise_harness::hosted::HostedDesk;
use poise_harness::raw_client::{A, RawClient, Window};
use poise_host::wire::{Arg, Conn, FdCount, HeldFd};

/// Keep the first value: the sandbox ends when it is closed.
fn sandbox(app: &mut RawClient, path: &Path) -> UnixStream {
    let listener = UnixListener::bind(path).unwrap();
    let (keep, close) = UnixStream::pair().unwrap();
    let manager = app.global("wp_security_context_manager_v1");
    let fds = vec![A::Fd(listener.into()), A::Fd(close.into())];
    let context = app.call(manager, "create_listener", fds);
    app.call(context, "set_sandbox_engine", vec![A::S("org.flatpak")]);
    app.call(context, "set_app_id", vec![A::S("org.example.App")]);
    app.call(context, "commit", vec![]);
    app.call(context, "destroy", vec![]);
    app.roundtrip();
    keep
}

fn advertised(app: &RawClient) -> BTreeSet<(String, u32)> {
    let globals = app.globals.iter();
    globals
        .flat_map(|(name, all)| all.iter().map(|(_, v)| (name.clone(), *v)))
        .collect()
}

#[test]
fn the_host_changes_nothing_about_the_globals() {
    let plain = HeadlessCompositor::start(1280, 720);
    let dir = tempfile::tempdir().unwrap();
    let mut direct = RawClient::connect(&plain.wayland_socket);
    let _keep = sandbox(&mut direct, &dir.path().join("plain"));
    let direct_sandboxed = RawClient::connect(&dir.path().join("plain"));

    let desk = HostedDesk::start();
    let mut app = RawClient::connect(&desk.wayland_socket);
    let _keep2 = sandbox(&mut app, &dir.path().join("hosted"));
    let sandboxed = RawClient::connect(&dir.path().join("hosted"));
    assert_eq!(advertised(&app), advertised(&direct));
    assert_eq!(advertised(&sandboxed), advertised(&direct_sandboxed));
    assert!(!desk.log().contains("not in Poise's tables"));
}

const HIDDEN: &[&str] = &[
    "ext_data_control_manager_v1",
    "ext_foreign_toplevel_image_capture_source_manager_v1",
    "ext_foreign_toplevel_list_v1",
    "ext_image_copy_capture_manager_v1",
    "ext_output_image_capture_source_manager_v1",
    "ext_session_lock_manager_v1",
    "ext_workspace_manager_v1",
    "poise_global_shortcuts_manager_v1",
    "poise_window_view_manager_v1",
    "wp_security_context_manager_v1",
    "zwlr_data_control_manager_v1",
    "zwlr_foreign_toplevel_manager_v1",
    "zwlr_gamma_control_manager_v1",
    "zwlr_layer_shell_v1",
    "zwlr_output_manager_v1",
    "zwlr_output_power_manager_v1",
    "zwlr_screencopy_manager_v1",
    "zwlr_virtual_pointer_manager_v1",
    "zwp_input_method_manager_v2",
    "zwp_virtual_keyboard_manager_v1",
];

/// By name, so that nobody shows one to a sandbox unseen.
#[test]
fn a_sandbox_hides_these_globals_and_no_others() {
    let comp = HeadlessCompositor::start(1280, 720);
    let dir = tempfile::tempdir().unwrap();
    let mut app = RawClient::connect(&comp.wayland_socket);
    let _keep = sandbox(&mut app, &dir.path().join("sandbox"));
    let inside = advertised(&RawClient::connect(&dir.path().join("sandbox")));
    let outside = advertised(&app);
    assert!(inside.is_subset(&outside));
    let hidden: Vec<_> = outside.difference(&inside).map(|(n, _)| n).collect();
    assert_eq!(hidden, HIDDEN);
}

#[test]
fn a_sandbox_holds_over_switches() {
    let desk = HostedDesk::start();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sandbox");
    let mut app = RawClient::connect(&desk.wayland_socket);
    let keep = sandbox(&mut app, &path);
    let mut inside = RawClient::connect(&path);
    inside.window("inside");
    let allowed = inside.globals.clone();
    assert!(!allowed.contains_key("zwlr_screencopy_manager_v1"));
    assert!(!allowed.contains_key("wp_security_context_manager_v1"));

    for _ in 0..3 {
        let next = desk.kill();
        // Also one that comes while Poise is gone.
        let late = RawClient::connect(&path);
        desk.wait_for(next);
        inside.roundtrip();
        assert_eq!(inside.globals, allowed);
        assert_eq!(advertised(&late), advertised(&inside));
        // Names are not secret, so it tries those that others see.
        app.roundtrip();
        for (interface, names) in app.globals.clone() {
            if allowed.contains_key(&interface) {
                continue;
            }
            for (name, version) in names {
                let mut thief = RawClient::connect(&path);
                thief.bind(&interface, name, version);
                assert!(!thief.try_roundtrip(), "got {interface}");
            }
        }
    }
    let sandboxed = desk.status()["apps"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|a| a["sandboxed"] == true)
        .count();
    assert_eq!(sandboxed, 1);

    drop(keep);
    let until = Instant::now() + Duration::from_secs(5);
    while UnixStream::connect(&path).is_ok() {
        assert!(Instant::now() < until, "the sandbox's socket is still open");
        std::thread::sleep(Duration::from_millis(10));
    }
    inside.roundtrip();
}

fn rss_mb(pid: i32) -> u64 {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
    let line = status.lines().find(|l| l.starts_with("VmRSS:")).unwrap();
    let kb: u64 = line.split_whitespace().nth(1).unwrap().parse().unwrap();
    kb / 1024
}

/// Another app that must not notice anything.
struct Witness(RawClient, Window);

impl Witness {
    fn new(desk: &HostedDesk) -> Self {
        let mut app = RawClient::connect(&desk.wayland_socket);
        let w = app.window("witness");
        Self(app, w)
    }

    fn works(&mut self) {
        let start = Instant::now();
        self.0.draw(self.1.surface, 50, 50, 0xffff_ffff);
        self.0.roundtrip();
        assert!(start.elapsed() < Duration::from_secs(3), "it was blocked");
    }
}

fn raw(desk: &HostedDesk) -> Conn {
    let sock = UnixStream::connect(&desk.wayland_socket).unwrap();
    Conn::new(sock, FdCount::default()).unwrap()
}

/// Whether the other side closes the connection.
fn is_closed(sock: &mut UnixStream) -> bool {
    sock.set_nonblocking(false).unwrap();
    sock.set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut buffer = [0; 4096];
    loop {
        match sock.read(&mut buffer) {
            Ok(0) => return true,
            Ok(_) => {}
            Err(e) => return e.kind() == std::io::ErrorKind::ConnectionReset,
        }
    }
}

#[test]
fn malformed_messages_end_only_their_app() {
    let desk = HostedDesk::start();
    let mut witness = Witness::new(&desk);
    let word = |w: u32| w.to_ne_bytes();
    let bad: [Vec<u8>; 7] = [
        // Sizes that cannot be.
        [word(1), word(0)].concat(),
        [word(1), word(7 << 16)].concat(),
        [word(1), word(0xffff << 16)].concat(),
        // Unknown object, unknown request, too short, too long.
        [word(99), word(8 << 16)].concat(),
        [word(1), word(8 << 16 | 77)].concat(),
        [word(1), word(8 << 16)].concat(),
        [word(1), word(16 << 16), word(2), word(3)].concat(),
    ];
    for (i, message) in bad.into_iter().enumerate() {
        let mut sock = UnixStream::connect(&desk.wayland_socket).unwrap();
        sock.write_all(&message).unwrap();
        // Enough for any size that a header can claim.
        let _ = sock.write_all(&[0xff; 70_000]);
        assert!(is_closed(&mut sock), "case {i}");
    }
    witness.works();
    desk.kill_and_wait();
    witness.works();
}

#[test]
fn a_flood_of_descriptors_is_stopped() {
    let desk = HostedDesk::start();
    let mut witness = Witness::new(&desk);
    let fds = |desk: &HostedDesk| {
        let dir = std::fs::read_dir(format!("/proc/{}/fd", desk.host_pid()));
        dir.unwrap().count()
    };
    let before = fds(&desk);
    // Descriptors that no message asked for.
    let mut conn = raw(&desk);
    let fd = HeldFd::new(
        OwnedFd::from(std::fs::File::open("/dev/null").unwrap()),
        &FdCount::default(),
    );
    let mut most = before;
    for id in 2..2000 {
        let mut args = vec![Arg::NewId(id)];
        args.extend((0..27).map(|_| Arg::Fd(fd.clone())));
        let _ = conn.send(1, 0, &args);
        if conn.flush() == poise_host::wire::Link::Closed {
            break;
        }
        if id % 50 == 0 {
            most = most.max(fds(&desk));
        }
    }
    assert!(most < before + 4096, "{most} descriptors");
    witness.works();

    // Descriptors in legal requests that are kept: a pool for each.
    let mut app = RawClient::connect(&desk.wayland_socket);
    let shm = app.global("wl_shm");
    let file = tempfile::tempfile().unwrap();
    file.set_len(4096).unwrap();
    for _ in 0..60_000 {
        let fd = A::Fd(file.try_clone().unwrap().into());
        app.call(shm, "create_pool", vec![fd, A::I(4096)]);
        app.pump(Duration::ZERO);
        if app.closed {
            break;
        }
    }
    assert!(!app.try_roundtrip(), "nothing stops it");
    witness.works();
    drop((app, conn));
    let until = Instant::now() + Duration::from_secs(10);
    while fds(&desk) > before + 2 {
        assert!(Instant::now() < until, "{} of {before}", fds(&desk));
        std::thread::sleep(Duration::from_millis(20));
    }
    desk.kill_and_wait();
    witness.works();
}

#[test]
fn an_app_that_does_not_read_costs_little() {
    let desk = HostedDesk::start();
    let mut witness = Witness::new(&desk);
    let mut app = RawClient::connect(&desk.wayland_socket);
    app.window("stuck");
    let before = rss_mb(desk.host_pid());
    // Each registry gets all globals again, and nobody reads them.
    let mut conn = Conn::new(app.socket(), FdCount::default()).unwrap();
    let until = Instant::now() + Duration::from_secs(4);
    let mut id = 1000;
    let mut next = 0;
    while Instant::now() < until {
        if conn.queued() < 100_000 && next < 400_000 {
            let _ = conn.send(1, 1, &[Arg::NewId(id)]);
            id += 1;
            next += 1;
        }
        if conn.flush() == poise_host::wire::Link::Closed {
            break;
        }
    }
    let used = rss_mb(desk.host_pid()) - before;
    assert!(used < 200, "{used} MB");
    witness.works();
    desk.kill_and_wait();
    witness.works();
    let used = rss_mb(desk.host_pid()) - before;
    assert!(used < 300, "{used} MB after a kill");
}

#[test]
fn many_objects_are_moved_in_time() {
    let desk = HostedDesk::start();
    let mut app = RawClient::connect(&desk.wayland_socket);
    let w = app.window("many");
    let shm = app.global("wl_shm");
    let file = tempfile::tempfile().unwrap();
    file.set_len(4096).unwrap();
    let pool = app.call(shm, "create_pool", vec![A::Fd(file.into()), A::I(4096)]);
    for i in 0..20_000 {
        let args = vec![A::I(0), A::I(1), A::I(1), A::I(4), A::U(0)];
        let buffer = app.call(pool, "create_buffer", args);
        app.call(w.surface, "attach", vec![A::O(buffer), A::I(0), A::I(0)]);
        app.call(w.surface, "frame", vec![]);
        app.call(w.surface, "commit", vec![]);
        // Read the replies as an app does; one that never reads is closed by Poise (as by any
        // libwayland compositor) once the socket is full.
        if i % 10 == 0 {
            app.pump(Duration::ZERO);
        }
        if i % 2 == 0 {
            app.call(buffer, "destroy", vec![]);
        }
    }
    // Creating them through two debug builds is slow on a busy machine; that is not what is timed.
    let alive = (0..3).any(|_| app.try_roundtrip());
    assert!(alive, "{:?} before the kill\n{}", app.error, desk.log());
    let start = Instant::now();
    let status = desk.kill_and_wait();
    println!("{} ms", status["last_freeze_ms"]);
    assert!(start.elapsed() < Duration::from_secs(12));
    let alive = app.try_roundtrip();
    assert!(alive, "{:?} after the kill\n{}", app.error, desk.log());
}

/// Poise's peer for every app is the host. When the host does not read for a while (a busy
/// machine), what Poise sends meanwhile must wait in Poise, not get the app closed: the host
/// decides when an app reads too little ([`poise_host::app::MAX_BACKLOG`]).
#[test]
fn a_slow_host_does_not_get_an_app_closed() {
    use poise_harness::hosted::signal;
    const SYNCS: usize = 30_000;
    let desk = HostedDesk::start();
    let mut app = RawClient::connect(&desk.wayland_socket);
    let poise = desk.poise_pid();
    // Poise stops reading: the host relays what fits into its socket and keeps the rest.
    signal(poise, libc::SIGSTOP);
    for _ in 0..SYNCS {
        app.call(1, "sync", vec![]);
    }
    let until = Instant::now() + Duration::from_millis(500);
    while Instant::now() < until {
        app.flush();
        std::thread::sleep(Duration::from_millis(10));
    }
    // Now the host stops reading, and Poise answers some 200 KB of requests (a `done` and a
    // `delete_id` each), far more than a socket holds.
    let host = desk.host_pid();
    signal(host, libc::SIGSTOP);
    signal(poise, libc::SIGCONT);
    std::thread::sleep(Duration::from_secs(1));
    signal(host, libc::SIGCONT);
    let all = app.wait(|a| a.events.iter().filter(|e| e.name == "done").count() >= SYNCS);
    let done = app.events.iter().filter(|e| e.name == "done").count();
    assert!(
        all && app.try_roundtrip(),
        "{done} of {SYNCS} answers, {:?}\n{}",
        app.error,
        desk.log()
    );
    assert!(!desk.log().contains("closed by Poise"), "{}", desk.log());
}

#[test]
fn bad_admin_requests_are_harmless() {
    let desk = HostedDesk::start();
    let path: PathBuf = desk.wayland_socket.with_extension("host");
    let mode = std::fs::metadata(&path).unwrap().permissions();
    assert_eq!(
        std::os::unix::fs::PermissionsExt::mode(&mode) & 0o777,
        0o600
    );
    for bad in [
        &b"\xff\xff\xff\xff"[..],
        b"\x02\x00\x00\x00{}",
        b"\x03\x00\x00\x00abc",
        b"\x01",
    ] {
        let mut sock = UnixStream::connect(&path).unwrap();
        sock.write_all(bad).unwrap();
    }
    let pid = desk.poise_pid();
    for bad in [
        serde_json::json!({"cmd": "switch", "command": []}),
        serde_json::json!({"cmd": "switch", "command": [1]}),
        serde_json::json!({"cmd": "switch", "back": true}),
        serde_json::json!({"cmd": 5}),
    ] {
        assert_eq!(desk.ask(&bad).unwrap()["ok"], false);
    }
    assert_eq!(desk.poise_pid(), pid);
}

/// The host sends what an app did again to the next Poise, so a request that ends Poise ends the
/// next one too. The host finds the app that does it and drops it, instead of the session.
#[test]
fn an_app_that_ends_every_poise_is_dropped() {
    drops_the_culprit("0");
}

/// Poise closes its sockets some time before its process ends, and the host kills it meanwhile.
#[test]
fn a_poise_that_ends_slowly_blames_the_same_app() {
    drops_the_culprit("1");
}

fn drops_the_culprit(slow_crash: &str) {
    let args = ["--crash-on-title", "deadly", "--slow-crash", slow_crash];
    let desk = HostedDesk::start_with(&["--probation", "0"], &args);
    let mut witness = Witness::new(&desk);
    let mut others: Vec<_> = (0..3).map(|_| Witness::new(&desk)).collect();
    let mut bad = RawClient::connect(&desk.wayland_socket);
    let w = bad.window("bad");
    let mut last = Witness::new(&desk);
    bad.call(w.role, "set_title", vec![A::S("deadly")]);
    assert!(!bad.try_roundtrip(), "nothing happened");
    let error = bad.error.expect("it is told why");
    assert!(error.contains("ended Poise twice"), "{error}");
    // The first end, one with all apps, and one with this app alone.
    desk.wait_for(4);
    witness.works();
    last.works();
    others.iter_mut().for_each(Witness::works);
    assert_eq!(desk.windows().len(), 5);
    let log = desk.log();
    let dropped = log.lines().filter(|l| l.contains("ended Poise twice"));
    assert_eq!(dropped.count(), 1, "{log}");
}

/// Somebody else ended Poise while an app came back: that is not the app's fault.
#[test]
fn an_app_is_not_dropped_for_a_kill() {
    let desk = HostedDesk::start();
    let mut apps: Vec<_> = (0..4).map(|_| Witness::new(&desk)).collect();
    for wait in [0, 10, 20, 40] {
        for _ in 0..3 {
            desk.kill();
            std::thread::sleep(Duration::from_millis(wait));
        }
        desk.kill_and_wait();
    }
    apps.iter_mut().for_each(Witness::works);
    assert_eq!(desk.windows().len(), 4);
}

/// Windows, menus, subsurfaces, drawings and layouts in random order, with kills in between.
fn random_session(seed: u64, steps: usize) {
    let mut random = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let mut below = move |n: usize| {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        (random >> 11) as usize % n.max(1)
    };
    let desk = HostedDesk::start();
    let mut apps: Vec<(RawClient, Vec<Window>, Vec<Window>)> = (0..3)
        .map(|_| (RawClient::connect(&desk.wayland_socket), vec![], vec![]))
        .collect();
    let mut kills = 0;
    for step in 0..steps {
        let i = below(apps.len());
        let (app, windows, menus) = &mut apps[i];
        // A toolkit destroys a menu that was closed, newest first.
        while menus
            .last()
            .is_some_and(|m| app.count(m.role, "popup_done") > 0)
        {
            let menu = menus.pop().unwrap();
            app.close_window(menu);
        }
        match below(14) {
            0 | 1 => windows.push(app.window(&format!("{seed}-{step}"))),
            2 if menus.is_empty() && windows.len() > 1 => {
                let w = windows.remove(below(windows.len()));
                app.close_window(w);
            }
            3 | 4 => {
                let parent = menus.last().or(windows.last()).map(|w| w.xdg);
                if let Some(parent) = parent {
                    app.events.retain(|e| e.name != "popup_done");
                    let menu = app.popup(parent);
                    menus.push(menu);
                }
            }
            5 => {
                if let Some(menu) = menus.pop() {
                    app.close_window(menu);
                }
            }
            6..=8 => {
                if let Some(w) = windows.last() {
                    let size = 10 + below(300) as i32;
                    app.call(w.surface, "frame", vec![]);
                    app.draw(w.surface, size, size, 0xff00_0000);
                    app.flush();
                }
            }
            9 | 10 => {
                let commands = [
                    "splitv",
                    "splith",
                    "layout tabbed",
                    "floating toggle",
                    "workspace 2",
                    "workspace 1",
                    "move container to workspace 3",
                    "move scratchpad",
                    "scratchpad show",
                    "fullscreen toggle",
                    "focus left",
                    "resize grow width 50 px",
                ];
                // Poise may be gone right now.
                if let Ok(mut ipc) = poise_ipc::IpcClient::connect(&desk.ipc_socket) {
                    let _ = ipc.run_command(commands[below(commands.len())]);
                }
            }
            11 => {
                desk.kill();
                kills += 1;
            }
            12 => {
                desk.kill_and_wait();
                kills += 1;
            }
            _ => app.roundtrip(),
        }
    }
    desk.kill_and_wait();
    let mut open = 0;
    for (app, windows, _) in &mut apps {
        app.roundtrip();
        open += windows.len();
    }
    assert_eq!(desk.windows().len(), open, "after {kills} kills");
}

#[test]
fn random_sessions_survive_random_kills() {
    let rounds = std::env::var("POISE_FUZZ")
        .ok()
        .and_then(|n| n.parse().ok());
    for seed in 0..rounds.unwrap_or(6) {
        println!("seed {seed}");
        random_session(seed, 60);
    }
}
