//! Single cases of the layouts with an order of their own: what a key, a switch of layout and a
//! screen beside them do.

use poise_math::Rect;
use poise_wm::{WindowId, WmState};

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
