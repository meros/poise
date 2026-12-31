//! Tier 1: the windows in the order they were used (`poise_window_switcher`).

use poise_math::Rect;
use poise_wm::recent::USED_AFTER_MS;
use poise_wm::{WindowId, WindowRow, WmCommand, WmState, parse_sway_commands};
use proptest::prelude::*;

struct Desk {
    wm: WmState,
    now: u64,
}

impl Desk {
    fn new() -> Self {
        let mut wm = WmState::new();
        for i in 0..2 {
            let rect = Rect::new(1000.0 * i as f32, 0.0, 1000.0, 500.0);
            wm.add_output(format!("O{i}"), rect, 1.0);
        }
        Self { wm, now: 0 }
    }

    /// Time goes by, and the shell says what has the focus after every event.
    fn wait(&mut self, ms: u64) {
        self.now += ms;
        self.see();
    }

    fn see(&mut self) {
        self.wm.see_focus(self.now);
        self.wm.check_invariants().unwrap();
    }

    fn run(&mut self, line: &str) {
        let _ = self.wm.run_commands(line);
        self.see();
    }

    fn open(&mut self, name: &str) -> WindowId {
        let (window, _) = self.wm.open_window(name, name);
        self.see();
        window
    }

    /// Three windows, each used for long. The last one has the focus.
    fn three() -> (Self, [WindowId; 3]) {
        let mut desk = Self::new();
        let windows = ["a", "b", "c"].map(|name| {
            let window = desk.open(name);
            desk.wait(USED_AFTER_MS);
            window
        });
        (desk, windows)
    }

    fn focus(&mut self, window: WindowId) {
        self.wm.apply(WmCommand::FocusWindow(window));
        self.see();
    }

    /// Those one can go back to.
    fn back(&self) -> Vec<WindowId> {
        let here = self.wm.window_in_use();
        let used = self.wm.windows_used_last();
        used.filter(|w| Some(*w) != here).collect()
    }

    /// What a tap of the switcher does.
    fn tap(&mut self) {
        self.wm.focus_is_used(self.now);
        let Some(to) = self.back().first().copied() else {
            return;
        };
        let node = self.wm.window_to_node[&to];
        self.wm.apply(WmCommand::Focus.on_container(node));
        assert_eq!(self.wm.window_in_use(), Some(to));
        self.wm.focus_is_used(self.now);
        self.see();
    }
}

#[test]
fn the_window_used_before_comes_first() {
    let (mut desk, [a, b, c]) = Desk::three();
    assert_eq!(desk.back(), [b, a]);
    desk.focus(a);
    desk.wait(USED_AFTER_MS);
    assert_eq!(desk.back(), [c, b]);
}

#[test]
fn passing_over_a_window_is_no_use_of_it() {
    let (mut desk, [a, b, c]) = Desk::three();
    desk.focus(b);
    desk.wait(USED_AFTER_MS - 1);
    desk.focus(a);
    assert_eq!(desk.back(), [c, b], "as before, with c left last");
    // A key press or a click in it is.
    desk.focus(b);
    desk.wm.focus_is_used(desk.now);
    desk.focus(c);
    assert_eq!(desk.back(), [b, a]);
}

#[test]
fn what_opens_without_the_focus_or_gets_it_from_a_closed_one_is_not_used() {
    let (mut desk, [a, b, c]) = Desk::three();
    desk.focus(a);
    desk.wait(USED_AFTER_MS);
    let d = desk.open("d");
    // Its neighbour has the focus for a moment.
    desk.wm.close_window(d);
    desk.see();
    desk.focus(a);
    assert_eq!(desk.back(), [c, b]);
}

#[test]
fn a_window_put_away_is_left_out_until_it_is_brought_out() {
    let (mut desk, [a, b, c]) = Desk::three();
    desk.run("move scratchpad");
    assert_eq!(desk.wm.window_in_use(), Some(b));
    assert_eq!(desk.back(), [a], "c was used last, and is put away");
    // Out, it is a window like any other.
    desk.run("scratchpad show");
    assert_eq!(desk.wm.window_in_use(), Some(c));
    desk.tap();
    assert_eq!(desk.wm.window_in_use(), Some(b));
    desk.tap();
    assert_eq!(desk.wm.window_in_use(), Some(c));
    // Put away again while it is the last used.
    desk.wm.focus_is_used(desk.now);
    desk.run("scratchpad show");
    assert!(!desk.back().contains(&c));
    desk.tap();
    assert!(desk.wm.window_in_use().is_some_and(|w| w != c));
}

#[test]
fn it_goes_behind_tabs_below_fullscreen_and_to_other_workspaces_and_screens() {
    for setup in [
        "layout tabbed",
        "fullscreen enable",
        "fullscreen enable global",
        "move container to workspace 7; workspace 7",
        "move container to output right; focus output right",
        "floating enable; fullscreen enable",
    ] {
        let (mut desk, [_, b, c]) = Desk::three();
        desk.run(setup);
        assert_eq!(desk.wm.window_in_use(), Some(c), "{setup}");
        desk.tap();
        assert_eq!(desk.wm.window_in_use(), Some(b), "{setup}");
        assert!(desk.wm.is_window_visible(b), "{setup}");
        desk.tap();
        assert_eq!(desk.wm.window_in_use(), Some(c), "{setup}");
    }
}

#[test]
fn a_focused_container_stands_for_its_last_window() {
    let (mut desk, [_, b, c]) = Desk::three();
    desk.run("splitv; focus parent");
    assert_eq!(desk.wm.focused_window(), None);
    assert_eq!(desk.wm.window_in_use(), Some(c));
    desk.tap();
    assert_eq!(desk.wm.window_in_use(), Some(b));
}

#[test]
fn a_live_switch_keeps_the_order() {
    let (mut desk, [a, b, c]) = Desk::three();
    desk.focus(a);
    let text = serde_json::to_string(&desk.wm.session()).unwrap();
    let mut new = Desk::new();
    new.wm
        .restore_session(serde_json::from_str(&text).unwrap())
        .unwrap();
    new.see();
    assert_eq!(new.back(), [c, b]);
    // Its clock starts anew, and `a` counts all the same.
    new.focus(b);
    assert_eq!(new.back(), [a, c]);

    // An older Poise does not say.
    let mut old: serde_json::Value = serde_json::from_str(&text).unwrap();
    old.as_object_mut().unwrap().remove("recent_windows");
    let mut new = Desk::new();
    new.wm
        .restore_session(serde_json::from_value(old).unwrap())
        .unwrap();
    new.see();
    assert_eq!(new.back(), []);
}

const COMMANDS: [&str; 18] = [
    "focus left",
    "focus right",
    "focus parent",
    "workspace 1",
    "workspace 2",
    "focus output right",
    "move container to workspace 2",
    "move container to output left",
    "move left",
    "layout tabbed",
    "layout stacking",
    "poise_engine scrolling",
    "fullscreen toggle",
    "fullscreen toggle global",
    "floating toggle",
    "move scratchpad",
    "scratchpad show",
    "poise_undo",
];

#[derive(Debug, Clone)]
enum Step {
    Open,
    Close(usize),
    /// The pointer goes over it, or the user clicks in it.
    Focus(usize, bool),
    Command(usize),
    Wait(u64),
    Tap,
    LiveSwitch,
}

fn steps() -> impl Strategy<Value = Vec<Step>> {
    let one = prop_oneof![
        3 => Just(Step::Open),
        1 => (0usize..8).prop_map(Step::Close),
        3 => (0usize..8, any::<bool>()).prop_map(|(w, used)| Step::Focus(w, used)),
        5 => (0..COMMANDS.len()).prop_map(Step::Command),
        3 => (0u64..1500).prop_map(Step::Wait),
        2 => Just(Step::Tap),
        1 => Just(Step::LiveSwitch),
    ];
    prop::collection::vec(one, 1..50)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// Whatever happens, no window is there twice and none that is gone or put away; a second tap
    /// goes back to where the first one started; and passing over windows changes nothing.
    #[test]
    fn the_order_is_sound_and_two_taps_return(steps in steps()) {
        let mut desk = Desk::new();
        for step in steps {
            let windows: Vec<WindowId> = desk.wm.window_to_node.keys().copied().collect();
            let pick = |at: usize| windows.get(at % windows.len().max(1)).copied();
            match step {
                Step::Open if windows.len() < 8 => _ = desk.open("w"),
                Step::Open => {}
                Step::Close(at) => {
                    if let Some(window) = pick(at) {
                        desk.wm.close_window(window);
                        desk.see();
                    }
                }
                Step::Focus(at, used) => {
                    if let Some(window) = pick(at) {
                        desk.focus(window);
                        if used {
                            desk.wm.focus_is_used(desk.now);
                        }
                    }
                }
                Step::Command(at) => desk.run(COMMANDS[at]),
                Step::Wait(ms) => desk.wait(ms),
                Step::Tap => desk.tap(),
                Step::LiveSwitch => {
                    let mut new = Desk::new();
                    new.wm.restore_session(desk.wm.session()).unwrap();
                    new.now = desk.now;
                    new.see();
                    desk = new;
                }
            }
            desk.wm.check_invariants().unwrap();
            let used: Vec<_> = desk.wm.windows_used_last().collect();
            for window in &used {
                prop_assert!(desk.wm.is_window_at_hand(*window));
            }

            // Over every window at once, and back.
            let start = desk.wm.window_in_use();
            let mut over = Desk { wm: desk.wm.clone(), now: desk.now };
            over.wm.focus_is_used(over.now);
            let before: Vec<_> = over.wm.windows_used_last().collect();
            for window in over.wm.window_to_node.keys().copied().collect::<Vec<_>>() {
                over.focus(window);
                over.wait(50);
            }
            if let Some(start) = start {
                over.focus(start);
            }
            if over.wm.window_in_use() == start {
                prop_assert_eq!(over.wm.windows_used_last().collect::<Vec<_>>(), before);
            }

            let mut taps = Desk { wm: desk.wm.clone(), now: desk.now };
            taps.tap();
            taps.tap();
            if start.is_some() {
                prop_assert_eq!(taps.wm.window_in_use(), start);
            }
        }
    }
}

#[test]
fn the_command_takes_its_words_in_any_order() {
    let parse = |line: &str| parse_sway_commands(line);
    let step = |back, workspace, stay| WmCommand::StepWindowSwitcher {
        back,
        row: WindowRow { workspace, stay },
    };
    for (words, want) in [
        ("next", step(false, false, false)),
        ("prev", step(true, false, false)),
        ("next workspace", step(false, true, false)),
        ("prev stay", step(true, false, true)),
        ("next stay workspace", step(false, true, true)),
        ("next workspace stay", step(false, true, true)),
    ] {
        assert_eq!(
            parse(&format!("poise_window_switcher {words}")),
            Ok(vec![want])
        );
    }
    for wrong in ["", "stay", "next all", "workspace next"] {
        assert!(parse(&format!("poise_window_switcher {wrong}")).is_err());
    }
}
