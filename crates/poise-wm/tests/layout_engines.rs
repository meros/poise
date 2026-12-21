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
    run(&mut wm, "focus left").unwrap();
    assert_eq!(wm.focused_window(), Some(w[1]));
    run(&mut wm, "focus up").unwrap();
    assert_eq!(wm.focused_window(), Some(w[0]));
    // `move` trades places in the flat order.
    run(&mut wm, "move right").unwrap();
    assert_eq!(wm.focused_window(), Some(w[0]));
    assert!(wm.window_rect(w[0]).unwrap().x > 0.0);
    assert_eq!(wm.window_rect(w[1]).unwrap().x, 0.0);
    // Height in the stack is set by the engine.
    let err = run(&mut wm, "resize grow height 10 ppt").unwrap_err();
    assert!(err.contains("master-stack"), "{err}");
}
