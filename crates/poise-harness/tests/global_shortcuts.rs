//! Shortcuts of apps that work while another window has the focus (`poise_global_shortcuts_v1`), and
//! what becomes of them when Poise is replaced.

use std::path::{Path, PathBuf};

use poise_config::{PoiseConfig, XwaylandMode};
use poise_harness::HeadlessCompositor;
use poise_harness::hosted::HostedDesk;
use poise_harness::raw_client::{A, RawClient};
use poise_harness::shortcuts::{Wish, allowed_before, ask, heard, keys};
use poise_shell_i3::ShellI3;

const F9: u32 = 67;
const F10: u32 = 68;
const LEFT_CTRL: u32 = 29;

const KEYBOARD: &str = "8:1:Keyboard";
const TALK: Wish<'_> = ("talk", "Push to talk", "F9");
const MUTE: Wish<'_> = ("mute", "Mute", "CTRL+F10");

/// The states of a shortcut's keys.
const ACTIVE: u32 = 0;
const NO_KEYS: u32 = 1;
const TAKEN: u32 = 2;

const HELD: [&str; 1] = ["pressed"];
const ONCE: [&str; 2] = ["pressed", "released"];

fn plug_in(run: &dyn Fn(&str) -> String) {
    let done = run(&format!("poise_test_device add keyboard {KEYBOARD}"));
    assert!(done.contains("true"), "{done}");
}

fn press(run: &dyn Fn(&str) -> String, key: u32, down: bool) {
    let down = u8::from(down);
    let done = run(&format!("poise_test_device_key {KEYBOARD} {key} {down}"));
    assert!(done.contains("true"), "{done}");
}

fn tap(run: &dyn Fn(&str) -> String, key: u32) {
    press(run, key, true);
    press(run, key, false);
}

/// The keys that a window with the focus got, without the modifiers.
fn typed(app: &RawClient, keyboard: u32) -> Vec<(u32, u32)> {
    let keys = app.of(keyboard, "key");
    keys.map(|e| (e.word(2), e.word(3))).collect()
}

/// A session in this process with a config file and a memory.
struct Desk {
    comp: HeadlessCompositor,
    config: PathBuf,
    dir: tempfile::TempDir,
}

impl Desk {
    fn new(config: &str, app: &str, allowed: &[Wish<'_>]) -> Self {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("config");
        std::fs::write(&path, config).expect("write");
        allowed_before(dir.path(), app, allowed);
        let mut config = PoiseConfig::load_file(&path).expect("config");
        config.xwayland = XwaylandMode::Disable;
        let state = Some(dir.path().join("poise"));
        let shell = ShellI3::factory_with_look(None, config, Some(path.clone()), state);
        let comp = HeadlessCompositor::start_with_shell(800, 600, shell);
        let desk = Self {
            comp,
            config: path,
            dir,
        };
        plug_in(&|c| desk.comp.run_command(c));
        desk
    }

    fn client(&self) -> RawClient {
        RawClient::connect(&self.comp.wayland_socket)
    }

    fn press(&self, key: u32, down: bool) {
        press(&|c| self.comp.run_command(c), key, down);
    }

    fn tap(&self, key: u32) {
        tap(&|c| self.comp.run_command(c), key);
    }

    fn reload(&self, config: &str) {
        std::fs::write(&self.config, config).expect("write");
        let done = self.comp.run_command("reload");
        assert!(done.contains("true"), "{done}");
    }
}

#[test]
fn a_shortcut_works_while_another_window_has_the_focus() {
    let desk = Desk::new("", "chat", &[TALK, MUTE]);
    let mut portal = desk.client();
    let mut game = desk.client();
    let seat = game.global("wl_seat");
    let keyboard = game.call(seat, "get_keyboard", vec![]);
    game.window("game");
    game.expect(keyboard, "enter");

    let chat = ask(&mut portal, "chat", &[TALK, MUTE]);
    portal.expect(chat.session, "allowed");
    let [talk, mute] = chat.shortcuts[..] else {
        panic!("two shortcuts");
    };
    assert_eq!(keys(&portal, talk), Some(("F9".into(), ACTIVE)));
    assert_eq!(keys(&portal, mute), Some(("Ctrl+F10".into(), ACTIVE)));

    desk.press(F9, true);
    portal.roundtrip();
    assert_eq!(heard(&portal, talk), HELD);
    desk.press(F9, false);
    portal.roundtrip();
    assert_eq!(heard(&portal, talk), ONCE);

    // Only with its modifier, and Ctrl may come up first.
    desk.tap(F10);
    portal.roundtrip();
    assert!(heard(&portal, mute).is_empty());
    desk.press(LEFT_CTRL, true);
    desk.press(F10, true);
    desk.press(LEFT_CTRL, false);
    desk.press(F10, false);
    portal.roundtrip();
    assert_eq!(heard(&portal, mute), ONCE);

    // The game got what was not the chat's.
    game.roundtrip();
    let keys = typed(&game, keyboard);
    let expected = [(F10, 1), (F10, 0), (LEFT_CTRL, 1), (LEFT_CTRL, 0)];
    assert_eq!(keys, expected);
}

#[test]
fn what_the_user_did_not_allow_is_closed() {
    let desk = Desk::new("", "chat", &[TALK]);
    let mut portal = desk.client();
    let other_keys = ("talk", "Push to talk", "F10");
    let other_words = ("talk", "Open the door", "F9");
    for (app, wish) in [
        ("chat", MUTE),
        ("chat", other_keys),
        ("chat", other_words),
        ("other", TALK),
        ("", TALK),
    ] {
        let session = ask(&mut portal, app, &[wish]);
        portal.expect(session.session, "closed");
        assert_eq!(portal.count(session.session, "allowed"), 0);
        desk.tap(F9);
        portal.roundtrip();
        assert!(heard(&portal, session.shortcuts[0]).is_empty());
    }
}

/// Neither a client's keyboard nor a command opens a microphone.
#[test]
fn only_a_real_keyboard_counts() {
    let desk = Desk::new("", "chat", &[TALK]);
    let mut portal = desk.client();
    let chat = ask(&mut portal, "chat", &[TALK]);
    portal.expect(chat.session, "allowed");
    desk.comp.run_command(&format!("poise_key {F9} 1"));
    desk.comp.run_command(&format!("poise_key {F9} 0"));
    portal.roundtrip();
    assert!(heard(&portal, chat.shortcuts[0]).is_empty());
}

#[test]
fn the_config_comes_first_and_the_app_is_told() {
    let desk = Desk::new("bindsym F9 workspace 2\n", "chat", &[TALK, MUTE]);
    let mut portal = desk.client();
    let chat = ask(&mut portal, "chat", &[TALK, MUTE]);
    portal.expect(chat.session, "allowed");
    let [talk, mute] = chat.shortcuts[..] else {
        panic!("two shortcuts");
    };
    assert_eq!(keys(&portal, talk), Some(("F9".into(), TAKEN)));
    assert_eq!(keys(&portal, mute), Some(("Ctrl+F10".into(), ACTIVE)));
    desk.tap(F9);
    portal.roundtrip();
    assert!(heard(&portal, talk).is_empty());

    desk.reload("bindsym --release Ctrl+F10 workspace 1\n");
    portal.roundtrip();
    assert_eq!(keys(&portal, talk), Some(("F9".into(), ACTIVE)));
    assert_eq!(keys(&portal, mute), Some(("Ctrl+F10".into(), TAKEN)));
    desk.press(F9, true);

    // Taken while it is held.
    desk.reload("bindsym F9 workspace 2\n");
    portal.roundtrip();
    assert_eq!(heard(&portal, talk), ONCE);
    desk.press(F9, false);
    portal.roundtrip();
    assert_eq!(heard(&portal, talk), ONCE);
}

#[test]
fn of_two_apps_the_first_has_the_keys_until_it_goes() {
    let desk = Desk::new("", "chat", &[TALK, ("none", "No keys", "")]);
    let (mut one, mut two) = (desk.client(), desk.client());
    let first = ask(&mut one, "chat", &[TALK]);
    one.expect(first.session, "allowed");
    let second = ask(&mut two, "chat", &[TALK, ("none", "No keys", "")]);
    two.expect(second.session, "allowed");
    assert_eq!(keys(&two, second.shortcuts[0]), Some(("F9".into(), TAKEN)));
    assert_eq!(
        keys(&two, second.shortcuts[1]),
        Some((String::new(), NO_KEYS))
    );

    desk.press(F9, true);
    drop(one);
    assert!(two.wait(|c| keys(c, second.shortcuts[0]) == Some(("F9".into(), ACTIVE))));
    desk.press(F9, false);
    desk.tap(F9);
    two.roundtrip();
    assert_eq!(heard(&two, second.shortcuts[0]), ONCE);
}

#[test]
fn a_lock_lets_go_and_nothing_fires_behind_it() {
    let desk = Desk::new("", "chat", &[TALK]);
    let mut portal = desk.client();
    let chat = ask(&mut portal, "chat", &[TALK]);
    portal.expect(chat.session, "allowed");
    desk.press(F9, true);

    let mut locker = desk.client();
    let lock = lock(&mut locker);
    portal.roundtrip();
    assert_eq!(heard(&portal, chat.shortcuts[0]), ONCE);
    desk.press(F9, false);
    desk.tap(F9);
    // Asked for behind the lock: it waits for the unlock like the others.
    let late = ask(&mut portal, "chat", &[TALK]);
    portal.expect(late.session, "allowed");
    desk.tap(F9);
    portal.roundtrip();
    assert_eq!(heard(&portal, chat.shortcuts[0]), ONCE);

    locker.call(lock, "unlock_and_destroy", vec![]);
    locker.roundtrip();
    desk.tap(F9);
    portal.roundtrip();
    assert_eq!(heard(&portal, chat.shortcuts[0]).len(), 4);
}

/// Lock the session, and wait until it is.
fn lock(app: &mut RawClient) -> u32 {
    let manager = app.global("ext_session_lock_manager_v1");
    let output = app.global("wl_output");
    let surface = app.surface();
    let lock = app.call(manager, "lock", vec![]);
    let args = vec![A::O(surface), A::O(output)];
    let role = app.call(lock, "get_lock_surface", args);
    let size = app.expect(role, "configure");
    let (w, h) = (size.word(1) as i32, size.word(2) as i32);
    app.draw(surface, w, h, 0xffff_0000);
    app.expect(lock, "locked");
    lock
}

#[test]
fn mistakes_of_a_client_are_errors() {
    let desk = Desk::new("", "chat", &[TALK]);
    type Mistake = fn(&mut RawClient, u32);
    let add = |c: &mut RawClient, session| {
        let args = vec![A::S("talk"), A::S(""), A::S("")];
        c.call(session, "add_shortcut", args);
    };
    let mistakes: [(&str, Mistake); 3] = [
        ("twice", |c, session| {
            c.call(session, "bind", vec![]);
            c.call(session, "bind", vec![]);
        }),
        ("late", |c, session| {
            c.call(session, "bind", vec![]);
            let args = vec![A::S("late"), A::S(""), A::S("")];
            c.call(session, "add_shortcut", args);
        }),
        ("same name", |c, session| {
            for _ in 0..2 {
                let args = vec![A::S("same"), A::S(""), A::S("")];
                c.call(session, "add_shortcut", args);
            }
        }),
    ];
    for (what, mistake) in mistakes {
        let mut client = desk.client();
        let manager = client.global("poise_global_shortcuts_manager_v1");
        let session = client.call(manager, "create_session", vec![A::S("chat")]);
        add(&mut client, session);
        mistake(&mut client, session);
        assert!(!client.try_roundtrip(), "{what}");
        assert!(client.error.is_some(), "{what}");
    }
    assert!(desk.dir.path().exists());
}

fn hosted(allowed: &[Wish<'_>]) -> HostedDesk {
    let desk = HostedDesk::start();
    let state: &Path = desk.dir();
    allowed_before(state, "chat", allowed);
    plug_in(&|c| desk.command(c));
    desk
}

/// The app does nothing: its shortcuts work again under the next Poise.
#[test]
fn shortcuts_outlive_a_crash_and_a_live_switch() {
    let desk = hosted(&[TALK, MUTE]);
    let mut portal = RawClient::connect(&desk.wayland_socket);
    let chat = ask(&mut portal, "chat", &[TALK, MUTE]);
    portal.expect(chat.session, "allowed");
    let talk = chat.shortcuts[0];
    tap(&|c| desk.command(c), F9);
    portal.roundtrip();
    assert_eq!(heard(&portal, talk).len(), 2);

    desk.kill_and_wait();
    plug_in(&|c| desk.command(c));
    tap(&|c| desk.command(c), F9);
    portal.roundtrip();
    assert_eq!(heard(&portal, talk).len(), 4);

    let next = desk.generation() + 1;
    let (done, reply) = desk.ctl(&["switch"]);
    assert!(done, "{reply}");
    desk.wait_for(next);
    plug_in(&|c| desk.command(c));
    tap(&|c| desk.command(c), F9);
    portal.roundtrip();
    assert_eq!(heard(&portal, talk).len(), 6);
    assert_eq!(portal.count(chat.session, "closed"), 0);
    assert_eq!(keys(&portal, talk), Some(("F9".into(), ACTIVE)));
}

/// A microphone does not stay open when Poise dies while its key is down.
#[test]
fn a_held_shortcut_is_released_when_poise_dies() {
    let desk = hosted(&[TALK]);
    let mut portal = RawClient::connect(&desk.wayland_socket);
    let chat = ask(&mut portal, "chat", &[TALK]);
    portal.expect(chat.session, "allowed");
    press(&|c| desk.command(c), F9, true);
    portal.roundtrip();
    assert_eq!(heard(&portal, chat.shortcuts[0]), HELD);
    desk.kill_and_wait();
    portal.roundtrip();
    assert_eq!(heard(&portal, chat.shortcuts[0]), ONCE);
}

/// What was refused or given back does not come again under the next Poise.
#[test]
fn a_closed_session_stays_closed() {
    let desk = hosted(&[TALK]);
    let mut portal = RawClient::connect(&desk.wayland_socket);
    let refused = ask(&mut portal, "other", &[TALK]);
    portal.expect(refused.session, "closed");
    let given_back = ask(&mut portal, "chat", &[TALK]);
    portal.expect(given_back.session, "allowed");
    portal.call(given_back.session, "destroy", vec![]);
    portal.roundtrip();

    // Allowed by now, but the app was told no.
    allowed_before(desk.dir(), "other", &[TALK]);
    desk.kill_and_wait();
    plug_in(&|c| desk.command(c));
    tap(&|c| desk.command(c), F9);
    portal.roundtrip();
    assert_eq!(portal.count(refused.session, "closed"), 1);
    for session in [&refused, &given_back] {
        assert!(heard(&portal, session.shortcuts[0]).is_empty());
    }
    portal.call(refused.shortcuts[0], "destroy", vec![]);
    portal.call(refused.session, "destroy", vec![]);
    portal.roundtrip();
}
