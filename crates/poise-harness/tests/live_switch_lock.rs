//! The screen stays locked over every end of Poise, and shows nothing but the lock.

use std::time::{Duration, Instant};

use poise_harness::hosted::{HostedDesk, signal};
use poise_harness::raw_client::{A, RawClient};
use serde_json::json;

const SECRET: u32 = 0xff10_fe30;

struct Locker {
    app: RawClient,
    lock: u32,
    surface: u32,
    role: u32,
}

impl Locker {
    /// Ask for the lock without waiting for it.
    fn ask(desk: &HostedDesk) -> Self {
        let mut app = RawClient::connect(&desk.wayland_socket);
        let manager = app.global("ext_session_lock_manager_v1");
        let output = app.global("wl_output");
        let surface = app.surface();
        let lock = app.call(manager, "lock", vec![]);
        let args = vec![A::O(surface), A::O(output)];
        let role = app.call(lock, "get_lock_surface", args);
        app.flush();
        Self {
            app,
            lock,
            surface,
            role,
        }
    }

    fn draw(&mut self) {
        let size = self.app.expect(self.role, "configure");
        let (w, h) = (size.word(1) as i32, size.word(2) as i32);
        self.app.draw(self.surface, w, h, 0xffff_0000);
    }

    /// The next frame is drawn at half alpha, as in the middle of a fade. Returns the object that
    /// sets the alpha.
    fn half_seen(&mut self) -> u32 {
        let modifier = self.app.global("wp_alpha_modifier_v1");
        let args = vec![A::O(self.surface)];
        let alpha = self.app.call(modifier, "get_surface", args);
        self.set_alpha(alpha, u32::MAX / 2);
        alpha
    }

    fn set_alpha(&mut self, alpha: u32, to: u32) {
        self.app.call(alpha, "set_multiplier", vec![A::U(to)]);
    }

    fn locked(desk: &HostedDesk) -> Self {
        let mut locker = Self::ask(desk);
        locker.draw();
        locker.app.expect(locker.lock, "locked");
        locker
    }

    fn unlock(&mut self) {
        self.app.call(self.lock, "unlock_and_destroy", vec![]);
        self.app.call(self.role, "destroy", vec![]);
        self.app.call(self.surface, "destroy", vec![]);
    }
}

fn start() -> (HostedDesk, RawClient) {
    start_with(&["--gles"])
}

/// For a lock that fades: its first frame may take a minute, not half a second, which a loaded
/// machine can miss.
fn start_for_fade() -> (HostedDesk, RawClient) {
    start_with(&["--gles", "--lock-first-frame", "60"])
}

fn start_with(poise_args: &[&str]) -> (HostedDesk, RawClient) {
    let desk = HostedDesk::start_with(&["--probation", "0"], poise_args);
    let mut app = RawClient::connect(&desk.wayland_socket);
    let w = app.window("secret");
    app.draw(w.surface, 1280, 720, SECRET);
    app.roundtrip();
    assert!(appears(&desk, &mut app), "the window is visible at first");
    (desk, app)
}

/// The window is seen within a while: windows fade in, and a busy software renderer can take
/// longer for the first picture than the IPC client waits (shaders are compiled then).
fn appears(desk: &HostedDesk, app: &mut RawClient) -> bool {
    let until = Instant::now() + Duration::from_secs(60);
    let (mut failed, mut greenest) = (0, [0u8; 4]);
    loop {
        match desk.picture() {
            None => failed += 1,
            Some(picture) => {
                for p in picture.data.chunks_exact(4) {
                    if is_secret(p) {
                        return true;
                    }
                    if i32::from(p[1]) - i32::from(p[0].max(p[2]))
                        > i32::from(greenest[1]) - i32::from(greenest[0].max(greenest[2]))
                    {
                        greenest.copy_from_slice(p);
                    }
                }
            }
        }
        if Instant::now() > until {
            eprintln!(
                "no window: {failed} pictures failed, greenest pixel {greenest:?}, windows {:?}",
                desk.windows()
            );
            return false;
        }
        app.pump(Duration::from_millis(50));
    }
}

fn is_secret(p: &[u8]) -> bool {
    p[1] > 150 && p[0] < 100 && p[2] < 100
}

fn shows_secret(desk: &HostedDesk) -> bool {
    let Some(picture) = desk.picture() else {
        return false;
    };
    // Windows are drawn with effects, so the color is not exact.
    let mut pixels = picture.data.chunks_exact(4);
    pixels.any(is_secret)
}

/// Look at the screen as often as possible until Poise `generation` is there, and a bit longer.
fn watch(desk: &HostedDesk, generation: u64) {
    let mut until = Instant::now() + Duration::from_secs(20);
    let mut there = false;
    while Instant::now() < until {
        // Poise refuses pictures while locked; a picture is taken only if the lock was lost.
        assert!(!shows_secret(desk), "content was shown while locked");
        if let Some(s) = desk.ask(&json!({"cmd": "status"})) {
            if !there && s["ready"] == true && s["generation"].as_u64() >= Some(generation) {
                there = true;
                until = Instant::now() + Duration::from_millis(300);
            }
        }
    }
    assert!(there, "no Poise {generation}");
}

/// Like [`watch`], from when Poise number `generation` runs: the one before may still answer a
/// picture request that came before the lock.
fn watch_from(desk: &HostedDesk, generation: u64) {
    desk.wait_for(generation);
    watch(desk, generation);
}

#[test]
fn a_locked_screen_stays_locked_and_can_be_unlocked() {
    let (desk, mut app) = start();
    let mut locker = Locker::locked(&desk);
    for _ in 0..3 {
        let next = desk.kill();
        watch(&desk, next);
        app.roundtrip();
        locker.app.roundtrip();
        assert_eq!(desk.status()["locked"], true);
        assert_eq!(locker.app.count(locker.lock, "locked"), 1);
        assert_eq!(locker.app.count(locker.lock, "finished"), 0);
        // It can go on drawing, also after a new size.
        locker.app.draw(locker.surface, 1280, 720, 0xffff_0000);
        locker.app.roundtrip();
    }
    locker.unlock();
    locker.app.roundtrip();
    app.roundtrip();
    assert_eq!(desk.status()["locked"], false);
    assert!(appears(&desk, &mut app));
}

/// A switch, the way back, and a build that fails: the lock and its client outlive them all.
#[test]
fn a_switch_while_locked_stays_locked() {
    let (desk, mut app) = start();
    let mut locker = Locker::locked(&desk);
    let good = desk.status()["command"].clone();
    let other = desk.poise_command(&["--gles", "--second-output"]);
    let bad = desk.poise_command(&["--crash"]);
    for (request, works) in [
        (json!({"cmd": "switch"}), true),
        (json!({"cmd": "switch", "command": other}), true),
        (json!({"cmd": "switch", "back": true}), true),
        (json!({"cmd": "switch", "command": bad}), false),
    ] {
        let next = desk.generation() + 1;
        let reply = std::thread::scope(|s| {
            let switch = s.spawn(|| desk.ask(&request));
            watch(&desk, next);
            switch.join().expect("switch").expect("an answer")
        });
        assert_eq!(reply["ok"], works, "{request}: {reply}");
        assert_eq!(reply["fell_back"] == true, !works, "{request}: {reply}");
        app.roundtrip();
        locker.holds(&desk);
    }
    assert_eq!(desk.status()["command"], good);
    locker.unlock();
    locker.app.roundtrip();
    app.roundtrip();
    assert_eq!(desk.status()["locked"], false);
    assert!(appears(&desk, &mut app));
}

/// The lock client has crashed: a switch does not open the screen, and a new client can.
#[test]
fn a_switch_with_a_dead_lock_client_stays_locked() {
    let (desk, mut app) = start();
    drop(Locker::locked(&desk));
    let next = desk.generation() + 1;
    let (ok, reply) = desk.ctl(&["switch"]);
    assert!(ok, "{reply}");
    watch_from(&desk, next);
    assert_eq!(desk.status()["lock"], "locked");
    let mut other = Locker::locked(&desk);
    other.unlock();
    other.app.roundtrip();
    app.roundtrip();
    assert_eq!(desk.status()["locked"], false);
    assert!(appears(&desk, &mut app));
}

#[test]
fn an_unlock_during_the_crash_counts() {
    let (desk, mut app) = start();
    let mut locker = Locker::locked(&desk);
    let next = desk.kill();
    locker.unlock();
    locker.app.roundtrip();
    desk.wait_for(next);
    app.roundtrip();
    locker.app.roundtrip();
    assert!(locker.app.error.is_none());
    assert_eq!(desk.status()["locked"], false);
    assert!(appears(&desk, &mut app));
}

#[test]
fn a_dead_lock_client_does_not_unlock() {
    let (desk, mut app) = start();
    let locker = Locker::locked(&desk);
    let next = desk.kill();
    drop(locker);
    watch(&desk, next);
    app.roundtrip();
    assert_eq!(desk.status()["locked"], true);
    // And once more without any lock client.
    let next = desk.kill();
    watch(&desk, next);
    assert_eq!(desk.status()["locked"], true);
    // A new lock client can take over, as without a switch.
    let mut other = Locker::locked(&desk);
    assert!(!shows_secret(&desk));
    other.unlock();
    other.app.roundtrip();
    app.roundtrip();
    assert_eq!(desk.status()["locked"], false);
    assert!(appears(&desk, &mut app));
}

#[test]
fn no_other_app_can_take_the_lock_during_a_switch() {
    let (desk, mut app) = start();
    let mut locker = Locker::locked(&desk);
    let next = desk.kill();
    let mut thief = Locker::ask(&desk);
    watch(&desk, next);
    app.roundtrip();
    locker.app.roundtrip();
    thief.app.expect(thief.lock, "finished");
    assert_eq!(thief.app.count(thief.lock, "locked"), 0);
    assert_eq!(locker.app.count(locker.lock, "finished"), 0);
    locker.unlock();
    locker.app.roundtrip();
    assert_eq!(desk.status()["locked"], false);
}

#[test]
fn a_lock_that_was_only_asked_for_is_kept() {
    let (desk, mut app) = start();
    // Poise hangs, so the request stays unanswered.
    let pid = desk.poise_pid();
    let mut prepared = RawClient::connect(&desk.wayland_socket);
    let manager = prepared.global("ext_session_lock_manager_v1");
    prepared.roundtrip();
    signal(pid, libc::SIGSTOP);
    let lock = prepared.call(manager, "lock", vec![]);
    prepared.flush();
    std::thread::sleep(Duration::from_millis(100));
    let next = desk.generation() + 1;
    signal(pid, libc::SIGKILL);
    watch(&desk, next);
    prepared.expect(lock, "locked");
    app.roundtrip();
    assert_eq!(desk.status()["locked"], true);
    prepared.call(lock, "unlock_and_destroy", vec![]);
    prepared.roundtrip();
    assert_eq!(desk.status()["locked"], false);
}

/// Poise dies while the lock fades over the desktop: the next one shows no more of it.
#[test]
fn a_lock_that_was_fading_in_comes_back_locked() {
    let (desk, mut app) = start_for_fade();
    assert!(desk.command("lock_fade on 60000").contains("true"));
    let mut locker = Locker::ask(&desk);
    locker.half_seen();
    locker.draw();
    locker.app.roundtrip();
    // The desktop is still on screen, so nobody has been told that it is locked.
    let dump = desk.inspect("dump");
    assert!(dump.contains(r#""lock_fade": "in""#), "the lock is fading");
    assert_eq!(desk.status()["lock"], "pending");
    assert_eq!(locker.app.count(locker.lock, "locked"), 0);
    let next = desk.generation() + 1;
    signal(desk.poise_pid(), libc::SIGKILL);
    watch(&desk, next);
    locker.app.expect(locker.lock, "locked");
    app.roundtrip();
    assert_eq!(desk.status()["lock"], "locked");
    let dump = desk.inspect("dump");
    assert!(
        dump.contains(r#""lock_fade": "off""#),
        "no fade after a switch"
    );
    locker.unlock();
    locker.app.roundtrip();
    assert_eq!(desk.status()["locked"], false);
}

/// Until the lock holds a switch is refused, and the fade goes on. While it fades out the lock
/// still holds: the next Poise shows the lock, without a fade, until its client ends it.
#[test]
fn a_switch_waits_for_a_lock_that_fades_in_and_not_out() {
    let (desk, _app) = start_for_fade();
    let pid = desk.poise_pid();
    let fading = |want: &str| {
        let dump = desk.inspect("dump");
        dump.contains(&format!(r#""lock_fade": "{want}""#))
    };
    assert!(desk.command("lock_fade on 60000").contains("true"));
    let mut locker = Locker::ask(&desk);
    let alpha = locker.half_seen();
    locker.draw();
    locker.app.roundtrip();
    let (ok, reply) = desk.ctl(&["switch"]);
    assert!(!ok, "{reply}");
    assert_eq!(desk.poise_pid(), pid);
    assert!(fading("in"));
    assert_eq!(locker.app.count(locker.lock, "locked"), 0);

    locker.set_alpha(alpha, u32::MAX);
    locker.app.call(locker.surface, "commit", vec![]);
    locker.app.expect(locker.lock, "locked");
    locker.set_alpha(alpha, u32::MAX / 2);
    locker.app.call(locker.surface, "commit", vec![]);
    locker.app.roundtrip();
    assert!(fading("out"));
    let next = desk.generation() + 1;
    let (ok, reply) = desk.ctl(&["switch"]);
    assert!(ok, "{reply}");
    watch_from(&desk, next);
    assert!(fading("off"));
    assert_eq!(desk.status()["lock"], "locked");
    locker.unlock();
    locker.app.roundtrip();
    assert_eq!(desk.status()["lock"], "unlocked");
}

/// The other order: the switch is on its way when the lock is asked for, with a fade armed.
#[test]
fn a_fading_lock_asked_for_during_a_switch_comes_back_locked() {
    let (desk, mut app) = start();
    let next = desk.generation() + 1;
    let pid = desk.poise_pid();
    assert!(desk.command("lock_fade on 60000").contains("true"));
    let mut prepared = RawClient::connect(&desk.wayland_socket);
    let manager = prepared.global("ext_session_lock_manager_v1");
    prepared.roundtrip();
    // Poise stands still, so the switch has begun and not ended when the lock comes.
    signal(pid, libc::SIGSTOP);
    std::thread::scope(|s| {
        let switch = s.spawn(|| desk.ctl(&["switch"]));
        let until = Instant::now() + Duration::from_secs(10);
        while desk.status()["switching"] != true {
            assert!(Instant::now() < until, "the switch has not begun");
            std::thread::sleep(Duration::from_millis(5));
        }
        let lock = prepared.call(manager, "lock", vec![]);
        prepared.flush();
        while desk.status()["lock"] != "pending" {
            assert!(Instant::now() < until, "the lock has not arrived");
            std::thread::sleep(Duration::from_millis(5));
        }
        signal(pid, libc::SIGCONT);
        watch_from(&desk, next);
        prepared.expect(lock, "locked");
        app.roundtrip();
        assert_eq!(desk.status()["lock"], "locked");
        let (ok, reply) = switch.join().expect("ctl");
        assert!(ok, "{reply}");
        prepared.call(lock, "unlock_and_destroy", vec![]);
        prepared.roundtrip();
        assert_eq!(desk.status()["lock"], "unlocked");
    });
}

#[test]
fn a_lock_that_nobody_holds_or_wants_is_dropped() {
    let (desk, mut app) = start();
    let pid = desk.poise_pid();
    let mut prepared = RawClient::connect(&desk.wayland_socket);
    let manager = prepared.global("ext_session_lock_manager_v1");
    prepared.roundtrip();
    signal(pid, libc::SIGSTOP);
    prepared.call(manager, "lock", vec![]);
    prepared.flush();
    std::thread::sleep(Duration::from_millis(100));
    drop(prepared);
    let next = desk.generation() + 1;
    signal(pid, libc::SIGKILL);
    desk.wait_for(next);
    app.roundtrip();
    assert_eq!(desk.status()["locked"], false);
    assert!(appears(&desk, &mut app));
}

/// The size that the last `configure` asked for.
fn asked_size(app: &RawClient, role: u32) -> (i32, i32) {
    let last = app.of(role, "configure").last().expect("a configure");
    (last.word(1) as i32, last.word(2) as i32)
}

impl Locker {
    /// Wait until Poise asks for another size than `old`. The client acks and does not draw.
    fn asked_for_other_than(&mut self, old: (i32, i32)) -> (i32, i32) {
        let role = self.role;
        let came = self.app.wait(|c| asked_size(c, role) != old);
        assert!(
            came,
            "no new size after {old:?}; error: {:?}",
            self.app.error
        );
        asked_size(&self.app, role)
    }

    /// Still connected, still holding the lock, and able to draw what Poise wants now.
    fn holds(&mut self, desk: &HostedDesk) {
        self.app.roundtrip();
        assert!(self.app.error.is_none(), "{:?}", self.app.error);
        assert_eq!(desk.status()["lock"], "locked");
        assert_eq!(self.app.count(self.lock, "locked"), 1);
        assert_eq!(self.app.count(self.lock, "finished"), 0);
        let (w, h) = asked_size(&self.app, self.role);
        self.app.draw(self.surface, w, h, 0xffff_0000);
        self.app.roundtrip();
        assert!(self.app.error.is_none(), "{:?}", self.app.error);
    }
}

/// Poise dies between the new size it asks for and the picture in that size: the picture that the
/// host has is of the old size.
#[test]
fn a_locker_that_has_not_drawn_its_new_size_stays() {
    let (desk, mut app) = start();
    let mut locker = Locker::locked(&desk);
    for change in [
        "scale 1.25",
        "scale 1.5",
        "mode 1000x600@60Hz",
        "transform 90",
        "scale 1",
    ] {
        eprintln!("--- {change}");
        let old = asked_size(&locker.app, locker.role);
        assert!(desk.command(&format!("output * {change}")).contains("true"));
        locker.asked_for_other_than(old);
        // The state is saved at most every 16 ms: the next Poise shall know of the change.
        std::thread::sleep(Duration::from_millis(100));
        let next = desk.kill();
        watch_from(&desk, next);
        locker.holds(&desk);
    }
    locker.unlock();
    locker.app.roundtrip();
    app.roundtrip();
    assert_eq!(desk.status()["locked"], false);
    assert!(appears(&desk, &mut app));
}

/// What the locker sent before it heard of the new Poise is in the size of the old one, frame after
/// frame, and its answer to the old configure comes too late.
#[test]
fn frames_that_a_locker_sent_to_the_old_poise_do_not_end_it() {
    let (desk, _app) = start();
    let mut locker = Locker::locked(&desk);
    let old = asked_size(&locker.app, locker.role);
    // Poise stands still: neither this change nor the frames reach it before it dies.
    let pid = desk.poise_pid();
    assert!(desk.command("output * scale 1.25").contains("true"));
    let new = locker.asked_for_other_than(old);
    // The state is saved at most every 16 ms.
    std::thread::sleep(Duration::from_millis(100));
    signal(pid, libc::SIGSTOP);
    let next = desk.generation() + 1;
    signal(pid, libc::SIGKILL);
    for (w, h) in [old, new, old, (400, 300)] {
        locker.app.draw(locker.surface, w, h, 0xffff_0000);
    }
    locker.app.flush();
    watch_from(&desk, next);
    locker.holds(&desk);
}

/// Two screens with a scale each: one lock surface keeps its size, the other has a new one.
#[test]
fn a_locker_on_two_screens_stays() {
    let (desk, _app) = start_with(&["--gles", "--second-output"]);
    let mut app = RawClient::connect(&desk.wayland_socket);
    let manager = app.global("ext_session_lock_manager_v1");
    let outputs: Vec<(u32, u32)> = app.globals["wl_output"].clone();
    assert_eq!(outputs.len(), 2);
    let lock = app.call(manager, "lock", vec![]);
    let screens: Vec<(u32, u32)> = outputs
        .into_iter()
        .map(|(name, version)| {
            let output = app.bind("wl_output", name, version);
            let surface = app.surface();
            let args = vec![A::O(surface), A::O(output)];
            (surface, app.call(lock, "get_lock_surface", args))
        })
        .collect();
    for (surface, role) in &screens {
        app.expect(*role, "configure");
        let (w, h) = asked_size(&app, *role);
        app.draw(*surface, w, h, 0xffff_0000);
    }
    app.expect(lock, "locked");
    for change in [
        "output HEADLESS-1 scale 1.25",
        "output HEADLESS-2 scale 1.5",
        "output HEADLESS-1 scale 2; output HEADLESS-2 scale 1",
    ] {
        let before: Vec<_> = screens.iter().map(|(_, r)| asked_size(&app, *r)).collect();
        assert!(desk.command(change).contains("true"));
        let asked = app.wait(|c| {
            let now = screens.iter().map(|(_, r)| asked_size(c, *r));
            let changed = now.zip(&before).filter(|(now, old)| now != *old).count();
            changed == change.split(';').count()
        });
        assert!(asked, "{change}: no new size; error: {:?}", app.error);
        // The state is saved at most every 16 ms: the next Poise shall know of the change.
        std::thread::sleep(Duration::from_millis(100));
        let next = desk.kill();
        watch_from(&desk, next);
        app.roundtrip();
        assert_eq!(desk.status()["lock"], "locked", "{change}");
        for (surface, role) in &screens {
            let (w, h) = asked_size(&app, *role);
            app.draw(*surface, w, h, 0xffff_0000);
        }
        app.roundtrip();
        assert_eq!(app.count(lock, "finished"), 0, "{change}");
    }
    app.call(lock, "unlock_and_destroy", vec![]);
    app.roundtrip();
    assert_eq!(desk.status()["locked"], false);
}

/// The kill comes at any moment around the change, and the locker draws as fast as it can.
#[test]
fn a_crash_at_any_moment_around_a_change_keeps_the_locker() {
    let (desk, _app) = start();
    let mut locker = Locker::locked(&desk);
    for (round, wait) in [0, 1, 3, 6, 10, 15, 20, 40].into_iter().enumerate() {
        let scale = if round % 2 == 0 { "1.5" } else { "1" };
        let next = desk.generation() + 1;
        let pid = desk.poise_pid();
        assert!(
            desk.command(&format!("output * scale {scale}"))
                .contains("true")
        );
        let kill_at = Instant::now() + Duration::from_millis(wait);
        let mut killed = false;
        while !killed || desk.generation() < next {
            if !killed && Instant::now() >= kill_at {
                signal(pid, libc::SIGKILL);
                killed = true;
            }
            let (w, h) = asked_size(&locker.app, locker.role);
            locker.app.draw(locker.surface, w, h, 0xffff_0000);
            locker.app.pump(Duration::from_millis(1));
            assert!(
                locker.app.error.is_none(),
                "{wait} ms: {:?}",
                locker.app.error
            );
        }
        watch_from(&desk, next);
        locker.holds(&desk);
    }
}

/// Only what came with the replay may have another size: a locker that has answered the new Poise
/// is held to the protocol again.
#[test]
fn a_locker_with_a_wrong_size_is_still_refused_later() {
    let (desk, _app) = start();
    let mut locker = Locker::locked(&desk);
    let next = desk.kill();
    watch_from(&desk, next);
    locker.holds(&desk);
    let old = asked_size(&locker.app, locker.role);
    assert!(desk.command("output * scale 1.25").contains("true"));
    locker.asked_for_other_than(old);
    locker.app.draw(locker.surface, old.0, old.1, 0xffff_0000);
    let refused = locker.app.wait(|c| c.error.is_some());
    assert!(refused, "a wrong size was accepted");
    // Without its client the screen stays locked.
    assert_eq!(desk.status()["locked"], true);
    assert!(!shows_secret(&desk));
}

/// Poise hangs behind the lock and the locker unlocks meanwhile. The word arrives: neither does the
/// screen open before it, nor is the user left before a lock that nobody ends.
#[test]
fn an_unlock_on_its_way_to_a_poise_that_hangs_counts() {
    let args = ["--probation", "0", "--hang-limit", "1"];
    let desk = HostedDesk::start_with(&args, &["--gles"]);
    let mut app = RawClient::connect(&desk.wayland_socket);
    let w = app.window("secret");
    app.draw(w.surface, 1280, 720, SECRET);
    app.roundtrip();
    let mut locker = Locker::locked(&desk);
    signal(desk.poise_pid(), libc::SIGSTOP);
    locker.unlock();
    locker.app.flush();
    desk.wait_for(2);
    locker.app.roundtrip();
    app.roundtrip();
    assert!(locker.app.error.is_none());
    assert_eq!(desk.status()["lock"], "unlocked");
    assert!(appears(&desk, &mut app));
}

/// The same hang without that word: it stays locked, and the locker can still end it.
#[test]
fn a_hang_behind_the_lock_does_not_open_it() {
    let args = ["--probation", "0", "--hang-limit", "1"];
    let desk = HostedDesk::start_with(&args, &["--gles"]);
    let mut app = RawClient::connect(&desk.wayland_socket);
    let w = app.window("secret");
    app.draw(w.surface, 1280, 720, SECRET);
    app.roundtrip();
    let mut locker = Locker::locked(&desk);
    signal(desk.poise_pid(), libc::SIGSTOP);
    watch_from(&desk, 2);
    app.roundtrip();
    locker.app.roundtrip();
    locker.holds(&desk);
    locker.unlock();
    locker.app.roundtrip();
    app.roundtrip();
    assert_eq!(desk.status()["lock"], "unlocked");
    assert!(appears(&desk, &mut app));
}
