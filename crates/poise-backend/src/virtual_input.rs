//! Zero-focus-steal, window-targeted synthetic Wayland input delivery (`wl_pointer` and
//! `wl_keyboard`) for capability-scoped AI agents.
//!
//! Events are written directly to the target client's bound `WlPointer` / `WlKeyboard` resources
//! with valid compositor serials and window-local coordinates, without ever moving the human's
//! cursor, switching workspaces, or modifying `Seat` focus or selection state.

use poise_ai::presence::ProvenanceKind;
use poise_ai::{
    AiBackendError, EventTopic, KeyAction, KeyStroke, PointerAction, VirtualInputCommand,
    VirtualInputResult, VirtualPointerButton,
};
use poise_wm::WindowId;
use serde_json::json;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_keyboard::{
    KeyState as WlKeyState, WlKeyboard,
};
use smithay::reexports::wayland_server::protocol::wl_pointer::{
    Axis as WlAxis, AxisSource as WlAxisSource, ButtonState as WlButtonState, WlPointer,
};
use smithay::utils::SERIAL_COUNTER;

use crate::state::PoiseState;

#[inline]
fn next_serial_u32() -> u32 {
    u32::from(SERIAL_COUNTER.next_serial())
}

#[inline]
fn send_pointer_frame(ptr: &WlPointer) {
    if ptr.version() >= 5 {
        ptr.frame();
    }
}

fn dispatch_pointer_click(
    ptr: &WlPointer,
    time_ms: u32,
    button: VirtualPointerButton,
    action: PointerAction,
) -> usize {
    let code = button.linux_button_code();
    match action {
        PointerAction::Move => {
            send_pointer_frame(ptr);
            1
        }
        PointerAction::Press => {
            ptr.button(next_serial_u32(), time_ms, code, WlButtonState::Pressed);
            send_pointer_frame(ptr);
            1
        }
        PointerAction::Release => {
            ptr.button(next_serial_u32(), time_ms, code, WlButtonState::Released);
            send_pointer_frame(ptr);
            1
        }
        PointerAction::Click => {
            ptr.button(next_serial_u32(), time_ms, code, WlButtonState::Pressed);
            send_pointer_frame(ptr);
            ptr.button(
                next_serial_u32(),
                time_ms.wrapping_add(1),
                code,
                WlButtonState::Released,
            );
            send_pointer_frame(ptr);
            2
        }
        PointerAction::DoubleClick => {
            for click_idx in 0..2u32 {
                let base = time_ms.wrapping_add(click_idx.saturating_mul(2));
                ptr.button(next_serial_u32(), base, code, WlButtonState::Pressed);
                send_pointer_frame(ptr);
                ptr.button(
                    next_serial_u32(),
                    base.wrapping_add(1),
                    code,
                    WlButtonState::Released,
                );
                send_pointer_frame(ptr);
            }
            4
        }
    }
}

fn dispatch_pointer_scroll(ptr: &WlPointer, time_ms: u32, dx: f64, dy: f64) -> usize {
    let mut axes_sent = 0usize;
    if ptr.version() >= 5 {
        ptr.axis_source(WlAxisSource::Wheel);
    }
    if dx != 0.0 {
        if ptr.version() >= 8 {
            let v120 = (dx * 8.0).round() as i32;
            if v120 != 0 {
                ptr.axis_value120(WlAxis::HorizontalScroll, v120);
            }
        }
        ptr.axis(time_ms, WlAxis::HorizontalScroll, dx);
        axes_sent += 1;
    }
    if dy != 0.0 {
        if ptr.version() >= 8 {
            let v120 = (dy * 8.0).round() as i32;
            if v120 != 0 {
                ptr.axis_value120(WlAxis::VerticalScroll, v120);
            }
        }
        ptr.axis(time_ms, WlAxis::VerticalScroll, dy);
        axes_sent += 1;
    }
    send_pointer_frame(ptr);
    axes_sent.max(1)
}

fn dispatch_keyboard_strokes(
    kbd: &WlKeyboard,
    surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    already_focused: bool,
    prev_mods: Option<smithay::input::keyboard::SerializedMods>,
    time_ms: u32,
    strokes: &[KeyStroke],
) -> usize {
    if !already_focused {
        kbd.enter(next_serial_u32(), surface, Vec::new());
    }

    let mut current_depressed: Option<u32> = None;
    let mut delivered = 0usize;

    for (idx, stroke) in strokes.iter().enumerate() {
        let depressed = stroke.modifiers.xkb_depressed_mask();
        if current_depressed != Some(depressed) {
            kbd.modifiers(next_serial_u32(), depressed, 0, 0, 0);
            current_depressed = Some(depressed);
        }
        let t = time_ms.wrapping_add((idx as u32).saturating_mul(2));
        match stroke.action {
            KeyAction::Press => {
                kbd.key(next_serial_u32(), t, stroke.evdev_code, WlKeyState::Pressed);
                delivered += 1;
            }
            KeyAction::Release => {
                kbd.key(
                    next_serial_u32(),
                    t,
                    stroke.evdev_code,
                    WlKeyState::Released,
                );
                delivered += 1;
            }
            KeyAction::Tap => {
                kbd.key(next_serial_u32(), t, stroke.evdev_code, WlKeyState::Pressed);
                kbd.key(
                    next_serial_u32(),
                    t.wrapping_add(1),
                    stroke.evdev_code,
                    WlKeyState::Released,
                );
                delivered += 2;
            }
        }
    }

    if !already_focused {
        if current_depressed.unwrap_or(0) != 0 {
            kbd.modifiers(next_serial_u32(), 0, 0, 0, 0);
        }
        kbd.leave(next_serial_u32(), surface);
    } else if let Some(prev) = prev_mods {
        kbd.modifiers(
            next_serial_u32(),
            prev.depressed,
            prev.latched,
            prev.locked,
            prev.layout_effective,
        );
    }

    delivered
}

/// Deliver a validated [`VirtualInputCommand`] directly to `window_id`'s Wayland client surface
/// without modifying human cursor coordinates, active workspace, or `Seat` focus.
pub fn inject_virtual_input(
    state: &mut PoiseState,
    window_id: WindowId,
    command: VirtualInputCommand,
) -> Result<VirtualInputResult, AiBackendError> {
    state.refuse_while_locked("input injection")?;
    if !state.wm.window_to_node.contains_key(&window_id) {
        return Err(AiBackendError::NotFound(format!(
            "window {} not found",
            window_id.raw()
        )));
    }
    let Some(toplevel) = state.window_toplevels.get(&window_id) else {
        return Err(AiBackendError::NotFound(format!(
            "window {} has no active Wayland toplevel surface",
            window_id.raw()
        )));
    };
    let surface = toplevel.wl_surface().clone();
    let client = state.display_handle.get_client(surface.id()).map_err(|_| {
        AiBackendError::NotFound(format!(
            "window {} Wayland client is no longer connected",
            window_id.raw()
        ))
    })?;

    let workspace = state
        .wm
        .window_workspace(window_id)
        .and_then(|ws_id| state.wm.workspaces.get(&ws_id))
        .map(|ws| ws.name.clone());
    let method = command.method_name().to_string();
    let time_ms = state.now_ms() as u32;

    let (delivered_events, target_resources, event_payload) = match &command {
        VirtualInputCommand::ClickWindow {
            x,
            y,
            button,
            action,
        } => {
            let pointer_handle = state.seat.get_pointer();
            let pointers: Vec<WlPointer> = pointer_handle
                .as_ref()
                .map(|p| p.client_pointers(&client).collect())
                .unwrap_or_default();
            let already_focused = pointer_handle
                .as_ref()
                .and_then(|p| p.current_focus())
                .is_some_and(|f| f == surface);

            let mut total_events = 0usize;
            for ptr in &pointers {
                if !already_focused {
                    ptr.enter(next_serial_u32(), &surface, *x, *y);
                }
                ptr.motion(time_ms, *x, *y);
                total_events += dispatch_pointer_click(ptr, time_ms, *button, *action);
                if !already_focused {
                    ptr.leave(next_serial_u32(), &surface);
                    send_pointer_frame(ptr);
                }
            }
            let payload = json!({
                "window_id": window_id.raw(),
                "workspace": workspace,
                "method": method,
                "x": x,
                "y": y,
                "button": button.as_str(),
                "action": action.as_str(),
                "delivered_events": total_events,
                "target_resources": pointers.len(),
                "focus_stolen": false,
            });
            (total_events, pointers.len(), payload)
        }
        VirtualInputCommand::ScrollWindow { x, y, dx, dy } => {
            let pointer_handle = state.seat.get_pointer();
            let pointers: Vec<WlPointer> = pointer_handle
                .as_ref()
                .map(|p| p.client_pointers(&client).collect())
                .unwrap_or_default();
            let already_focused = pointer_handle
                .as_ref()
                .and_then(|p| p.current_focus())
                .is_some_and(|f| f == surface);

            let mut total_events = 0usize;
            for ptr in &pointers {
                if !already_focused {
                    ptr.enter(next_serial_u32(), &surface, *x, *y);
                }
                ptr.motion(time_ms, *x, *y);
                total_events += dispatch_pointer_scroll(ptr, time_ms, *dx, *dy);
                if !already_focused {
                    ptr.leave(next_serial_u32(), &surface);
                    send_pointer_frame(ptr);
                }
            }
            let payload = json!({
                "window_id": window_id.raw(),
                "workspace": workspace,
                "method": method,
                "x": x,
                "y": y,
                "dx": dx,
                "dy": dy,
                "delivered_events": total_events,
                "target_resources": pointers.len(),
                "focus_stolen": false,
            });
            (total_events, pointers.len(), payload)
        }
        VirtualInputCommand::SendKey { key, stroke } => {
            let kbd_handle = state.seat.get_keyboard();
            let keyboards: Vec<WlKeyboard> = kbd_handle
                .as_ref()
                .map(|k| k.client_keyboards(&client).collect())
                .unwrap_or_default();
            let already_focused = kbd_handle
                .as_ref()
                .and_then(|k| k.current_focus())
                .is_some_and(|f| f == surface);
            let prev_mods = kbd_handle.as_ref().map(|k| k.modifier_state().serialized);

            let mut total_events = 0usize;
            for kbd in &keyboards {
                total_events += dispatch_keyboard_strokes(
                    kbd,
                    &surface,
                    already_focused,
                    prev_mods,
                    time_ms,
                    std::slice::from_ref(stroke),
                );
            }
            let payload = json!({
                "window_id": window_id.raw(),
                "workspace": workspace,
                "method": method,
                "key": key,
                "evdev_code": stroke.evdev_code,
                "modifiers": stroke.modifiers.as_names(),
                "action": stroke.action.as_str(),
                "delivered_events": total_events,
                "target_resources": keyboards.len(),
                "focus_stolen": false,
            });
            (total_events, keyboards.len(), payload)
        }
        VirtualInputCommand::TypeText { text, strokes } => {
            let kbd_handle = state.seat.get_keyboard();
            let keyboards: Vec<WlKeyboard> = kbd_handle
                .as_ref()
                .map(|k| k.client_keyboards(&client).collect())
                .unwrap_or_default();
            let already_focused = kbd_handle
                .as_ref()
                .and_then(|k| k.current_focus())
                .is_some_and(|f| f == surface);
            let prev_mods = kbd_handle.as_ref().map(|k| k.modifier_state().serialized);

            let mut total_events = 0usize;
            for kbd in &keyboards {
                total_events += dispatch_keyboard_strokes(
                    kbd,
                    &surface,
                    already_focused,
                    prev_mods,
                    time_ms,
                    strokes,
                );
            }
            let payload = json!({
                "window_id": window_id.raw(),
                "workspace": workspace,
                "method": method,
                "char_count": text.chars().count(),
                "stroke_count": strokes.len(),
                "delivered_events": total_events,
                "target_resources": keyboards.len(),
                "focus_stolen": false,
            });
            (total_events, keyboards.len(), payload)
        }
    };

    // Flush Wayland client buffers immediately so the target client receives synthetic events promptly.
    let _ = state.display_handle.flush_clients();

    // Trigger deterministic Visual Provenance Pulse for real-time human transparency (e.g. AgentPeek).
    state.trigger_provenance_pulse(window_id, ProvenanceKind::Input);
    state.sync_scene(0.0);

    // Emit structured `input.injected` AiEvent for authorized subscribers.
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
        delivered_events,
        target_resources,
        focus_stolen: false,
    })
}
