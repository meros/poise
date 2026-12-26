//! Zero-focus-steal, window-targeted synthetic Wayland input delivery (`wl_pointer` and
//! `wl_keyboard`): the engine's half of the shell's [`Injection`]. The AI tools that ask for it
//! are in `poise-shell-i3`.
//!
//! Events are written directly to the target client's bound `WlPointer` / `WlKeyboard` resources
//! with valid compositor serials and window-local coordinates, without ever moving the human's
//! cursor, switching workspaces, or modifying `Seat` focus or selection state.

use poise_shell::{Delivered, InjectRefused, Injection, KeyInjection, KeyMotion, PointerInjection};
use poise_types::WindowId;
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

fn dispatch_pointer_action(ptr: &WlPointer, time_ms: u32, action: PointerInjection) -> usize {
    match action {
        PointerInjection::Move => {
            send_pointer_frame(ptr);
            1
        }
        PointerInjection::Press(code) => {
            ptr.button(next_serial_u32(), time_ms, code, WlButtonState::Pressed);
            send_pointer_frame(ptr);
            1
        }
        PointerInjection::Release(code) => {
            ptr.button(next_serial_u32(), time_ms, code, WlButtonState::Released);
            send_pointer_frame(ptr);
            1
        }
        PointerInjection::Click(code) => {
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
        PointerInjection::DoubleClick(code) => {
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
        PointerInjection::Scroll { dx, dy } => dispatch_pointer_scroll(ptr, time_ms, dx, dy),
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
    strokes: &[KeyInjection],
) -> usize {
    if !already_focused {
        kbd.enter(next_serial_u32(), surface, Vec::new());
    }

    let mut current_depressed: Option<u32> = None;
    let mut delivered = 0usize;

    for (idx, stroke) in strokes.iter().enumerate() {
        let depressed = stroke.depressed_mods;
        if current_depressed != Some(depressed) {
            kbd.modifiers(next_serial_u32(), depressed, 0, 0, 0);
            current_depressed = Some(depressed);
        }
        let t = time_ms.wrapping_add((idx as u32).saturating_mul(2));
        match stroke.motion {
            KeyMotion::Press => {
                kbd.key(next_serial_u32(), t, stroke.evdev_code, WlKeyState::Pressed);
                delivered += 1;
            }
            KeyMotion::Release => {
                kbd.key(
                    next_serial_u32(),
                    t,
                    stroke.evdev_code,
                    WlKeyState::Released,
                );
                delivered += 1;
            }
            KeyMotion::Tap => {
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

impl PoiseState {
    /// Deliver `injection` straight to `window`'s client, without moving the seat's pointer,
    /// keyboard focus or selection. Refused while the session is locked.
    pub fn inject_input(
        &mut self,
        window: WindowId,
        injection: &Injection,
    ) -> Result<Delivered, InjectRefused> {
        self.refuse_while_locked("input injection")
            .map_err(|e| InjectRefused::Locked(e.to_string()))?;
        let Some(toplevel) = self.window_toplevels.get(&window) else {
            return Err(InjectRefused::NoTarget(format!(
                "window {} has no active Wayland toplevel surface",
                window.raw()
            )));
        };
        let surface = toplevel.wl_surface().clone();
        let client = self.display_handle.get_client(surface.id()).map_err(|_| {
            InjectRefused::NoTarget(format!(
                "window {} Wayland client is no longer connected",
                window.raw()
            ))
        })?;
        let time_ms = self.now_ms() as u32;
        // It may be out of sight, and is to answer.
        self.window_in_use(window);

        let delivered = match injection {
            Injection::Pointer { x, y, action } => {
                let pointer_handle = self.seat.get_pointer();
                let pointers: Vec<WlPointer> = pointer_handle
                    .as_ref()
                    .map(|p| p.client_pointers(&client).collect())
                    .unwrap_or_default();
                let already_focused = pointer_handle
                    .as_ref()
                    .and_then(|p| p.current_focus())
                    .is_some_and(|f| f == surface);

                let mut events = 0usize;
                for ptr in &pointers {
                    if !already_focused {
                        ptr.enter(next_serial_u32(), &surface, *x, *y);
                    }
                    ptr.motion(time_ms, *x, *y);
                    events += dispatch_pointer_action(ptr, time_ms, *action);
                    if !already_focused {
                        ptr.leave(next_serial_u32(), &surface);
                        send_pointer_frame(ptr);
                    }
                }
                Delivered {
                    events,
                    resources: pointers.len(),
                }
            }
            Injection::Keys(strokes) => {
                let kbd_handle = self.seat.get_keyboard();
                let keyboards: Vec<WlKeyboard> = kbd_handle
                    .as_ref()
                    .map(|k| k.client_keyboards(&client).collect())
                    .unwrap_or_default();
                let already_focused = kbd_handle
                    .as_ref()
                    .and_then(|k| k.current_focus())
                    .is_some_and(|f| f == surface);
                let prev_mods = kbd_handle.as_ref().map(|k| k.modifier_state().serialized);

                let mut events = 0usize;
                for kbd in &keyboards {
                    events += dispatch_keyboard_strokes(
                        kbd,
                        &surface,
                        already_focused,
                        prev_mods,
                        time_ms,
                        strokes,
                    );
                }
                Delivered {
                    events,
                    resources: keyboards.len(),
                }
            }
        };

        // Flush Wayland client buffers so the client gets the events promptly.
        let _ = self.display_handle.flush_clients();
        Ok(delivered)
    }
}
