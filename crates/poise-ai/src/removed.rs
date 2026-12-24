//! What Poise 0.9 took out of the AI control plane: a caller of an old name is told so, and what
//! to use instead when there is something.

/// The removed RPC methods, without their `ai.` or `poise.` prefix, and what does the job now
/// (empty when nothing does). The MCP tools had the same names after `poise_`.
const REMOVED: &[(&str, &str)] = &[
    ("add_rule", USE_FOR_WINDOW),
    ("apply_profile", ""),
    ("apply_recipe", USE_COMMANDS),
    ("arrange_workspace", USE_COMMANDS),
    ("cancel_preview", USE_DRY_RUN),
    ("claim_handoff", ""),
    ("clear_callouts", ""),
    ("commit_preview", USE_DRY_RUN),
    ("compile_intent", USE_COMMANDS),
    ("complete_handoff", ""),
    ("create_agent_workspace", USE_COMMANDS),
    ("create_handoff", ""),
    ("delete_profile", ""),
    ("destroy_agent_workspace", USE_COMMANDS),
    ("export_config", ""),
    ("get_telemetry", ""),
    ("import_config", ""),
    ("list_handoffs", ""),
    ("list_overlays", ""),
    ("list_profiles", ""),
    ("list_rules", USE_FOR_WINDOW),
    ("move_window_to_workspace", USE_COMMANDS),
    (
        "peek_workspace",
        "capture_window shows a window on any workspace",
    ),
    ("preview_layout", USE_DRY_RUN),
    ("remove_rule", USE_FOR_WINDOW),
    ("run_intent", USE_COMMANDS),
    ("run_workflow", USE_COMMANDS),
    ("save_profile", ""),
    ("scrub_timeline", USE_UNDO),
    ("set_callouts", ""),
    ("set_spotlight", ""),
    ("solve_layout", USE_COMMANDS),
    ("start_walkthrough", ""),
    ("step_walkthrough", ""),
    ("stop_walkthrough", ""),
    ("timeline_diff", USE_UNDO),
    ("timeline_list", USE_UNDO),
    ("timeline_mark", USE_UNDO),
    ("timeline_restore", USE_UNDO),
    (
        "toggle_agent_hud",
        "list_approvals and describe_capabilities say the same",
    ),
    ("toggle_command_palette", ""),
    ("toggle_overview", USE_COMMANDS),
    ("toggle_pip", ""),
];

const USE_COMMANDS: &str = "use run_commands";
const USE_DRY_RUN: &str = "use run_commands with dry_run";
const USE_FOR_WINDOW: &str = "use for_window in the config";
const USE_UNDO: &str = "use undo and redo";

/// What to tell the caller of `name`, an RPC method (`ai.solve_layout`) or an MCP tool
/// (`poise_solve_layout`), when it was removed.
#[must_use]
pub fn removed_message(name: &str) -> Option<String> {
    let bare = ["ai.", "poise.", "poise_"]
        .iter()
        .find_map(|prefix| name.strip_prefix(prefix))?;
    let (_, instead) = REMOVED.iter().find(|(old, _)| *old == bare)?;
    Some(if instead.is_empty() {
        format!("`{name}` was removed in Poise 0.9")
    } else {
        format!("`{name}` was removed in Poise 0.9: {instead}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_removed_name_says_so_and_an_unknown_one_does_not() {
        for name in [
            "ai.solve_layout",
            "poise.solve_layout",
            "poise_solve_layout",
        ] {
            assert_eq!(
                removed_message(name).unwrap(),
                format!("`{name}` was removed in Poise 0.9: use run_commands")
            );
        }
        assert!(removed_message("ai.run_commands").is_none());
        assert!(removed_message("solve_layout").is_none());
        assert!(removed_message("ai.nonsense").is_none());
    }
}
