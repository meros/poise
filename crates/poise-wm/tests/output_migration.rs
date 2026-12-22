//! Tier 1: workspace migration policy on output unplug / disable / replug (Sway semantics).

use poise_math::Rect;
use poise_wm::{OutputId, WmCommand, WmState, WorkspaceId};
use proptest::prelude::*;

fn ws_named(wm: &WmState, name: &str) -> WorkspaceId {
    wm.workspaces
        .values()
        .find(|w| w.name == name)
        .map(|w| w.id)
        .expect("workspace exists")
}

fn output_named(wm: &WmState, name: &str) -> Option<OutputId> {
    wm.find_output_by_name(name)
}

fn laptop_plus_external() -> (WmState, OutputId, OutputId) {
    let mut wm = WmState::new();
    let (edp, _) = wm.add_output("eDP-1", Rect::new(0.0, 0.0, 1920.0, 1200.0), 1.0);
    let (dp, _) = wm.add_output("DP-1", Rect::new(1920.0, 0.0, 2560.0, 1440.0), 1.0);
    (wm, edp, dp)
}

#[test]
fn lid_close_moves_workspaces_to_external_and_back_on_lid_open() {
    let (mut wm, edp, dp) = laptop_plus_external();
    // ws 1 on eDP-1 (with a window), ws 2 on DP-1; open ws 3 on eDP-1 too.
    wm.apply(WmCommand::FocusOutput(edp));
    let (w1, _) = wm.open_window("term", "foot");
    wm.apply(WmCommand::FocusWorkspace("3".into()));
    let (w3, _) = wm.open_window("browser", "firefox");
    wm.apply(WmCommand::FocusWorkspace("1".into()));
    assert_eq!(wm.workspaces[&ws_named(&wm, "3")].output, Some(edp));

    // Lid closes: eDP-1 disabled.
    wm.remove_output(edp);
    wm.check_invariants().unwrap();
    for name in ["1", "2", "3"] {
        assert_eq!(
            wm.workspaces[&ws_named(&wm, name)].output,
            Some(dp),
            "{name}"
        );
    }
    assert_eq!(wm.focused_output, Some(dp));
    // The external output keeps showing what it showed.
    assert_eq!(wm.outputs[&dp].active_workspace, ws_named(&wm, "2"));
    assert!(wm.window_to_node.contains_key(&w1));
    assert!(wm.window_to_node.contains_key(&w3));

    // Lid opens: eDP-1 back (new OutputId), its workspaces return, ws 1 visible again.
    let (edp2, _) = wm.add_output("eDP-1", Rect::new(0.0, 0.0, 1920.0, 1200.0), 1.0);
    wm.check_invariants().unwrap();
    assert_eq!(wm.workspaces[&ws_named(&wm, "1")].output, Some(edp2));
    assert_eq!(wm.workspaces[&ws_named(&wm, "3")].output, Some(edp2));
    assert_eq!(wm.workspaces[&ws_named(&wm, "2")].output, Some(dp));
    assert_eq!(wm.outputs[&edp2].active_workspace, ws_named(&wm, "1"));
    assert_eq!(wm.outputs[&dp].active_workspace, ws_named(&wm, "2"));
    assert!(wm.workspace_home.is_empty());
    // No stray workspace was created for the returning output.
    assert_eq!(wm.workspaces.len(), 3);
}

#[test]
fn unplugging_external_moves_its_visible_workspace_off_without_stealing_focus_view() {
    let (mut wm, edp, dp) = laptop_plus_external();
    wm.apply(WmCommand::FocusOutput(dp));
    wm.open_window("music", "spotify");
    wm.apply(WmCommand::FocusOutput(edp));
    let before_active = wm.outputs[&edp].active_workspace;

    wm.remove_output(dp);
    wm.check_invariants().unwrap();
    assert_eq!(wm.workspaces[&ws_named(&wm, "2")].output, Some(edp));
    assert_eq!(wm.outputs[&edp].active_workspace, before_active);
    assert_eq!(wm.focused_output, Some(edp));

    // When the workspace's returning output owned the laptop's visible workspace, the laptop
    // gets another of its own workspaces.
    wm.apply(WmCommand::FocusWorkspace("2".into()));
    assert_eq!(wm.outputs[&edp].active_workspace, ws_named(&wm, "2"));
    let (dp2, _) = wm.add_output("DP-1", Rect::new(1920.0, 0.0, 2560.0, 1440.0), 1.0);
    wm.check_invariants().unwrap();
    assert_eq!(wm.workspaces[&ws_named(&wm, "2")].output, Some(dp2));
    assert_eq!(wm.outputs[&edp].active_workspace, ws_named(&wm, "1"));
}

#[test]
fn a_focused_empty_workspace_that_goes_home_stays_in_view() {
    let (mut wm, edp, dp) = laptop_plus_external();
    wm.apply(WmCommand::FocusOutput(dp));
    let (a, _) = wm.open_window("a", "a");
    wm.apply(WmCommand::FocusWorkspace("4".into()));
    wm.open_window("b", "b");
    wm.remove_output(dp);
    // On the laptop the user goes to workspace 2 and closes its last window.
    wm.apply(WmCommand::FocusWorkspace("2".into()));
    wm.close_window(a);
    let ws2 = ws_named(&wm, "2");
    assert_eq!(wm.outputs[&edp].active_workspace, ws2);

    let (dp2, _) = wm.add_output("DP-1", Rect::new(1920.0, 0.0, 2560.0, 1440.0), 1.0);
    wm.check_invariants().unwrap();
    // It goes home and is shown there with the focus, instead of the one DP-1 showed last.
    assert_eq!(wm.workspaces[&ws2].output, Some(dp2));
    assert_eq!(wm.outputs[&dp2].active_workspace, ws2);
    assert_eq!(wm.focused_output, Some(dp2));
    assert_eq!(wm.workspaces[&ws_named(&wm, "4")].output, Some(dp2));
    assert_eq!(wm.outputs[&edp].active_workspace, ws_named(&wm, "1"));
    // Shown, it survives the next command.
    wm.apply(WmCommand::FocusOutput(edp));
    assert_eq!(wm.find_workspace_by_name("2"), Some(ws2));
}

#[test]
fn explicit_move_to_output_forgets_hotplug_home() {
    let (mut wm, edp, dp) = laptop_plus_external();
    wm.remove_output(dp);
    let ws2 = ws_named(&wm, "2");
    assert_eq!(
        wm.workspace_home.get(&ws2).map(String::as_str),
        Some("DP-1")
    );
    wm.apply(WmCommand::FocusWorkspace("2".into()));
    wm.apply(WmCommand::MoveWorkspaceToOutput("eDP-1".into()));
    assert!(!wm.workspace_home.contains_key(&ws2));
    wm.add_output("DP-1", Rect::new(1920.0, 0.0, 2560.0, 1440.0), 1.0);
    assert_eq!(wm.workspaces[&ws2].output, Some(edp));
    wm.check_invariants().unwrap();
}

#[test]
fn moving_visible_workspace_away_gives_source_output_a_workspace() {
    let (mut wm, edp, dp) = laptop_plus_external();
    wm.apply(WmCommand::FocusOutput(edp));
    wm.apply(WmCommand::MoveWorkspaceToOutput("DP-1".into()));
    let edp_active = wm.outputs[&edp].active_workspace;
    assert_eq!(wm.workspaces[&edp_active].output, Some(edp));
    assert_eq!(wm.outputs[&dp].active_workspace, ws_named(&wm, "1"));
    wm.check_invariants().unwrap();
}

#[test]
fn removing_every_output_then_replugging_adopts_orphans() {
    let (mut wm, edp, dp) = laptop_plus_external();
    wm.open_window("a", "a");
    wm.remove_output(edp);
    wm.remove_output(dp);
    assert!(wm.outputs.is_empty());
    let (hdmi, _) = wm.add_output("HDMI-A-1", Rect::new(0.0, 0.0, 1920.0, 1080.0), 1.0);
    wm.check_invariants().unwrap();
    for ws in wm.workspaces.values() {
        assert_eq!(ws.output, Some(hdmi));
    }
    assert_eq!(wm.focused_output, Some(hdmi));
    // Homes are kept, so the original outputs still reclaim their workspaces later.
    let (dp2, _) = wm.add_output("DP-1", Rect::new(1920.0, 0.0, 2560.0, 1440.0), 1.0);
    assert_eq!(wm.workspaces[&ws_named(&wm, "2")].output, Some(dp2));
    assert!(output_named(&wm, "eDP-1").is_none());
}

#[derive(Debug, Clone)]
enum Op {
    Plug(usize),
    Unplug(usize),
    OpenWindow,
    FocusWorkspace(u8),
    MoveWorkspaceTo(usize),
    FocusOutput(usize),
}

const NAMES: [&str; 3] = ["eDP-1", "DP-1", "HDMI-A-1"];

fn op_strategy() -> impl Strategy<Value = Op> {
    prop_oneof![
        (0..3usize).prop_map(Op::Plug),
        (0..3usize).prop_map(Op::Unplug),
        Just(Op::OpenWindow),
        (1..6u8).prop_map(Op::FocusWorkspace),
        (0..3usize).prop_map(Op::MoveWorkspaceTo),
        (0..3usize).prop_map(Op::FocusOutput),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// Arbitrary plug/unplug/workspace sequences never lose windows, never leave a workspace on
    /// a dead output while any output exists, and every output shows one of its own workspaces.
    #[test]
    fn hotplug_sequences_preserve_invariants(ops in proptest::collection::vec(op_strategy(), 1..40)) {
        let mut wm = WmState::new();
        wm.add_output(NAMES[0], Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let mut windows = 0usize;
        for op in ops {
            match op {
                Op::Plug(i) => {
                    if output_named(&wm, NAMES[i]).is_none() {
                        wm.add_output(NAMES[i], Rect::new(1280.0 * i as f32, 0.0, 1280.0, 720.0), 1.0);
                    }
                }
                Op::Unplug(i) => {
                    if let Some(id) = output_named(&wm, NAMES[i]) {
                        wm.remove_output(id);
                    }
                }
                Op::OpenWindow => {
                    if !wm.outputs.is_empty() {
                        wm.open_window("w", "app");
                        windows += 1;
                    }
                }
                Op::FocusWorkspace(n) => {
                    if !wm.outputs.is_empty() {
                        wm.apply(WmCommand::FocusWorkspace(n.to_string()));
                    }
                }
                Op::MoveWorkspaceTo(i) => {
                    wm.apply(WmCommand::MoveWorkspaceToOutput(NAMES[i].to_string()));
                }
                Op::FocusOutput(i) => {
                    if let Some(id) = output_named(&wm, NAMES[i]) {
                        wm.apply(WmCommand::FocusOutput(id));
                    }
                }
            }
            prop_assert!(wm.check_invariants().is_ok(), "{:?}", wm.check_invariants());
            prop_assert_eq!(wm.window_to_node.len(), windows);
            if !wm.outputs.is_empty() {
                for ws in wm.workspaces.values() {
                    prop_assert!(ws.output.is_some_and(|o| wm.outputs.contains_key(&o)));
                }
                for out in wm.outputs.values() {
                    prop_assert_eq!(wm.workspaces[&out.active_workspace].output, Some(out.id));
                }
                prop_assert!(wm.focused_output.is_some_and(|o| wm.outputs.contains_key(&o)));
            }
        }
    }

    /// Unplugging an output and plugging it straight back restores exactly the previous
    /// workspace-to-output assignment and visible workspaces.
    #[test]
    fn unplug_replug_roundtrip_restores_assignment(
        victim in 0..3usize,
        extra_ws in proptest::collection::vec((0..3usize, 1..9u8), 0..8),
    ) {
        let mut wm = WmState::new();
        for (i, name) in NAMES.iter().enumerate() {
            wm.add_output(*name, Rect::new(1280.0 * i as f32, 0.0, 1280.0, 720.0), 1.0);
        }
        for (out, n) in extra_ws {
            let id = output_named(&wm, NAMES[out]).unwrap();
            wm.apply(WmCommand::FocusOutput(id));
            wm.apply(WmCommand::FocusWorkspace(n.to_string()));
        }
        let snapshot = |wm: &WmState| -> Vec<(String, Option<String>, bool)> {
            wm.workspaces.values().map(|ws| {
                let out = ws.output.and_then(|o| wm.outputs.get(&o));
                (
                    ws.name.clone(),
                    out.map(|o| o.name.clone()),
                    out.is_some_and(|o| o.active_workspace == ws.id),
                )
            }).collect()
        };
        let before = snapshot(&wm);
        let id = output_named(&wm, NAMES[victim]).unwrap();
        wm.remove_output(id);
        wm.add_output(NAMES[victim], Rect::new(1280.0 * victim as f32, 0.0, 1280.0, 720.0), 1.0);
        prop_assert_eq!(snapshot(&wm), before);
        prop_assert!(wm.check_invariants().is_ok());
    }
}
