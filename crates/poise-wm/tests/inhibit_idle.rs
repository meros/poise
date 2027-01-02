//! Tier 1: which windows keep the screen awake by rule (`inhibit_idle`), as in sway.

use poise_math::Rect;
use poise_types::InhibitIdle;
use poise_wm::{IdleFacts, WindowId, WmState, parse_for_window_rule, parse_sway_commands};

fn desk() -> WmState {
    let mut wm = WmState::new();
    for (i, name) in ["A", "B"].into_iter().enumerate() {
        wm.add_output(name, Rect::new(1000.0 * i as f32, 0.0, 1000.0, 500.0), 1.0);
    }
    wm
}

fn run(wm: &mut WmState, line: &str) {
    let (_, results) = wm.run_commands(line);
    assert!(results.iter().all(Result::is_ok), "{line}: {results:?}");
}

fn mode(wm: &WmState, window: WindowId) -> Option<InhibitIdle> {
    wm.inhibit_idle_of(window)
}

/// The modes that need no screen of their own are in `idle_inhibit.rs` of the harness too.
#[test]
fn a_window_in_something_fullscreen_counts_as_fullscreen() {
    let mut wm = desk();
    let (a, _) = wm.open_window("a", "a");
    run(&mut wm, "splitv");
    let (b, _) = wm.open_window("b", "b");
    run(&mut wm, "[title=.] inhibit_idle fullscreen");
    assert!(!wm.keeps_awake(a) && !wm.keeps_awake(b));
    run(&mut wm, "focus parent; fullscreen enable");
    assert!(wm.keeps_awake(a) && wm.keeps_awake(b));
    // Behind a tab of what is fullscreen nobody sees it.
    run(&mut wm, "focus child; layout tabbed; [title=b] focus");
    assert!(!wm.keeps_awake(a) && wm.keeps_awake(b));
}

#[test]
fn visible_is_on_any_screen() {
    let mut wm = desk();
    let (a, _) = wm.open_window("a", "a");
    run(&mut wm, "inhibit_idle visible; focus output B");
    assert!(wm.keeps_awake(a));
    run(&mut wm, "output A power off");
    assert!(!wm.keeps_awake(a), "a screen that is off shows nothing");
    run(&mut wm, "output A power on; output B power off");
    assert!(wm.keeps_awake(a));
}

/// A rule runs once, and a command changes what it set. `none` takes it away.
#[test]
fn a_rule_sets_it_and_a_command_changes_it() {
    let mut wm = desk();
    let rule = "for_window [app_id=\"game\"] inhibit_idle focus";
    wm.set_window_rules(vec![parse_for_window_rule(rule).expect("rule")]);
    let (game, _) = wm.open_window("one", "game");
    let (other, _) = wm.open_window("two", "other");
    assert_eq!(mode(&wm, game), Some(InhibitIdle::Focus));
    assert_eq!(mode(&wm, other), None);
    assert!(!wm.keeps_awake(game));
    run(&mut wm, "[app_id=game] inhibit_idle open");
    assert!(wm.keeps_awake(game));
    wm.update_window_metadata(game, Some("three".into()), None);
    assert_eq!(mode(&wm, game), Some(InhibitIdle::Open));
    run(&mut wm, "[app_id=game] inhibit_idle none");
    assert_eq!(mode(&wm, game), None);
    // Taking it away twice is no error, as in sway.
    run(&mut wm, "[app_id=game] inhibit_idle none");
}

/// An undo is about where windows are.
#[test]
fn undo_leaves_it() {
    let mut wm = desk();
    let (a, _) = wm.open_window("a", "a");
    let float = parse_sway_commands("floating enable").expect("valid");
    wm.apply_transaction("float", float);
    run(&mut wm, "inhibit_idle open");
    wm.undo().expect("something to undo");
    assert_eq!(mode(&wm, a), Some(InhibitIdle::Open));
}

#[test]
fn what_is_no_window_or_no_mode_is_an_error() {
    let mut wm = desk();
    let fails = |wm: &mut WmState, line: &str| {
        let (_, results) = wm.run_commands(line);
        results
            .last()
            .expect("a result")
            .clone()
            .expect_err(line)
            .to_string()
    };
    assert!(fails(&mut wm, "inhibit_idle open").contains("Only views"));
    wm.open_window("a", "a");
    wm.open_window("b", "b");
    run(&mut wm, "splitv");
    wm.open_window("c", "c");
    run(&mut wm, "focus parent");
    assert!(fails(&mut wm, "inhibit_idle open").contains("Only views"));
    for line in ["inhibit_idle", "inhibit_idle on", "inhibit_idle open now"] {
        let error = fails(&mut wm, line);
        assert!(
            error.contains("focus|fullscreen|open|none|visible"),
            "{line}: {error}"
        );
    }
}

#[test]
fn a_locked_session_is_told_to_keep_nothing_awake() {
    let mut wm = desk();
    let (a, _) = wm.open_window("a", "a");
    run(&mut wm, "inhibit_idle open");
    assert!(wm.inhibits_idle(a));
    wm.idle_facts = IdleFacts {
        locked: true,
        apps: [a].into(),
    };
    assert!(!wm.inhibits_idle(a));
}

#[test]
fn the_next_poise_has_it() {
    let mut old = desk();
    let (a, _) = old.open_window("a", "a");
    let (b, _) = old.open_window("b", "b");
    run(&mut old, "[title=a] inhibit_idle open");
    let session = serde_json::to_string(&old.session()).expect("json");
    assert_eq!(
        session.matches("inhibit_idle").count(),
        1,
        "only where it is"
    );
    let mut new = desk();
    new.restore_session(serde_json::from_str(&session).expect("read"))
        .expect("fits");
    new.return_window(a, "a".into(), "a".into(), None);
    new.return_window(b, "b".into(), "b".into(), None);
    assert_eq!(mode(&new, a), Some(InhibitIdle::Open));
    assert_eq!(mode(&new, b), None);
}
