//! The AI half of the timeline: restoring a keyframe, and the scrub mode's keyframes. The mode
//! itself is the shell's (`crate::mode`, step 6d).

use crate::mode::{TimelineScrubKeyframe, TimelineScrubMode};
use poise_ai::{AiBackendError, EventTopic, TimelineError, TimelineKeyframe, TimelineScrubResult};
use poise_wm::TransactionOutcome;
use serde_json::json;

use super::AiEngine;

/// Apply the layout preview (or restore its keyframe) as one undo step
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
