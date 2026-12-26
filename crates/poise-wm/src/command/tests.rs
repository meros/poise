//! Commands in sway's syntax, and what is wrong with those that are refused.

use super::*;

#[test]
fn parses_seat_cursor_commands() {
    assert_eq!(
        parse_sway_commands("seat seat0 cursor move 10 -5; seat - cursor set 100 200.5")
            .expect("valid commands"),
        vec![
            WmCommand::SeatCursor(CursorWarp::Relative { dx: 10.0, dy: -5.0 }),
            WmCommand::SeatCursor(CursorWarp::Absolute { x: 100.0, y: 200.5 }),
        ]
    );
    assert!(parse_sway_commands("seat seat0 cursor move nan 1").is_err());
}

#[test]
fn parses_sway_commands() {
    let cmds =
        parse_sway_commands("split v; focus left; move container to workspace 2; floating toggle")
            .expect("valid commands");
    assert_eq!(
        cmds,
        vec![
            WmCommand::Split(SplitOrientation::Vertical),
            WmCommand::FocusDirection(Direction::Left),
            WmCommand::MoveToWorkspace("2".to_string()),
            WmCommand::ToggleFloating,
        ]
    );
}

#[test]
fn parses_quoted_layer_effects_sequences() {
    let cmd = r#"layer_effects "posture-bar" "liquid_glass_refraction 1.45; liquid_glass_frost 0.35"; layer_effects "posture" "liquid_glass enable; liquid_glass_surface droplet""#;
    let cmds = parse_sway_commands(cmd).expect("valid layer_effects");
    assert_eq!(
        cmds,
        vec![
            WmCommand::LayerEffects {
                namespace: "posture-bar".to_string(),
                directives: "liquid_glass_refraction 1.45; liquid_glass_frost 0.35".to_string(),
            },
            WmCommand::LayerEffects {
                namespace: "posture".to_string(),
                directives: "liquid_glass enable; liquid_glass_surface droplet".to_string(),
            },
        ]
    );
}

#[test]
fn parses_daily_driver_commands() {
    let cmds = parse_sway_commands(
            r#"workspace number 17:w3; resize grow width 10px; [con_id=42] focus; mode default; nop posture toggle; output * power off"#,
        )
        .expect("daily commands");
    assert_eq!(cmds.len(), 6);
    assert_eq!(parse_workspace_num("17:w3"), Some(17));
    assert_eq!(parse_workspace_num("scratch"), None);
}

#[test]
fn parses_exit() {
    assert_eq!(parse_sway_commands("exit"), Ok(vec![WmCommand::Exit]));
    let mut wm = crate::WmState::new();
    assert_eq!(
        wm.apply(WmCommand::Exit),
        vec![crate::WmEvent::ExitRequested]
    );
}

#[test]
fn parses_poise_undo_and_redo() {
    let cmds = parse_sway_commands("poise_undo; poise_redo").expect("undo/redo commands");
    assert_eq!(cmds, vec![WmCommand::Undo, WmCommand::Redo]);
}

#[test]
fn parses_workspace_transform_commands() {
    let cmds = parse_sway_commands(
            r#"workspace_transform "2" 0.8 0 1061 0; workspace_transform "1" 0.8 0.85 -1061 0; workspace_transform current 1 1"#,
        )
        .expect("workspace_transform must parse");
    assert_eq!(
        cmds,
        vec![
            WmCommand::WorkspaceTransform {
                target: WorkspaceTransformTarget::Name("2".to_string()),
                scale: 0.8,
                alpha: 0.0,
                dx: 1061.0,
                dy: 0.0,
            },
            WmCommand::WorkspaceTransform {
                target: WorkspaceTransformTarget::Name("1".to_string()),
                scale: 0.8,
                alpha: 0.85,
                dx: -1061.0,
                dy: 0.0,
            },
            WmCommand::WorkspaceTransform {
                target: WorkspaceTransformTarget::Current,
                scale: 1.0,
                alpha: 1.0,
                dx: 0.0,
                dy: 0.0,
            },
        ]
    );
    // Validation errors match SwayFX's bounds and arity checks.
    assert!(parse_sway_commands("workspace_transform 1 0 1").is_err());
    assert!(parse_sway_commands("workspace_transform 1 4.5 1").is_err());
    assert!(parse_sway_commands("workspace_transform 1 0.8 -0.1").is_err());
    assert!(parse_sway_commands("workspace_transform 1 0.8 1.1").is_err());
    assert!(parse_sway_commands("workspace_transform 1 0.8 1 100").is_err());
    assert!(parse_sway_commands("workspace_transform 1 0.8 1 200000 0").is_err());
}
