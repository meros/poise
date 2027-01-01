//! Dogfood input protocols, kept out of `state.rs`:
//!
//! - `zwp_text_input_v3` + `zwp_input_method_v2` (IME: fcitx5, ibus) — Smithay routes text-input
//!   focus with keyboard focus; input-method keyboard grabs see every forwarded key.
//! - `zwp_virtual_keyboard_v1` (on-screen keyboards, IME key passthrough, wtype).
//! - `zwlr_virtual_pointer_v1` (wayvnc, ydotool, wlrctl).
//! - `zwp_relative_pointer_v1` + `zwp_pointer_constraints_v1` (games, VMs, remote desktops):
//!   a constraint is active only while its surface has both pointer and keyboard focus;
//!   a locked pointer never moves (so the DRM cursor plane stays put) and only relative motion
//!   is sent; a confined pointer is clamped to the surface region.
//! - `zwp_keyboard_shortcuts_inhibit_v1`: honors `seat * shortcuts_inhibitor`, with a
//!   never-inhibited escape combo that toggles the focused surface's inhibitor.
//! - `zwp_pointer_gestures_v1` + Sway `bindgesture`: compositor bindings claim gestures before
//!   clients see them.
//! - Live input config reload (XKB layout/options, repeat info, libinput generation bump).

mod constraints;
mod gestures;
mod ime;
mod inhibitor;

use std::collections::{HashMap, HashSet};

use poise_input::GestureKind;
use poise_math::Point;
use poise_shell::config::InputConfig;
use poise_wayland::{InputEvent, Scroll, ScrollSource};
use serde_json::json;
use smithay::backend::input::{Axis, AxisSource};
use smithay::input::pointer::{AxisFrame, CursorImageStatus};
use smithay::reexports::wayland_server::backend::ObjectId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::input_method::InputMethodManagerState;
use smithay::wayland::keyboard_shortcuts_inhibit::{
    KeyboardShortcutsInhibitState, KeyboardShortcutsInhibitor,
};
use smithay::wayland::pointer_constraints::PointerConstraintsState;
use smithay::wayland::pointer_gestures::PointerGesturesState;
use smithay::wayland::relative_pointer::RelativePointerManagerState;
use smithay::wayland::text_input::TextInputManagerState;
use smithay::wayland::virtual_keyboard::{
    VirtualKeyboardManagerGlobalData, VirtualKeyboardManagerState,
};
use smithay::{
    delegate_input_method_manager, delegate_keyboard_shortcuts_inhibit,
    delegate_pointer_constraints, delegate_pointer_gestures, delegate_relative_pointer,
    delegate_text_input_manager,
};
use tracing::info;
use wayland_server::Resource;

use smithay::reexports::wayland_protocols_misc::zwp_virtual_keyboard_v1::server::zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1;

use crate::state::PoiseState;

pub use constraints::{ActiveConstraint, ConstraintKind};
pub use gestures::GestureOwner;
pub use ime::{TrackedImePopup, place_ime_popup};

/// Protocol globals and runtime state for the dogfood input protocols.
pub struct InputProtocolState {
    pub text_input: TextInputManagerState,
    pub input_method: InputMethodManagerState,
    pub virtual_keyboard: VirtualKeyboardManagerState,
    pub pointer_constraints: PointerConstraintsState,
    pub relative_pointer: RelativePointerManagerState,
    pub shortcuts_inhibit: KeyboardShortcutsInhibitState,
    pub pointer_gestures: PointerGesturesState,

    /// Surface whose constraint Poise activated (tracked so focus changes can deactivate it).
    pub constrained_surface: Option<WlSurface>,
    /// Where on that surface its app wants the pointer when the lock ends. Kept here, as the
    /// constraint is gone already when the app ends it by itself.
    pub lock_hint: Option<smithay::utils::Point<f64, smithay::utils::Logical>>,
    /// Last absolute device position, used to turn absolute motion into relative deltas while
    /// the pointer is locked (nested backend, tablets).
    pub last_absolute: Option<Point>,
    /// Keyboard focus as last reported by `SeatHandler::focus_changed` (the keyboard handle is
    /// locked during that callback, so it cannot be queried there). While a menu has the keys, what
    /// the menu hangs from.
    pub keyboard_focus: Option<WlSurface>,
    pub inhibitors: Vec<KeyboardShortcutsInhibitor>,
    /// Surfaces whose inhibitor the user suspended with the escape combo.
    pub suspended_inhibitors: HashSet<ObjectId>,
    /// The gesture in progress: its kind, and who has it. Updates and the end go where the
    /// begin went.
    pub gesture: Option<(GestureKind, GestureOwner)>,
    pub ime_popups: HashMap<ObjectId, TrackedImePopup>,
    /// Bumped whenever input config changes so backends can re-apply libinput settings.
    pub input_config_generation: u64,
    /// The input settings the engine last applied: the seat keyboard, libinput devices, the
    /// inhibitor policy. The shell hands them over at start and on a reload.
    pub(crate) applied_input: InputConfig,
}

impl InputProtocolState {
    pub fn new(
        display: &smithay::reexports::wayland_server::DisplayHandle,
        input: &InputConfig,
    ) -> Self {
        Self {
            text_input: TextInputManagerState::new::<PoiseState>(display),
            // Input injection is privileged: hidden from sandboxed (Flatpak) clients.
            input_method: InputMethodManagerState::new::<PoiseState, _>(
                display,
                crate::desktop_compat::is_unsandboxed,
            ),
            virtual_keyboard: VirtualKeyboardManagerState::new::<PoiseState, _>(
                display,
                crate::desktop_compat::is_unsandboxed,
            ),
            pointer_constraints: PointerConstraintsState::new::<PoiseState>(display),
            relative_pointer: RelativePointerManagerState::new::<PoiseState>(display),
            shortcuts_inhibit: KeyboardShortcutsInhibitState::new::<PoiseState>(display),
            pointer_gestures: PointerGesturesState::new::<PoiseState>(display),
            constrained_surface: None,
            lock_hint: None,
            last_absolute: None,
            keyboard_focus: None,
            inhibitors: Vec::new(),
            suspended_inhibitors: HashSet::new(),
            gesture: None,
            ime_popups: HashMap::new(),
            input_config_generation: 0,
            applied_input: input.clone(),
        }
    }
}

/// A scroll of an app as the seat takes it.
fn axis_frame(scroll: Scroll) -> AxisFrame {
    let mut frame = AxisFrame::new(scroll.time_ms);
    frame.source = scroll.source.map(|source| match source {
        ScrollSource::Wheel => AxisSource::Wheel,
        ScrollSource::Finger => AxisSource::Finger,
        ScrollSource::Continuous => AxisSource::Continuous,
        ScrollSource::WheelTilt => AxisSource::WheelTilt,
    });
    let axes = [
        (Axis::Horizontal, scroll.horizontal),
        (Axis::Vertical, scroll.vertical),
    ];
    for (axis, by) in axes {
        frame = frame.value(axis, by.value);
        if let Some(v120) = by.v120 {
            frame = frame.v120(axis, v120);
        }
        if by.stopped {
            frame = frame.stop(axis);
        }
    }
    frame
}

impl PoiseState {
    /// An app moves the pointer (wayvnc, wlrctl). It goes the way of the mouse.
    pub(crate) fn input_event(&mut self, event: InputEvent) {
        match event {
            InputEvent::PointerMoved { dx, dy, time_ms } => {
                let time_us = u64::from(time_ms) * 1000;
                self.forward_relative_pointer_motion(dx, dy, dx, dy, time_us);
            }
            InputEvent::PointerPlaced {
                x,
                y,
                screen,
                time_ms,
            } => {
                let rect = screen
                    .and_then(|id| self.output_rect_for(id))
                    .or_else(|| self.total_output_bounds())
                    .unwrap_or_else(|| self.output_rect());
                let pos = Point::new(rect.x + (x as f32) * rect.w, rect.y + (y as f32) * rect.h);
                self.forward_pointer_motion(pos, time_ms);
            }
            InputEvent::PointerButton {
                button,
                pressed,
                time_ms,
            } => self.forward_pointer_button(button, pressed, time_ms),
            InputEvent::PointerScrolled(scroll) => self.forward_pointer_axis(axis_frame(scroll)),
        }
    }

    // ---------------------------------------------------------------------------------------
    // Pointer motion entry points (absolute + relative), constraint-aware.
    // ---------------------------------------------------------------------------------------

    // ---------------------------------------------------------------------------------------
    // Keyboard focus hook + keyboard-shortcuts inhibitor.
    // ---------------------------------------------------------------------------------------

    /// Called from `SeatHandler::focus_changed` (the keyboard handle is locked there: never call
    /// back into it from this method).
    pub fn on_keyboard_focus_changed(&mut self, focused: Option<&WlSurface>) {
        // An open menu ends nothing that its window or panel holds.
        let owner = focused.map(|s| self.keys_owner(s));
        let focused = owner.as_ref();
        let previous = self.input_protocols.keyboard_focus.take();
        if let Some(prev) = &previous
            && focused != Some(prev)
        {
            // Leaving a surface ends a user suspension of its inhibitor.
            self.input_protocols.suspended_inhibitors.remove(&prev.id());
        }
        self.input_protocols.keyboard_focus = focused.cloned();
        if previous.as_ref() != focused {
            self.ping_surface_window(focused, crate::xdg_ping::PingReason::Focus);
        }
        self.refresh_shortcuts_inhibitors();
        self.refresh_pointer_constraint();
    }

    // ---------------------------------------------------------------------------------------
    // Touchpad gestures (bindgesture first, then zwp_pointer_gestures_v1).
    // ---------------------------------------------------------------------------------------

    // ---------------------------------------------------------------------------------------
    // Live input config reload.
    // ---------------------------------------------------------------------------------------

    /// Apply the input settings the shell hands over on a reload: XKB keymap + repeat info on
    /// the seat keyboard, inhibitor policy, and a libinput generation bump for the DRM backend.
    pub fn apply_input_config(&mut self, next: &InputConfig) {
        let next = next.clone();
        if next == self.input_protocols.applied_input {
            return;
        }
        let prev = std::mem::replace(&mut self.input_protocols.applied_input, next.clone());
        self.input_protocols.input_config_generation += 1;
        if prev.hide_cursor != next.hide_cursor {
            self.restart_pointer_hide();
        }
        let had = {
            let set = prev.for_device("", "keyboard");
            let on = |lock: Option<bool>| lock.unwrap_or_default();
            (on(set.xkb_numlock), on(set.xkb_capslock))
        };
        let keymap = self.input_devices.keymap().clone();
        self.input_settings_changed();
        let rebuilt = keymap != *self.input_devices.keymap();
        self.reapply_xkb_locks(rebuilt, had);
        self.refresh_shortcuts_inhibitors();
        info!(
            generation = self.input_protocols.input_config_generation,
            "input config re-applied"
        );
    }

    // ---------------------------------------------------------------------------------------
    // Harness / diagnostic IPC (`poise_input ...`).
    // ---------------------------------------------------------------------------------------

    /// `poise_motion_rel <dx> <dy>`, `poise_motion_abs <x> <y>`, `poise_key <evdev> <0|1>`,
    /// `poise_release_keys` (what a VT switch does to held keys),
    /// `poise_test_session pause|resume|sleep` (a VT switch away and back, or what follows a sleep;
    /// DRM on a `noop` seat only),
    /// `poise_gesture swipe|pinch|hold <fingers> <dx> <dy> [scale] [rotation]`,
    /// `poise_inspect_input`.
    pub fn handle_input_ipc_command(&mut self, cmd: &str) -> Option<String> {
        let mut tokens = cmd.split_whitespace();
        let head = tokens.next()?;
        let nums: Vec<f64> = tokens.clone().filter_map(|t| t.parse().ok()).collect();
        let t = self.now_ms() as u32;
        let ok = || json!([{ "success": true }]).to_string();
        if self.screen_input.test_commands
            && let Some(done) = self.screen_input_test_command(cmd)
        {
            return Some(json!([{ "success": done }]).to_string());
        }
        match head {
            "poise_motion_rel" if nums.len() == 2 => {
                self.forward_relative_pointer_motion(
                    nums[0],
                    nums[1],
                    nums[0],
                    nums[1],
                    u64::from(t) * 1000,
                );
                Some(ok())
            }
            "poise_motion_abs" if nums.len() == 2 => {
                self.forward_pointer_motion(Point::new(nums[0] as f32, nums[1] as f32), t);
                Some(ok())
            }
            "poise_key" if nums.len() == 2 => {
                let state = if nums[1] != 0.0 {
                    smithay::backend::input::KeyState::Pressed
                } else {
                    smithay::backend::input::KeyState::Released
                };
                // evdev code -> XKB keycode (+8).
                self.command_key((nums[0] as u32 + 8).into(), state, t);
                Some(ok())
            }
            "poise_button" if nums.len() == 2 => {
                self.command_button(nums[0] as u32, nums[1] != 0.0, t);
                Some(ok())
            }
            "poise_hold_input" if nums.len() == 1 => {
                if nums[0] != 0.0 {
                    self.hold_input();
                } else {
                    self.resume_input();
                }
                Some(ok())
            }
            "poise_test_session" => {
                match tokens.next()? {
                    "pause" => self.test_session_switch = Some(false),
                    "resume" => self.test_session_switch = Some(true),
                    "sleep" => self.test_sleep = true,
                    _ => return None,
                }
                Some(ok())
            }
            "poise_release_keys" => {
                self.release_held_keys();
                Some(ok())
            }
            "poise_gesture" => {
                let kind = tokens.next()?;
                let n: Vec<f64> = tokens.filter_map(|t| t.parse().ok()).collect();
                let fingers = *n.first()? as u32;
                let (dx, dy) = (
                    n.get(1).copied().unwrap_or(0.0),
                    n.get(2).copied().unwrap_or(0.0),
                );
                match kind {
                    "swipe" => {
                        self.gesture_swipe_begin(fingers, t);
                        self.gesture_swipe_update(dx, dy, t);
                        self.gesture_swipe_end(false, t);
                    }
                    "pinch" => {
                        let scale = n.get(3).copied().unwrap_or(1.0);
                        let rot = n.get(4).copied().unwrap_or(0.0);
                        self.gesture_pinch_begin(fingers, t);
                        self.gesture_pinch_update(dx, dy, scale, rot, t);
                        self.gesture_pinch_end(false, t);
                    }
                    "hold" => {
                        self.gesture_hold_begin(fingers, t);
                        self.gesture_hold_end(false, t);
                    }
                    _ => return None,
                }
                Some(ok())
            }
            // One phase at a time, so a test can move the fingers between frames:
            // `poise_gesture_begin swipe|pinch|hold <fingers>`, `poise_gesture_update <dx> <dy>
            // [scale] [rotation]`, `poise_gesture_end [cancel]`.
            "poise_gesture_begin" => {
                let kind = tokens.next()?;
                let fingers = tokens.next()?.parse::<u32>().ok()?;
                match kind {
                    "swipe" => self.gesture_swipe_begin(fingers, t),
                    "pinch" => self.gesture_pinch_begin(fingers, t),
                    "hold" => self.gesture_hold_begin(fingers, t),
                    _ => return None,
                }
                Some(ok())
            }
            "poise_gesture_update" if nums.len() >= 2 => {
                match self.input_protocols.gesture.as_ref().map(|(k, _)| *k) {
                    Some(GestureKind::Pinch) => self.gesture_pinch_update(
                        nums[0],
                        nums[1],
                        nums.get(2).copied().unwrap_or(1.0),
                        nums.get(3).copied().unwrap_or(0.0),
                        t,
                    ),
                    _ => self.gesture_swipe_update(nums[0], nums[1], t),
                }
                Some(ok())
            }
            "poise_gesture_end" => {
                let cancelled = tokens.next() == Some("cancel");
                match self.input_protocols.gesture.as_ref().map(|(k, _)| *k) {
                    Some(GestureKind::Pinch) => self.gesture_pinch_end(cancelled, t),
                    Some(GestureKind::Hold) => self.gesture_hold_end(cancelled, t),
                    _ => self.gesture_swipe_end(cancelled, t),
                }
                Some(ok())
            }
            "poise_inspect_input" => {
                self.sync_scene(0.0);
                Some(self.inspect_input_json())
            }
            _ => None,
        }
    }

    /// The pointer that a client set, in the pixels of the output it is on.
    fn inspect_pointer_picture(&self) -> serde_json::Value {
        let scale = self.output_at(self.pointer_pos);
        let scale = scale
            .and_then(|id| self.outputs.get(&id))
            .map(|o| o.info.scale);
        let (scale, none) = (scale.unwrap_or(1.0), (0, 0));
        let drawn = self.cursor_descriptor(scale, none);
        if drawn.buffer.is_none() {
            return serde_json::Value::Null;
        }
        json!({
            "size": [drawn.size.0, drawn.size.1],
            "hotspot": [drawn.hotspot.x * scale, drawn.hotspot.y * scale],
            "from_theme": self.themed_pointer().is_some(),
        })
    }

    fn inspect_input_json(&self) -> String {
        let constraint = self.active_pointer_constraint().map(|c| {
            json!({
                "kind": match c.kind {
                    ConstraintKind::Locked => "locked",
                    ConstraintKind::Confined => "confined",
                },
                "bounds": c.bounds,
            })
        });
        let inhibitor = self.focused_inhibitor_state();
        let pointer_focus = self
            .seat
            .get_pointer()
            .and_then(|p| p.current_focus())
            .and_then(|s| self.clients.surfaces.id(&s))
            .map(|sid| sid.0);
        let mut ime_popup_rects: Vec<_> = self
            .input_protocols
            .ime_popups
            .values()
            .filter_map(|p| {
                let node = self.scene.get(p.scene_node)?;
                Some(json!({
                    "surface_id": p.surface_id.0,
                    "visible": node.visible,
                    "x": node.local_rect.x,
                    "y": node.local_rect.y,
                    "w": node.local_rect.w,
                    "h": node.local_rect.h,
                    "z_index": node.z_index,
                }))
            })
            .collect();
        ime_popup_rects.sort_by_key(|v| v["surface_id"].as_u64().unwrap_or(0));
        json!({
            "pointer": { "x": self.pointer_pos.x, "y": self.pointer_pos.y },
            "pointer_focus_surface_id": pointer_focus,
            "pointer_picture": self.inspect_pointer_picture(),
            "cursor_hidden": matches!(self.cursor_status, CursorImageStatus::Hidden),
            "shell_cursor": self.shell_cursor_shape.map(|s| format!("{s:?}")),
            "constraint": constraint,
            "shortcuts_inhibitor": {
                "present": inhibitor.present,
                "active": inhibitor.active,
                "policy": self.input_protocols.applied_input.shortcuts_inhibitor,
            },
            "gesture_claimed": self.input_protocols.gesture.as_ref().is_some_and(|(_, o)| *o == GestureOwner::Shell),
            "ime_popups": self.input_protocols.ime_popups.len(),
            "ime_popup_rects": ime_popup_rects,
            "input_config_generation": self.input_protocols.input_config_generation,
            "xkb_layout": self.input_protocols.applied_input.xkb_layout,
            "repeat_rate": self.input_protocols.applied_input.repeat_rate,
        })
        .to_string()
    }
}

// -------------------------------------------------------------------------------------------
// Smithay handler impls + delegates.
// -------------------------------------------------------------------------------------------

delegate_text_input_manager!(PoiseState);
delegate_input_method_manager!(PoiseState);
// Not `delegate_virtual_keyboard_manager!`: `crate::keys` handles the keyboards themselves.
smithay::reexports::wayland_server::delegate_global_dispatch!(PoiseState: [
    ZwpVirtualKeyboardManagerV1: VirtualKeyboardManagerGlobalData
] => VirtualKeyboardManagerState);
smithay::reexports::wayland_server::delegate_dispatch!(PoiseState: [
    ZwpVirtualKeyboardManagerV1: ()
] => VirtualKeyboardManagerState);
delegate_pointer_constraints!(PoiseState);
delegate_relative_pointer!(PoiseState);
delegate_keyboard_shortcuts_inhibit!(PoiseState);
delegate_pointer_gestures!(PoiseState);

#[cfg(test)]
mod tests {
    use poise_wayland::ScrollAxis;

    use super::*;

    #[test]
    fn a_scroll_keeps_what_the_app_said_of_each_axis() {
        let all = [
            (ScrollSource::Wheel, AxisSource::Wheel),
            (ScrollSource::Finger, AxisSource::Finger),
            (ScrollSource::Continuous, AxisSource::Continuous),
            (ScrollSource::WheelTilt, AxisSource::WheelTilt),
        ];
        for (source, seat) in all {
            let frame = axis_frame(Scroll {
                time_ms: 7,
                source: Some(source),
                horizontal: ScrollAxis {
                    value: 1.5,
                    v120: None,
                    stopped: true,
                },
                vertical: ScrollAxis {
                    value: -15.0,
                    v120: Some(-120),
                    stopped: false,
                },
            });
            assert_eq!((frame.time, frame.source), (7, Some(seat)));
            assert_eq!(frame.axis, (1.5, -15.0));
            assert_eq!(frame.v120, Some((0, -120)));
            assert_eq!(frame.stop, (true, false));
        }
        let frame = axis_frame(Scroll::default());
        assert_eq!(
            (frame.source, frame.v120),
            (None, None),
            "nothing is made up"
        );
    }
}
