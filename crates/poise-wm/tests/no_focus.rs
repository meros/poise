//! Tier 1: `no_focus` opens a window without giving it the focus (sway's `should_focus`).

use poise_math::Rect;
use poise_shell::{Event, OutputInfo, Request, WindowInfo, World, X11Properties};
use poise_wm::{
    LayoutMode, WindowCriteria, WindowId, WmState, parse_for_window_rule, parse_no_focus_rule,
};

struct Desk {
    world: World,
    wm: WmState,
}

impl Desk {
    fn new(no_focus: &[&str]) -> Self {
        let mut desk = Self {
            world: World::new(),
            wm: WmState::new(),
        };
        let output = desk.world.add_output(OutputInfo {
            name: "A".into(),
            make: "Poise".into(),
            model: "Virtual".into(),
            serial: String::new(),
            rect: Rect::new(0.0, 0.0, 1000.0, 500.0),
            usable: Rect::new(0.0, 0.0, 1000.0, 500.0),
            scale: 1.0,
            refresh_mhz: 60_000,
        });
        desk.wm.event(&desk.world, &Event::OutputAdded { output });
        desk.rules(no_focus);
        desk
    }

    fn rules(&mut self, no_focus: &[&str]) {
        let rules: Vec<WindowCriteria> = (no_focus.iter())
            .map(|c| parse_no_focus_rule(&format!("no_focus {c}")).expect("criteria"))
            .collect();
        self.wm.set_no_focus(&rules);
    }

    fn for_window(&mut self, rule: &str) {
        let rule = parse_for_window_rule(&format!("for_window {rule}")).expect("rule");
        self.wm.set_window_rules(vec![rule]);
    }

    fn open_as(&mut self, info: WindowInfo) -> WindowId {
        let window = self.world.open_window(info);
        self.wm.event(&self.world, &Event::WindowOpened { window });
        self.wm.check_invariants().expect("a sound tree");
        window
    }

    fn open(&mut self, app: &str) -> WindowId {
        self.open_as(info(app))
    }

    fn dialog(&mut self, app: &str, parent: WindowId) -> WindowId {
        self.open_as(WindowInfo {
            parent: Some(parent),
            has_parent: true,
            size: (300, 200),
            ..info(app)
        })
    }

    fn ask(&mut self, window: WindowId, request: Request) {
        let request = Event::Request { window, request };
        self.wm.event(&self.world, &request);
    }

    fn run(&mut self, line: &str) {
        let (_, results) = self.wm.run_commands(line);
        assert!(results.iter().all(Result::is_ok), "{line}: {results:?}");
    }

    fn focused(&self) -> Option<WindowId> {
        self.wm.focused_window()
    }

    fn floats(&self, window: WindowId) -> bool {
        self.wm.is_floating(self.wm.window_to_node[&window])
    }
}

fn info(app: &str) -> WindowInfo {
    WindowInfo {
        title: format!("{app}'s title"),
        app_id: app.into(),
        ..WindowInfo::default()
    }
}

#[test]
fn a_window_that_matches_opens_without_the_focus() {
    let mut desk = Desk::new(&["[app_id=\"^quiet$\"]", "[title=\"^other\"]"]);
    let editor = desk.open("editor");
    let quiet = desk.open("quiet");
    assert!(!desk.floats(quiet));
    assert_eq!(desk.focused(), Some(editor), "tiled");
    let dialog = desk.dialog("quiet", editor);
    assert!(desk.floats(dialog));
    assert_eq!(desk.focused(), Some(editor), "floating");
    desk.open("other");
    assert_eq!(desk.focused(), Some(editor), "the second rule");
    let loud = desk.open("loud");
    assert_eq!(desk.focused(), Some(loud), "no rule matches it");
}

/// The window that is under one that opens fullscreen or as a dialog of it has another way in.
#[test]
fn a_dialog_over_something_fullscreen_does_not_get_it_either() {
    let mut desk = Desk::new(&["[app_id=\"^quiet$\"]"]);
    desk.open("other");
    let game = desk.open("game");
    desk.run("fullscreen enable");
    desk.dialog("quiet", game);
    assert_eq!(desk.focused(), Some(game));
    let dialog = desk.dialog("loud", game);
    assert_eq!(desk.focused(), Some(dialog));
}

#[test]
fn the_first_window_of_a_workspace_gets_the_focus() {
    // `workspace_layout`. In sway a tabbed one puts the first window in a container, and then the
    // rule holds for it too, against what its manual says.
    for layout in [LayoutMode::SplitH, LayoutMode::Tabbed] {
        let mut desk = Desk::new(&["[app_id=\"^quiet$\"]"]);
        desk.wm.default_layout = layout;
        let first = desk.open("quiet");
        assert_eq!(desk.focused(), Some(first), "{layout:?}");
        desk.open("quiet");
        assert_eq!(desk.focused(), Some(first), "{layout:?}");
        desk.run("workspace 2");
        let there = desk.open("quiet");
        assert_eq!(desk.focused(), Some(there), "{layout:?}");
    }
    // A floating window counts as one that is there.
    let mut desk = Desk::new(&["[app_id=\"^quiet$\"]"]);
    let floating = desk.open("editor");
    desk.run("floating enable");
    desk.open("quiet");
    assert_eq!(desk.focused(), Some(floating));
}

/// In sway the rule is read when the window maps, after `for_window`, when all about it is known.
#[test]
fn every_criterion_counts_as_the_window_is_once_it_is_placed() {
    let mut desk = Desk::new(&["[class=\"^Steam$\"]"]);
    let editor = desk.open("editor");
    let steam = |class: &str| WindowInfo {
        x11: Some(X11Properties {
            class: class.into(),
        }),
        ..info(class)
    };
    desk.open_as(steam("Steam"));
    assert_eq!(desk.focused(), Some(editor), "class");
    let wayland = desk.open("Steam");
    assert_eq!(desk.focused(), Some(wayland), "an app id is no class");

    desk.rules(&["[floating]"]);
    desk.dialog("dialog", editor);
    assert_eq!(desk.focused(), Some(wayland), "floating by its hints");

    desk.for_window("[app_id=\"^noted$\"] mark --add later");
    desk.rules(&["[con_mark=\"^later$\"]"]);
    desk.open("noted");
    assert_eq!(desk.focused(), Some(wayland), "a mark from for_window");

    desk.rules(&["[app_id=__focused__]"]);
    desk.open("Steam");
    assert_eq!(desk.focused(), Some(wayland), "the same app again");
    let other = desk.open("other");
    assert_eq!(desk.focused(), Some(other));
}

#[test]
fn other_rules_work_beside_it() {
    let mut desk = Desk::new(&["[app_id=\"^quiet$\"]"]);
    let editor = desk.open("editor");
    desk.for_window("[app_id=\".\"] move container to workspace 2");
    desk.open("loud");
    assert_eq!(desk.focused(), Some(editor), "it is elsewhere");
    desk.for_window("[app_id=\".\"] move scratchpad");
    desk.open("loud");
    assert_eq!(desk.focused(), Some(editor), "it is put away");
    // As in sway: the command gives it the focus, not its opening.
    desk.for_window("[app_id=\".\"] focus");
    let quiet = desk.open("quiet");
    assert_eq!(desk.focused(), Some(quiet));
}

#[test]
fn it_can_get_the_focus_later() {
    let mut desk = Desk::new(&["[app_id=\"^quiet$\"]"]);
    let editor = desk.open("editor");
    let quiet = desk.open("quiet");
    desk.run("focus right");
    assert_eq!(desk.focused(), Some(quiet), "a key");
    desk.run("focus left");
    assert_eq!(desk.focused(), Some(editor));
    desk.ask(quiet, Request::Focus);
    assert_eq!(desk.focused(), Some(quiet), "a taskbar");
    let last = desk.world.close_window(quiet).expect("open");
    let last = Box::new(last);
    let closed = Event::WindowClosed {
        window: quiet,
        last,
    };
    desk.wm.event(&desk.world, &closed);
    assert_eq!(desk.focused(), Some(editor));
    let quiet = desk.open("quiet");
    desk.run("[app_id=\"^editor$\"] kill; [app_id=\"^quiet$\"] focus");
    assert_eq!(desk.focused(), Some(quiet));
}

/// What fills the screen has the keyboard, in sway too.
#[test]
fn a_window_that_opens_fullscreen_has_the_focus() {
    let mut desk = Desk::new(&["[app_id=\"^quiet$\"]"]);
    desk.open("editor");
    let quiet = desk.open("quiet");
    let request = Request::Fullscreen {
        output: None,
        before_open: true,
    };
    desk.ask(quiet, request);
    assert_eq!(desk.focused(), Some(quiet));
}

/// Sway reads `no_focus` once, when the window maps. A browser whose page has another title later
/// does not lose the keyboard under your hands.
#[test]
fn a_title_that_comes_after_the_window_takes_nothing_away() {
    let mut desk = Desk::new(&["[title=\"^late$\"]"]);
    desk.open("editor");
    let browser = desk.open("browser");
    let changes = (desk.world).update_window(browser, |w| w.title = "late".into());
    let changed = Event::WindowChanged {
        window: browser,
        changes,
    };
    desk.wm.event(&desk.world, &changed);
    assert_eq!(desk.focused(), Some(browser));
}

/// The app of a window comes back to the next Poise, which has the rule.
#[test]
fn a_live_switch_keeps_the_focus_where_it_was() {
    for on_quiet in [true, false] {
        let mut old = Desk::new(&["[app_id=\"^quiet$\"]"]);
        let editor = old.open("editor");
        let quiet = old.open("quiet");
        if on_quiet {
            old.run("focus right");
        }
        let mut new = Desk::new(&["[app_id=\"^quiet$\"]"]);
        new.wm.restore_session(old.wm.session()).expect("fits");
        for (window, app) in [(editor, "editor"), (quiet, "quiet")] {
            let title = format!("{app}'s title");
            new.wm.return_window(window, title, app.into(), None);
        }
        let want = if on_quiet { quiet } else { editor };
        assert_eq!(new.focused(), Some(want));
        // And the rule counts on.
        new.world.raise_window_ids(100);
        new.open("quiet");
        assert_eq!(new.focused(), Some(want));
    }
}

#[test]
fn the_line_is_read_as_sways() {
    let parse = parse_no_focus_rule;
    assert!(parse("no_focus [app_id=\"a\" title=\"b c\"]").is_ok());
    for bad in [
        "no_focus",
        "no_focus app",
        "no_focus []",
        "no_focus [bogus=1]",
    ] {
        assert!(parse(bad).is_err(), "{bad}");
    }
}
