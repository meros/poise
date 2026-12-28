//! `bindsym` for mouse buttons: where one works, whose window it is about, and what still works
//! beside it.

use super::*;

const MIDDLE: u32 = 0x112;
const NONE: Modifiers = Modifiers::NONE;
/// In the left and in the right one of [`two`]'s tiles.
const LEFT_TILE: Point = Point::new(300.0, 300.0);
const RIGHT_TILE: Point = Point::new(900.0, 300.0);

fn two() -> Rig {
    let mut rig = Rig::new();
    rig.open();
    rig.open();
    rig.rest();
    rig
}

fn bound(mut rig: Rig, lines: &str) -> Rig {
    let parsed = PoiseConfig::from_sway_config(lines);
    assert!(
        parsed.parse_warnings.is_empty(),
        "{:?}",
        parsed.parse_warnings
    );
    rig.shell
        .file
        .mouse_bindings
        .clone_from(&parsed.mouse_bindings);
    rig.shell.config.mouse_bindings = parsed.mouse_bindings;
    rig
}

fn windows(rig: &Rig) -> usize {
    rig.eng.world.windows().count()
}

fn workspace(rig: &Rig) -> String {
    let id = rig.shell.wm.active_workspace_id().expect("a workspace");
    rig.shell.wm.workspaces[&id].name.clone()
}

/// How many windows are on workspace 1.
fn on_first(rig: &Rig) -> usize {
    let wm = &rig.shell.wm;
    let on = |w: &WindowId| {
        wm.window_workspace(*w)
            .is_some_and(|ws| wm.workspaces[&ws].name == "1")
    };
    wm.window_to_node.keys().filter(|w| on(w)).count()
}

fn click(rig: &mut Rig, button: u32, at: Point) {
    rig.point(at);
    rig.button(button, true, NONE);
    rig.button(button, false, NONE);
}

fn wheel(rig: &mut Rig, at: Point, vertical: f64, modifiers: Modifiers) -> bool {
    rig.send(&Event::PointerAxis {
        axis: poise_shell::Axis {
            vertical,
            ..poise_shell::Axis::default()
        },
        at,
        hit: None,
        modifiers,
        time_ms: 0,
    })
}

/// The window under the pointer closes, and the focus stays where it was.
#[test]
fn a_command_is_about_the_window_under_the_pointer() {
    let mut rig = bound(two(), "bindsym --whole-window button2 kill");
    let focused = rig.shell.wm.focused_window();
    rig.point(LEFT_TILE);
    let under = rig.shell.wm.focused_window();
    rig.command("focus right");
    rig.rest();
    assert_ne!(rig.shell.wm.focused_window(), under);
    rig.button(MIDDLE, true, NONE);
    rig.button(MIDDLE, false, NONE);
    assert_eq!(windows(&rig), 1);
    assert_eq!(rig.shell.wm.focused_window(), focused);
    assert_ne!(under, focused, "the test closes the other one");
}

/// Without a flag it is for title bars, so a click in the window is the app's.
#[test]
fn without_a_flag_only_a_title_bar_counts() {
    let mut rig = bound(two(), "bindsym button2 kill");
    click(&mut rig, MIDDLE, LEFT_TILE);
    assert_eq!(windows(&rig), 2);
    rig.command("layout tabbed");
    rig.rest();
    let bar = rig.shell.wm.visible_tab_bars()[0].tabs[0].rect.center();
    assert!(rig.shell.look.part_at(&rig.eng.scene, bar).is_some());
    click(&mut rig, RIGHT, bar);
    assert_eq!(windows(&rig), 2, "this is another button");
    click(&mut rig, MIDDLE, bar);
    assert_eq!(windows(&rig), 1);
}

#[test]
fn an_empty_workspace_counts_only_for_the_whole_window() {
    for (flags, runs) in [
        ("--whole-window", true),
        ("--border", false),
        ("--whole-window --exclude-titlebar", false),
    ] {
        let mut rig = bound(Rig::new(), &format!("bindsym {flags} button2 workspace 3"));
        click(&mut rig, MIDDLE, LEFT_TILE);
        assert_eq!(workspace(&rig) == "3", runs, "{flags}");
    }
}

/// The app sees nothing of a press that waits for its release, and nothing runs when the button
/// comes up with other keys down.
#[test]
fn a_release_binding_runs_when_the_button_comes_up() {
    let mut rig = bound(
        two(),
        "bindsym --whole-window --release button2 workspace 3",
    );
    rig.point(LEFT_TILE);
    rig.button(MIDDLE, true, NONE);
    assert!(rig.down[&MIDDLE], "the shell has it");
    assert_eq!(workspace(&rig), "1");
    rig.button(MIDDLE, false, SUPER);
    assert_eq!(workspace(&rig), "1");
    click(&mut rig, MIDDLE, LEFT_TILE);
    assert_eq!(workspace(&rig), "3");
}

#[test]
fn nothing_runs_while_another_button_is_down() {
    let mut rig = bound(two(), "bindsym --whole-window button2 workspace 3");
    rig.point(LEFT_TILE);
    rig.button(LEFT, true, NONE);
    rig.button(MIDDLE, true, NONE);
    rig.button(MIDDLE, false, NONE);
    assert_eq!(workspace(&rig), "1");
    rig.button(LEFT, false, NONE);
    click(&mut rig, MIDDLE, LEFT_TILE);
    assert_eq!(workspace(&rig), "3");
}

/// The release of a button that went down before the lock never comes.
#[test]
fn a_lock_forgets_the_buttons() {
    let mut rig = bound(two(), "bindsym --whole-window button2 workspace 3");
    rig.point(LEFT_TILE);
    rig.button(LEFT, true, NONE);
    rig.lock(true);
    rig.lock(false);
    click(&mut rig, MIDDLE, LEFT_TILE);
    assert_eq!(workspace(&rig), "3");
}

/// One command for each click of the wheel, however many events a click is, and the wheel without
/// the keys is the app's.
#[test]
fn the_wheel_runs_once_for_a_click() {
    let mut rig = bound(
        two(),
        "bindsym --whole-window Mod4+button4 resize shrink width 10 px\n\
         bindsym --whole-window Mod4+button5 move container to workspace 3",
    );
    assert!(!wheel(&mut rig, LEFT_TILE, 15.0, NONE));
    assert!(wheel(&mut rig, LEFT_TILE, -5.0, SUPER), "not the app's");
    for _ in 0..2 {
        assert!(wheel(&mut rig, LEFT_TILE, 5.0, SUPER));
    }
    assert_eq!(on_first(&rig), 2, "two thirds of a click");
    wheel(&mut rig, LEFT_TILE, 5.0, SUPER);
    assert_eq!(on_first(&rig), 1);
    assert!(
        !wheel(&mut rig, RIGHT_TILE, 0.0, SUPER),
        "the end of a scroll is the app's"
    );
}

/// `floating_modifier` keeps the buttons that nothing is bound to.
#[test]
fn a_drag_works_beside_a_binding() {
    let mut rig = bound(two(), "bindsym --whole-window Mod4+button2 kill");
    rig.point(LEFT_TILE);
    rig.button(LEFT, true, SUPER);
    rig.point(Point::new(400.0, 400.0));
    assert!(matches!(rig.shell.owner, Owner::Carry(_)));
    rig.button(LEFT, false, SUPER);
    assert_eq!(windows(&rig), 2);
}

/// In its mode only.
#[test]
fn a_mode_has_mouse_bindings_of_its_own() {
    let mut rig = bound(
        two(),
        "mode \"m\" {\n  bindsym --whole-window button2 workspace 3\n}\n",
    );
    click(&mut rig, MIDDLE, LEFT_TILE);
    assert_eq!(workspace(&rig), "1");
    rig.shell.wm.active_binding_mode = "m".into();
    click(&mut rig, MIDDLE, LEFT_TILE);
    assert_eq!(workspace(&rig), "3");
}
