//! Layout engines with their own state: master-stack and the scrolling strip, beside the manual
//! tree, which must behave exactly as before.

use poise_math::Rect;
use poise_wm::{LayoutEngineKind, WindowId, WmCommand, WmState};

/// One output of 1000x500 and `n` windows, the last one focused.
fn desk(n: usize) -> (WmState, Vec<WindowId>) {
    let mut wm = WmState::new();
    wm.add_output("O0".to_string(), Rect::new(0.0, 0.0, 1000.0, 500.0), 1.0);
    let windows = (0..n)
        .map(|i| wm.open_window(format!("w{i}"), "app").0)
        .collect();
    (wm, windows)
}

fn run(wm: &mut WmState, command: &str) -> Result<(), String> {
    let (_, results) = wm.run_commands(command);
    results
        .into_iter()
        .try_for_each(|r| r.map(|_| ()).map_err(|e| e.to_string()))
}

fn active_workspace(wm: &WmState) -> &poise_wm::Workspace {
    &wm.workspaces[&wm.active_workspace_id().expect("a workspace")]
}

#[test]
fn a_manual_tree_workspace_serializes_as_before() {
    let (wm, _) = desk(2);
    let json = serde_json::to_value(active_workspace(&wm)).expect("serializes");
    assert!(json.get("engine_state").is_none(), "{json}");
    let back: poise_wm::Workspace = serde_json::from_value(json).expect("deserializes");
    assert_eq!(&back, active_workspace(&wm));
}

#[test]
fn engine_state_round_trips_through_serde() {
    let (mut wm, _) = desk(2);
    wm.apply(WmCommand::SetWorkspaceEngine(LayoutEngineKind::MasterStack));
    let id = wm.active_workspace_id().expect("a workspace");
    wm.workspaces
        .get_mut(&id)
        .expect("workspace")
        .engine_state
        .master_stack
        .master_ratio = 0.7;
    let json = serde_json::to_string(&wm.workspaces[&id]).expect("serializes");
    assert!(json.contains("engine_state"), "{json}");
    let back: poise_wm::Workspace = serde_json::from_str(&json).expect("deserializes");
    assert_eq!(back, wm.workspaces[&id]);
}

#[test]
fn master_stack_focus_move_and_resize_go_through_the_engine() {
    let (mut wm, w) = desk(3);
    run(&mut wm, "poise_engine master-stack").unwrap();
    // Flat order: w0 is the master, w1 and w2 the stack.
    assert_eq!(wm.window_rect(w[0]).unwrap().x, 0.0);
    assert_eq!(wm.focused_window(), Some(w[2]));
    run(&mut wm, "focus up").unwrap();
    assert_eq!(wm.focused_window(), Some(w[1]));
    // The keys go to what lies there: left of the whole stack is the master.
    run(&mut wm, "focus left").unwrap();
    assert_eq!(wm.focused_window(), Some(w[0]));
    // `move` trades places with that, here the one of the stack that had the focus last.
    run(&mut wm, "move right").unwrap();
    assert_eq!(wm.focused_window(), Some(w[0]));
    assert!(wm.window_rect(w[0]).unwrap().x > 0.0);
    assert_eq!(wm.window_rect(w[1]).unwrap().x, 0.0);
    // Height in the stack is set by the engine.
    let err = run(&mut wm, "resize grow height 10 ppt").unwrap_err();
    assert!(err.contains("master-stack"), "{err}");
}

fn rects(wm: &WmState, windows: &[WindowId]) -> Vec<Rect> {
    windows
        .iter()
        .map(|w| wm.window_rect(*w).expect("placed"))
        .collect()
}

fn configured(events: &[poise_wm::WmEvent]) -> Vec<WindowId> {
    events
        .iter()
        .filter_map(|e| match e {
            poise_wm::WmEvent::ConfigureRequested { window, .. } => Some(*window),
            _ => None,
        })
        .collect()
}

fn strip(wm: &WmState) -> &poise_wm::ScrollingLayout {
    &active_workspace(wm).engine_state.scrolling
}

#[test]
fn master_count_and_ratio_are_state_of_the_engine() {
    let (mut wm, w) = desk(4);
    run(&mut wm, "poise_engine master-stack").unwrap();
    run(&mut wm, "poise_layout master_count +1").unwrap();
    let r = rects(&wm, &w);
    // Two masters share the left column, two windows the right one.
    assert_eq!(r[0].x, r[1].x);
    assert!(r[1].y > r[0].y);
    assert_eq!(r[2].x, r[3].x);
    assert!(r[2].x > r[0].x);
    run(&mut wm, "poise_layout master_ratio 70").unwrap();
    let ratio = active_workspace(&wm).engine_state.master_stack.master_ratio;
    assert!((ratio - 0.7).abs() < 1e-6, "{ratio}");
    assert!((wm.window_rect(w[0]).unwrap().w - 700.0).abs() < 1.0);
    // `resize` of a master window moves the edge between the columns.
    run(&mut wm, "[title=w0] focus").unwrap();
    run(&mut wm, "resize shrink width 10 ppt").unwrap();
    let ratio = active_workspace(&wm).engine_state.master_stack.master_ratio;
    assert!((ratio - 0.6).abs() < 1e-5, "{ratio}");
    // The state is kept when the workspace goes back to the manual tree and returns.
    run(&mut wm, "poise_engine manual").unwrap();
    run(&mut wm, "poise_engine master-stack").unwrap();
    assert_eq!(
        active_workspace(&wm).engine_state.master_stack.master_count,
        2
    );
    // Commands of another engine are refused.
    assert!(run(&mut wm, "poise_layout scroll 100").is_err());
}

#[test]
fn promote_makes_the_focused_window_the_master() {
    let (mut wm, w) = desk(4);
    assert!(run(&mut wm, "poise_layout promote").is_err(), "manual tree");
    run(&mut wm, "poise_engine master-stack").unwrap();
    let before = rects(&wm, &w);
    // Only the two trade places, and the focus stays with the window.
    run(&mut wm, "poise_layout promote").unwrap();
    assert_eq!(wm.focused_window(), Some(w[3]));
    let now = rects(&wm, &w);
    assert_eq!(now, [before[3], before[1], before[2], before[0]]);
    // The master has nowhere to go.
    run(&mut wm, "poise_layout promote").unwrap();
    assert_eq!(rects(&wm, &w), now);
    // Picked by its title from the stack, whatever has the focus.
    run(&mut wm, "[title=w1] focus; poise_layout promote").unwrap();
    assert_eq!(wm.window_rect(w[1]), Some(before[0]));
    wm.check_invariants().unwrap();
    // A floating or fullscreen window is not in the stack.
    run(&mut wm, "[title=w2] focus; fullscreen enable").unwrap();
    assert!(run(&mut wm, "poise_layout promote").is_err());
    run(&mut wm, "fullscreen disable; floating enable").unwrap();
    assert!(run(&mut wm, "poise_layout promote").is_err());
}

#[test]
fn the_stack_zooms_out_in_its_place() {
    let (mut wm, w) = desk(3);
    run(&mut wm, "poise_engine master-stack").unwrap();
    let before = rects(&wm, &w);
    let frames = |wm: &WmState| w.iter().map(|w| wm.frame_rect(*w).unwrap()).collect();
    assert_eq!(before, frames(&wm) as Vec<Rect>);
    run(&mut wm, "poise_layout stack_zoom toggle").unwrap();
    // The places stay, and what is laid out in those of the stack is twice as large.
    assert_eq!(rects(&wm, &w), before);
    let zoomed: Vec<Rect> = frames(&wm);
    assert_eq!(zoomed[0], before[0]);
    for i in 1..3 {
        assert_eq!(zoomed[i].center(), before[i].center());
        assert!((zoomed[i].w - 2.0 * before[i].w).abs() < 0.01);
        assert!((zoomed[i].h - 2.0 * before[i].h).abs() < 0.01);
    }
    // Who is promoted is at full size, and who was the master is not.
    run(&mut wm, "poise_layout promote").unwrap();
    assert_eq!(wm.frame_rect(w[2]), Some(before[0]));
    assert_eq!(wm.frame_rect(w[0]), Some(zoomed[2]));
    // Nor is one that covers the screen, and a layout without a stack zooms nothing.
    run(&mut wm, "[title=w1] focus; fullscreen enable").unwrap();
    assert_eq!(wm.frame_rect(w[1]), wm.window_rect(w[1]));
    run(&mut wm, "fullscreen disable; poise_engine manual").unwrap();
    assert_eq!(rects(&wm, &w), frames(&wm) as Vec<Rect>);
    assert!(run(&mut wm, "poise_layout stack_zoom toggle").is_err());
}

#[test]
fn engine_state_is_undone_with_the_rest() {
    let (mut wm, _) = desk(3);
    run(&mut wm, "poise_engine master-stack").unwrap();
    run(&mut wm, "poise_layout master_count 2").unwrap();
    let three = poise_wm::parse_sway_commands("poise_layout master_count 3").unwrap();
    wm.apply_transaction("three masters", three);
    assert_eq!(
        active_workspace(&wm).engine_state.master_stack.master_count,
        3
    );
    wm.undo().expect("a checkpoint");
    assert_eq!(
        active_workspace(&wm).engine_state.master_stack.master_count,
        2
    );
}

#[test]
fn the_strip_gives_windows_their_own_width() {
    let (mut wm, w) = desk(3);
    run(&mut wm, "poise_engine scrolling").unwrap();
    // Half the output each, side by side, wider together than the output.
    let r = rects(&wm, &w);
    assert_eq!(r.iter().map(|r| r.w).collect::<Vec<_>>(), [500.0; 3]);
    assert_eq!(
        r.iter().map(|r| r.x).collect::<Vec<_>>(),
        [0.0, 500.0, 1000.0]
    );
    // The focused last column is in view.
    assert_eq!(strip(&wm).viewport, 500.0);

    // A new window opens right of the focused one; nobody else changes size.
    run(&mut wm, "focus left").unwrap();
    run(&mut wm, "focus left").unwrap();
    assert_eq!(strip(&wm).viewport, 0.0);
    let (new, events) = wm.open_window("new", "app");
    assert_eq!(configured(&events), [new]);
    let order: Vec<WindowId> = strip(&wm).columns.iter().map(|c| c.windows[0]).collect();
    assert_eq!(order, [w[0], new, w[1], w[2]]);
    assert_eq!(wm.window_rect(new).unwrap().x, 500.0);
    assert_eq!(wm.window_rect(w[2]).unwrap().x, 1500.0);
}

fn widths(wm: &WmState, windows: &[WindowId]) -> Vec<f32> {
    rects(wm, windows).iter().map(|r| r.w.round()).collect()
}

#[test]
fn an_only_column_fills_the_output_until_a_second_one_opens() {
    let (mut wm, w) = desk(1);
    run(&mut wm, "poise_engine scrolling").unwrap();
    let full = Rect::new(0.0, 0.0, 1000.0, 500.0);
    assert_eq!(wm.window_rect(w[0]), Some(full));
    // Growing it does nothing, so it is not a width set by hand either.
    run(&mut wm, "poise_layout column_width +10").unwrap();
    let (second, events) = wm.open_window("second", "app");
    assert_eq!(widths(&wm, &[w[0], second]), [500.0, 500.0]);
    assert!(configured(&events).contains(&w[0]), "told its new size");
    // Closing, floating and moving away all leave it alone again.
    wm.close_window(second);
    assert_eq!(wm.window_rect(w[0]), Some(full));
    let (third, _) = wm.open_window("third", "app");
    run(&mut wm, "floating enable").unwrap();
    assert_eq!(wm.window_rect(w[0]), Some(full));
    run(&mut wm, "floating disable").unwrap();
    assert_eq!(widths(&wm, &[w[0], third]), [500.0, 500.0]);
    run(&mut wm, "move container to workspace 3").unwrap();
    assert_eq!(wm.window_rect(w[0]), Some(full));
    // Two windows in the only column share its height, over the whole width.
    run(&mut wm, "[title=third] move container to workspace 1").unwrap();
    run(&mut wm, "[title=third] focus; poise_layout consume left").unwrap();
    assert_eq!(strip(&wm).columns.len(), 1);
    assert_eq!(widths(&wm, &[w[0], third]), [1000.0, 1000.0]);
    run(&mut wm, "poise_layout expel").unwrap();
    assert_eq!(widths(&wm, &[w[0], third]), [500.0, 500.0]);
}

#[test]
fn an_only_column_keeps_a_width_set_by_hand() {
    // What sets it, and the width it gives, from a column that fills the output.
    for (command, width) in [
        ("poise_layout column_width 50ppt", 500.0),
        ("poise_layout column_width 700px", 700.0),
        ("poise_layout column_width 100ppt", 1000.0),
        ("poise_layout column_width cycle", 333.0),
        ("poise_layout column_width -10", 900.0),
        ("resize shrink width 20 ppt", 800.0),
        ("resize set width 60 ppt", 600.0),
    ] {
        let (mut wm, w) = desk(1);
        run(&mut wm, "poise_engine scrolling").unwrap();
        run(&mut wm, command).unwrap();
        assert_eq!(widths(&wm, &w), [width], "{command}");
        let (second, _) = wm.open_window("second", "app");
        assert_eq!(widths(&wm, &[w[0], second]), [width, 500.0], "{command}");
        wm.close_window(second);
        assert_eq!(widths(&wm, &w), [width], "{command}, alone again");
        // The live switch carries it.
        let text = serde_json::to_string(strip(&wm)).expect("serializes");
        let back: poise_wm::ScrollingLayout = serde_json::from_str(&text).expect("deserializes");
        assert_eq!(&back, strip(&wm), "{command}");
    }
}

#[test]
fn scrolling_changes_no_rect_and_settles_on_a_column() {
    let (mut wm, w) = desk(4);
    run(&mut wm, "poise_engine scrolling").unwrap();
    run(&mut wm, "[title=w0] focus").unwrap();
    let before = rects(&wm, &w);
    let (events, results) = wm.run_commands("poise_layout scroll 300");
    assert!(results.iter().all(Result::is_ok));
    assert!(configured(&events).is_empty());
    assert!(strip(&wm).held);
    assert_eq!(strip(&wm).viewport, 300.0);
    let (events, _) = wm.run_commands("poise_layout scroll 400");
    assert!(configured(&events).is_empty());
    assert_eq!(rects(&wm, &w), before);
    // Let go at 700: column 1 starts at 500 and column 2 at 1000; 500 is nearer.
    run(&mut wm, "poise_layout scroll end").unwrap();
    assert!(!strip(&wm).held);
    assert_eq!(strip(&wm).viewport, 500.0);
    // w0 scrolled out of view, so the column that is in view now has the focus.
    assert_eq!(wm.focused_window(), Some(w[1]));
    assert_eq!(rects(&wm, &w), before);
}

#[test]
fn columns_change_width_and_take_windows_in() {
    let (mut wm, w) = desk(3);
    run(&mut wm, "poise_engine scrolling").unwrap();
    run(&mut wm, "poise_layout column_width cycle").unwrap();
    assert!((wm.window_rect(w[2]).unwrap().w - 666.666).abs() < 0.1);
    run(&mut wm, "poise_layout column_width 800px").unwrap();
    assert_eq!(wm.window_rect(w[2]).unwrap().w, 800.0);
    run(&mut wm, "resize grow width 10 ppt").unwrap();
    assert_eq!(wm.window_rect(w[2]).unwrap().w, 900.0);
    // w2 joins the column of w1, below it.
    run(&mut wm, "poise_layout consume left").unwrap();
    assert_eq!(strip(&wm).columns.len(), 2);
    let (a, b) = (wm.window_rect(w[1]).unwrap(), wm.window_rect(w[2]).unwrap());
    assert_eq!(a.x, b.x);
    assert!(b.y > a.y);
    run(&mut wm, "focus up").unwrap();
    assert_eq!(wm.focused_window(), Some(w[1]));
    run(&mut wm, "poise_layout expel").unwrap();
    let order = |wm: &WmState| -> Vec<WindowId> {
        strip(wm).columns.iter().map(|c| c.windows[0]).collect()
    };
    assert_eq!(order(&wm), [w[0], w[2], w[1]]);
    // `move` reorders columns in the strip only.
    run(&mut wm, "move left").unwrap();
    assert_eq!(order(&wm), [w[0], w[1], w[2]]);
    assert!(wm.window_rect(w[1]).unwrap().x < wm.window_rect(w[2]).unwrap().x);
    // So does `swap container`.
    run(&mut wm, "[title=w0] mark m; swap container with mark m").unwrap();
    assert_eq!(order(&wm), [w[1], w[0], w[2]]);
}

#[test]
fn engine_commands_parse() {
    use poise_wm::{
        Adjust, ColumnWidth, EngineCommand, ScrollCommand, WidthChange, ZoomChange,
        parse_sway_commands,
    };
    let one = |s: &str| parse_sway_commands(s).map(|mut v| v.remove(0));
    let layout = |c: EngineCommand| Ok(WmCommand::Layout(c));
    assert_eq!(
        one("poise_layout master_count +1"),
        layout(EngineCommand::MasterCount(Adjust::By(1.0)))
    );
    assert_eq!(
        one("poise_layout master_ratio 60"),
        layout(EngineCommand::MasterRatio(Adjust::Set(60.0)))
    );
    for (word, change) in [
        ("toggle", ZoomChange::Toggle),
        ("on", ZoomChange::On),
        ("off", ZoomChange::Off),
        ("40", ZoomChange::To(Adjust::Set(40.0))),
        ("-10", ZoomChange::To(Adjust::By(-10.0))),
    ] {
        assert_eq!(
            one(&format!("poise_layout stack_zoom {word}")),
            layout(EngineCommand::StackZoom(change))
        );
    }
    assert!(one("poise_layout stack_zoom 0").is_err());
    assert_eq!(one("poise_layout promote"), layout(EngineCommand::Promote));
    assert_eq!(
        one("poise_layout column_width 50ppt"),
        layout(EngineCommand::ColumnWidth(WidthChange::Set(
            ColumnWidth::Proportion(0.5)
        )))
    );
    assert_eq!(
        one("poise_layout column_width -10"),
        layout(EngineCommand::ColumnWidth(WidthChange::Grow(-10.0)))
    );
    assert_eq!(
        one("poise_layout scroll -80"),
        layout(EngineCommand::Scroll(ScrollCommand::By(-80.0)))
    );
    assert_eq!(
        one("poise_layout scroll end"),
        layout(EngineCommand::Scroll(ScrollCommand::End))
    );
    assert_eq!(
        one("poise_layout scroll end 1200"),
        layout(EngineCommand::Scroll(ScrollCommand::Fling(1200.0)))
    );
    assert_eq!(
        one("poise_engine scrolling"),
        Ok(WmCommand::SetWorkspaceEngine(LayoutEngineKind::Scrolling))
    );
    assert!(one("poise_layout column_width 0").is_err());
    assert!(one("poise_layout scroll nan").is_err());
    assert!(one("poise_layout dance").is_err());
}

fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect::new(x, y, w, h)
}

/// `n` windows that opened one after the other on a workspace with the dwindle engine.
fn dwindle(n: usize) -> (WmState, Vec<WindowId>) {
    let (mut wm, _) = desk(0);
    run(&mut wm, "poise_engine dwindle").unwrap();
    let windows = (0..n)
        .map(|i| wm.open_window(format!("w{i}"), "app").0)
        .collect();
    (wm, windows)
}

#[test]
fn a_new_window_takes_half_of_the_focused_one_along_its_longer_side() {
    // 1000x500: side by side; then 500x500 is square, 500x250 wide, and 250x250 square.
    let (mut wm, w) = dwindle(4);
    assert_eq!(
        rects(&wm, &w),
        [
            rect(0.0, 0.0, 500.0, 500.0),
            rect(500.0, 0.0, 250.0, 500.0),
            rect(750.0, 0.0, 250.0, 250.0),
            rect(750.0, 250.0, 250.0, 250.0),
        ]
    );
    // It is the focused one that is split, and nobody else is told a new size.
    run(&mut wm, "[title=w0] focus").unwrap();
    let (new, events) = wm.open_window("new", "app");
    let mut told = configured(&events);
    told.sort();
    told.dedup();
    assert_eq!(told, [w[0], new]);
    assert_eq!(wm.window_rect(new), Some(rect(250.0, 0.0, 250.0, 500.0)));
    // Windows that are there when the engine starts lie as if they had opened in it.
    let (mut late, l) = desk(4);
    run(&mut late, "poise_engine dwindle").unwrap();
    let (fresh, f) = dwindle(4);
    assert_eq!(rects(&late, &l), rects(&fresh, &f));
}

#[test]
fn a_closed_window_leaves_its_place_to_its_neighbour() {
    let (mut wm, w) = dwindle(3);
    run(&mut wm, "[title=w1] focus").unwrap();
    // What is left of the right half fills it.
    wm.close_window(w[1]);
    assert_eq!(wm.window_rect(w[2]), Some(rect(500.0, 0.0, 500.0, 500.0)));
    // w2 above w3 in a tall place; they turn when they get all of the wide screen.
    let (mut wm, _) = desk(0);
    run(&mut wm, "poise_engine dwindle").unwrap();
    let a = wm.open_window("a", "app").0;
    run(&mut wm, "poise_layout preselect right").unwrap();
    let b = wm.open_window("b", "app").0;
    run(&mut wm, "resize shrink width 20 ppt").unwrap();
    let c = wm.open_window("c", "app").0;
    assert_eq!(
        rects(&wm, &[b, c]),
        [
            rect(700.0, 0.0, 300.0, 250.0),
            rect(700.0, 250.0, 300.0, 250.0)
        ]
    );
    wm.close_window(a);
    assert_eq!(
        rects(&wm, &[b, c]),
        [rect(0.0, 0.0, 500.0, 500.0), rect(500.0, 0.0, 500.0, 500.0)]
    );
}

#[test]
fn a_split_never_turns_because_of_a_resize_but_with_the_screen() {
    let (mut wm, w) = dwindle(2);
    // The left place gets narrower than it is high, then is split: one above the other.
    run(&mut wm, "[title=w0] focus; resize shrink width 20 ppt").unwrap();
    let new = wm.open_window("new", "app").0;
    assert_eq!(wm.window_rect(new), Some(rect(0.0, 250.0, 300.0, 250.0)));
    run(&mut wm, "resize grow width 40 ppt").unwrap();
    let grown = wm.window_rect(new).unwrap();
    assert!(
        grown.approx_eq(rect(0.0, 250.0, 700.0, 250.0), 0.01),
        "{grown:?}"
    );
    // A portrait screen: the splits that nobody chose lie anew.
    let output = wm.find_output_by_name("O0").expect("output");
    wm.resize_output(output, Rect::new(0.0, 0.0, 500.0, 1000.0));
    let r = wm.window_rect(w[1]).unwrap();
    assert_eq!((r.x, r.w), (0.0, 500.0));
    assert!(r.y > 0.0);
}

#[test]
fn dwindle_focus_goes_straight_across_and_back() {
    // w0 | w1 | (w2 / w3)
    let (mut wm, w) = dwindle(4);
    let mut goes = |command: &str, to: usize| {
        run(&mut wm, command).unwrap();
        assert_eq!(wm.focused_window(), Some(w[to]), "{command}");
    };
    goes("focus left", 1);
    goes("focus left", 0);
    goes("focus right", 1);
    // Both lie beside w1; w3 had the focus last.
    goes("focus right", 3);
    goes("focus up", 2);
    goes("focus left", 1);
    goes("focus right", 2);
    // 2 x 2: from the lower left to the lower right, whatever had the focus there last.
    let (mut wm, w) = dwindle(2);
    run(&mut wm, "poise_layout preselect down").unwrap();
    let lower_right = wm.open_window("lr", "app").0;
    run(&mut wm, "[title=w0] focus; poise_layout preselect down").unwrap();
    let lower_left = wm.open_window("ll", "app").0;
    run(&mut wm, "[title=w1] focus; [title=ll] focus; focus right").unwrap();
    assert_eq!(wm.focused_window(), Some(lower_right));
    run(&mut wm, "focus up; focus left").unwrap();
    assert_eq!(wm.focused_window(), Some(w[0]));
    assert_ne!(lower_left, w[0]);
}

#[test]
fn dwindle_moves_by_trading_places() {
    let (mut wm, w) = dwindle(3);
    let before = rects(&wm, &w);
    run(&mut wm, "move left").unwrap();
    assert_eq!(rects(&wm, &w), [before[0], before[2], before[1]]);
    assert_eq!(wm.focused_window(), Some(w[2]));
    // `swap container` reaches the engine's own order too.
    run(&mut wm, "[title=w0] mark m; swap container with mark m").unwrap();
    assert_eq!(rects(&wm, &w), [before[1], before[2], before[0]]);
    wm.check_invariants().unwrap();
}

#[test]
fn dwindle_resizes_the_nearest_edge_as_far_as_there_is_room() {
    let (mut wm, w) = dwindle(3);
    // w1 | w2 share the right half; the edge between them moves, then the one to w0.
    run(&mut wm, "resize grow left 100 px").unwrap();
    assert_eq!(widths(&wm, &w), [500.0, 150.0, 350.0]);
    run(&mut wm, "[title=w1] focus; resize grow left 100 px").unwrap();
    assert_eq!(widths(&wm, &w), [400.0, 180.0, 420.0]);
    run(&mut wm, "resize set width 300 px").unwrap();
    assert_eq!(widths(&wm, &w), [400.0, 300.0, 300.0]);
    // No window gets smaller than 100 px.
    run(&mut wm, "resize grow width 90 ppt").unwrap();
    assert_eq!(widths(&wm, &w), [400.0, 500.0, 100.0]);
    assert!(run(&mut wm, "resize grow width 10 px").is_err());
    assert!(run(&mut wm, "resize grow height 10 px").is_err());
    run(&mut wm, "poise_layout balance").unwrap();
    assert_eq!(widths(&wm, &w), [333.0, 333.0, 333.0]);
}

#[test]
fn dwindle_commands_change_the_split_of_the_focused_window() {
    let (mut wm, w) = dwindle(2);
    run(&mut wm, "poise_layout swap_split").unwrap();
    assert_eq!(wm.window_rect(w[1]), Some(rect(0.0, 0.0, 500.0, 500.0)));
    run(&mut wm, "poise_layout toggle_split").unwrap();
    assert_eq!(wm.window_rect(w[1]), Some(rect(0.0, 0.0, 1000.0, 250.0)));
    // A side chosen for one window waits for it, and counts once.
    run(&mut wm, "poise_layout preselect left; focus down").unwrap();
    let other = wm.open_window("other", "app").0;
    assert_eq!(
        wm.window_rect(other),
        Some(rect(500.0, 250.0, 500.0, 250.0))
    );
    run(&mut wm, "[title=w1] focus").unwrap();
    let new = wm.open_window("new", "app").0;
    assert_eq!(wm.window_rect(new), Some(rect(0.0, 0.0, 500.0, 250.0)));
    run(&mut wm, "[title=w1] focus").unwrap();
    let next = wm.open_window("next", "app").0;
    assert_eq!(wm.window_rect(next).unwrap().x, 750.0);
    // Taken back; and other engines have none of these.
    run(
        &mut wm,
        "poise_layout preselect up; poise_layout preselect off",
    )
    .unwrap();
    let last = wm.open_window("last", "app").0;
    assert!(wm.window_rect(last).unwrap().x > 750.0);
    assert!(run(&mut wm, "poise_layout promote").is_err());
    assert!(run(&mut wm, "poise_layout preselect sideways").is_err());
    run(&mut wm, "poise_engine scrolling").unwrap();
    assert!(run(&mut wm, "poise_layout balance").is_err());
}

#[test]
fn a_live_switch_carries_the_dwindle_splits() {
    let (mut old, w) = dwindle(4);
    run(
        &mut old,
        "resize grow height 10 ppt; poise_layout preselect up",
    )
    .unwrap();
    let text = serde_json::to_string(&old.session()).expect("serializes");
    let mut new = desk(0).0;
    new.restore_session(serde_json::from_str(&text).expect("deserializes"))
        .unwrap();
    assert_eq!(rects(&new, &w), rects(&old, &w));
    let state = |wm: &WmState| active_workspace(wm).engine_state.dwindle.clone();
    assert_eq!(state(&new), state(&old));
}
