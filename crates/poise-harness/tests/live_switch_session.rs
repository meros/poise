//! What a login session needs from `poise-host` besides its windows: IPC connections that outlive
//! Poise, a session that ends in order, and exit codes that say whether to try without the host.

use std::io::{ErrorKind, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use poise_harness::hosted::{HostedDesk, signal};
use poise_harness::input_client::InputTestClient;
use serde_json::{Value, json};

const T: Duration = Duration::from_secs(10);

const RUN_COMMAND: u32 = 0;
const SUBSCRIBE: u32 = 2;
const GET_VERSION: u32 = 7;
const EVENT: u32 = 1 << 31;
const MODE: u32 = EVENT | 2;
const SHUTDOWN: u32 = EVENT | 6;

/// A raw i3 IPC connection, which never connects again by itself.
struct Ipc(UnixStream);

impl Ipc {
    fn connect(path: &Path) -> Self {
        let sock = UnixStream::connect(path).expect("connect SWAYSOCK");
        sock.set_read_timeout(Some(T)).expect("timeout");
        Self(sock)
    }

    fn send(&mut self, ty: u32, payload: &str) {
        let mut bytes = b"i3-ipc".to_vec();
        bytes.extend((payload.len() as u32).to_ne_bytes());
        bytes.extend(ty.to_ne_bytes());
        bytes.extend(payload.as_bytes());
        self.0.write_all(&bytes).expect("send");
    }

    /// The next message, or `None` when the connection was closed.
    fn next(&mut self) -> Option<(u32, Value)> {
        let mut header = [0; 14];
        match self.0.read_exact(&mut header) {
            Ok(()) => {}
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::UnexpectedEof | ErrorKind::ConnectionReset
                ) =>
            {
                return None;
            }
            Err(e) => panic!("no message from IPC: {e}"),
        }
        assert_eq!(&header[..6], b"i3-ipc");
        let word = |i: usize| u32::from_ne_bytes(header[i..i + 4].try_into().expect("4 bytes"));
        let mut payload = vec![0; word(6) as usize];
        self.0.read_exact(&mut payload).expect("payload");
        Some((word(10), serde_json::from_slice(&payload).expect("json")))
    }

    /// Skip events until the reply to a request of type `ty`.
    fn reply(&mut self, ty: u32) -> Value {
        loop {
            let (got, value) = self.next().expect("connection closed before the reply");
            if got == ty {
                return value;
            }
            assert!(
                got & EVENT != 0,
                "a reply of type {got} that nobody asked for"
            );
        }
    }
}

/// `swaymsg -mt subscribe '[]'` in Home Manager's startup line: when it returns, the line stops
/// the session target and every service with it. It must live as long as the session.
#[test]
fn a_subscriber_stays_connected_over_kill_switch_and_back() {
    let desk = HostedDesk::start();
    let mut nothing = Ipc::connect(&desk.ipc_socket);
    nothing.send(SUBSCRIBE, "[]");
    assert_eq!(nothing.reply(SUBSCRIBE)["success"], true);
    let mut watcher = Ipc::connect(&desk.ipc_socket);
    watcher.send(SUBSCRIBE, r#"["workspace","shutdown"]"#);
    assert_eq!(watcher.reply(SUBSCRIBE)["success"], true);

    for (round, how) in ["kill", "switch", "back", "kill"].into_iter().enumerate() {
        match how {
            "kill" => drop(desk.kill_and_wait()),
            how => assert!(desk.ctl(&[how]).0, "{how}"),
        }
        let name = format!("round-{round}");
        let _ = desk.command(&format!("workspace {name}"));
        // Events of the new Poise arrive, without a second reply to the subscribe, and nobody
        // hears that the compositor shuts down. `reload` says to read the state again.
        let mut reloaded = false;
        loop {
            let (ty, event) = watcher.next().expect("the watcher was disconnected");
            assert_ne!(ty, SHUTDOWN, "a {how} is no shutdown");
            assert_eq!(ty, EVENT, "{event}");
            reloaded |= event["change"] == "reload";
            if event["change"] == "focus" && event["current"]["name"] == json!(name) {
                break;
            }
        }
        assert!(reloaded, "no reload event after a {how}");
        watcher.send(GET_VERSION, "");
        let _ = watcher.reply(GET_VERSION);
    }
    nothing.send(GET_VERSION, "");
    let (ty, _) = nothing.next().expect("the subscriber was disconnected");
    assert_eq!(
        ty, GET_VERSION,
        "a subscriber to nothing hears only replies"
    );
}

/// What `GET_VERSION` promises on this connection.
fn features(ipc: &mut Ipc) -> Vec<String> {
    ipc.send(GET_VERSION, "");
    let version = ipc.reply(GET_VERSION);
    serde_json::from_value(version["poise_features"].clone()).expect("poise_features")
}

/// A panel outlives the build it asked. `reload` tells it to ask again, on the same connection,
/// and the answer is that of the build that runs now.
#[test]
fn a_panel_hears_when_to_ask_again_what_poise_can_do() {
    let desk = HostedDesk::start();
    let mut panel = Ipc::connect(&desk.ipc_socket);
    panel.send(SUBSCRIBE, r#"["workspace"]"#);
    assert_eq!(panel.reply(SUBSCRIBE)["success"], true);
    let all = features(&mut panel);
    assert_eq!(all, poise_ipc::features::FEATURES);

    let fewer = desk.poise_command(&["--without-feature", "layer_effects"]);
    let mut to_fewer = vec!["switch", "--"];
    to_fewer.extend(fewer.iter().map(String::as_str));
    for (args, has_it) in [(&to_fewer[..], false), (&["back"], true)] {
        let (ok, reply) = desk.ctl(args);
        assert!(ok, "{reply}");
        loop {
            let (ty, event) = panel.next().expect("the panel was disconnected");
            assert_ne!(ty, SHUTDOWN, "{event}");
            if event["change"] == "reload" {
                break;
            }
        }
        let now = features(&mut panel);
        assert_eq!(now.contains(&"layer_effects".to_owned()), has_it, "{now:?}");
        assert_eq!(now.len(), all.len() - usize::from(!has_it));
    }
}

/// The binding mode outlives a switch, so a bar must hear the mode that is active, not `default`.
#[test]
fn a_mode_subscriber_hears_the_mode_that_is_active() {
    let desk = HostedDesk::start_with(&["--probation", "0"], &["--binding-mode", "resize"]);
    let mut bar = Ipc::connect(&desk.ipc_socket);
    bar.send(SUBSCRIBE, r#"["mode"]"#);
    assert_eq!(bar.reply(SUBSCRIBE)["success"], true);
    let mut hears = |mode: &str| {
        let (ty, event) = bar.next().expect("the bar was disconnected");
        assert_eq!((ty, &event["change"]), (MODE, &json!(mode)), "{event}");
        // Nothing else came with it, such as the answer to the host's own question.
        bar.send(GET_VERSION, "");
        let (ty, message) = bar.next().expect("the bar was disconnected");
        assert_eq!(ty, GET_VERSION, "{message}");
    };
    let _ = desk.command("mode resize");
    hears("resize");
    // Poise reports its state at most every 16 ms.
    std::thread::sleep(Duration::from_millis(50));
    desk.kill_and_wait();
    hears("resize");
    assert!(desk.ctl(&["switch"]).0);
    hears("resize");
    let _ = desk.command("mode default");
    hears("default");
    std::thread::sleep(Duration::from_millis(50));
    assert!(desk.ctl(&["switch"]).0);
    hears("default");
}

/// The old Poise closes the sockets of its apps first and takes a while until it has ended. They
/// belong to the next Poise, however long that is, and so do the clients of `SWAYSOCK`.
#[test]
fn a_poise_that_ends_slowly_loses_no_app() {
    let desk = HostedDesk::start_with(&["--probation", "0"], &["--slow-exit", "1.2"]);
    let mut app = InputTestClient::connect(&desk.wayland_socket);
    app.open_toplevel("app");
    let mut watcher = Ipc::connect(&desk.ipc_socket);
    watcher.send(SUBSCRIBE, "[]");
    assert_eq!(watcher.reply(SUBSCRIBE)["success"], true);
    for how in ["switch", "ended by itself"] {
        // Poise reports its state at most every 16 ms.
        std::thread::sleep(Duration::from_millis(50));
        if how == "switch" {
            assert!(desk.ctl(&["switch"]).0);
        } else {
            let next = desk.generation() + 1;
            signal(desk.poise_pid(), libc::SIGTERM);
            desk.wait_for(next);
        }
        let windows = desk.windows();
        assert_eq!(windows.len(), 1, "{how}: {windows:?}");
        app.roundtrip();
        watcher.send(GET_VERSION, "");
        let _ = watcher.reply(GET_VERSION);
    }
}

/// Who connects while no Poise runs waits for the next one instead of failing.
#[test]
fn ipc_asked_while_poise_is_gone_is_answered_by_the_next() {
    let desk = HostedDesk::start();
    let old = desk.poise_pid();
    desk.kill();
    // Until the host has seen it, a request still goes to the dying Poise and is lost with it.
    while desk.status()["poise_pid"] == json!(old) {
        std::thread::sleep(Duration::from_millis(1));
    }
    let mut new = Ipc::connect(&desk.ipc_socket);
    new.send(GET_VERSION, "");
    let _ = new.reply(GET_VERSION);
}

/// A request that Poise took and did not answer is not repeated: it may be what killed Poise.
#[test]
fn an_unanswered_request_ends_its_connection() {
    let desk = HostedDesk::start_with(&["--probation", "0", "--hang-limit", "1"], &[]);
    let mut ipc = Ipc::connect(&desk.ipc_socket);
    ipc.send(GET_VERSION, "");
    let _ = ipc.reply(GET_VERSION);
    signal(desk.poise_pid(), libc::SIGSTOP);
    ipc.send(RUN_COMMAND, "workspace lost");
    desk.wait_for(2);
    assert!(ipc.next().is_none(), "the lost request got an answer");
    assert!(!desk.workspaces().iter().any(|w| w.name == "lost"));
}

/// Replies reach a client that has closed its sending side, and junk ends only its connection.
#[test]
fn ipc_of_odd_clients_works_through_the_host() {
    let desk = HostedDesk::start();
    let mut half = Ipc::connect(&desk.ipc_socket);
    half.send(GET_VERSION, "");
    half.0
        .shutdown(std::net::Shutdown::Write)
        .expect("shutdown");
    let _ = half.reply(GET_VERSION);
    assert!(half.next().is_none(), "closed after the last reply");

    let mut junk = Ipc::connect(&desk.ipc_socket);
    junk.0.write_all(&[7; 64]).expect("send");
    assert!(junk.next().is_none());

    let mut fine = Ipc::connect(&desk.ipc_socket);
    fine.send(GET_VERSION, "");
    fine.send(RUN_COMMAND, "nop");
    let _ = fine.reply(GET_VERSION);
    let _ = fine.reply(RUN_COMMAND);
}

/// At a log-out subscribers hear `shutdown` and are closed.
#[test]
fn a_logout_tells_subscribers_and_closes_them() {
    let mut desk = HostedDesk::start();
    let mut watcher = Ipc::connect(&desk.ipc_socket);
    watcher.send(SUBSCRIBE, r#"["shutdown"]"#);
    assert_eq!(watcher.reply(SUBSCRIBE)["success"], true);
    let _ = desk.ipc().run_command("exit");
    let (ty, event) = watcher.next().expect("a shutdown event");
    assert_eq!((ty, &event["change"]), (SHUTDOWN, &json!("exit")));
    assert!(watcher.next().is_none());
    assert_eq!(desk.wait_end(), Some(0));
    assert!(!desk.ipc_socket.exists(), "SWAYSOCK was left behind");
}

/// A Poise that never gets ready ends the host soon, with the code that says "try without me".
#[test]
fn a_session_that_never_starts_ends_with_its_own_code() {
    let tmp = tempfile::tempdir().expect("tempdir");
    for (arg, limit) in [("--crash", "30"), ("--hang", "1")] {
        let start = Instant::now();
        let mut host = std::process::Command::new(env!("CARGO_BIN_EXE_test-host"))
            .args(["--start-limit", limit, "--socket"])
            .arg(tmp.path().join("wayland-bad"))
            .arg("--")
            .args([env!("CARGO_BIN_EXE_test-poise"), arg])
            .env("XDG_RUNTIME_DIR", tmp.path())
            .spawn()
            .expect("start test-host");
        assert_eq!(host.wait().expect("wait").code(), Some(3), "{arg}");
        assert!(start.elapsed() < Duration::from_secs(25), "{arg}");
    }
}

/// When the host dies, its Poise must not live on with the devices: the next one needs them.
#[test]
fn poise_never_outlives_its_host() {
    let desk = HostedDesk::start_with(&["--hang-limit", "0"], &[]);
    let poise = desk.poise_pid();
    // Even one that does not run its event loop.
    signal(poise, libc::SIGSTOP);
    signal(desk.host_pid(), libc::SIGKILL);
    let until = Instant::now() + T;
    let alive = || {
        std::fs::read_to_string(format!("/proc/{poise}/stat"))
            .is_ok_and(|s| !s.rsplit_once(')').is_some_and(|(_, r)| r.starts_with(" Z")))
    };
    while alive() {
        assert!(Instant::now() < until, "Poise lives on without its host");
        std::thread::sleep(Duration::from_millis(10));
    }
}
