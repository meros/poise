//! A real GTK 4 app and the devices of a screen: a live switch, an unplugged screen and a console
//! switch must not crash it. GTK keeps objects of a pen device after it freed the device.
//!
//! The program is `tests/clients/gtk-probe.c`; `POISE_GTK_PROBE` names it. Without it the tests
//! only say that they did not run.

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use poise_harness::hosted::HostedDesk;
use poise_harness::wait;

const FINGER: &str = "1:2:Finger";
const PEN: &str = "1:3:Pen";

struct Probe {
    child: Child,
    alive: Arc<AtomicUsize>,
}

impl Probe {
    fn start(desk: &HostedDesk, mode: &str) -> Option<Self> {
        let Some(program) = std::env::var_os("POISE_GTK_PROBE") else {
            eprintln!("NOT RUN: POISE_GTK_PROBE does not name the GTK program");
            return None;
        };
        let mut child = Command::new(program)
            .arg(mode)
            .env("XDG_RUNTIME_DIR", desk.dir())
            .env("HOME", desk.dir())
            .env("WAYLAND_DISPLAY", &desk.wayland_socket)
            .env("GDK_BACKEND", "wayland")
            .env("GSK_RENDERER", "cairo")
            .env("GTK_A11Y", "none")
            .env("GSETTINGS_BACKEND", "memory")
            // Freed memory is garbage at once: a use of it crashes every time.
            .env("MALLOC_PERTURB_", "85")
            .env_remove("DISPLAY")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .stdout(Stdio::piped())
            .spawn()
            .expect("start the GTK program");
        let out = child.stdout.take().expect("stdout");
        let alive = Arc::new(AtomicUsize::new(0));
        let count = alive.clone();
        std::thread::spawn(move || {
            for _ in BufReader::new(out).lines().map_while(Result::ok) {
                count.fetch_add(1, Ordering::Relaxed);
            }
        });
        let mut probe = Self { child, alive };
        probe.lives("start");
        Some(probe)
    }

    /// Its loop runs on, and it has read what Poise sent before.
    fn lives(&mut self, what: &str) {
        let want = self.alive.load(Ordering::Relaxed) + 3;
        let mut ended = None;
        wait::wait_for("the GTK app", || {
            ended = self.child.try_wait().expect("wait");
            ended.is_some() || self.alive.load(Ordering::Relaxed) >= want
        });
        assert!(ended.is_none(), "{what}: the GTK app ended: {ended:?}");
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn ok(desk: &HostedDesk, cmd: &str) {
    let reply = desk.command(cmd);
    // A build before 0.9 writes no space after the colon.
    let done = ["\"success\": true", "\"success\":true"];
    assert!(done.iter().any(|d| reply.contains(d)), "{cmd}: {reply}");
}

fn devices(desk: &HostedDesk, what: &str, kinds: &[&str]) {
    for kind in kinds {
        let id = if *kind == "touch" { FINGER } else { PEN };
        ok(
            desk,
            &format!("poise_test_screen_device {what} {kind} {id}"),
        );
    }
}

/// Touch and pen are in use, as when the owner writes while the switch comes.
fn use_them(desk: &HostedDesk, kinds: &[&str]) {
    if kinds.contains(&"touch") {
        ok(desk, &format!("poise_test_touch {FINGER} down 0 0.5 0.5"));
        ok(desk, &format!("poise_test_touch {FINGER} frame"));
    }
    if kinds.contains(&"pen") {
        ok(desk, &format!("poise_test_pen {PEN} pen in 0.25 0.5"));
        ok(
            desk,
            &format!("poise_test_pen {PEN} pen down 0.25 0.5 0.5 0 0"),
        );
    }
}

fn check(mode: &str, args: &[&str], kinds: &[&str], used: bool) {
    let desk = HostedDesk::start_with(&["--probation", "0"], args);
    ok(&desk, "output * scale 1.5");
    devices(&desk, "add", kinds);
    let Some(mut app) = Probe::start(&desk, mode) else {
        return;
    };
    // The screen goes with its devices, and comes back.
    for _ in 0..2 {
        ok(&desk, "poise_add_virtual_output TEST-9 1200 600 S1");
        ok(&desk, "output TEST-9 scale 2");
        app.lives("another screen");
        devices(&desk, "remove", kinds);
        ok(&desk, "poise_remove_virtual_output TEST-9");
        app.lives("the screen is unplugged");
        devices(&desk, "add", kinds);
    }
    // A console switch or sleep takes the devices away and brings them back; an unplugged screen
    // takes them for longer.
    for round in 0..3 {
        if used {
            use_them(&desk, kinds);
        }
        devices(&desk, "remove", kinds);
        if round == 1 {
            app.lives("devices away");
        }
        devices(&desk, "add", kinds);
        app.lives("devices back");
    }
    for round in 0..3 {
        if used {
            use_them(&desk, kinds);
        }
        desk.kill_and_wait();
        app.lives(&format!("switch {round}"));
        devices(&desk, "add", kinds);
        app.lives(&format!("devices after switch {round}"));
        ok(&desk, "output * scale 1.25");
        app.lives("another scale");
        ok(&desk, "output * scale 1.5");
        // No wait: the next Poise can come before the app has drawn at this scale.
    }
    app.lives("the last scale");
}

fn switch_to(command: &[String]) -> Vec<&str> {
    let mut args = vec!["switch", "--"];
    args.extend(command.iter().map(String::as_str));
    args
}

fn switch(desk: &HostedDesk, command: &[String]) {
    let (done, reply) = desk.ctl(&switch_to(command));
    assert!(done, "{reply}");
}

/// `POISE_OLD_TEST` is the `test-poise` of an older build, for instance the installed one. Before
/// 0.9 a build sends `zwp_tablet_v2.removed` at a switch, and any scale to the pen's cursor.
fn older(desk: &HostedDesk) -> [Vec<String>; 2] {
    let new: Vec<String> =
        serde_json::from_value(desk.status()["command"].clone()).expect("command");
    let mut old = new.clone();
    old[0] = std::env::var("POISE_OLD_TEST").expect("POISE_OLD_TEST, an older test-poise");
    [old, new]
}

fn settle(desk: &HostedDesk, app: &mut Probe, what: &str) {
    app.lives(what);
    devices(desk, "add", &["touch", "pen"]);
    for scale in ["1.25", "1.5"] {
        ok(desk, &format!("output * scale {scale}"));
        app.lives(&format!("{what}, scale {scale}"));
    }
}

fn from_an_older_build(mode: &str) {
    let desk = HostedDesk::start_with(&["--probation", "1"], TWO);
    let [old, new] = older(&desk);
    switch(&desk, &old);
    ok(&desk, "output * scale 1.5");
    devices(&desk, "add", &["touch", "pen"]);
    let Some(mut app) = Probe::start(&desk, mode) else {
        return;
    };
    for round in 0..2 {
        switch(&desk, &new);
        settle(&desk, &mut app, &format!("switch {round} to this build"));
    }
}

#[test]
#[ignore = "needs an older test-poise in POISE_OLD_TEST"]
fn shell_from_an_older_build() {
    from_an_older_build("shell");
}

#[test]
#[ignore = "needs an older test-poise in POISE_OLD_TEST"]
fn parked_locker_from_an_older_build() {
    from_an_older_build("parked");
}

/// An app that was started under this build. One that lived through the first switch from the older
/// build has a pen's cursor whose pen is gone, and the older build sends it a scale.
fn back_to_an_older_build(crash: bool) {
    let probation = if crash { "20" } else { "1" };
    let desk = HostedDesk::start_with(&["--probation", probation], TWO);
    let [old, new] = older(&desk);
    let runs = |generation: u64, command: &[String]| {
        let status = desk.wait_for(generation);
        assert_eq!(status["command"], serde_json::json!(command));
    };
    switch(&desk, &old);
    std::thread::scope(|scope| {
        // The answer comes when the build has proved itself, or has failed.
        let asked = scope.spawn(|| desk.ctl(&switch_to(&new)));
        runs(3, &new);
        ok(&desk, "output * scale 1.5");
        devices(&desk, "add", &["touch", "pen"]);
        let Some(mut app) = Probe::start(&desk, "shell") else {
            return;
        };
        if crash {
            desk.kill();
        } else {
            assert!(asked.join().expect("switch").0);
            let (done, reply) = desk.ctl(&["back"]);
            assert!(done, "{reply}");
        }
        runs(4, &old);
        settle(&desk, &mut app, "back");
    });
}

#[test]
#[ignore = "needs an older test-poise in POISE_OLD_TEST"]
fn back_to_an_older_build_by_command() {
    back_to_an_older_build(false);
}

#[test]
#[ignore = "needs an older test-poise in POISE_OLD_TEST"]
fn back_to_an_older_build_after_a_crash() {
    back_to_an_older_build(true);
}

/// Started ahead, without a window.
#[test]
fn parked_locker_with_touch_and_pen() {
    check("parked", TWO, &["touch", "pen"], false);
}

const TWO: &[&str] = &["--second-output"];

#[test]
fn shell_without_devices() {
    check("shell", TWO, &[], false);
}

#[test]
fn shell_with_touch() {
    check("shell", TWO, &["touch"], true);
}

#[test]
fn shell_with_a_pen_that_is_not_used() {
    check("shell", &[], &["pen"], false);
}

#[test]
fn shell_with_touch_and_pen_in_use() {
    check("shell", TWO, &["touch", "pen"], true);
}

#[test]
fn locker_with_touch_and_pen() {
    check("lock", TWO, &["touch", "pen"], false);
}

#[test]
fn locker_with_touch_and_pen_in_use() {
    check("lock", TWO, &["touch", "pen"], true);
}
