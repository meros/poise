//! The AI halves of the timeline and the command palette: restoring a keyframe, the scrub mode's
//! keyframes, the palette's tool result and its spatial preview. The modes themselves are the
//! shell's (`crate::mode`, step 6d).

use std::collections::BTreeSet;

use crate::mode::{TimelineScrubKeyframe, TimelineScrubMode};
use poise_ai::{
    AiBackendError, CommandPaletteResult, EventTopic, IntentAction, PaneConstraint, PaneRole,
    RuntimeDesktopInfo, TimelineError, TimelineKeyframe, TimelineScrubResult, WorkspaceRecipe,
    build_semantic_snapshot, compile_intent_with_profiles, compile_recipe, dry_run_solved_layout,
    solve_spatial_constraints,
};
use poise_wm::{LayoutDiff, TransactionOutcome, WindowId, WmState};
use serde_json::json;

use super::{AiEngine, AiRuntimeBridge};

/// Apply the layout preview of the command palette (or restore its keyframe) as one undo step
/// and say so on the mode topic.
pub fn commit_layout_preview<E: AiEngine>(state: &mut E) -> Option<TransactionOutcome> {
    let preview = state.shell_mut().mode_stack.take_layout_preview()?;
    let outcome = if let Some(seq) = preview.restore_seq {
        restore_timeline_keyframe_for_current_actor(state, seq).ok()?
    } else {
        let out = state
            .wm_mut()
            .apply_transaction(preview.label.clone(), preview.commands.clone());
        state.trigger_arrange_provenance(&out.diff, &preview.commands);
        state.process_wm_events(out.events.clone());
        out
    };
    let mode = state.shell().mode_stack.active_mode_name().to_string();
    state.push_ai_event(
        EventTopic::Mode,
        "mode.changed",
        json!({
            "action": "commit_preview",
            "composition_mode": mode,
            "preview_active": false,
            "preview_label": preview.label,
            "checkpoint_id": outcome.checkpoint_id,
        }),
    );
    Some(outcome)
}

/// Restore a timeline keyframe onto the WM as one undo step, with configures and events, as
/// `actor`.
pub fn restore_timeline_keyframe_live<E: AiEngine>(
    state: &mut E,
    seq: u64,
    actor: &str,
) -> Result<(TimelineKeyframe, TransactionOutcome), AiBackendError> {
    let entry = state
        .shell()
        .ai
        .timeline
        .get(seq)
        .ok_or_else(|| AiBackendError::NotFound(TimelineError::NotFound(seq).to_string()))?
        .clone();
    let label = format!("timeline:restore:{seq}");
    let outcome = state
        .wm_mut()
        .restore_snapshot_with_undo(entry.snapshot, label.clone());
    state.trigger_arrange_provenance(&outcome.diff, &[]);
    let prev_actor = state
        .shell_mut()
        .ai
        .active_ai_actor
        .replace(actor.to_string());
    state.process_wm_events(outcome.events.clone());
    state.shell_mut().ai.active_ai_actor = prev_actor;
    Ok((entry.keyframe, outcome))
}

/// [`restore_timeline_keyframe_live`] as the actor of the moment (`human` outside an AI call),
/// for the layout preview and the timeline keys.
pub fn restore_timeline_keyframe_for_current_actor<E: AiEngine>(
    state: &mut E,
    seq: u64,
) -> Result<TransactionOutcome, String> {
    let actor = state
        .shell()
        .ai
        .active_ai_actor
        .clone()
        .unwrap_or_else(|| "human".to_string());
    restore_timeline_keyframe_live(state, seq, &actor)
        .map(|(_, out)| out)
        .map_err(|e| e.to_string())
}

/// Enter or leave the timeline scrub mode, which shows keyframes without changing the WM.
pub fn toggle_timeline_scrub<E: AiEngine>(
    state: &mut E,
    enabled: Option<bool>,
    seq: Option<u64>,
) -> Result<TimelineScrubResult, AiBackendError> {
    let timeline = &state.shell().ai.timeline;
    let scrub_entries: Vec<TimelineScrubKeyframe> = timeline
        .iter()
        .map(|e| TimelineScrubKeyframe {
            seq: e.keyframe.seq,
            timestamp_ms: e.keyframe.timestamp_ms,
            label: e.keyframe.label.clone(),
            actor: e.keyframe.actor.clone(),
            snapshot: e.snapshot.clone(),
        })
        .collect();
    let keyframes: Vec<TimelineKeyframe> = timeline.iter().map(|e| e.keyframe.clone()).collect();

    if let Some(target_seq) = seq
        && !keyframes.iter().any(|k| k.seq == target_seq)
    {
        return Err(AiBackendError::NotFound(
            TimelineError::NotFound(target_seq).to_string(),
        ));
    }

    let want_active = match enabled {
        Some(on) => on,
        None => seq.is_some() || !state.shell().mode_stack.is_timeline_scrub_active(),
    };

    if want_active {
        let mode = TimelineScrubMode::new(scrub_entries, seq);
        state.shell_mut().mode_stack.enter_timeline_scrub(mode);
    } else {
        state.shell_mut().mode_stack.exit_timeline_scrub();
    }
    state.sync_scene();

    let active = state.shell().mode_stack.is_timeline_scrub_active();
    let selected_index = state
        .shell()
        .mode_stack
        .active_timeline_scrub()
        .map_or(0, |m| m.selected_index)
        .min(keyframes.len().saturating_sub(1));
    let selected_keyframe = keyframes.get(selected_index).cloned();
    let res = TimelineScrubResult {
        active,
        composition_mode: state.shell().mode_stack.active_mode_name().to_string(),
        keyframe_count: keyframes.len(),
        selected_index,
        selected_keyframe: selected_keyframe.clone(),
        keyframes,
    };
    state.push_ai_event(
        EventTopic::Mode,
        "mode.changed",
        json!({
            "composition_mode": res.composition_mode,
            "timeline_scrub_active": res.active,
            "keyframe_count": res.keyframe_count,
            "selected_index": res.selected_index,
            "selected_seq": selected_keyframe.map(|k| k.seq),
        }),
    );
    Ok(res)
}

/// Open or close the command palette, and tell the event stream.
pub fn toggle_command_palette<E: AiEngine>(
    state: &mut E,
    enabled: Option<bool>,
    initial_query: Option<String>,
) -> CommandPaletteResult {
    state
        .shell_mut()
        .set_command_palette(enabled, initial_query);
    state.sync_scene();

    let active = state.shell().mode_stack.is_command_palette_active();
    let (query, suggestion_count, selected_index, has_spatial_preview, preview_summary) =
        if let Some(pal) = state.shell().mode_stack.active_command_palette() {
            (
                pal.query.clone(),
                pal.suggestions.len(),
                pal.selected_index,
                pal.preview_diff.is_some(),
                pal.preview_summary.clone(),
            )
        } else {
            (String::new(), 0, 0, false, None)
        };

    let res = CommandPaletteResult {
        active,
        composition_mode: state.shell().mode_stack.active_mode_name().to_string(),
        query,
        suggestion_count,
        selected_index,
        has_spatial_preview,
        preview_summary,
    };
    state.push_ai_event(
        EventTopic::Mode,
        "mode.changed",
        json!({
            "composition_mode": res.composition_mode,
            "command_palette_active": res.active,
            "query": res.query,
            "has_spatial_preview": res.has_spatial_preview,
        }),
    );
    res
}

/// Compile `query` against the desktop and work out, without changing anything, the layout it
/// would make when it is a spatial layout, a profile or a recipe.
#[must_use]
pub fn palette_spatial_preview(
    ai: &AiRuntimeBridge,
    wm: &WmState,
    query: &str,
) -> Option<(LayoutDiff, String, f32)> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return None;
    }
    let snap = build_semantic_snapshot(wm, &RuntimeDesktopInfo::default());
    let profiles = ai.profile_names();
    let compiled = compile_intent_with_profiles(trimmed, &snap, &profiles).ok()?;
    match compiled.plan {
        IntentAction::SolveLayout(spec) => {
            let ws_name = spec.workspace.or_else(|| {
                wm.active_workspace_id()
                    .and_then(|id| wm.workspaces.get(&id))
                    .map(|w| w.name.clone())
            })?;
            let ws_id = wm.find_workspace_by_name(&ws_name)?;
            let mut constraints = spec.constraints;
            let explicit: BTreeSet<WindowId> = constraints.iter().map(|c| c.window_id).collect();
            let mut extras: Vec<WindowId> = wm
                .window_to_node
                .iter()
                .filter_map(|(&win, &nid)| {
                    let c = wm.containers.get(&nid)?;
                    if c.workspace != ws_id || wm.is_scratchpad_hidden(nid) || wm.is_floating(nid) {
                        return None;
                    }
                    (!explicit.contains(&win)).then_some(win)
                })
                .collect();
            extras.sort_by_key(|w| w.raw());
            for win in extras {
                constraints.push(PaneConstraint::new(win, PaneRole::Utility));
            }
            if constraints.is_empty() {
                return None;
            }
            let bounds = wm.workspace_area(ws_id);
            let solved = solve_spatial_constraints(bounds, wm.inner_gap, &constraints);
            let diff = dry_run_solved_layout(wm, &ws_name, &solved);
            Some((diff, compiled.summary, compiled.confidence))
        }
        IntentAction::ApplyProfile { name, workspace } => {
            let plan = ai
                .profiles
                .compile_apply(wm, &name, workspace.as_deref())
                .ok()?;
            let diff = wm.dry_run_transaction(&plan.commands);
            Some((diff, compiled.summary, compiled.confidence))
        }
        IntentAction::ApplyRecipe {
            recipe,
            workspace,
            target_window,
        } => {
            let parsed = WorkspaceRecipe::parse(&recipe).ok()?;
            let plan = compile_recipe(
                wm,
                parsed,
                workspace.as_deref(),
                target_window.map(WindowId),
            )
            .ok()?;
            let diff = wm.dry_run_transaction(&plan.commands);
            Some((diff, compiled.summary, compiled.confidence))
        }
        _ => None,
    }
}
