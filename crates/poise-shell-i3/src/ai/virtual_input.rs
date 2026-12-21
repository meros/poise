//! `ai.click_window`, `ai.scroll_window`, `ai.send_key` and `ai.type_text`: the shell turns the
//! agent's command into an [`Injection`], the engine delivers it to the window's client without
//! moving the seat, and the shell pulses the window and tells the event stream.

use poise_ai::{
    AiBackendError, EventTopic, KeyAction, KeyStroke, PointerAction, VirtualInputCommand,
    VirtualInputResult, VirtualPointerButton,
};
use poise_presence::ProvenanceKind;
use poise_shell::{InjectRefused, Injection, KeyInjection, KeyMotion, PointerInjection};
use poise_wm::WindowId;
use serde_json::json;

use super::AiEngine;

fn pointer_injection(button: VirtualPointerButton, action: PointerAction) -> PointerInjection {
    let code = button.linux_button_code();
    match action {
        PointerAction::Move => PointerInjection::Move,
        PointerAction::Press => PointerInjection::Press(code),
        PointerAction::Release => PointerInjection::Release(code),
        PointerAction::Click => PointerInjection::Click(code),
        PointerAction::DoubleClick => PointerInjection::DoubleClick(code),
    }
}

fn key_injection(stroke: &KeyStroke) -> KeyInjection {
    KeyInjection {
        evdev_code: stroke.evdev_code,
        depressed_mods: stroke.modifiers.xkb_depressed_mask(),
        motion: match stroke.action {
            KeyAction::Press => KeyMotion::Press,
            KeyAction::Release => KeyMotion::Release,
            KeyAction::Tap => KeyMotion::Tap,
        },
    }
}

/// Deliver a validated [`VirtualInputCommand`] to `window_id`'s client without moving the
/// human's pointer, workspace or keyboard focus.
pub fn inject_virtual_input<E: AiEngine>(
    state: &mut E,
    window_id: WindowId,
    command: VirtualInputCommand,
) -> Result<VirtualInputResult, AiBackendError> {
    state
        .refuse_while_locked("input injection")
        .map_err(AiBackendError::SessionLocked)?;
    if !state.wm().window_to_node.contains_key(&window_id) {
        return Err(AiBackendError::NotFound(format!(
            "window {} not found",
            window_id.raw()
        )));
    }
    let injection = match &command {
        VirtualInputCommand::ClickWindow {
            x,
            y,
            button,
            action,
        } => Injection::Pointer {
            x: *x,
            y: *y,
            action: pointer_injection(*button, *action),
        },
        VirtualInputCommand::ScrollWindow { x, y, dx, dy } => Injection::Pointer {
            x: *x,
            y: *y,
            action: PointerInjection::Scroll { dx: *dx, dy: *dy },
        },
        VirtualInputCommand::SendKey { stroke, .. } => Injection::Keys(vec![key_injection(stroke)]),
        VirtualInputCommand::TypeText { strokes, .. } => {
            Injection::Keys(strokes.iter().map(key_injection).collect())
        }
    };
    let delivered = state
        .inject_input(window_id, &injection)
        .map_err(|refused| match refused {
            InjectRefused::Locked(why) => AiBackendError::SessionLocked(why),
            InjectRefused::NoTarget(why) => AiBackendError::NotFound(why),
        })?;

    let workspace = state
        .wm()
        .window_workspace(window_id)
        .and_then(|ws_id| state.wm().workspaces.get(&ws_id))
        .map(|ws| ws.name.clone());
    let method = command.method_name().to_string();
    let event_payload = match &command {
        VirtualInputCommand::ClickWindow {
            x,
            y,
            button,
            action,
        } => json!({
            "window_id": window_id.raw(),
            "workspace": workspace,
            "method": method,
            "x": x,
            "y": y,
            "button": button.as_str(),
            "action": action.as_str(),
            "delivered_events": delivered.events,
            "target_resources": delivered.resources,
            "focus_stolen": false,
        }),
        VirtualInputCommand::ScrollWindow { x, y, dx, dy } => json!({
            "window_id": window_id.raw(),
            "workspace": workspace,
            "method": method,
            "x": x,
            "y": y,
            "dx": dx,
            "dy": dy,
            "delivered_events": delivered.events,
            "target_resources": delivered.resources,
            "focus_stolen": false,
        }),
        VirtualInputCommand::SendKey { key, stroke } => json!({
            "window_id": window_id.raw(),
            "workspace": workspace,
            "method": method,
            "key": key,
            "evdev_code": stroke.evdev_code,
            "modifiers": stroke.modifiers.as_names(),
            "action": stroke.action.as_str(),
            "delivered_events": delivered.events,
            "target_resources": delivered.resources,
            "focus_stolen": false,
        }),
        VirtualInputCommand::TypeText { text, strokes } => json!({
            "window_id": window_id.raw(),
            "workspace": workspace,
            "method": method,
            "char_count": text.chars().count(),
            "stroke_count": strokes.len(),
            "delivered_events": delivered.events,
            "target_resources": delivered.resources,
            "focus_stolen": false,
        }),
    };

    // A provenance pulse, so the human sees the agent act.
    state.trigger_provenance_pulse(window_id, ProvenanceKind::Input);
    state.sync_scene();
    state.push_window_ai_event(
        EventTopic::Input,
        "input.injected",
        window_id,
        event_payload,
    );

    Ok(VirtualInputResult {
        window_id: window_id.raw(),
        workspace,
        method,
        delivered_events: delivered.events,
        target_resources: delivered.resources,
        focus_stolen: false,
    })
}
