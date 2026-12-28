//! Undo brings back the layout, and only that: the screens are those that are there now, and the
//! settings those that are set now.

use poise_math::{Point, Rect};
use poise_wm::{
    FloatReason, LayoutMode, NodeId, OutputId, WindowId, WmState, WorkspaceAssignment, WorkspaceId,
    parse_sway_commands,
};
use proptest::prelude::*;

const LAPTOP: Rect = Rect::new(0.0, 0.0, 1000.0, 800.0);
const DESK: Rect = Rect::new(1000.0, 0.0, 1600.0, 900.0);

fn run(wm: &mut WmState, text: &str) {
    wm.apply_transaction(text, parse_sway_commands(text).expect("valid command"));
}

/// Workspace 1 with `a` and `b` on eDP-1, workspace 2 with `c` on DP-1, the focus on `b`.
fn two_screens() -> (WmState, OutputId, OutputId) {
    let mut wm = WmState::new();
    let (edp, _) = wm.add_output("eDP-1", LAPTOP, 1.0);
    let (dp, _) = wm.add_output("DP-1", DESK, 1.0);
    run(&mut wm, "focus output DP-1");
    wm.open_window("c", "c");
    run(&mut wm, "focus output eDP-1");
    wm.open_window("a", "a");
    wm.open_window("b", "b");
    wm.history.clear();
    (wm, edp, dp)
}

/// Every workspace on its screen, with its windows and where they are.
fn picture(wm: &WmState) -> Vec<String> {
    let mut lines = Vec::new();
    for ws in wm.workspaces.values() {
        let output = ws.output.and_then(|o| wm.outputs.get(&o));
        let on = output.map_or("nowhere", |o| &o.name);
        let shown = output.is_some_and(|o| o.active_workspace == ws.id);
        // An empty one out of sight waits for the next change to go.
        if shown || wm.window_count_on(ws.id) > 0 {
            let engine = ws.layout_engine;
            lines.push(format!("{} on {on}, shown {shown}, {engine:?}", ws.name));
        }
    }
    for (window, node) in &wm.window_to_node {
        let c = &wm.containers[node];
        let ws = &wm.workspaces[&c.workspace].name;
        let title = wm.window_title(*window).unwrap_or_default();
        if wm.is_scratchpad_hidden(*node) {
            lines.push(format!("{title} put away"));
        } else {
            let (floats, sticky) = (wm.is_floating(*node), wm.is_sticky(*node));
            let full = c.fullscreen;
            lines.push(format!(
                "{title} on {ws} at {:?}, {floats} {sticky} {full:?}",
                c.rect
            ));
        }
    }
    lines.sort();
    lines.push(format!("focus {:?}", wm.focused_window()));
    lines
}

fn names(wm: &WmState) -> Vec<&str> {
    wm.outputs.values().map(|o| o.name.as_str()).collect()
}

#[test]
fn a_screen_that_went_away_does_not_come_back() {
    let (mut wm, _, dp) = two_screens();
    let before = picture(&wm);
    run(&mut wm, "move left");
    wm.remove_output(dp);
    wm.undo().expect("a step");
    wm.check_invariants().expect("a sound tree");
    assert_eq!(names(&wm), ["eDP-1"]);
    let two = wm.find_workspace_by_name("2").expect("its workspace");
    assert_eq!(wm.workspaces[&two].output, wm.find_output_by_name("eDP-1"));

    wm.add_output("DP-1", DESK, 1.0);
    assert_eq!(
        picture(&wm),
        before,
        "the screen is back, and all is as it was"
    );
}

#[test]
fn a_screen_that_came_stays() {
    let mut wm = WmState::new();
    wm.add_output("eDP-1", LAPTOP, 1.0);
    wm.open_window("a", "a");
    wm.open_window("b", "b");
    run(&mut wm, "move left");
    let (dp, _) = wm.add_output("DP-1", DESK, 1.0);
    run(&mut wm, "focus output DP-1");
    wm.open_window("c", "c");
    let c = wm.focused_window().expect("c");
    wm.undo().expect("the focus");
    wm.undo().expect("the move");
    wm.check_invariants().expect("a sound tree");
    assert_eq!(names(&wm), ["eDP-1", "DP-1"]);
    let ws = wm.window_workspace(c).expect("c is open");
    assert_eq!(
        wm.workspaces[&ws].output,
        Some(dp),
        "c stays where it opened"
    );
    assert_eq!(wm.outputs[&dp].active_workspace, ws, "and in sight");
}

#[test]
fn a_new_size_of_a_screen_stays() {
    let (mut wm, edp, _) = two_screens();
    run(&mut wm, "move left");
    let small = Rect::new(0.0, 0.0, 500.0, 400.0);
    wm.configure_output(edp, small, 2.0, 144_000);
    wm.set_output_usable_area(edp, Rect::new(0.0, 30.0, 500.0, 370.0));
    let screen = wm.outputs[&edp].clone();
    wm.undo().expect("a step");
    assert_eq!(wm.outputs[&edp], screen);
    let windows = wm.window_to_node.keys().filter_map(|w| wm.window_rect(*w));
    let widths = windows.filter(|r| r.x < 500.0).map(|r| r.w);
    assert!((widths.sum::<f32>() - 500.0).abs() < 0.5, "sizes follow it");
}

#[test]
fn a_monitor_that_came_back_on_another_port_is_the_same_one() {
    let (mut wm, ..) = two_screens();
    plug(&mut wm, "HDMI");
    run(&mut wm, "focus output HDMI");
    wm.open_window("d", "d");
    run(&mut wm, "focus output eDP-1");
    run(&mut wm, "move left");
    happen(&mut wm, "redock", 0);
    wm.undo().expect("a step");
    let hdmi = wm.find_output_by_name("HDMI-2").expect("on its new port");
    let d = wm.window_to_node.keys().next_back().expect("d");
    assert_eq!(
        wm.window_workspace(*d),
        Some(wm.outputs[&hdmi].active_workspace)
    );
}

#[test]
fn settings_stay_as_they_are_now() {
    let (mut wm, ..) = two_screens();
    wm.set_gaps(10.0, 0.0);
    run(&mut wm, "move left");
    let moved = picture(&wm);
    // A reload of a config with other gaps, and a key that starts a mode.
    wm.set_gaps(24.0, 6.0);
    wm.side_gaps.top = Some(40.0);
    wm.default_layout = LayoutMode::Tabbed;
    wm.active_binding_mode = "resize".into();
    let glass = std::collections::BTreeMap::from([("bar".to_string(), Default::default())]);
    wm.layer_effects = glass.clone();
    for redo in [false, true] {
        let step = if redo { wm.redo() } else { wm.undo() };
        step.expect("a step");
        assert_eq!((wm.inner_gap, wm.outer_gap), (24.0, 6.0));
        assert_eq!(wm.side_gaps.top, Some(40.0));
        assert_eq!(wm.default_layout, LayoutMode::Tabbed);
        assert_eq!(wm.active_binding_mode, "resize");
        assert_eq!(wm.layer_effects, glass);
        // The windows stand where these gaps put them.
        let now = picture(&wm);
        wm.relayout_all();
        assert_eq!(picture(&wm), now);
    }
    assert_ne!(picture(&wm), moved, "with the new gaps");
}

#[test]
fn what_an_app_says_of_itself_stays() {
    let (mut wm, ..) = two_screens();
    let b = wm.focused_window().expect("b");
    run(&mut wm, "move left");
    wm.update_window_metadata(b, Some("page two".into()), None);
    wm.undo().expect("a step");
    assert_eq!(wm.window_title(b), Some("page two"));
}

#[test]
fn a_window_that_opened_since_stays_on_its_workspace() {
    let (mut wm, ..) = two_screens();
    run(&mut wm, "move left");
    run(&mut wm, "workspace 7");
    let (d, _) = wm.open_window("d", "d");
    let (e, _) = wm.open_window("e", "e");
    wm.run_commands("move scratchpad");
    for _ in 0..2 {
        wm.undo().expect("a step");
        wm.check_invariants().expect("a sound tree");
    }
    let seven = wm.find_workspace_by_name("7").expect("still there");
    assert_eq!(wm.window_workspace(d), Some(seven));
    let e = wm.window_to_node[&e];
    assert!(wm.is_scratchpad_hidden(e), "it was put away, and stays so");
}

#[test]
fn a_command_that_only_changes_a_setting_is_no_step() {
    let (mut wm, ..) = two_screens();
    for text in [
        "gaps inner all set 20",
        "gaps inner current set 30",
        "gaps outer all plus 5",
    ] {
        run(&mut wm, text);
        assert_eq!(wm.history.undo_depth(), 0, "{text}");
    }
    run(&mut wm, "gaps inner current set 8, move left");
    let area = |wm: &WmState| wm.effective_workspace_gaps(wm.active_workspace_id().unwrap());
    let gaps = area(&wm);
    wm.undo().expect("the move");
    assert_eq!(area(&wm), gaps);
}

/// The desktop goes on where it was when the pointer let go of an edge.
#[test]
fn undo_gives_back_an_edge_that_the_pointer_holds() {
    let (mut wm, ..) = two_screens();
    run(&mut wm, "move left");
    let moved = picture(&wm);
    wm.hover_seams(Point::new(500.0, 400.0));
    assert!(wm.hold_seams(), "an edge is there");
    wm.move_seams(Point::new(620.0, 400.0));
    assert_ne!(picture(&wm), moved);
    wm.undo().expect("the move");
    wm.drop_seams();
    wm.redo().expect("the drop made no step of its own");
    assert_eq!(picture(&wm), moved);
}

const COMMANDS: &[&str] = &[
    "move left",
    "move right",
    "splitv",
    "layout tabbed",
    "layout splith",
    "floating toggle",
    "sticky toggle",
    "fullscreen toggle",
    "fullscreen toggle global",
    "focus parent",
    "focus left",
    "focus output right",
    "workspace 1",
    "workspace 2",
    "workspace 5",
    "workspace 7",
    "move container to workspace 5",
    "move container to workspace 7",
    "move container to output right",
    "move workspace to output right",
    "move scratchpad",
    "scratchpad show",
    "resize grow width 10 ppt",
    "poise_engine master-stack",
    "poise_engine scrolling",
    "poise_engine dwindle",
    "poise_engine manual",
    "poise_engine floating",
    "poise_maximize",
    "border none",
    "border pixel 3",
    "poise_window_zoom +30",
    "poise_window_zoom reset",
    "poise_workspace_title 1 first",
];

/// What can happen to a desktop between a step and its undo.
const EVENTS: &[&str] = &[
    "unplug eDP-1",
    "unplug DP-1",
    "unplug HDMI",
    "plug eDP-1",
    "plug DP-1",
    "plug HDMI",
    "shrink eDP-1",
    "bar DP-1",
    "redock",
    "open",
    "close",
    "title",
    "gaps",
    "mode",
    "group",
    "float",
    "put away",
    "workspace",
];

/// The HDMI one says what it is, so it is known on another port too.
const HDMI: &str = "Dell U27 7";

fn plug(wm: &mut WmState, name: &str) {
    let rect = Rect::new(2600.0, 0.0, 800.0, 1200.0);
    let known = if name.starts_with("HDMI") { HDMI } else { name };
    if wm.find_output_by_name(known).is_some() {
        return;
    }
    match name {
        "eDP-1" => wm.add_output(name, LAPTOP, 1.0),
        "DP-1" => wm.add_output(name, DESK, 1.0),
        _ => wm.add_output_detailed(name, "Dell", "U27", "7", rect, 1.0, 60_000),
    };
}

/// A command of the user, which makes no step.
fn quietly(wm: &mut WmState, text: &str) {
    wm.run_commands(text);
}

fn happen(wm: &mut WmState, event: &str, pick: usize) {
    let (what, name) = event.split_once(' ').unwrap_or((event, ""));
    let output = wm.find_output_by_name(if name == "HDMI" { HDMI } else { name });
    let windows: Vec<WindowId> = wm.window_to_node.keys().copied().collect();
    let window = (!windows.is_empty()).then(|| windows[pick % windows.len()]);
    match (what, output, window) {
        ("unplug", Some(output), _) => {
            wm.remove_output(output);
        }
        ("plug", ..) => plug(wm, name),
        ("shrink", Some(output), _) => {
            wm.configure_output(output, Rect::new(0.0, 0.0, 700.0, 500.0), 1.5, 60_000);
        }
        ("bar", Some(output), _) => {
            wm.set_output_usable_area(output, Rect::new(1000.0, 40.0, 1600.0, 860.0));
        }
        ("redock", ..) => {
            if let Some(output) = wm.find_output_by_name(HDMI) {
                let port = wm.outputs[&output].name.clone();
                wm.remove_output(output);
                plug(wm, if port == "HDMI" { "HDMI-2" } else { "HDMI" });
            }
        }
        ("group", ..) => {
            quietly(wm, "splitv");
            wm.open_window(format!("new{}", windows.len()), "new");
            quietly(wm, "focus parent");
        }
        ("float", ..) => quietly(wm, "floating toggle"),
        ("put", ..) => quietly(wm, "move scratchpad"),
        ("workspace", ..) => quietly(wm, &format!("workspace {}", pick + 3)),
        ("open", ..) => {
            wm.open_window(format!("new{}", windows.len()), "new");
        }
        ("close", _, Some(window)) => {
            wm.close_window(window);
        }
        ("title", _, Some(window)) => {
            wm.update_window_metadata(window, Some(format!("page {pick}")), None);
        }
        ("gaps", ..) => {
            wm.set_gaps(pick as f32 * 3.0, 0.0);
        }
        ("mode", ..) => wm.active_binding_mode = format!("mode{pick}"),
        _ => {}
    }
}

/// A desktop after `setup`, and one step from there.
fn desktop(setup: &[usize], step: usize) -> WmState {
    let (mut wm, ..) = two_screens();
    if setup.len() % 2 == 0 {
        plug(&mut wm, "HDMI");
    }
    wm.workspace_outputs = vec![WorkspaceAssignment {
        workspace: "5".into(),
        outputs: vec!["HDMI".into()],
    }];
    for command in setup {
        run(&mut wm, COMMANDS[*command]);
    }
    wm.history.clear();
    run(&mut wm, COMMANDS[step]);
    wm
}

/// Everything about the world and the settings that no undo may touch.
fn facts(wm: &WmState) -> String {
    let mut outputs: Vec<_> = wm.outputs.values().cloned().collect();
    for output in &mut outputs {
        output.active_workspace = WorkspaceId(0);
    }
    let titles: Vec<_> = wm
        .window_to_node
        .keys()
        .map(|w| wm.window_title(*w))
        .collect();
    format!(
        "{outputs:?} {titles:?} {} {} {:?} {:?} {} {:?}",
        wm.inner_gap,
        wm.outer_gap,
        wm.side_gaps,
        wm.default_layout,
        wm.active_binding_mode,
        wm.layer_effects
    )
}

fn cases() -> u32 {
    let wanted = std::env::var("PROPTEST_CASES").ok();
    wanted.and_then(|n| n.parse().ok()).unwrap_or(400)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(cases()))]

    /// Whatever happens in between, an undo leaves every screen, window and setting as it is, and
    /// a redo gives the same desktop again.
    #[test]
    fn undo_changes_only_the_layout(
        setup in prop::collection::vec(0..COMMANDS.len(), 0..10),
        step in 0..COMMANDS.len(),
        events in prop::collection::vec((0..EVENTS.len(), 0usize..6), 0..8),
    ) {
        let mut wm = desktop(&setup, step);
        for (event, pick) in &events {
            happen(&mut wm, EVENTS[*event], *pick);
        }
        // A screen that comes leaves the focus of what covers all screens to the next command.
        quietly(&mut wm, "nop");
        let (before, now) = (facts(&wm), picture(&wm));
        // How a window that the step does not know is held. One that floats for its desktop does so
        // as long as that is one.
        let floats = |wm: &WmState, id: NodeId| {
            let up = std::iter::successors(Some(id), |n| wm.containers[n].parent);
            let asked = |n: NodeId| wm.containers[&n].float_reason == FloatReason::Asked;
            wm.is_floating(id) && up.last().is_some_and(asked)
        };
        let held = |wm: &WmState| {
            let new = wm.window_to_node.iter().filter(|(w, _)| w.raw() > 3);
            new.map(|(w, n)| (*w, floats(wm, *n), wm.is_scratchpad_hidden(*n)))
                .collect::<Vec<_>>()
        };
        let held_before = held(&wm);
        if wm.undo().is_some() {
            prop_assert_eq!(held(&wm), held_before);
            prop_assert_eq!(wm.check_invariants(), Ok(()));
            prop_assert_eq!(facts(&wm), before.clone());
            for output in wm.outputs.values() {
                let shown = &wm.workspaces[&output.active_workspace];
                prop_assert_eq!(shown.output, Some(output.id));
            }
            wm.redo().expect("what was undone");
            prop_assert_eq!(wm.check_invariants(), Ok(()));
            prop_assert_eq!(facts(&wm), before);
            prop_assert_eq!(picture(&wm), now);
        }
    }

    /// It does not matter whether a screen comes or goes before the undo or after it.
    #[test]
    fn undo_and_a_screen_go_in_any_order(
        setup in prop::collection::vec(0..COMMANDS.len(), 0..10),
        step in 0..COMMANDS.len(),
        event in 0usize..9,
    ) {
        let mut first = desktop(&setup, step);
        let mut last = first.clone();
        if first.undo().is_some() {
            happen(&mut first, EVENTS[event], 0);
            quietly(&mut first, "nop");
            happen(&mut last, EVENTS[event], 0);
            last.undo().expect("the same step");
            prop_assert_eq!(picture(&last), picture(&first));
        }
    }
}
