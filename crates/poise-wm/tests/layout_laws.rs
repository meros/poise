//! What holds for every layout, on random desks of two screens with a layout each: the laws of
//! docs/internals/LAYOUT_ENGINE.md. A new layout is in here through `ALL_LAYOUTS`. The law about the preview
//! of a drop is in `tiled_drag.rs`.

use std::collections::BTreeMap;

use poise_math::{Point, Rect};
use poise_wm::{
    ALL_LAYOUTS, Beyond, Direction, FloatReason, LayoutEngineKind, NodeId, OutputId, WindowId,
    WmCommand, WmEvent, WmSnapshot, WmState,
};
use proptest::prelude::*;

const COMMANDS: [&str; 41] = [
    "splitv",
    "splith",
    "layout tabbed",
    "layout stacking",
    "layout toggle split",
    "focus left",
    "focus right",
    "focus up",
    "focus down",
    "focus next",
    "focus parent",
    "focus output O0",
    "focus output O1",
    "move left",
    "move right",
    "move up",
    "move down",
    "move container to workspace 3",
    "floating toggle",
    "fullscreen toggle",
    "resize grow width 80 px",
    "resize shrink height 5 ppt",
    "poise_layout master_count +1",
    "poise_layout stack_zoom 50",
    "poise_layout column_width cycle",
    "poise_layout scroll 300",
    "poise_layout consume left",
    "poise_layout expel",
    "poise_layout toggle_split",
    "poise_layout preselect up",
    "poise_layout promote",
    "poise_engine",
    "focus parent",
    "mark m",
    "swap container with mark m",
    "move container to mark m",
    "poise_layout consume right",
    "poise_engine floating",
    "poise_maximize",
    "border none",
    "border normal",
];

#[derive(Debug, Clone)]
struct Desk {
    /// `None` opens a window.
    steps: Vec<Option<usize>>,
    layouts: [LayoutEngineKind; 2],
    gap: f32,
}

fn desks(layouts: &'static [LayoutEngineKind]) -> impl Strategy<Value = Desk> {
    let step = prop_oneof![
        2 => Just(None),
        3 => (0..COMMANDS.len()).prop_map(Some),
    ];
    let layout = || prop::sample::select(layouts);
    let gap = prop_oneof![Just(0.0f32), Just(10.0)];
    (prop::collection::vec(step, 2..30), layout(), layout(), gap).prop_map(
        |(steps, first, second, gap)| Desk {
            steps,
            layouts: [first, second],
            gap,
        },
    )
}

impl Desk {
    fn build(&self) -> WmState {
        let mut wm = WmState::new();
        for (i, layout) in self.layouts.into_iter().enumerate() {
            let rect = Rect::new(1000.0 * i as f32, 0.0, 1000.0, 500.0);
            wm.add_output(format!("O{i}"), rect, 1.0);
            wm.run_commands(&format!("focus output O{i}"));
            wm.apply(WmCommand::SetWorkspaceEngine(layout));
        }
        wm.set_gaps(self.gap, 0.0);
        for (i, step) in self.steps.iter().enumerate() {
            match step.map(|at| COMMANDS[at]) {
                None => {
                    wm.open_window(format!("w{i}"), "app");
                }
                Some("poise_engine") => {
                    let next = self.layouts[i % 2];
                    wm.apply(WmCommand::SetWorkspaceEngine(next));
                }
                // Some have nothing to do, which is an error of theirs.
                Some(command) => {
                    wm.run_commands(command);
                }
            }
            wm.check_invariants().expect("a sound tree");
        }
        // The strip is let go, as when the keys are.
        wm.run_commands("poise_layout scroll end");
        wm
    }
}

/// The windows tiled on the workspace that `window` is on, with their places in its layout.
fn tiles(wm: &WmState, output: OutputId) -> BTreeMap<WindowId, Rect> {
    let ws = wm.outputs[&output].active_workspace;
    (wm.containers.values())
        .filter(|c| c.workspace == ws && !wm.is_floating(c.id))
        .filter_map(|c| Some((c.as_leaf()?.window, c.rect)))
        .collect()
}

fn layout_on(wm: &WmState, output: OutputId) -> LayoutEngineKind {
    wm.workspaces[&wm.outputs[&output].active_workspace].layout_engine
}

fn output(wm: &WmState, name: &str) -> OutputId {
    wm.find_output_by_name(name).expect("an output")
}

/// The focused window when it is a tile and nothing is fullscreen.
fn focused_tile(wm: &WmState) -> Option<WindowId> {
    let covered = wm.containers.values().any(|c| c.fullscreen.is_fullscreen());
    let window = wm.focused_window().filter(|_| !covered)?;
    (!wm.is_floating(wm.window_to_node[&window])).then_some(window)
}

/// `PROPTEST_CASES` asks for a longer run.
fn cases() -> u32 {
    let wanted = std::env::var("PROPTEST_CASES").ok();
    wanted.and_then(|n| n.parse().ok()).unwrap_or(256)
}

const FLAT: &[LayoutEngineKind] = ALL_LAYOUTS.split_at(1).1;

/// What a key can say about tiles without taking one off its workspace.
const AMONG_TILES: [&str; 33] = [
    "splitv",
    "splith",
    "split toggle",
    "split none",
    "layout tabbed",
    "layout stacking",
    "layout splitv",
    "layout default",
    "layout toggle",
    "layout toggle split",
    "layout toggle tabbed split",
    "focus parent",
    "focus child",
    "focus left",
    "focus down",
    "focus next",
    "move left",
    "move right",
    "move up",
    "move down",
    "mark m",
    "mark --add n",
    "swap container with mark m",
    "move container to mark m",
    "move container to workspace current-one",
    "move container to output current",
    "resize grow width 80 px",
    "poise_layout preselect up",
    "poise_layout toggle_split",
    "poise_layout balance",
    "poise_layout column_width cycle",
    "poise_layout consume left",
    "poise_layout promote",
];

/// The tree of tiles below `id`, as text. A container around a single other one says nothing.
fn shape(wm: &WmState, id: NodeId) -> String {
    let c = &wm.containers[&id];
    match (c.as_leaf(), c.children()) {
        (Some(meta), _) => meta.title.clone(),
        (None, [only]) if !wm.containers[only].children().is_empty() => shape(wm, *only),
        (None, children) => {
            let parts: Vec<String> = children.iter().map(|n| shape(wm, *n)).collect();
            format!(
                "{:?}[{}]",
                c.layout_mode().expect("a branch"),
                parts.join(" ")
            )
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(cases()))]

    /// Law 1: the layout has exactly the tiles of its workspace (`check_invariants` compares them).
    /// Each is shown in a place of its own, and together they fill the area.
    #[test]
    fn every_tile_has_a_place_and_is_shown_there(desk in desks(&ALL_LAYOUTS)) {
        let wm = desk.build();
        for output in wm.outputs.keys().copied() {
            let ws = wm.outputs[&output].active_workspace;
            let tiles = tiles(&wm, output);
            let covered = |w: &WindowId| wm.fullscreen_ancestor(wm.window_to_node[w]).is_some();
            if tiles.is_empty() || tiles.keys().any(covered) {
                continue;
            }
            let hidden = wm.containers.values().any(|c| {
                c.fullscreen.is_fullscreen() && c.workspace == ws
            });
            let shown = |w: &WindowId| wm.is_window_visible_on_workspace(*w);
            let flat = layout_on(&wm, output) != LayoutEngineKind::ManualTree;
            if flat && !hidden {
                prop_assert!(tiles.keys().all(shown), "{tiles:?}");
            }
            let seen: Vec<Rect> = tiles.iter().filter(|(w, _)| flat || shown(w)).map(|t| *t.1).collect();
            for (i, a) in seen.iter().enumerate() {
                // Dwindle halves until nothing is left.
                prop_assert!(!a.is_empty() || seen.len() > 8, "{tiles:?}");
                for b in &seen[i + 1..] {
                    let both = a.intersection(*b).unwrap_or(Rect::ZERO);
                    prop_assert!(both.w.min(both.h) < 0.5, "{a:?} and {b:?}");
                }
            }
            if flat && desk.gap == 0.0 && wm.strip_scroll(ws).is_none() {
                let sum: f32 = seen.iter().map(|r| r.w * r.h).sum();
                prop_assert!((sum - 500_000.0).abs() < 50.0, "{sum}: {tiles:?}");
            }
        }
    }

    /// The same state gives the same places: laying out once more changes nothing.
    #[test]
    fn places_follow_from_the_state(desk in desks(&ALL_LAYOUTS)) {
        let mut wm = desk.build();
        let before = WmSnapshot::capture(&wm);
        wm.set_gaps(desk.gap, 0.0);
        prop_assert!(before.structural_eq(&WmSnapshot::capture(&wm)));
    }

    /// What floats has the place that follows from its content's, and a maximised one all that the
    /// panels leave. On a workspace that is no floating desktop nothing floats for that reason.
    #[test]
    fn what_floats_is_where_its_state_says(desk in desks(&ALL_LAYOUTS)) {
        let wm = desk.build();
        for ws in wm.workspaces.values().filter(|ws| ws.output.is_some()) {
            for id in &ws.floating {
                let c = &wm.containers[id];
                if c.fullscreen.is_fullscreen() {
                    continue;
                }
                let place = wm.floating_place(*id);
                let output = &wm.outputs[&ws.output.expect("an output")];
                let expected = if c.maximised { output.usable_area } else { place };
                prop_assert_eq!(c.rect, expected);
                let content = c.floating_rect.size();
                let frame = place.w - content.w;
                prop_assert!(frame >= 0.0 && place.h - content.h >= frame);
                prop_assert!(ws.floats || c.sticky || c.float_reason == FloatReason::Asked);
            }
        }
    }

    /// Law 4: past the edge of its screen a window is nearest to the edge of the next one, and the focus
    /// back and forth finds it again. A floating desktop has no edge that windows are beside.
    #[test]
    fn a_window_moved_over_an_edge_is_found_there(desk in desks(&ALL_LAYOUTS)) {
        let mut wm = desk.build();
        let Some(window) = focused_tile(&wm) else { return Ok(()) };
        if wm.workspaces.values().any(|ws| ws.floats) {
            return Ok(());
        }
        let from = wm.focused_output.expect("an output");
        let (way, back) = if from == output(&wm, "O0") {
            ("right", "left")
        } else {
            ("left", "right")
        };
        for _ in 0..40 {
            wm.run_commands(&format!("move {way}"));
            if wm.focused_output != Some(from) {
                break;
            }
        }
        prop_assert_eq!(wm.focused_window(), Some(window));
        let there = wm.focused_output.expect("an output");
        prop_assert_ne!(there, from, "it came to the edge");
        // Sway's tree puts it beside the window that had the focus where it runs the other way.
        if layout_on(&wm, there) != LayoutEngineKind::ManualTree {
            let area = wm.workspace_area(wm.outputs[&there].active_workspace);
            let away = |w: &WindowId| {
                let seen = wm.screen_rect(wm.window_to_node[w]).expect("placed");
                if way == "right" { seen.x - area.x } else { area.right() - seen.right() }
            };
            let nearest = tiles(&wm, there).keys().map(away).fold(f32::MAX, f32::min);
            prop_assert!(away(&window) < nearest + 1.0 && away(&window) > -1.0);
        }
        let goes_to = |wm: &mut WmState, dir: &str, to: OutputId| {
            for _ in 0..80 {
                wm.run_commands(&format!("focus {dir}"));
                if wm.focused_output == Some(to) {
                    return true;
                }
            }
            false
        };
        prop_assert!(goes_to(&mut wm, back, from));
        prop_assert!(goes_to(&mut wm, way, there));
        prop_assert_eq!(wm.focused_window(), Some(window));
    }

    /// Law 12: whether a window is a tile or floats after it came to a workspace depends on the window and
    /// on the workspace, and not on how it came.
    #[test]
    fn how_a_window_comes_does_not_say_what_it_is(
        desk in desks(&ALL_LAYOUTS),
        desktop in any::<bool>(),
        at in (0.0f32..1000.0, 0.0f32..500.0),
    ) {
        let desk = desk.build();
        let Some(window) = desk.focused_window() else { return Ok(()) };
        let id = desk.window_to_node[&window];
        let here = desk.containers[&id].workspace;
        let from = desk.workspaces[&here].output.expect("an output");
        let (way, name) = if from == output(&desk, "O0") { ("right", "O1") } else { ("left", "O0") };
        let there = desk.outputs[&output(&desk, name)].active_workspace;
        let screen = desk.outputs[&output(&desk, name)].rect;
        for how in 0..4 {
            let mut wm = desk.clone();
            wm.run_commands(&format!("focus output {name}"));
            let engine = if desktop { "floating" } else { "manual" };
            wm.run_commands(&format!("poise_engine {engine}"));
            wm.apply(WmCommand::FocusWindow(window));
            let c = &wm.containers[&id];
            if wm.is_floating(id) && !c.floating {
                // A part of a floating group.
                return Ok(());
            }
            let asked = c.floating && (c.float_reason == FloatReason::Asked || c.sticky);
            match how {
                0 => {
                    // Through the tiles that are beside it, if any.
                    for _ in 0..12 {
                        if wm.window_workspace(window) == Some(here) {
                            wm.run_commands(&format!("move {way} 200 px"));
                        }
                    }
                }
                1 => {
                    let name = wm.workspaces[&there].name.clone();
                    wm.run_commands(&format!("move container to workspace {name}"));
                }
                2 => {
                    let px = 200.0;
                    let direction = if way == "right" { Direction::Right } else { Direction::Left };
                    let beyond = Beyond::Workspace(there);
                    for _ in 0..12 {
                        if wm.window_workspace(window) == Some(here) {
                            wm.apply(WmCommand::MoveDirectionBy { direction, px, beyond });
                        }
                    }
                }
                _ => {
                    let to = Point::new(screen.x + at.0, at.1);
                    if let Some(to) = wm.drop_target_on(window, there, to) {
                        wm.apply(WmCommand::DropWindow { window, to });
                    }
                }
            }
            wm.check_invariants().expect("a sound tree");
            if wm.window_workspace(window) != Some(there) {
                continue;
            }
            prop_assert_eq!(wm.is_floating(id), asked || desktop, "way {}", how);
        }
    }

    /// Law 5: in a flat layout a step and the step back bring everything back, where no edge was met.
    #[test]
    fn a_step_and_the_step_back(desk in desks(FLAT), way in 0usize..4) {
        let mut wm = desk.build();
        let Some(window) = focused_tile(&wm) else { return Ok(()) };
        let here = wm.focused_output.expect("an output");
        let before = tiles(&wm, here);
        let (there, back) = [("left", "right"), ("right", "left"), ("up", "down"), ("down", "up")][way];
        wm.run_commands(&format!("move {there}"));
        if wm.focused_output != Some(here) || tiles(&wm, here) == before {
            return Ok(());
        }
        wm.run_commands(&format!("move {back}"));
        prop_assert_eq!(wm.focused_window(), Some(window));
        prop_assert_eq!(tiles(&wm, here), before);
    }

    /// Law 7, the command: undo brings the layouts back as they were.
    #[test]
    fn undo_brings_every_layout_back(desk in desks(&ALL_LAYOUTS), command in 0..COMMANDS.len()) {
        let mut wm = desk.build();
        let before = WmSnapshot::capture(&wm);
        let command = COMMANDS[command];
        let command = if command == "poise_engine" { "poise_engine dwindle" } else { command };
        let commands = poise_wm::parse_sway_commands(command).expect("a command");
        let done = wm.apply_transaction(command, commands);
        if done.checkpoint_id.is_none() {
            return Ok(());
        }
        prop_assert!(wm.undo().is_some());
        prop_assert!(before.structural_eq(&WmSnapshot::capture(&wm)), "{command}");
    }

    /// Law 7, the hand: what it gives back is as it was, and what it did is one step to undo.
    #[test]
    fn an_edge_given_back_is_where_it_was(
        desk in desks(&ALL_LAYOUTS),
        at in (0.0f32..2000.0, 0.0f32..500.0),
        by in (-300.0f32..300.0, -200.0f32..200.0),
    ) {
        let mut wm = desk.build();
        let before = WmSnapshot::capture(&wm);
        let at = Point::new(at.0, at.1);
        let Some(window) = wm.window_to_node.keys().copied().find(|w| {
            let id = wm.window_to_node[w];
            wm.screen_rect(id).is_some_and(|r| r.contains(at)) && wm.is_window_visible(*w)
        }) else { return Ok(()) };
        for keep in [false, true] {
            if !wm.hold_seams_of(window, at) {
                return Ok(());
            }
            wm.move_seams(at.offset(by.0, by.1));
            wm.move_seams(at.offset(by.0 * 0.5, by.1 * 0.5));
            wm.check_invariants().expect("a sound tree");
            if keep {
                let depth = wm.history.undo_depth();
                wm.drop_seams();
                if wm.history.undo_depth() > depth {
                    wm.undo();
                }
            } else {
                wm.cancel_seams();
            }
            prop_assert!(before.structural_eq(&WmSnapshot::capture(&wm)), "keep: {keep}");
        }
    }

    /// Law 11: a command that fails changed nothing at all, and made no step to undo.
    #[test]
    fn a_refused_command_leaves_everything_equal(
        desk in desks(&ALL_LAYOUTS),
        commands in prop::collection::vec(0..AMONG_TILES.len(), 1..6),
    ) {
        let mut wm = desk.build();
        for command in commands.into_iter().map(|at| AMONG_TILES[at]) {
            let covered = wm.containers.values().any(|c| c.fullscreen.is_fullscreen());
            let flat = layout_on(&wm, wm.focused_output.expect("an output")) != LayoutEngineKind::ManualTree;
            let (before, undo) = (WmSnapshot::capture(&wm), wm.history.undo_depth());
            let parsed = poise_wm::parse_sway_commands(command).expect("a command");
            let done = wm.apply_transaction(command, parsed);
            wm.check_invariants().expect("a sound tree");
            if done.failures.is_empty() || !flat || covered {
                continue;
            }
            prop_assert!(before.structural_eq(&WmSnapshot::capture(&wm)), "{command}");
            prop_assert_eq!(wm.history.undo_depth(), undo, "{}", command);
            let quiet = done.events.iter().all(|e| matches!(e, WmEvent::News { .. }));
            prop_assert!(quiet, "{command}: {:?}", done.events);
        }
    }

    /// Law 11: what a flat layout does not show stays as it was left, whatever the keys say
    /// meanwhile. Back in the tree every window is where it was.
    #[test]
    fn the_tree_is_as_it_was_left(
        desk in desks(&ALL_LAYOUTS[..1]),
        kind in prop::sample::select(FLAT),
        commands in prop::collection::vec(0..AMONG_TILES.len(), 1..12),
    ) {
        let mut wm = desk.build();
        let output = wm.focused_output.expect("an output");
        let ws = wm.outputs[&output].active_workspace;
        // Something that floats or is fullscreen shows a tree of its own.
        if wm.containers.values().any(|c| c.fullscreen.is_fullscreen() || c.floating) {
            return Ok(());
        }
        wm.apply(WmCommand::SetWorkspaceEngine(LayoutEngineKind::ManualTree));
        let name = wm.workspaces[&ws].name.clone();
        let root = wm.workspaces[&ws].root;
        let (tree, places) = (shape(&wm, root), tiles(&wm, output));
        wm.apply(WmCommand::SetWorkspaceEngine(kind));
        for command in commands.into_iter().map(|at| AMONG_TILES[at]) {
            wm.run_commands(&command.replace("current-one", &name));
            wm.check_invariants().expect("a sound tree");
            if wm.focused_output != Some(output) || !tiles(&wm, output).keys().eq(places.keys()) {
                // A window went to the other screen, or came from there.
                return Ok(());
            }
            prop_assert_eq!(&shape(&wm, root), &tree, "{}", command);
        }
        wm.apply(WmCommand::SetWorkspaceEngine(LayoutEngineKind::ManualTree));
        prop_assert_eq!(tiles(&wm, output), places);
    }

    /// `focus next` meets every tile of a flat layout once.
    #[test]
    fn focus_next_meets_every_tile(desk in desks(FLAT)) {
        let mut wm = desk.build();
        let Some(window) = focused_tile(&wm) else { return Ok(()) };
        let all = tiles(&wm, wm.focused_output.expect("an output"));
        let mut met = Vec::new();
        for _ in 0..all.len() {
            wm.run_commands("focus next");
            met.extend(wm.focused_window());
        }
        prop_assert_eq!(met.last(), Some(&window));
        met.sort_unstable();
        prop_assert!(met.iter().eq(all.keys()), "{met:?} of {all:?}");
    }
}
