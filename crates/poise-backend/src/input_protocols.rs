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

use std::collections::HashSet;

use poise_config::InputConfig;
use poise_input::{
    GestureKind, GestureOutcome, GestureTracker, InhibitRoute, InhibitorState, Modifiers, RegionOp,
    ShortcutsInhibitorPolicy, confine_point, region_contains, route_key_for_inhibitor,
};
use poise_math::{Point, Rect};
use serde_json::json;
use smithay::input::keyboard::XkbConfig;
use smithay::input::pointer::{
    AxisFrame, GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent,
    GesturePinchEndEvent, GesturePinchUpdateEvent, GestureSwipeBeginEvent, GestureSwipeEndEvent,
    GestureSwipeUpdateEvent, RelativeMotionEvent,
};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::backend::ObjectId;
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point as SmithayPoint, Rectangle, SERIAL_COUNTER};
use smithay::wayland::compositor::{RectangleKind, get_parent};
use smithay::wayland::input_method::{InputMethodHandler, InputMethodManagerState, PopupSurface};
use smithay::wayland::keyboard_shortcuts_inhibit::{
    KeyboardShortcutsInhibitHandler, KeyboardShortcutsInhibitState, KeyboardShortcutsInhibitor,
};
use smithay::wayland::pointer_constraints::{
    PointerConstraint, PointerConstraintsHandler, PointerConstraintsState, with_pointer_constraint,
};
use smithay::wayland::pointer_gestures::PointerGesturesState;
use smithay::wayland::relative_pointer::RelativePointerManagerState;
use smithay::wayland::text_input::TextInputManagerState;
use smithay::reexports::wayland_protocols_misc::zwp_virtual_keyboard_v1::server::zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1;
use smithay::wayland::virtual_keyboard::{
    VirtualKeyboardManagerGlobalData, VirtualKeyboardManagerState,
};
use smithay::{
    delegate_input_method_manager, delegate_keyboard_shortcuts_inhibit,
    delegate_pointer_constraints, delegate_pointer_gestures, delegate_relative_pointer,
    delegate_text_input_manager,
};
use tracing::{debug, info, warn};

use crate::delegate_virtual_pointer;
use crate::protocols::virtual_pointer::{VirtualPointerHandler, VirtualPointerManagerState};
use crate::state::PoiseState;

/// Kind of the pointer constraint currently in effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConstraintKind {
    Locked,
    Confined,
}

/// An active pointer constraint resolved to global geometry.
#[derive(Debug, Clone)]
pub struct ActiveConstraint {
    pub surface: WlSurface,
    pub kind: ConstraintKind,
    pub bounds: Rect,
    pub region: Vec<RegionOp>,
}

/// Protocol globals and runtime state for the dogfood input protocols.
pub struct InputProtocolState {
    pub text_input: TextInputManagerState,
    pub input_method: InputMethodManagerState,
    pub virtual_keyboard: VirtualKeyboardManagerState,
    pub virtual_pointer: VirtualPointerManagerState,
    pub pointer_constraints: PointerConstraintsState,
    pub relative_pointer: RelativePointerManagerState,
    pub shortcuts_inhibit: KeyboardShortcutsInhibitState,
    pub pointer_gestures: PointerGesturesState,

    /// Surface whose constraint Poise activated (tracked so focus changes can deactivate it).
    pub constrained_surface: Option<WlSurface>,
    /// Last absolute device position, used to turn absolute motion into relative deltas while
    /// the pointer is locked (nested backend, tablets).
    pub last_absolute: Option<Point>,
    /// Keyboard focus as last reported by `SeatHandler::focus_changed` (the keyboard handle is
    /// locked during that callback, so it cannot be queried there).
    pub keyboard_focus: Option<WlSurface>,
    pub inhibitors: Vec<KeyboardShortcutsInhibitor>,
    /// Surfaces whose inhibitor the user suspended with the escape combo.
    pub suspended_inhibitors: HashSet<ObjectId>,
    pub gestures: GestureTracker,
    pub ime_popups: Vec<PopupSurface>,
    /// Bumped whenever input config changes so backends can re-apply libinput settings.
    pub input_config_generation: u64,
    applied_input: InputConfig,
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
            virtual_pointer: VirtualPointerManagerState::new::<PoiseState, _>(
                display,
                crate::desktop_compat::is_unsandboxed,
            ),
            pointer_constraints: PointerConstraintsState::new::<PoiseState>(display),
            relative_pointer: RelativePointerManagerState::new::<PoiseState>(display),
            shortcuts_inhibit: KeyboardShortcutsInhibitState::new::<PoiseState>(display),
            pointer_gestures: PointerGesturesState::new::<PoiseState>(display),
            constrained_surface: None,
            last_absolute: None,
            keyboard_focus: None,
            inhibitors: Vec::new(),
            suspended_inhibitors: HashSet::new(),
            gestures: GestureTracker::new(),
            ime_popups: Vec::new(),
            input_config_generation: 0,
            applied_input: input.clone(),
        }
    }
}

fn root_surface(surface: &WlSurface) -> WlSurface {
    let mut root = surface.clone();
    while let Some(parent) = get_parent(&root) {
        root = parent;
    }
    root
}

fn region_ops(
    region: Option<&smithay::wayland::compositor::RegionAttributes>,
    origin: Point,
) -> Vec<RegionOp> {
    region.map_or_else(Vec::new, |r| {
        r.rects
            .iter()
            .map(|(kind, rect)| {
                let g = Rect::new(
                    origin.x + rect.loc.x as f32,
                    origin.y + rect.loc.y as f32,
                    rect.size.w as f32,
                    rect.size.h as f32,
                );
                match kind {
                    RectangleKind::Add => RegionOp::Add(g),
                    RectangleKind::Subtract => RegionOp::Subtract(g),
                }
            })
            .collect()
    })
}

impl PoiseState {
    // ---------------------------------------------------------------------------------------
    // Pointer motion entry points (absolute + relative), constraint-aware.
    // ---------------------------------------------------------------------------------------

    /// Absolute pointer motion (nested winit, tablets, `poise_click`, virtual pointer absolute).
    pub fn forward_pointer_motion(&mut self, pos: Point, time_msec: u32) {
        let last_abs = self.input_protocols.last_absolute.replace(pos);
        if let Some(active) = self.active_pointer_constraint() {
            match active.kind {
                ConstraintKind::Locked => {
                    let prev = last_abs.unwrap_or(pos);
                    let (dx, dy) = (f64::from(pos.x - prev.x), f64::from(pos.y - prev.y));
                    self.send_relative_motion(dx, dy, dx, dy, u64::from(time_msec) * 1000);
                    return;
                }
                ConstraintKind::Confined => {
                    let clamped =
                        confine_point(&active.region, active.bounds, self.pointer_pos, pos);
                    self.forward_pointer_motion_unconstrained(clamped, time_msec);
                    self.refresh_pointer_constraint();
                    return;
                }
            }
        }
        self.forward_pointer_motion_unconstrained(pos, time_msec);
        self.refresh_pointer_constraint();
    }

    /// Relative pointer motion with identical accelerated/unaccelerated deltas.
    pub fn forward_pointer_motion_relative(&mut self, dx: f64, dy: f64, time_msec: u32) {
        self.forward_relative_pointer_motion(dx, dy, dx, dy, u64::from(time_msec) * 1000);
    }

    /// Relative pointer motion from a physical device (libinput) or a virtual pointer.
    /// Moves the cursor (unless locked/confined) and emits `zwp_relative_pointer_v1` events.
    pub fn forward_relative_pointer_motion(
        &mut self,
        dx: f64,
        dy: f64,
        dx_unaccel: f64,
        dy_unaccel: f64,
        utime: u64,
    ) {
        let time_msec = (utime / 1000) as u32;
        let target = Point::new(
            self.pointer_pos.x + dx as f32,
            self.pointer_pos.y + dy as f32,
        );
        match self.active_pointer_constraint() {
            Some(active) if active.kind == ConstraintKind::Locked => {
                // The cursor (and the DRM cursor plane) stays where it is.
                self.idle_notifier_state.notify_activity(&self.seat);
            }
            Some(active) => {
                let clamped =
                    confine_point(&active.region, active.bounds, self.pointer_pos, target);
                self.forward_pointer_motion_unconstrained(clamped, time_msec);
            }
            None => self.forward_pointer_motion_unconstrained(target, time_msec),
        }
        self.send_relative_motion(dx, dy, dx_unaccel, dy_unaccel, utime);
        self.refresh_pointer_constraint();
    }

    fn send_relative_motion(&mut self, dx: f64, dy: f64, ux: f64, uy: f64, utime: u64) {
        if self.is_session_locked() {
            return;
        }
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let focus = self.pointer_focus_geometry().map(|(s, _, o)| {
            (
                s,
                SmithayPoint::<f64, Logical>::from((f64::from(o.x), f64::from(o.y))),
            )
        });
        pointer.relative_motion(
            self,
            focus,
            &RelativeMotionEvent {
                delta: (dx, dy).into(),
                delta_unaccel: (ux, uy).into(),
                utime,
            },
        );
        pointer.frame(self);
    }

    /// The pointer-focused surface, its visible global rectangle, and the global position of its
    /// surface-local (0,0) (from the scene hit-test).
    fn pointer_focus_geometry(&self) -> Option<(WlSurface, Rect, Point)> {
        let focus = self.seat.get_pointer()?.current_focus()?;
        let hit = poise_input::hit_test(&self.scene, self.pointer_pos)?;
        let hit_surface = self.surface_id_to_wl.get(&hit.surface_id)?;
        if *hit_surface != focus {
            return None;
        }
        let rect = self.scene.get(hit.node_id)?.local_rect;
        Some((focus, rect, self.scene.surface_origin(hit.node_id)?))
    }

    /// The constraint currently locking/confining the pointer, if any.
    pub fn active_pointer_constraint(&self) -> Option<ActiveConstraint> {
        let surface = self.input_protocols.constrained_surface.clone()?;
        let pointer = self.seat.get_pointer()?;
        let (focus, bounds, origin) = self.pointer_focus_geometry()?;
        if focus != surface {
            return None;
        }
        with_pointer_constraint(&surface, &pointer, |c| {
            let c = c?;
            if !c.is_active() {
                return None;
            }
            let kind = match &*c {
                PointerConstraint::Locked(_) => ConstraintKind::Locked,
                PointerConstraint::Confined(_) => ConstraintKind::Confined,
            };
            Some(ActiveConstraint {
                surface: surface.clone(),
                kind,
                bounds,
                region: region_ops(c.region(), origin),
            })
        })
    }

    /// Activate the pointer-focused surface's constraint when it also has keyboard focus and the
    /// pointer is inside its region; deactivate a previously active one when focus moved away.
    pub fn refresh_pointer_constraint(&mut self) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let kb_root = self
            .input_protocols
            .keyboard_focus
            .as_ref()
            .map(root_surface);
        let pointer_focus = pointer.current_focus();
        let locked_session = self.is_session_locked();

        if let Some(prev) = self.input_protocols.constrained_surface.clone() {
            let keep = !locked_session
                && prev.is_alive()
                && pointer_focus.as_ref() == Some(&prev)
                && kb_root.as_ref() == Some(&root_surface(&prev));
            if keep {
                return;
            }
            self.input_protocols.constrained_surface = None;
            let origin = self
                .pointer_focus_geometry()
                .filter(|(s, ..)| *s == prev)
                .map(|(.., o)| o);
            let hint = with_pointer_constraint(&prev, &pointer, |c| {
                let c = c?;
                if !c.is_active() {
                    return None;
                }
                let hint = match &*c {
                    PointerConstraint::Locked(l) => l.cursor_position_hint(),
                    PointerConstraint::Confined(_) => None,
                };
                c.deactivate();
                hint
            });
            debug!("pointer constraint deactivated (focus changed)");
            if let (Some(h), Some(o)) = (hint, origin) {
                self.pointer_pos = Point::new(o.x + h.x as f32, o.y + h.y as f32);
                self.cursor_dirty = true;
            }
        }

        if locked_session {
            return;
        }
        let Some(surface) = pointer_focus else {
            return;
        };
        if kb_root.as_ref() != Some(&root_surface(&surface)) {
            return;
        }
        let Some((_, bounds, origin)) = self.pointer_focus_geometry() else {
            return;
        };
        let pos = self.pointer_pos;
        let activated = with_pointer_constraint(&surface, &pointer, |c| {
            let Some(c) = c else {
                return false;
            };
            if c.is_active() {
                return true;
            }
            let ops = region_ops(c.region(), origin);
            if !region_contains(&ops, bounds, pos) {
                return false;
            }
            c.activate();
            true
        });
        if activated {
            debug!("pointer constraint activated");
            self.input_protocols.constrained_surface = Some(surface);
        }
    }

    // ---------------------------------------------------------------------------------------
    // Keyboard focus hook + keyboard-shortcuts inhibitor.
    // ---------------------------------------------------------------------------------------

    /// Called from `SeatHandler::focus_changed` (the keyboard handle is locked there: never call
    /// back into it from this method).
    pub fn on_keyboard_focus_changed(&mut self, focused: Option<&WlSurface>) {
        let previous = self.input_protocols.keyboard_focus.take();
        if let Some(prev) = &previous
            && focused != Some(prev)
        {
            // Leaving a surface ends a user suspension of its inhibitor.
            self.input_protocols.suspended_inhibitors.remove(&prev.id());
        }
        self.input_protocols.keyboard_focus = focused.cloned();
        self.refresh_shortcuts_inhibitors();
        self.refresh_pointer_constraint();
    }

    /// (De)activate inhibitors so only the keyboard-focused, non-suspended surface's inhibitor is
    /// active, and none at all under `shortcuts_inhibitor disable`.
    pub fn refresh_shortcuts_inhibitors(&mut self) {
        self.input_protocols
            .inhibitors
            .retain(|i| i.wl_surface().is_alive());
        let enabled = self.config.input.shortcuts_inhibitor == ShortcutsInhibitorPolicy::Enable;
        let focus = self.input_protocols.keyboard_focus.clone();
        for inhibitor in &self.input_protocols.inhibitors {
            let surface = inhibitor.wl_surface();
            let want = enabled
                && focus.as_ref() == Some(surface)
                && !self
                    .input_protocols
                    .suspended_inhibitors
                    .contains(&surface.id());
            if want && !inhibitor.is_active() {
                inhibitor.activate();
            } else if !want && inhibitor.is_active() {
                inhibitor.inactivate();
            }
        }
    }

    /// Inhibitor state of the keyboard-focused surface.
    #[must_use]
    pub fn focused_inhibitor_state(&self) -> InhibitorState {
        if self.config.input.shortcuts_inhibitor == ShortcutsInhibitorPolicy::Disable {
            return InhibitorState::default();
        }
        let Some(focus) = self.input_protocols.keyboard_focus.as_ref() else {
            return InhibitorState::default();
        };
        self.input_protocols
            .inhibitors
            .iter()
            .find(|i| i.wl_surface() == focus)
            .map_or_else(InhibitorState::default, |i| InhibitorState {
                present: true,
                active: i.is_active(),
            })
    }

    /// Decide whether a key goes to the inhibiting client, the compositor, or toggles the
    /// inhibitor. Called from the `forward_key` filter (the keyboard handle is locked there).
    pub fn route_key_through_inhibitor(
        &mut self,
        modifiers: Modifiers,
        key: &str,
        pressed: bool,
    ) -> InhibitRoute {
        let state = self.focused_inhibitor_state();
        if !state.present {
            return InhibitRoute::Normal;
        }
        let escape = self.config.shortcuts_inhibit_escape();
        let route = route_key_for_inhibitor(
            &self.keymap,
            &self.wm.active_binding_mode,
            &escape,
            state,
            modifiers,
            key,
            pressed,
        );
        if route == InhibitRoute::ToggleInhibitor
            && let Some(focus) = self.input_protocols.keyboard_focus.clone()
        {
            let suspended = &mut self.input_protocols.suspended_inhibitors;
            if !suspended.remove(&focus.id()) {
                suspended.insert(focus.id());
            }
            info!(
                suspended = suspended.contains(&focus.id()),
                "keyboard shortcuts inhibitor toggled by escape combo"
            );
            self.refresh_shortcuts_inhibitors();
        }
        route
    }

    // ---------------------------------------------------------------------------------------
    // Touchpad gestures (bindgesture first, then zwp_pointer_gestures_v1).
    // ---------------------------------------------------------------------------------------

    fn gesture_bindings_active(&self) -> bool {
        !self.is_session_locked()
    }

    fn finish_gesture(&mut self, outcome: GestureOutcome) -> bool {
        match outcome {
            GestureOutcome::Forward => true,
            GestureOutcome::Consumed => false,
            GestureOutcome::Action(action) => {
                info!(?action, "gesture binding fired");
                self.execute_input_action(action);
                false
            }
        }
    }

    fn gesture_begin_outcome(&mut self, kind: GestureKind, fingers: u32) -> bool {
        self.idle_notifier_state.notify_activity(&self.seat);
        if !self.gesture_bindings_active() {
            return true;
        }
        let outcome =
            self.input_protocols
                .gestures
                .begin(&self.config.gesture_bindings, kind, fingers);
        outcome == GestureOutcome::Forward
    }

    fn gesture_end_outcome(&mut self, cancelled: bool) -> bool {
        let outcome = self
            .input_protocols
            .gestures
            .end(&self.config.gesture_bindings, cancelled);
        self.finish_gesture(outcome)
    }

    pub fn gesture_swipe_begin(&mut self, fingers: u32, time: u32) {
        if self.gesture_begin_outcome(GestureKind::Swipe, fingers)
            && let Some(pointer) = self.seat.get_pointer()
        {
            let serial = SERIAL_COUNTER.next_serial();
            pointer.gesture_swipe_begin(
                self,
                &GestureSwipeBeginEvent {
                    serial,
                    time,
                    fingers,
                },
            );
            pointer.frame(self);
        }
    }

    pub fn gesture_swipe_update(&mut self, dx: f64, dy: f64, time: u32) {
        let outcome = self.input_protocols.gestures.update(dx, dy, None, 0.0);
        if outcome == GestureOutcome::Forward
            && let Some(pointer) = self.seat.get_pointer()
        {
            pointer.gesture_swipe_update(
                self,
                &GestureSwipeUpdateEvent {
                    time,
                    delta: (dx, dy).into(),
                },
            );
            pointer.frame(self);
        }
    }

    pub fn gesture_swipe_end(&mut self, cancelled: bool, time: u32) {
        if self.gesture_end_outcome(cancelled)
            && let Some(pointer) = self.seat.get_pointer()
        {
            let serial = SERIAL_COUNTER.next_serial();
            pointer.gesture_swipe_end(
                self,
                &GestureSwipeEndEvent {
                    serial,
                    time,
                    cancelled,
                },
            );
            pointer.frame(self);
        }
    }

    pub fn gesture_pinch_begin(&mut self, fingers: u32, time: u32) {
        if self.gesture_begin_outcome(GestureKind::Pinch, fingers)
            && let Some(pointer) = self.seat.get_pointer()
        {
            let serial = SERIAL_COUNTER.next_serial();
            pointer.gesture_pinch_begin(
                self,
                &GesturePinchBeginEvent {
                    serial,
                    time,
                    fingers,
                },
            );
            pointer.frame(self);
        }
    }

    pub fn gesture_pinch_update(&mut self, dx: f64, dy: f64, scale: f64, rotation: f64, time: u32) {
        let outcome = self
            .input_protocols
            .gestures
            .update(dx, dy, Some(scale), rotation);
        if outcome == GestureOutcome::Forward
            && let Some(pointer) = self.seat.get_pointer()
        {
            pointer.gesture_pinch_update(
                self,
                &GesturePinchUpdateEvent {
                    time,
                    delta: (dx, dy).into(),
                    scale,
                    rotation,
                },
            );
            pointer.frame(self);
        }
    }

    pub fn gesture_pinch_end(&mut self, cancelled: bool, time: u32) {
        if self.gesture_end_outcome(cancelled)
            && let Some(pointer) = self.seat.get_pointer()
        {
            let serial = SERIAL_COUNTER.next_serial();
            pointer.gesture_pinch_end(
                self,
                &GesturePinchEndEvent {
                    serial,
                    time,
                    cancelled,
                },
            );
            pointer.frame(self);
        }
    }

    pub fn gesture_hold_begin(&mut self, fingers: u32, time: u32) {
        if self.gesture_begin_outcome(GestureKind::Hold, fingers)
            && let Some(pointer) = self.seat.get_pointer()
        {
            let serial = SERIAL_COUNTER.next_serial();
            pointer.gesture_hold_begin(
                self,
                &GestureHoldBeginEvent {
                    serial,
                    time,
                    fingers,
                },
            );
            pointer.frame(self);
        }
    }

    pub fn gesture_hold_end(&mut self, cancelled: bool, time: u32) {
        if self.gesture_end_outcome(cancelled)
            && let Some(pointer) = self.seat.get_pointer()
        {
            let serial = SERIAL_COUNTER.next_serial();
            pointer.gesture_hold_end(
                self,
                &GestureHoldEndEvent {
                    serial,
                    time,
                    cancelled,
                },
            );
            pointer.frame(self);
        }
    }

    // ---------------------------------------------------------------------------------------
    // Live input config reload.
    // ---------------------------------------------------------------------------------------

    /// Re-apply input config after `reload_config`: XKB keymap + repeat info on the seat
    /// keyboard, inhibitor policy, and a libinput generation bump for the DRM backend.
    pub fn apply_input_config(&mut self) {
        let next = self.config.input.clone();
        if next == self.input_protocols.applied_input {
            return;
        }
        let prev = std::mem::replace(&mut self.input_protocols.applied_input, next.clone());
        self.input_protocols.input_config_generation += 1;
        if let Some(keyboard) = self.seat.get_keyboard() {
            let xkb_changed = prev.xkb_layout != next.xkb_layout
                || prev.xkb_variant != next.xkb_variant
                || prev.xkb_options != next.xkb_options;
            if xkb_changed {
                let xkb = XkbConfig {
                    layout: &next.xkb_layout,
                    variant: next.xkb_variant.as_deref().unwrap_or(""),
                    options: next.xkb_options.clone(),
                    ..Default::default()
                };
                if let Err(err) = keyboard.set_xkb_config(self, xkb) {
                    warn!("reloaded XKB config rejected ({err:?}); keeping previous keymap");
                }
            }
            if prev.repeat_rate != next.repeat_rate || prev.repeat_delay != next.repeat_delay {
                keyboard.change_repeat_info(next.repeat_rate.max(1), next.repeat_delay.max(50));
            }
        }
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
    /// `poise_gesture swipe|pinch|hold <fingers> <dx> <dy> [scale] [rotation]`,
    /// `poise_inspect_input`.
    pub fn handle_input_ipc_command(&mut self, cmd: &str) -> Option<String> {
        let mut tokens = cmd.split_whitespace();
        let head = tokens.next()?;
        let nums: Vec<f64> = tokens.clone().filter_map(|t| t.parse().ok()).collect();
        let t = self.now_ms() as u32;
        let ok = || json!([{ "success": true }]).to_string();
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
                self.forward_key((nums[0] as u32 + 8).into(), state, t);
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
            "poise_inspect_input" => Some(self.inspect_input_json()),
            _ => None,
        }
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
            .and_then(|s| self.surface_to_id.get(&s.id()).copied())
            .map(|sid| sid.0);
        json!({
            "pointer": { "x": self.pointer_pos.x, "y": self.pointer_pos.y },
            "pointer_focus_surface_id": pointer_focus,
            "constraint": constraint,
            "shortcuts_inhibitor": {
                "present": inhibitor.present,
                "active": inhibitor.active,
                "policy": self.config.input.shortcuts_inhibitor,
            },
            "gesture_bindings": self.config.gesture_bindings.len(),
            "gesture_claimed": self.input_protocols.gestures.is_claimed(),
            "ime_popups": self.input_protocols.ime_popups.len(),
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

impl InputMethodHandler for PoiseState {
    fn new_popup(&mut self, surface: PopupSurface) {
        // Candidate windows are tracked but not composited yet (see docs/ROADMAP.md).
        debug!("input-method popup created");
        self.input_protocols.ime_popups.push(surface);
    }

    fn dismiss_popup(&mut self, surface: PopupSurface) {
        self.input_protocols
            .ime_popups
            .retain(|p| p.wl_surface() != surface.wl_surface());
    }

    fn popup_repositioned(&mut self, _surface: PopupSurface) {}

    fn parent_geometry(&self, parent: &WlSurface) -> Rectangle<i32, Logical> {
        let rect = self
            .surface_to_window
            .get(&parent.id())
            .and_then(|w| self.wm.window_to_node.get(w))
            .and_then(|n| self.wm.containers.get(n))
            .map(|c| c.rect)
            .unwrap_or_default();
        let (x, y, w, h) = rect.to_i32_rounded();
        Rectangle::new((x, y).into(), (w, h).into())
    }
}

impl KeyboardShortcutsInhibitHandler for PoiseState {
    fn keyboard_shortcuts_inhibit_state(&mut self) -> &mut KeyboardShortcutsInhibitState {
        &mut self.input_protocols.shortcuts_inhibit
    }

    fn new_inhibitor(&mut self, inhibitor: KeyboardShortcutsInhibitor) {
        debug!("keyboard shortcuts inhibitor requested");
        self.input_protocols.inhibitors.push(inhibitor);
        self.refresh_shortcuts_inhibitors();
    }

    fn inhibitor_destroyed(&mut self, inhibitor: KeyboardShortcutsInhibitor) {
        let surface = inhibitor.wl_surface().clone();
        self.input_protocols
            .inhibitors
            .retain(|i| i.wl_surface() != &surface);
        self.input_protocols
            .suspended_inhibitors
            .remove(&surface.id());
    }
}

impl PointerConstraintsHandler for PoiseState {
    fn new_constraint(
        &mut self,
        _surface: &WlSurface,
        _pointer: &smithay::input::pointer::PointerHandle<Self>,
    ) {
        self.refresh_pointer_constraint();
    }

    fn cursor_position_hint(
        &mut self,
        _surface: &WlSurface,
        _pointer: &smithay::input::pointer::PointerHandle<Self>,
        _location: SmithayPoint<f64, Logical>,
    ) {
        // Applied when the lock is released (see `refresh_pointer_constraint`).
    }
}

impl VirtualPointerHandler for PoiseState {
    fn virtual_pointer_motion(&mut self, time_msec: u32, dx: f64, dy: f64) {
        self.forward_relative_pointer_motion(dx, dy, dx, dy, u64::from(time_msec) * 1000);
    }

    fn virtual_pointer_motion_absolute(
        &mut self,
        time_msec: u32,
        x: f64,
        y: f64,
        output: Option<&WlOutput>,
    ) {
        let rect = output
            .and_then(|o| self.output_id_for_wl_output(o))
            .and_then(|id| self.output_rect_for(id))
            .or_else(|| self.wm.total_output_bounds())
            .unwrap_or_else(|| self.output_rect());
        let pos = Point::new(rect.x + (x as f32) * rect.w, rect.y + (y as f32) * rect.h);
        self.forward_pointer_motion(pos, time_msec);
    }

    fn virtual_pointer_button(&mut self, time_msec: u32, button: u32, pressed: bool) {
        self.forward_pointer_button(button, pressed, time_msec);
    }

    fn virtual_pointer_axis(&mut self, frame: AxisFrame) {
        self.forward_pointer_axis(frame);
    }
}

delegate_text_input_manager!(PoiseState);
delegate_input_method_manager!(PoiseState);
// Not `delegate_virtual_keyboard_manager!`: `crate::keys` handles the keyboards themselves.
smithay::reexports::wayland_server::delegate_global_dispatch!(PoiseState: [
    ZwpVirtualKeyboardManagerV1: VirtualKeyboardManagerGlobalData
] => VirtualKeyboardManagerState);
smithay::reexports::wayland_server::delegate_dispatch!(PoiseState: [
    ZwpVirtualKeyboardManagerV1: ()
] => VirtualKeyboardManagerState);
delegate_virtual_pointer!(PoiseState);
delegate_pointer_constraints!(PoiseState);
delegate_relative_pointer!(PoiseState);
delegate_keyboard_shortcuts_inhibit!(PoiseState);
delegate_pointer_gestures!(PoiseState);
