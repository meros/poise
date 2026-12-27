//! The state as a whole: windows, workspaces, outputs, rules and commands together.

use crate::AgentAnnotation;
use crate::WmCommand;
use crate::WmSnapshot;
use proptest::prelude::*;

use super::*;
use crate::command::{Direction, SplitOrientation};

fn output_power(wm: &WmState, name: &str) -> bool {
    let out = wm.outputs.values().find(|o| o.name == name);
    out.expect("output exists").power
}

fn run(wm: &mut WmState, command: &str) {
    let (commands, error) = crate::command::parse_command_list(command);
    assert!(error.is_none(), "{command}: {error:?}");
    wm.apply_transaction(command, commands);
}

#[test]
fn power_off_keeps_layout_and_survives_undo() {
    let mut wm = WmState::new();
    let (dp, _) = wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
    wm.add_output("DP-2", Rect::new(1280.0, 0.0, 1280.0, 720.0), 1.0);
    let (w1, _) = wm.open_window("a", "app");
    wm.open_window("b", "app");
    let rect = wm.window_rect(w1);
    let ws = wm.outputs[&dp].active_workspace;

    // The checkpoint of this layout change was taken with DP-1 on.
    run(&mut wm, "layout tabbed");
    let depth = wm.history.undo_depth();
    run(&mut wm, "output DP-1 power off");
    assert_eq!(wm.history.undo_depth(), depth, "power makes no undo step");
    assert!(!output_power(&wm, "DP-1"));
    assert!(output_power(&wm, "DP-2"));
    assert_eq!(wm.outputs[&dp].active_workspace, ws);

    assert!(wm.undo().is_some());
    assert!(!output_power(&wm, "DP-1"), "undo must not light a screen");
    assert_eq!(wm.window_rect(w1), rect);
    run(&mut wm, "output DP-1 dpms on");
    assert!(wm.redo().is_some());
    assert!(output_power(&wm, "DP-1"), "redo must not darken a screen");
}

#[test]
fn replugged_output_stays_off_until_power_on() {
    let rect = Rect::new(0.0, 0.0, 1280.0, 720.0);
    let mut wm = WmState::new();
    let (id, _) = wm.add_output("DP-1", rect, 1.0);
    run(&mut wm, "output * power off");
    wm.remove_output(id);
    let (id, _) = wm.add_output("DP-1", rect, 1.0);
    assert!(!output_power(&wm, "DP-1"));

    // `power on` while it is unplugged counts too.
    for on in ["output * power on", "output DP-1 power on"] {
        run(&mut wm, "output DP-1 power off");
        let id = *wm.outputs.keys().next().unwrap_or(&id);
        wm.remove_output(id);
        run(&mut wm, on);
        wm.add_output("DP-1", rect, 1.0);
        assert!(output_power(&wm, "DP-1"), "{on}");
    }
}

#[test]
fn splith_tiles_two_windows_side_by_side() {
    let mut wm = WmState::new();
    wm.add_output("eDP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
    let (w1, _) = wm.open_window("term-1", "foot");
    let (w2, _) = wm.open_window("term-2", "foot");
    assert!(wm.check_invariants().is_ok());

    let r1 = wm.window_rect(w1).expect("w1 rect");
    let r2 = wm.window_rect(w2).expect("w2 rect");
    assert!(r1.approx_eq(Rect::new(0.0, 0.0, 640.0, 720.0), 0.5));
    assert!(r2.approx_eq(Rect::new(640.0, 0.0, 640.0, 720.0), 0.5));
    assert_eq!(wm.focused_window(), Some(w2));
}

#[test]
fn nested_split_and_focus_navigation() {
    let mut wm = WmState::new();
    wm.add_output("DP-1", Rect::new(0.0, 0.0, 1200.0, 800.0), 1.0);
    let (w1, _) = wm.open_window("a", "app");
    let (w2, _) = wm.open_window("b", "app");
    wm.apply(WmCommand::Split(SplitOrientation::Vertical));
    let (w3, _) = wm.open_window("c", "app");
    assert!(wm.check_invariants().is_ok());

    assert!(
        wm.window_rect(w1)
            .unwrap()
            .approx_eq(Rect::new(0.0, 0.0, 600.0, 800.0), 0.5)
    );
    assert!(
        wm.window_rect(w2)
            .unwrap()
            .approx_eq(Rect::new(600.0, 0.0, 600.0, 400.0), 0.5)
    );
    assert!(
        wm.window_rect(w3)
            .unwrap()
            .approx_eq(Rect::new(600.0, 400.0, 600.0, 400.0), 0.5)
    );

    assert_eq!(wm.focused_window(), Some(w3));
    wm.apply(WmCommand::FocusDirection(Direction::Up));
    assert_eq!(wm.focused_window(), Some(w2));
    wm.apply(WmCommand::FocusDirection(Direction::Left));
    assert_eq!(wm.focused_window(), Some(w1));
}

#[test]
fn pluggable_master_stack_layout_works() {
    let mut wm = WmState::new();
    wm.add_output("DP-1", Rect::new(0.0, 0.0, 1000.0, 600.0), 1.0);
    wm.apply(WmCommand::SetWorkspaceEngine(LayoutEngineKind::MasterStack));
    let (w1, _) = wm.open_window("master", "app");
    let (w2, _) = wm.open_window("stack-1", "app");
    let (w3, _) = wm.open_window("stack-2", "app");
    assert!(wm.check_invariants().is_ok());

    assert!(
        wm.window_rect(w1)
            .unwrap()
            .approx_eq(Rect::new(0.0, 0.0, 550.0, 600.0), 0.5)
    );
    assert!(
        wm.window_rect(w2)
            .unwrap()
            .approx_eq(Rect::new(550.0, 0.0, 450.0, 300.0), 0.5)
    );
    assert!(
        wm.window_rect(w3)
            .unwrap()
            .approx_eq(Rect::new(550.0, 300.0, 450.0, 300.0), 0.5)
    );
}

#[test]
fn output_hotplug_migrates_workspaces_cleanly() {
    let mut wm = WmState::new();
    let (out1, _) = wm.add_output("HDMI-1", Rect::new(0.0, 0.0, 1920.0, 1080.0), 1.0);
    let (out2, _) = wm.add_output("DP-1", Rect::new(1920.0, 0.0, 1280.0, 720.0), 1.0);
    let (w1, _) = wm.open_window("kept", "app");
    wm.remove_output(out1);
    assert!(wm.check_invariants().is_ok());
    assert_eq!(wm.focused_output, Some(out2));
    assert!(wm.window_to_node.contains_key(&w1));
}

#[test]
fn workspace_number_and_window_rules_work() {
    let mut wm = WmState::new();
    wm.window_rules.push(WindowRule {
        app_id: Some("pwvucontrol".to_string()),
        floating: Some(true),
        sticky: Some(true),
        ..WindowRule::default()
    });
    wm.add_output("eDP-1", Rect::new(0.0, 0.0, 1920.0, 1080.0), 1.0);
    wm.apply(WmCommand::FocusWorkspaceNumber("17:w3".to_string()));
    assert_eq!(
        wm.workspaces[&wm.active_workspace_id().unwrap()].name,
        "17:w3"
    );
    // Switching by `17` finds existing `17:w3` instead of creating a duplicate!
    wm.apply(WmCommand::FocusWorkspaceNumber("17:renamed".to_string()));
    // (The empty workspace it started on is gone.)
    assert_eq!(wm.workspaces.len(), 1);

    let (w_float, _) = wm.open_window("Volume", "pwvucontrol");
    let container = &wm.containers[&wm.window_to_node[&w_float]];
    assert!(container.floating);
    assert!(container.sticky);
    assert!(wm.check_invariants().is_ok());
}

#[test]
fn transaction_dry_run_undo_redo_and_annotations() {
    let mut wm = WmState::new();
    wm.add_output("DP-1", Rect::new(0.0, 0.0, 1200.0, 800.0), 1.0);
    let (w1, _) = wm.open_window("editor", "code");
    let (w2, _) = wm.open_window("browser", "firefox");
    let (w3, _) = wm.open_window("terminal", "foot");

    let before_snap = WmSnapshot::capture(&wm);
    let cmds = vec![
        WmCommand::FocusWindow(w2),
        WmCommand::MoveToWorkspace("2".to_string()),
        WmCommand::FocusWorkspace("2".to_string()),
        WmCommand::AnnotateWindow {
            window: w2,
            annotation: AgentAnnotation {
                badge: Some("PR".to_string()),
                status: Some("reviewing".to_string()),
                owner: Some("agent-1".to_string()),
                tags: [("pr".to_string(), "42".to_string())].into_iter().collect(),
            },
        },
    ];

    // Dry run returns accurate LayoutDiff without mutating live state.
    let preview = wm.dry_run_transaction(&cmds);
    assert!(preview.changed);
    assert!(WmSnapshot::capture(&wm).structural_eq(&before_snap));
    assert_eq!(wm.history.undo_depth(), 0);
    assert!(wm.window_annotation(w2).unwrap().is_empty());
    assert_eq!(preview.focus_before, Some(w3));
    assert_eq!(preview.focus_after, Some(w2));
    assert_eq!(preview.workspace_changes.len(), 1);
    assert_eq!(preview.workspace_changes[0].after.as_deref(), Some("2"));
    assert!(preview.window_changes.iter().any(|wc| wc.window == w2));

    // Commit transaction atomically.
    let outcome = wm.apply_transaction("move browser to ws2", cmds);
    assert!(outcome.checkpoint_id.is_some());
    assert_eq!(outcome.diff, preview);
    assert_eq!(wm.history.undo_depth(), 1);
    assert_eq!(wm.history.redo_depth(), 0);
    assert_eq!(wm.focused_window(), Some(w2));
    assert_eq!(
        wm.window_annotation(w2).unwrap().badge.as_deref(),
        Some("PR")
    );
    let after_snap = WmSnapshot::capture(&wm);
    assert!(wm.check_invariants().is_ok());

    // Undo restores exact prior state in one step.
    let undone = wm.undo().expect("undo entry");
    assert_eq!(undone.entry.label, "move browser to ws2");
    assert!(WmSnapshot::capture(&wm).structural_eq(&before_snap));
    assert_eq!(wm.history.undo_depth(), 0);
    assert_eq!(wm.history.redo_depth(), 1);
    assert!(wm.window_annotation(w2).unwrap().is_empty());
    assert!(wm.check_invariants().is_ok());

    // Redo restores exact post-transaction state in one step.
    let redone = wm.redo().expect("redo entry");
    assert_eq!(redone.entry.label, "move browser to ws2");
    assert!(WmSnapshot::capture(&wm).structural_eq(&after_snap));
    assert_eq!(wm.history.undo_depth(), 1);
    assert_eq!(wm.history.redo_depth(), 0);
    assert_eq!(
        wm.window_annotation(w2).unwrap().badge.as_deref(),
        Some("PR")
    );
    assert!(wm.check_invariants().is_ok());

    // Verify poise_undo / poise_redo via WmCommand::apply.
    let evs = wm.apply(WmCommand::Undo);
    assert!(
        evs.iter()
            .any(|e| matches!(e, WmEvent::HistoryRestored { is_redo: false, .. }))
    );
    assert!(WmSnapshot::capture(&wm).structural_eq(&before_snap));
    let evs = wm.apply(WmCommand::Redo);
    assert!(
        evs.iter()
            .any(|e| matches!(e, WmEvent::HistoryRestored { is_redo: true, .. }))
    );
    assert!(WmSnapshot::capture(&wm).structural_eq(&after_snap));

    // Ensure w1 is still valid and bounded history evicts oldest.
    assert!(wm.window_rect(w1).is_some());
    wm.history = WmHistory::new(2);
    wm.apply_transaction(
        "t1",
        vec![WmCommand::SetGaps {
            inner: Some(4.0),
            outer: None,
        }],
    );
    wm.apply_transaction(
        "t2",
        vec![WmCommand::SetGaps {
            inner: Some(8.0),
            outer: None,
        }],
    );
    wm.apply_transaction(
        "t3",
        vec![WmCommand::SetGaps {
            inner: Some(12.0),
            outer: None,
        }],
    );
    assert_eq!(wm.history.undo_depth(), 2);
    assert_eq!(wm.history.undo_entries()[0].label, "t2");
    assert_eq!(wm.history.undo_entries()[1].label, "t3");
}

#[derive(Debug, Clone)]
enum TxOp {
    SplitH,
    SplitV,
    FocusDir(Direction),
    MoveDir(Direction),
    ToggleFloat,
    ToggleFullscreen,
    SwitchWs(u8),
    MoveToWs(u8),
    SetLayout(LayoutMode),
    SetGaps(u8),
    MasterStack,
    ManualTree,
}

fn tx_op_strategy() -> impl Strategy<Value = TxOp> {
    prop_oneof![
        Just(TxOp::SplitH),
        Just(TxOp::SplitV),
        Just(TxOp::FocusDir(Direction::Left)),
        Just(TxOp::FocusDir(Direction::Right)),
        Just(TxOp::FocusDir(Direction::Up)),
        Just(TxOp::FocusDir(Direction::Down)),
        Just(TxOp::MoveDir(Direction::Left)),
        Just(TxOp::MoveDir(Direction::Right)),
        Just(TxOp::ToggleFloat),
        Just(TxOp::ToggleFullscreen),
        (1u8..=3).prop_map(TxOp::SwitchWs),
        (1u8..=3).prop_map(TxOp::MoveToWs),
        Just(TxOp::SetLayout(LayoutMode::SplitH)),
        Just(TxOp::SetLayout(LayoutMode::SplitV)),
        Just(TxOp::SetLayout(LayoutMode::Tabbed)),
        Just(TxOp::SetLayout(LayoutMode::Stacked)),
        (0u8..=16).prop_map(TxOp::SetGaps),
        Just(TxOp::MasterStack),
        Just(TxOp::ManualTree),
    ]
}

fn tx_op_to_cmd(op: &TxOp) -> WmCommand {
    match op {
        TxOp::SplitH => WmCommand::Split(SplitOrientation::Horizontal),
        TxOp::SplitV => WmCommand::Split(SplitOrientation::Vertical),
        TxOp::FocusDir(d) => WmCommand::FocusDirection(*d),
        TxOp::MoveDir(d) => WmCommand::MoveDirection(*d),
        TxOp::ToggleFloat => WmCommand::ToggleFloating,
        TxOp::ToggleFullscreen => WmCommand::SetFullscreen {
            enable: None,
            global: false,
        },
        TxOp::SwitchWs(n) => WmCommand::FocusWorkspace(n.to_string()),
        TxOp::MoveToWs(n) => WmCommand::MoveToWorkspace(n.to_string()),
        TxOp::SetLayout(l) => WmCommand::SetLayout(*l),
        TxOp::SetGaps(g) => WmCommand::SetGaps {
            inner: Some(f32::from(*g)),
            outer: None,
        },
        TxOp::MasterStack => WmCommand::SetWorkspaceEngine(LayoutEngineKind::MasterStack),
        TxOp::ManualTree => WmCommand::SetWorkspaceEngine(LayoutEngineKind::ManualTree),
    }
}

proptest! {
    #[test]
    fn transaction_undo_redo_round_trip_and_dry_run_invariants(
        batches in prop::collection::vec(prop::collection::vec(tx_op_strategy(), 1..5), 1..12)
    ) {
        let mut wm = WmState::new();
        wm.add_output("test-0", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        for i in 0..4 {
            let _ = wm.open_window(format!("win-{i}"), format!("app-{i}"));
        }

        let mut snapshots = vec![WmSnapshot::capture(&wm)];

        for (idx, batch) in batches.iter().enumerate() {
            let cmds: Vec<WmCommand> = batch.iter().map(tx_op_to_cmd).collect();
            let before = WmSnapshot::capture(&wm);

            let dry = wm.dry_run_transaction(&cmds);
            prop_assert!(
                WmSnapshot::capture(&wm).structural_eq(&before),
                "dry_run_transaction mutated live state at batch {idx}"
            );

            let outcome = wm.apply_transaction(format!("batch-{idx}"), cmds);
            prop_assert_eq!(outcome.diff, dry);
            prop_assert!(wm.check_invariants().is_ok());

            if outcome.checkpoint_id.is_some() {
                snapshots.push(WmSnapshot::capture(&wm));
            }
        }

        // Undo every committed checkpoint and assert exact restoration at every step.
        for expected in snapshots.iter().rev().skip(1) {
            let step = wm.undo();
            prop_assert!(step.is_some());
            prop_assert!(wm.check_invariants().is_ok());
            prop_assert!(WmSnapshot::capture(&wm).structural_eq(expected));
        }
        prop_assert!(wm.undo().is_none());

        // Redo every checkpoint and assert exact forward replay.
        for expected in snapshots.iter().skip(1) {
            let step = wm.redo();
            prop_assert!(step.is_some());
            prop_assert!(wm.check_invariants().is_ok());
            prop_assert!(WmSnapshot::capture(&wm).structural_eq(expected));
        }
        prop_assert!(wm.redo().is_none());
    }
}

#[derive(Debug, Clone)]
enum Op {
    Open,
    CloseFocused,
    SplitH,
    SplitV,
    FocusDir(Direction),
    MoveDir(Direction),
    ToggleFloat,
    ToggleFullscreen,
    SwitchWs(u8),
    MoveToWs(u8),
    SetLayout(LayoutMode),
    ScratchMove,
    ScratchToggle,
}

fn op_strategy() -> impl Strategy<Value = Op> {
    prop_oneof![
        4 => Just(Op::Open),
        2 => Just(Op::CloseFocused),
        2 => Just(Op::SplitH),
        2 => Just(Op::SplitV),
        2 => prop_oneof![
            Just(Op::FocusDir(Direction::Left)),
            Just(Op::FocusDir(Direction::Right)),
            Just(Op::FocusDir(Direction::Up)),
            Just(Op::FocusDir(Direction::Down)),
        ],
        2 => prop_oneof![
            Just(Op::MoveDir(Direction::Left)),
            Just(Op::MoveDir(Direction::Right)),
            Just(Op::MoveDir(Direction::Up)),
            Just(Op::MoveDir(Direction::Down)),
        ],
        2 => Just(Op::ToggleFloat),
        1 => Just(Op::ToggleFullscreen),
        2 => (1u8..=4).prop_map(Op::SwitchWs),
        2 => (1u8..=4).prop_map(Op::MoveToWs),
        2 => prop_oneof![
            Just(Op::SetLayout(LayoutMode::SplitH)),
            Just(Op::SetLayout(LayoutMode::SplitV)),
            Just(Op::SetLayout(LayoutMode::Tabbed)),
            Just(Op::SetLayout(LayoutMode::Stacked)),
        ],
        1 => Just(Op::ScratchMove),
        1 => Just(Op::ScratchToggle),
    ]
}

proptest! {
    #[test]
    fn arbitrary_wm_operations_preserve_all_invariants(ops in prop::collection::vec(op_strategy(), 1..60)) {
        let mut wm = WmState::new();
        wm.add_output("test-0", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);

        for (i, op) in ops.into_iter().enumerate() {
            match op {
                Op::Open => {
                    let _ = wm.open_window(format!("w-{i}"), "test");
                }
                Op::CloseFocused => {
                    if let Some(w) = wm.focused_window() {
                        wm.close_window(w);
                    }
                }
                Op::SplitH => { wm.apply(WmCommand::Split(SplitOrientation::Horizontal)); }
                Op::SplitV => { wm.apply(WmCommand::Split(SplitOrientation::Vertical)); }
                Op::FocusDir(d) => { wm.apply(WmCommand::FocusDirection(d)); }
                Op::MoveDir(d) => { wm.apply(WmCommand::MoveDirection(d)); }
                Op::ToggleFloat => { wm.apply(WmCommand::ToggleFloating); }
                Op::ToggleFullscreen => { wm.apply(WmCommand::SetFullscreen {
                    enable: None,
                    global: false,
                }); }
                Op::SwitchWs(n) => { wm.apply(WmCommand::FocusWorkspace(n.to_string())); }
                Op::MoveToWs(n) => { wm.apply(WmCommand::MoveToWorkspace(n.to_string())); }
                Op::SetLayout(l) => { wm.apply(WmCommand::SetLayout(l)); }
                Op::ScratchMove => { wm.apply(WmCommand::MoveToScratchpad); }
                Op::ScratchToggle => { wm.apply(WmCommand::ToggleScratchpad); }
            }
            if let Err(err) = wm.check_invariants() {
                prop_assert!(false, "invariant broken at step {i}: {err}");
            }
        }
    }
}

#[test]
fn inner_gap_also_applies_at_the_workspace_edges() {
    let mut wm = WmState::new();
    wm.inner_gap = 4.0;
    wm.outer_gap = 3.0;
    wm.add_output("eDP-1", Rect::new(0.0, 0.0, 1000.0, 500.0), 1.0);
    let (a, _) = wm.open_window("a", "A");
    let (b, _) = wm.open_window("b", "B");
    assert_eq!(wm.window_rect(a), Some(Rect::new(7.0, 7.0, 491.0, 486.0)));
    assert_eq!(wm.window_rect(b), Some(Rect::new(502.0, 7.0, 491.0, 486.0)));
}

#[test]
fn for_window_dispatches_arbitrary_sway_commands_once_per_window() {
    let mut wm = WmState::new();
    wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
    wm.default_blur_enabled = true;
    wm.default_shadows_enabled = false;

    // Register rules via both parse_for_window_rule and runtime Sway IPC `for_window`.
    let rule1 = crate::parse_for_window_rule(
            r#"for_window [app_id="^foot$"] floating enable, resize set 640 400, move position center, mark term, blur disable, shadows enable"#,
        )
        .expect("valid for_window");
    wm.window_rules.push(rule1);

    let (_, res) = wm.run_commands(
            r#"for_window [title="Picture-in-Picture"] move container to workspace 3, sticky enable, border none"#,
        );
    assert!(res.iter().all(Result::is_ok), "runtime for_window IPC");

    let (_, res) = wm.run_commands(r#"for_window [app_id="toggle-me"] floating toggle"#);
    assert!(res.iter().all(Result::is_ok));

    // Opening foot fires rule1 atomically across all chained commands.
    let (w_foot, _) = wm.open_window("shell", "foot");
    let n_foot = wm.window_to_node[&w_foot];
    assert!(wm.is_floating(n_foot));
    let r_foot = wm.window_rect(w_foot).unwrap();
    assert!(
        r_foot.approx_eq(Rect::new(320.0, 160.0, 640.0, 400.0), 1.0),
        "expected centered 640x400, got {r_foot:?}"
    );
    assert!(wm.containers[&n_foot].marks.contains(&"term".to_string()));
    let meta = wm.containers[&n_foot].as_leaf().unwrap();
    assert_eq!(meta.blur, Some(false));
    assert_eq!(meta.shadows, Some(true));

    // Title update triggers the PiP rule once, moving it to workspace 3.
    let (w_pip, _) = wm.open_window("YouTube", "firefox");
    wm.update_window_metadata(w_pip, Some("Picture-in-Picture".to_string()), None);
    let ws_pip = wm.window_workspace(w_pip).unwrap();
    assert_eq!(wm.workspaces[&ws_pip].name, "3");
    let n_pip = wm.window_to_node[&w_pip];
    assert!(wm.containers[&n_pip].sticky);
    assert_eq!(
        wm.containers[&n_pip].as_leaf().unwrap().border,
        Some(poise_types::Border::None)
    );

    // Moving w_pip back to workspace 1 and changing title again must NOT re-trigger rule2.
    let (_, res) = wm.run_commands(r#"[app_id="firefox"] move container to workspace 1"#);
    assert!(res.iter().all(Result::is_ok));
    wm.update_window_metadata(w_pip, Some("Picture-in-Picture (2)".to_string()), None);
    let ws_after = wm.window_workspace(w_pip).unwrap();
    assert_eq!(wm.workspaces[&ws_after].name, "1");

    // `floating toggle` rule must fire once on open and NOT toggle back off on title update.
    let (w_tog, _) = wm.open_window("first", "toggle-me");
    let n_tog = wm.window_to_node[&w_tog];
    assert!(wm.is_floating(n_tog));
    wm.update_window_metadata(w_tog, Some("second".to_string()), None);
    assert!(wm.is_floating(n_tog));

    // Runtime per-window `blur toggle` and `shadows toggle` inherit global defaults when None.
    let (_, res) = wm.run_commands(r#"[app_id="firefox"] blur toggle, shadows toggle"#);
    assert!(res.iter().all(Result::is_ok));
    let pip_meta = wm.containers[&n_pip].as_leaf().unwrap();
    assert_eq!(pip_meta.blur, Some(false), "toggled from default true");
    assert_eq!(pip_meta.shadows, Some(true), "toggled from default false");
}

#[test]
fn clone_without_history_skips_history_and_preserves_state() {
    let mut wm = WmState::new();
    wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
    let (w1, _) = wm.open_window("a", "foot");
    wm.apply_transaction(
        "gap1",
        vec![WmCommand::SetGaps {
            inner: Some(6.0),
            outer: None,
        }],
    );
    wm.apply_transaction(
        "gap2",
        vec![WmCommand::SetGaps {
            inner: Some(12.0),
            outer: None,
        }],
    );
    assert_eq!(wm.history.undo_depth(), 2);

    let cloned = wm.clone_without_history();
    assert_eq!(cloned.history.undo_depth(), 0);
    assert_eq!(cloned.history.redo_depth(), 0);
    assert_eq!(cloned.history.capacity(), wm.history.capacity());
    assert_eq!(cloned.focused_window(), Some(w1));
    assert!((cloned.inner_gap - 12.0).abs() < 1e-4);
}

#[test]
fn focus_hover_avoids_relayout_and_structural_eq_ignores_focus_seq() {
    let mut wm = WmState::new();
    wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
    let (w1, _) = wm.open_window("left", "foot");
    let (w2, _) = wm.open_window("right", "firefox");
    assert_eq!(wm.focused_window(), Some(w2));

    let snap_before = WmSnapshot::capture(&wm);
    let rev_before = wm.layout_rev;

    // Switching focus between tiled siblings must NOT emit LayoutChanged or bump layout_rev.
    let ev1 = wm.apply(WmCommand::FocusWindow(w1));
    assert!(
        !ev1.iter()
            .any(|e| matches!(e, WmEvent::LayoutChanged { .. })),
        "focusing tiled sibling must not trigger relayout: {ev1:?}"
    );
    assert_eq!(wm.layout_rev, rev_before);

    let ev2 = wm.apply(WmCommand::FocusWindow(w2));
    assert!(
        !ev2.iter()
            .any(|e| matches!(e, WmEvent::LayoutChanged { .. })),
        "focusing back must not trigger relayout: {ev2:?}"
    );
    assert_eq!(wm.layout_rev, rev_before);

    // Focus A -> B -> A incremented `focus_seq`, yet snapshots remain structurally equal!
    let snap_after = WmSnapshot::capture(&wm);
    assert_ne!(snap_before.next_focus_seq, snap_after.next_focus_seq);
    assert!(snap_before.structural_eq(&snap_after));

    // By contrast, switching active tab inside a Tabbed container DOES mark layout dirty.
    wm.run_commands("layout tabbed");
    let rev_tab = wm.layout_rev;
    let ev_tab = wm.apply(WmCommand::FocusWindow(w1));
    assert!(
        ev_tab
            .iter()
            .any(|e| matches!(e, WmEvent::LayoutChanged { .. })),
        "changing active child of tabbed container must mark layout dirty"
    );
    assert!(wm.layout_rev > rev_tab);
}

#[test]
fn floating_drag_api_avoids_relayout_churn_and_commits_once_on_end() {
    let mut wm = WmState::new();
    wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
    wm.floating_min_size = (100, 80);
    wm.floating_max_size = (600, 500);
    let (_tiled, _) = wm.open_window("tiled", "foot");
    let (flt, _) = wm.open_window("dialog", "popup");
    wm.run_commands("floating enable, resize set 400 300");
    let start = wm.begin_floating_drag(flt).expect("floating start rect");
    let rev_before = wm.layout_rev;

    // 50 move ticks: zero LayoutChanged, zero ConfigureRequested, zero layout_rev bumps.
    for i in 1..=50 {
        let next = Rect::new(start.x + i as f32, start.y + i as f32, start.w, start.h);
        let evs = wm.update_floating_drag(flt, next);
        assert!(
            !evs.iter()
                .any(|e| matches!(e, WmEvent::LayoutChanged { .. })),
            "move tick {i} must not emit LayoutChanged"
        );
        assert!(
            !evs.iter()
                .any(|e| matches!(e, WmEvent::ConfigureRequested { .. })),
            "pure move tick {i} must not emit ConfigureRequested"
        );
        assert_eq!(wm.layout_rev, rev_before);
    }

    // Resize ticks clamp to floating_min_size / floating_max_size and emit ConfigureRequested
    // without emitting LayoutChanged.
    let too_small = Rect::new(start.x, start.y, 10.0, 10.0);
    let resize_evs = wm.update_floating_drag(flt, too_small);
    assert!(
        !resize_evs
            .iter()
            .any(|e| matches!(e, WmEvent::LayoutChanged { .. }))
    );
    assert!(
        resize_evs
            .iter()
            .any(|e| matches!(e, WmEvent::ConfigureRequested { window, .. } if *window == flt))
    );
    let clamped_rect = wm.window_rect(flt).unwrap();
    assert!((clamped_rect.w - 100.0).abs() < 0.5);
    assert!((clamped_rect.h - 80.0).abs() < 0.5);

    // end_floating_drag emits exactly one LayoutChanged and bumps layout_rev once.
    let end_evs = wm.end_floating_drag(flt);
    let layout_count = end_evs
        .iter()
        .filter(|e| matches!(e, WmEvent::LayoutChanged { .. }))
        .count();
    assert_eq!(layout_count, 1);
    assert_eq!(wm.layout_rev, rev_before + 1);
    assert!(wm.check_invariants().is_ok());
}

#[test]
fn split_floating_leaves_match_floating_criteria_not_tiling() {
    let mut wm = WmState::new();
    wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
    let (t1, _) = wm.open_window("tiled", "foot");
    let (f1, _) = wm.open_window("f1", "app1");
    wm.run_commands("floating enable; splitv");
    let (f2, _) = wm.open_window("f2", "app2");
    let n_t1 = wm.window_to_node[&t1];
    let n_f1 = wm.window_to_node[&f1];
    let n_f2 = wm.window_to_node[&f2];

    assert!(!wm.is_floating(n_t1));
    assert!(wm.is_floating(n_f1));
    assert!(wm.is_floating(n_f2));
    // Inside a split floating container, leaf `c.floating` is false while `is_floating` is true!
    assert!(!wm.containers[&n_f1].floating);
    assert!(!wm.containers[&n_f2].floating);

    let floating_crit = crate::criteria::WindowCriteria::parse("floating").unwrap();
    let tiling_crit = crate::criteria::WindowCriteria::parse("tiling").unwrap();
    let floating_matches = wm.match_criteria(&floating_crit);
    let tiling_matches = wm.match_criteria(&tiling_crit);

    assert!(floating_matches.contains(&n_f1));
    assert!(floating_matches.contains(&n_f2));
    assert!(!floating_matches.contains(&n_t1));
    assert_eq!(tiling_matches, vec![n_t1]);
}

#[test]
fn reload_window_rules_preserves_applied_for_unchanged_rules() {
    let mut wm = WmState::new();
    wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
    let toggle_rule =
        crate::command::parse_for_window_rule(r#"for_window [app_id="^toggle"] floating toggle"#)
            .unwrap();
    wm.set_window_rules(vec![toggle_rule.clone()]);

    let (w, _) = wm.open_window("win", "toggle-app");
    let nid = wm.window_to_node[&w];
    assert!(wm.is_floating(nid), "first open should float");

    // Reload with the same rule (plus a new rule): `floating toggle` MUST NOT re-fire.
    let mark_rule =
        crate::command::parse_for_window_rule(r#"for_window [app_id="^toggle"] mark reloaded"#)
            .unwrap();
    wm.set_window_rules(vec![mark_rule, toggle_rule]);
    wm.update_window_metadata(w, Some("new title".to_string()), None);
    assert!(
        wm.is_floating(nid),
        "unchanged floating toggle rule must not re-fire after reload"
    );
    assert!(
        wm.containers[&nid].marks.contains(&"reloaded".to_string()),
        "newly added rule should apply"
    );
}

#[test]
fn assign_rules_auto_back_and_forth_and_smart_gaps_borders() {
    let mut wm = WmState::new();
    wm.add_output("DP-1", Rect::new(0.0, 0.0, 1200.0, 800.0), 1.0);
    wm.workspace_auto_back_and_forth = true;
    wm.set_window_assigns(vec![
        crate::command::parse_assign_rule(r#"assign [app_id="^chat$"] → number 3:chat"#).unwrap(),
    ]);

    let (w_main, _) = wm.open_window("editor", "code");
    let ws1 = wm.active_workspace_id().unwrap();
    let (w_chat, _) = wm.open_window("Slack", "chat");

    // Assigned window lands on 3:chat without stealing focus from ws1.
    let chat_ws = wm.window_workspace(w_chat).unwrap();
    assert_eq!(wm.workspaces[&chat_ws].name, "3:chat");
    assert_eq!(wm.active_workspace_id(), Some(ws1));
    assert_eq!(wm.focused_window(), Some(w_main));

    // workspace_auto_back_and_forth: switch to 3:chat, then switching to 3:chat again goes back to 1.
    wm.run_commands("workspace number 3:chat");
    assert_eq!(wm.active_workspace_id(), Some(chat_ws));
    wm.run_commands("workspace number 3:chat");
    assert_eq!(wm.active_workspace_id(), Some(ws1));
    // --no-auto-back-and-forth stays on ws1.
    wm.run_commands("workspace --no-auto-back-and-forth 1");
    assert_eq!(wm.active_workspace_id(), Some(ws1));

    // smart_gaps + smart_borders + default_floating_border.
    wm.inner_gap = 10.0;
    wm.outer_gap = 20.0;
    wm.border_width = 3.0;
    wm.floating_border_width = Some(1.0);
    wm.smart_gaps = SmartGaps::On;
    wm.smart_borders = SmartBorders::On;
    wm.set_gaps(10.0, 20.0);

    let n_main = wm.window_to_node[&w_main];
    // Single tiled window on ws1: smart_gaps omits gaps, smart_borders hides border.
    assert_eq!(wm.effective_workspace_gaps(ws1), Gaps::default());
    assert_eq!(wm.effective_border_width(n_main), 0.0);
    assert_eq!(
        wm.window_rect(w_main).unwrap(),
        Rect::new(0.0, 0.0, 1200.0, 800.0)
    );

    // Second tiled window restores gaps and border.
    let (w_second, _) = wm.open_window("term", "foot");
    assert_eq!(wm.effective_workspace_gaps(ws1), Gaps::even(10.0, 20.0));
    assert_eq!(wm.effective_border_width(n_main), 3.0);

    // Floating window uses floating_border_width.
    wm.apply(WmCommand::FocusWindow(w_second));
    wm.run_commands("floating enable");
    let n_second = wm.window_to_node[&w_second];
    assert_eq!(wm.effective_border_width(n_second), 1.0);
}

proptest! {
    #[test]
    fn prop_floating_drag_never_emits_relayout_and_clamps_limits(
        steps in prop::collection::vec((-400.0f32..400.0, -400.0f32..400.0, 0.0f32..1400.0, 0.0f32..1000.0), 1..25)
    ) {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        wm.floating_min_size = (80, 60);
        wm.floating_max_size = (900, 600);
        let (win, _) = wm.open_window("flt", "app");
        wm.run_commands("floating enable");
        prop_assert!(wm.begin_floating_drag(win).is_some());
        let rev_before = wm.layout_rev;

        for (x, y, w, h) in steps {
            let evs = wm.update_floating_drag(win, Rect::new(x, y, w, h));
            let has_layout = evs.iter().any(|e| matches!(e, WmEvent::LayoutChanged { .. }));
            prop_assert!(!has_layout);
            prop_assert_eq!(wm.layout_rev, rev_before);
            let r = wm.window_rect(win).unwrap();
            prop_assert!(r.w >= 79.9 && r.w <= 900.1);
            prop_assert!(r.h >= 59.9 && r.h <= 600.1);
            prop_assert!(wm.check_invariants().is_ok());
        }

        let end = wm.end_floating_drag(win);
        let layout_count = end
            .iter()
            .filter(|e| matches!(e, WmEvent::LayoutChanged { .. }))
            .count();
        prop_assert_eq!(layout_count, 1);
        prop_assert_eq!(wm.layout_rev, rev_before + 1);
        prop_assert!(wm.check_invariants().is_ok());
    }
}
