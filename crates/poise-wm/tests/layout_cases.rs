//! Single cases of the layouts with an order of their own: what a key, a switch of layout and a
//! screen beside them do.

use poise_math::Rect;
use poise_wm::{
    ALL_LAYOUTS, LayoutEngineKind, NodeId, WindowId, WmCommand, WmEvent, WmSnapshot, WmState,
};

/// `outputs` screens of 1000x500 side by side, the first with the focus.
fn desk(outputs: usize) -> WmState {
    let mut wm = WmState::new();
    for i in 0..outputs {
        let rect = Rect::new(1000.0 * i as f32, 0.0, 1000.0, 500.0);
        wm.add_output(format!("O{i}"), rect, 1.0);
    }
    run(&mut wm, "focus output O0");
    wm
}

/// Run `script`: commands separated by `;`, where `open <name>` opens a window.
#[track_caller]
fn run(wm: &mut WmState, script: &str) {
    for command in script.split(';').map(str::trim) {
        if let Some(name) = command.strip_prefix("open ") {
            wm.open_window(name, name);
        } else {
            let (_, results) = wm.run_commands(command);
            assert!(results.iter().all(Result::is_ok), "{command}: {results:?}");
        }
        wm.check_invariants().expect(command);
    }
}

#[track_caller]
fn window(wm: &WmState, name: &str) -> WindowId {
    let titled = |c: &&poise_wm::Container| c.as_leaf().is_some_and(|m| m.title == name);
    let found = wm.containers.values().find(titled).expect(name);
    found.as_leaf().expect("a window").window
}

fn rect(wm: &WmState, name: &str) -> Rect {
    wm.window_rect(window(wm, name)).expect("placed")
}

fn focused(wm: &WmState) -> String {
    let node = wm.focused_node.and_then(|n| wm.containers.get(&n));
    let meta = node.and_then(|c| c.as_leaf());
    meta.map_or_else(String::new, |m| m.title.clone())
}

/// The tiles of the workspace in front, from left to right and from top to bottom.
fn in_order(wm: &WmState) -> String {
    let ws = wm.active_workspace_id().expect("a workspace");
    let mut tiles: Vec<_> = (wm.containers.values())
        .filter(|c| c.workspace == ws && !wm.is_floating(c.id))
        .filter_map(|c| Some((c.rect, c.as_leaf()?.title.clone())))
        .collect();
    tiles.sort_by(|(a, _), (b, _)| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)));
    let names: Vec<String> = tiles.into_iter().map(|(_, name)| name).collect();
    names.join(" ")
}

#[test]
fn windows_that_opened_under_another_layout_keep_their_order() {
    let mut wm = desk(1);
    run(
        &mut wm,
        "poise_engine scrolling; open a; poise_engine manual; open b; open c; open d; \
         poise_engine scrolling",
    );
    assert_eq!(in_order(&wm), "a b c d");
}

#[test]
fn a_fullscreen_window_does_not_trade_its_place() {
    for layout in ["master-stack", "dwindle", "scrolling"] {
        let mut wm = desk(1);
        run(
            &mut wm,
            &format!(
                "poise_engine {layout}; open a; open b; focus left; fullscreen enable; move right"
            ),
        );
        assert_eq!(focused(&wm), "a", "{layout}");
        assert!(wm.is_window_fullscreen(window(&wm, "a")), "{layout}");
        assert!(!wm.is_window_fullscreen(window(&wm, "b")), "{layout}");
        run(&mut wm, "fullscreen disable");
        assert_eq!(in_order(&wm), "a b", "{layout}");
    }
}

#[test]
fn a_fullscreen_group_of_tabs_keeps_the_focus_and_the_screen() {
    for layout in ["master-stack", "dwindle", "scrolling"] {
        let mut wm = desk(1);
        run(
            &mut wm,
            "open a; splith; layout tabbed; open b; focus parent; open c; [title=b] focus; \
             focus parent; fullscreen enable; focus child",
        );
        let group = wm.fullscreen_ancestor(wm.focused_node.expect("b"));
        run(&mut wm, &format!("poise_engine {layout}; move right"));
        assert_eq!(focused(&wm), "b", "{layout}");
        assert_eq!(wm.fullscreen_ancestor(wm.focused_node.expect("b")), group);
        // In there the keys go by the tabs, which are what is seen.
        run(&mut wm, "focus left");
        assert_eq!(focused(&wm), "a", "{layout}");
    }
}

#[test]
fn a_column_starts_to_float_where_it_is_seen() {
    let mut wm = desk(1);
    run(&mut wm, "poise_engine scrolling; open a; open b; open c");
    run(&mut wm, "floating enable");
    let c = rect(&wm, "c");
    assert!(c.x >= 500.0 && c.right() <= 1000.0, "{c:?}");
    // One that is out of sight comes in.
    run(&mut wm, "open d; open e; [title=a] floating enable");
    let a = rect(&wm, "a");
    assert!(a.x >= 0.0 && a.right() <= 1000.0, "{a:?}");
}

#[test]
fn the_focus_enters_at_the_edge_it_comes_over() {
    let script = "focus output O1; poise_engine scrolling; open a; open b; move left; \
                  focus output O0; focus right";
    let mut wm = desk(2);
    run(&mut wm, script);
    assert_eq!(focused(&wm), "b");
    // From the other side, a strip that is scrolled to its end: what is seen there.
    let mut wm = desk(2);
    run(
        &mut wm,
        "poise_engine scrolling; open a; open b; open c; open d; focus left; focus output O1; \
         focus left",
    );
    assert_eq!(focused(&wm), "d");
}

#[test]
fn a_column_far_out_goes_to_the_screen_beside_its_own() {
    // Two screens at the right, one above the other: seen from the lower part of the first screen
    // the lower one is nearer, wherever on the strip the window is.
    let mut wm = WmState::new();
    for (name, y, x) in [
        ("O0", 0.0, 0.0),
        ("up", -400.0, 1000.0),
        ("low", 200.0, 1000.0),
    ] {
        wm.add_output(name.to_string(), Rect::new(x, y, 1000.0, 500.0), 1.0);
    }
    wm.add_output(
        "far".to_string(),
        Rect::new(2000.0, 0.0, 1000.0, 500.0),
        1.0,
    );
    run(
        &mut wm,
        "focus output O0; poise_engine scrolling; open a; open b; open c; open d; open e; open f; \
         move container to output right",
    );
    let ws = wm.window_workspace(window(&wm, "f")).expect("a workspace");
    let output = wm.workspaces[&ws].output.expect("an output");
    assert_ne!(wm.outputs[&output].name, "far");
}

const FLAT: [&str; 3] = ["master-stack", "dwindle", "scrolling"];

#[test]
fn a_tab_that_gets_a_place_of_its_own_is_shown() {
    for group in ["tabbed", "stacking"] {
        for layout in FLAT {
            let mut wm = desk(1);
            run(
                &mut wm,
                &format!("open a; splith; layout {group}; open b; open c; focus parent; open d"),
            );
            assert!(!wm.is_window_visible(window(&wm, "a")));
            run(&mut wm, &format!("poise_engine {layout}"));
            let shown = |wm: &WmState, name: &str| {
                let desktop = poise_wm::desktop::DesktopCache::default()
                    .desktop(wm, &Default::default(), &Default::default())
                    .clone();
                let id = window(wm, name);
                let place = desktop.placement(id).expect("a placement");
                assert_eq!(
                    place.shown == poise_desktop::Shown::Normal,
                    wm.is_window_visible(id)
                );
                wm.is_window_visible(id)
            };
            for name in ["a", "b", "c", "d"] {
                assert!(shown(&wm, name), "{name} of {group} in {layout}");
            }
            // The members of a group that is fullscreen share one place again.
            run(&mut wm, "[title=b] focus; focus parent; fullscreen enable");
            let seen = ["a", "b", "c", "d"].map(|name| shown(&wm, name));
            assert_eq!(seen, [false, true, false, false], "{group} in {layout}");
            run(&mut wm, "fullscreen disable; poise_engine manual");
            let seen = ["a", "b", "c", "d"].map(|name| shown(&wm, name));
            assert_eq!(seen, [false, true, false, true], "{group}");
        }
    }
}

#[test]
fn a_flat_layout_starts_with_the_order_of_the_last_one() {
    for (from, to) in [
        ("master-stack", "scrolling"),
        ("scrolling", "dwindle"),
        ("dwindle", "master-stack"),
    ] {
        let mut wm = desk(1);
        run(
            &mut wm,
            &format!("poise_engine {from}; open a; open b; focus left; move right"),
        );
        assert_eq!(in_order(&wm), "b a", "{from}");
        run(&mut wm, &format!("poise_engine {to}"));
        assert_eq!(in_order(&wm), "b a", "{from} to {to}");
        run(&mut wm, "poise_engine manual");
        assert_eq!(in_order(&wm), "a b", "the tree is as it was");
    }
}

#[test]
fn focus_next_goes_through_the_order_and_around() {
    for layout in FLAT {
        let mut wm = desk(1);
        run(
            &mut wm,
            &format!("open a; open b; open c; open d; poise_engine {layout}; [title=a] focus"),
        );
        for next in ["b", "c", "d", "a"] {
            run(&mut wm, "focus next");
            assert_eq!(focused(&wm), next, "{layout}");
        }
        run(&mut wm, "focus prev");
        assert_eq!(focused(&wm), "d", "{layout}");
        wm.focus_wrapping = poise_wm::FocusWrapping::No;
        run(&mut wm, "focus next");
        assert_eq!(focused(&wm), "d", "{layout}");
    }
}

#[test]
fn a_move_and_the_way_back_trade_with_the_same_window() {
    // Right of a are b and c. The last one there is c, but a trades with b.
    let mut wm = desk(1);
    run(
        &mut wm,
        "poise_engine dwindle; open a; open b; open c; focus up; focus left",
    );
    let before = ["a", "b", "c"].map(|name| rect(&wm, name));
    run(&mut wm, "move right; [title=c] focus; [title=a] focus");
    run(&mut wm, "move left; move right");
    run(&mut wm, "move left");
    assert_eq!(rect(&wm, "a"), before[0]);
    assert_eq!(focused(&wm), "a");
}

/// Dwindle halves until a place is smaller than the gap. What is in it then stays in it, and does not
/// come nearer to the windows beside it than the one that the move changed places with.
#[test]
fn a_place_smaller_than_the_gap_keeps_its_windows() {
    let mut wm = desk(1);
    wm.set_gaps(10.0, 0.0);
    run(&mut wm, "poise_engine dwindle; open a; open b; focus left");
    for i in 0..11 {
        run(&mut wm, &format!("open w{i}"));
    }
    for i in 0..11 {
        let place = rect(&wm, &format!("w{i}"));
        assert!(
            place.right() <= 495.0 && place.bottom() <= 490.0,
            "w{i}: {place:?}"
        );
    }

    run(&mut wm, "[title=\"^w0$\"] focus");
    let before = in_order(&wm);
    run(&mut wm, "move right");
    assert_ne!(in_order(&wm), before);
    run(&mut wm, "move left");
    assert_eq!(in_order(&wm), before);
}

/// Dwindle halves until no width is left, and then several windows are at one place. Each step still
/// goes on from there, to the edge and over it, and the focus does too.
#[test]
fn windows_without_a_width_are_passed_one_by_one() {
    let mut wm = desk(2);
    wm.set_gaps(10.0, 0.0);
    run(&mut wm, "poise_engine dwindle");
    for i in 0..14 {
        run(&mut wm, &format!("open w{i}"));
    }
    run(&mut wm, "poise_layout toggle_split");
    let first = wm.focused_output;
    assert_eq!(rect(&wm, "w12"), rect(&wm, "w13"));
    assert_eq!(rect(&wm, "w13").w, 0.0);

    run(&mut wm, "focus left");
    assert_ne!(focused(&wm), "w13");
    run(&mut wm, "focus right; focus right; focus right");
    assert_ne!(wm.focused_output, first, "the focus came to the edge");

    run(&mut wm, "[title=\"^w13$\"] focus; move right");
    assert_ne!(wm.focused_output, first, "the window was at the edge");
    assert_eq!(focused(&wm), "w13");
}

#[test]
fn a_group_goes_as_one_or_not_at_all() {
    let group = "open a; open b; splitv; open c; focus parent";
    for layout in FLAT {
        let mut wm = desk(1);
        run(
            &mut wm,
            &format!("{group}; poise_engine {layout}; move left"),
        );
        assert_eq!(in_order(&wm), "b c a", "{layout}");
    }
    // Once something is between them they are no block any more.
    let mut wm = desk(1);
    let apart = "poise_engine scrolling; [title=b] focus; move left; focus parent";
    run(&mut wm, &format!("{group}; {apart}"));
    let (_, results) = wm.run_commands("move right");
    let refused = results[0].as_ref().expect_err("c is not beside b");
    assert!(
        refused.to_string().contains("do not lie together"),
        "{refused}"
    );
    assert_eq!(in_order(&wm), "b a c");
}

#[test]
fn nothing_is_reordered_below_a_fullscreen_window() {
    for (layout, words) in [
        ("master-stack", &["promote"][..]),
        ("scrolling", &["consume left", "expel"]),
        ("dwindle", &["swap_split"]),
    ] {
        let mut wm = desk(1);
        run(
            &mut wm,
            &format!("poise_engine {layout}; open a; open b; fullscreen enable"),
        );
        for word in words {
            let (_, results) = wm.run_commands(&format!("poise_layout {word}"));
            assert!(results[0].is_err(), "{word}");
        }
        run(&mut wm, "fullscreen disable");
        assert_eq!(in_order(&wm), "a b", "{layout}");
    }
}

#[test]
fn a_session_of_an_older_poise_keeps_its_layouts() {
    let mut wm = desk(1);
    run(&mut wm, "open a; open b");
    let (a, b) = (window(&wm, "a").0, window(&wm, "b").0);
    let ws = &wm.workspaces[&wm.active_workspace_id().expect("a workspace")];
    let mut json = serde_json::to_value(ws).expect("serializes");
    json["layout_engine"] = "dwindle".into();
    json["engine_state"] = serde_json::json!({
        "master_stack": {
            "master_ratio": 0.6, "master_count": 2, "stack_zoomed": true, "stack_zoom": 0.5
        },
        "scrolling": {
            "columns": [{ "windows": [b], "width": { "proportion": 0.5 }, "active": 0 }],
            "viewport": 5.0,
            "focus": b,
            "default_width": { "proportion": 0.5 },
            "area": { "x": 0.0, "y": 0.0, "w": 1000.0, "h": 500.0 },
            "gap": 4.0,
            "held": true
        },
        "dwindle": {
            "root": [{ "window": b }],
            "focus": b,
            "recent": [b],
            "preselect": null,
            "area": { "x": 0.0, "y": 0.0, "w": 1000.0, "h": 500.0 },
            "gap": 4.0
        }
    });
    let old: poise_wm::Workspace = serde_json::from_value(json).expect("an older workspace");
    assert_eq!(old.engine_state.master_stack.master_count, 2);
    assert_eq!(old.engine_state.scrolling.columns.len(), 1);
    assert!(!old.engine_state.scrolling.held, "nobody holds it any more");
    wm.workspaces.insert(old.id, old);
    // What it did not know yet comes in where a window opens.
    run(&mut wm, "gaps inner current set 0");
    assert_eq!(in_order(&wm), "b a");
    assert_ne!(a, b);
}

#[test]
fn a_group_on_the_strip_has_nothing_above_or_below_its_columns() {
    let mut wm = desk(1);
    wm.add_output("low", Rect::new(0.0, 500.0, 1000.0, 500.0), 1.0);
    run(
        &mut wm,
        "focus output O0; open a; open b; splitv; open c; focus parent; poise_engine scrolling; \
         move down",
    );
    for name in ["b", "c"] {
        assert!(
            rect(&wm, name).y >= 500.0,
            "{name} went to the screen below"
        );
    }
}

#[test]
fn a_group_that_lies_together_changes_places_with_a_window() {
    let group = "open a; mark a; open b; splitv; open c; focus parent";
    for layout in ["master-stack", "scrolling"] {
        for (between, after) in [("", "b c a"), ("; [title=a] focus; open x", "b c x a")] {
            let mut wm = desk(1);
            run(
                &mut wm,
                &format!(
                    "{group}; mark group; poise_engine {layout}{between}; \
                     [con_mark=group] swap container with mark a"
                ),
            );
            assert_eq!(in_order(&wm), after, "{layout}");
            run(&mut wm, "[con_mark=group] swap container with mark a");
            let back = if between.is_empty() {
                "a b c"
            } else {
                "a x b c"
            };
            assert_eq!(in_order(&wm), back, "{layout}");
        }
    }
    // Two in one column, and a window in another one.
    let mut wm = desk(1);
    run(
        &mut wm,
        &format!(
            "{group}; mark group; poise_engine scrolling; [title=c] focus; \
             poise_layout consume left; [con_mark=group] swap container with mark a"
        ),
    );
    assert_eq!(in_order(&wm), "b c a");
    assert_eq!(rect(&wm, "b").x, rect(&wm, "c").x);
}

#[test]
fn a_window_goes_beside_the_mark_that_it_is_moved_to() {
    for layout in FLAT {
        let mut wm = desk(1);
        run(
            &mut wm,
            &format!(
                "poise_engine {layout}; open a; mark a; open b; open c; move container to mark a"
            ),
        );
        assert_eq!(in_order(&wm), "a c b", "{layout}");
        run(
            &mut wm,
            "[title=b] focus; workspace 2; open d; move container to mark a; workspace 1",
        );
        assert_eq!(in_order(&wm), "a d c b", "{layout}");
    }
}

#[test]
fn a_chosen_side_goes_with_the_window_that_leaves() {
    let mut wm = desk(1);
    run(
        &mut wm,
        "workspace 2; open c; mark c; workspace 1; poise_engine dwindle; open a; open b; \
         [title=a] focus; poise_layout preselect up; swap container with mark c; \
         workspace 2; [title=a] focus; swap container with mark c; workspace 1; [title=a] focus; \
         open d",
    );
    assert_eq!(
        rect(&wm, "a").y,
        0.0,
        "d opens below, as nobody chose a side"
    );
}

#[test]
fn undo_leaves_no_strip_in_a_hand() {
    let mut wm = desk(1);
    run(
        &mut wm,
        "poise_engine scrolling; open a; open b; open c; open d; poise_layout scroll -100",
    );
    let swap = poise_wm::parse_sway_commands("move left").expect("a command");
    wm.apply_transaction("move left", swap);
    run(&mut wm, "poise_layout scroll end");
    assert!(wm.undo().is_some());
    run(&mut wm, "[title=a] focus");
    let ws = wm.active_workspace_id().expect("a workspace");
    assert_eq!(wm.strip_scroll(ws), Some(0.0));
}

#[test]
fn what_does_not_scroll_is_where_it_is() {
    // Two screens at the right, one above the other, and a window that floats off the first one.
    let mut wm = desk(1);
    wm.add_output("up", Rect::new(1000.0, -500.0, 1000.0, 500.0), 1.0);
    wm.add_output("low", Rect::new(1000.0, 0.0, 1000.0, 500.0), 1.0);
    run(
        &mut wm,
        "focus output O0; open a; floating enable; move absolute position 100 px -300 px; \
         move container to output right",
    );
    let ws = wm.window_workspace(window(&wm, "a")).expect("a workspace");
    let output = wm.workspaces[&ws].output.expect("an output");
    assert_eq!(wm.outputs[&output].name, "up");
    // One that fills all screens starts to float where it is seen.
    let mut wm = desk(1);
    wm.add_output("up", Rect::new(1000.0, -500.0, 1000.0, 500.0), 1.0);
    run(
        &mut wm,
        "focus output O0; open b; open a; focus parent; fullscreen enable global; [title=a] focus",
    );
    let before = rect(&wm, "a");
    run(&mut wm, "floating enable");
    assert_eq!(rect(&wm, "a").center(), before.center());
}

#[test]
fn a_window_from_the_overview_joins_the_tabs_of_a_workspace() {
    let mut wm = desk(1);
    run(
        &mut wm,
        "workspace 2; layout tabbed; open a; open b; workspace 1; open c",
    );
    let to = wm.window_workspace(window(&wm, "a")).expect("a workspace");
    wm.apply(WmCommand::MoveDirectionBy {
        direction: poise_wm::Direction::Right,
        px: 10.0,
        beyond: poise_wm::Beyond::Workspace(to),
    });
    run(&mut wm, "workspace 2");
    assert_eq!(rect(&wm, "c"), rect(&wm, "a"));
}

/// The compiler asks a new layout for its words; this asks for the rest of what a user meets.
#[test]
fn every_layout_has_its_words_and_its_place_in_the_docs() {
    let docs = include_str!("../../../docs/LAYOUTS.md");
    for (i, kind) in ALL_LAYOUTS.into_iter().enumerate() {
        for word in kind.words() {
            let parsed = poise_wm::parse_sway_commands(&format!("poise_engine {word}"));
            assert_eq!(
                parsed,
                Ok(vec![WmCommand::SetWorkspaceEngine(kind)]),
                "{word}"
            );
        }
        assert!(
            docs.contains(&format!("poise_engine {}", kind.name())),
            "{kind:?}"
        );
        // Without a wildcard: a new kind has to come to `ALL_LAYOUTS` too.
        let at = match kind {
            LayoutEngineKind::ManualTree => 0,
            LayoutEngineKind::MasterStack => 1,
            LayoutEngineKind::Scrolling => 2,
            LayoutEngineKind::Dwindle => 3,
        };
        assert_eq!(at, i);
    }
}

#[test]
fn a_strip_that_is_not_in_front_is_held_by_nobody() {
    let mut wm = desk(2);
    run(
        &mut wm,
        "poise_engine scrolling; open a; open b; open c; poise_layout scroll -200; \
         focus output O1",
    );
    let c = wm.screen_rect(wm.window_to_node[&window(&wm, "c")]);
    assert_eq!(
        c.map(|r| r.right()),
        Some(1000.0),
        "it shows what was used last"
    );
}

fn leaves(wm: &WmState, id: NodeId) -> usize {
    let c = &wm.containers[&id];
    let below: usize = c.children().iter().map(|n| leaves(wm, *n)).sum();
    below + usize::from(c.as_leaf().is_some())
}

/// The commands of `line` fail, in a line that says `why`, and change nothing.
#[track_caller]
fn refused(wm: &mut WmState, line: &str, why: &str) {
    let before = WmSnapshot::capture(wm);
    let (events, results) = wm.run_commands(line);
    for result in results {
        let error = result.expect_err(line).to_string();
        assert!(
            error.contains(why) && !error.contains('\n'),
            "{line}: {error}"
        );
    }
    let quiet = events.iter().all(|e| matches!(e, WmEvent::News { .. }));
    assert!(quiet, "{line}: {events:?}");
    assert!(before.structural_eq(&WmSnapshot::capture(wm)), "{line}");
}

#[test]
fn what_a_layout_does_not_show_cannot_be_changed_there() {
    for layout in FLAT {
        let mut wm = desk(1);
        run(&mut wm, "open a; open b; splitv; open c");
        let places = ["a", "b", "c"].map(|w| rect(&wm, w));
        run(&mut wm, &format!("poise_engine {layout}"));
        for (line, what) in [
            ("layout tabbed", "tabs are"),
            ("layout stacking", "stacks are"),
            ("splitv; splith; split toggle; split none", "splits are"),
            ("layout splitv; layout toggle; layout default", "splits are"),
            ("[title=a] layout tabbed", "tabs are"),
            ("focus parent; layout tabbed", "tabs are"),
        ] {
            let line = line.strip_prefix("focus parent; ").map_or(line, |rest| {
                run(&mut wm, "focus parent");
                rest
            });
            let why = format!("{what} not shown in {layout}; poise_engine manual shows them");
            refused(&mut wm, line, &why);
        }
        run(&mut wm, "poise_engine manual");
        assert_eq!(["a", "b", "c"].map(|w| rect(&wm, w)), places, "{layout}");
        // There the same command does it.
        run(&mut wm, "[title=c] focus; layout tabbed");
        assert_eq!(wm.visible_tab_bars().len(), 1);
    }
}

#[test]
fn an_empty_workspace_keeps_what_it_does_not_show() {
    let mut wm = desk(1);
    run(&mut wm, "poise_engine dwindle");
    refused(&mut wm, "layout tabbed; splitv", "not shown in dwindle");
}

#[test]
fn tabs_that_are_seen_can_be_changed_in_every_layout() {
    for layout in FLAT {
        // In a group that floats.
        let mut wm = desk(1);
        run(
            &mut wm,
            &format!(
                "poise_engine {layout}; open a; open b; floating enable; splith; layout tabbed; open c"
            ),
        );
        assert_eq!(wm.visible_tab_bars().len(), 1, "{layout}");
        run(&mut wm, "layout splitv");
        assert_eq!(wm.visible_tab_bars().len(), 0, "{layout}");

        // In a fullscreen one, but not around it.
        let mut wm = desk(1);
        run(
            &mut wm,
            &format!(
                "open a; open b; splitv; open c; focus parent; poise_engine {layout}; \
                 fullscreen enable; focus child; layout tabbed"
            ),
        );
        assert_eq!(wm.visible_tab_bars().len(), 1, "{layout}");
        run(&mut wm, "focus parent");
        refused(&mut wm, "layout tabbed; splitv", "not shown in");
        refused(&mut wm, "[title=a] layout tabbed", "tabs are not shown in");

        // A window that is fullscreen shows nothing of what is around it.
        let mut wm = desk(1);
        run(
            &mut wm,
            &format!("poise_engine {layout}; open a; open b; fullscreen enable"),
        );
        refused(&mut wm, "layout tabbed; splitv", "not shown in");
    }
}

#[test]
fn focus_parent_goes_to_a_group_that_is_seen_to_be_larger() {
    for layout in FLAT {
        let mut wm = desk(1);
        // H[a V[b H[c]]]
        run(&mut wm, "open a; open b; splitv; open c; splith");
        run(&mut wm, &format!("poise_engine {layout}; focus parent"));
        let windows = |wm: &WmState| leaves(wm, wm.focused_node.expect("a focus"));
        assert_eq!(windows(&wm), 2, "{layout}");
        run(&mut wm, "focus parent");
        assert_eq!(windows(&wm), 3, "{layout}");
        run(&mut wm, "focus child; focus child");
        assert_eq!(focused(&wm), "c", "{layout}");

        let mut wm = desk(1);
        run(&mut wm, &format!("poise_engine {layout}; open a"));
        refused(&mut wm, "focus parent", "no larger group");
    }
}

#[test]
fn a_window_goes_to_a_mark_or_trades_places_only_in_what_is_shown() {
    for layout in FLAT {
        let mut wm = desk(1);
        run(&mut wm, "open a; mark a; open b; splitv; open c");
        let places = ["a", "b", "c"].map(|w| rect(&wm, w));
        run(
            &mut wm,
            &format!(
                "poise_engine {layout}; move container to mark a; swap container with mark a; \
                 move container to workspace 1; poise_engine manual"
            ),
        );
        assert_eq!(["a", "b", "c"].map(|w| rect(&wm, w)), places, "{layout}");
    }
}

#[test]
fn undo_goes_back_over_a_refused_command_and_a_switch_of_the_layout() {
    let mut wm = desk(1);
    run(&mut wm, "open a; open b");
    let step = |wm: &mut WmState, line: &str| {
        let commands = poise_wm::parse_sway_commands(line).expect("a command");
        wm.apply_transaction(line, commands).checkpoint_id.is_some()
    };
    assert!(step(&mut wm, "layout tabbed"));
    assert!(step(&mut wm, "poise_engine dwindle"));
    assert!(!step(&mut wm, "layout splitv"));
    assert!(!step(&mut wm, "splitv"));
    run(&mut wm, "poise_undo");
    assert_eq!(wm.visible_tab_bars().len(), 1);
    run(&mut wm, "poise_undo");
    assert_eq!(wm.visible_tab_bars().len(), 0);
    assert_eq!(in_order(&wm), "a b");
}

#[test]
fn a_word_for_another_layout_changes_nothing() {
    let words = [
        ("preselect left", "dwindle"),
        ("toggle_split", "dwindle"),
        ("swap_split", "dwindle"),
        ("balance", "dwindle"),
        ("column_width cycle", "scrolling"),
        ("consume left", "scrolling"),
        ("expel", "scrolling"),
        ("center", "scrolling"),
        ("promote", "master-stack"),
        ("master_ratio 70", "master-stack"),
        ("master_count 2", "master-stack"),
        ("stack_zoom on", "master-stack"),
    ];
    for layout in ["manual", "master-stack", "scrolling", "dwindle"] {
        let mut wm = desk(1);
        run(
            &mut wm,
            &format!("poise_engine {layout}; open a; open b; open c"),
        );
        for (word, _) in words.iter().filter(|(_, of)| *of != layout) {
            refused(
                &mut wm,
                &format!("poise_layout {word}"),
                "has no such command",
            );
        }
        // Nor does its own while something else covers it.
        run(&mut wm, "fullscreen enable");
        for (word, _) in words
            .iter()
            .filter(|(word, of)| *of == layout && *word != "center")
        {
            refused(&mut wm, &format!("poise_layout {word}"), "fullscreen");
        }
    }
}
