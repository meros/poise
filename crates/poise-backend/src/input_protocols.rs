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

use std::collections::{HashMap, HashSet};

use poise_shell::config::InputConfig;
use poise_input::{
    GestureKind, InhibitorState, RegionOp, ShortcutsInhibitorPolicy, confine_point,
    region_contains,
};
use poise_math::{Point, Rect};
use poise_scene::{SceneNodeId, SceneNodeKind, SurfaceId};
use poise_shell::{Gesture, GesturePhase, Handled};
use serde_json::json;
use smithay::input::keyboard::XkbConfig;
use smithay::input::pointer::{
    AxisFrame, CursorImageStatus, GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent,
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

/// Stacking layer for `zwp_input_popup_surface_v2` IME candidate popups: above windows, `top`
/// layer surfaces (600), and `xdg_popup`s (700+), below `overlay` (800).
const IME_POPUP_Z: i32 = 750;

/// One tracked `zwp_input_popup_surface_v2` IME candidate popup with its scene node.
pub struct TrackedImePopup {
    pub surface: PopupSurface,
    pub surface_id: SurfaceId,
    pub scene_node: SceneNodeId,
}

/// Place an IME candidate popup of size `(pw, ph)` relative to `cursor` (in global logical
/// coordinates) within `output`.
///
/// Prefers directly below `cursor` left-aligned; flips above `cursor` if the bottom edge would
/// overflow `output` and above fits; clamps horizontally and vertically to stay inside `output`.
#[must_use]
pub fn place_ime_popup(cursor: Rect, popup_size: (f32, f32), output: Rect) -> Rect {
    let (pw, ph) = (popup_size.0.max(0.0), popup_size.1.max(0.0));
    let mut x = cursor.x;
    let mut y = cursor.bottom();

    if y + ph > output.bottom() {
        let above_y = cursor.y - ph;
        if above_y >= output.y {
            y = above_y;
        } else {
            y = (output.bottom() - ph).max(output.y);
        }
    }
    if y < output.y {
        y = output.y;
    }

    if x + pw > output.right() {
        x = (output.right() - pw).max(output.x);
    }
    if x < output.x {
        x = output.x;
    }

    Rect::new(x, y, pw, ph)
}

/// Who has the gesture in progress.
#[derive(Debug, Clone, PartialEq)]
pub enum GestureOwner {
    /// The client under the pointer gets every phase.
    Client,
    /// The shell took it: no client sees any of it.
    Shell,
    /// The shell waits for its direction: the phases so far, held back from the client.
    Held(Vec<(GesturePhase, u32)>),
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
            gesture: None,
            ime_popups: HashMap::new(),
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
        self.pointer_is_back(false);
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
        self.pointer_is_back(false);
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
                let at = self.along_screens(self.pointer_pos, clamped);
                self.forward_pointer_motion_unconstrained(at, time_msec);
            }
            None => {
                let at = self.along_screens(self.pointer_pos, target);
                self.forward_pointer_motion_unconstrained(at, time_msec);
            }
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

    /// The pointer-focused surface, its visible world-space bounding rectangle, and its virtual
    /// focus origin (`pointer_pos - hit.local_pos`) so Smithay computes exact surface-local
    /// coordinates even under scaling, rotation, perspective, `workspace_transform`, and clones.
    fn pointer_focus_geometry(&self) -> Option<(WlSurface, Rect, Point)> {
        let focus = self.seat.get_pointer()?.current_focus()?;
        let hit = poise_input::hit_test(&self.scene, self.pointer_pos)?;
        let hit_surface = self.surface_id_to_wl.get(&hit.surface_id)?;
        if *hit_surface != focus {
            return None;
        }
        let rect = self
            .scene
            .world_bounds(hit.node_id)
            .or_else(|| self.scene.get(hit.node_id).map(|n| n.local_rect))?;
        let virtual_origin = Point::new(
            self.pointer_pos.x - hit.local_pos.x,
            self.pointer_pos.y - hit.local_pos.y,
        );
        Some((focus, rect, virtual_origin))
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
                self.pointer_pos = self.on_screens(Point::new(o.x + h.x as f32, o.y + h.y as f32));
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
        if previous.as_ref() != focused {
            self.ping_surface_window(focused, crate::xdg_ping::PingReason::Focus);
        }
        self.refresh_shortcuts_inhibitors();
        self.refresh_pointer_constraint();
    }

    /// (De)activate inhibitors so only the keyboard-focused, non-suspended surface's inhibitor is
    /// active, and none at all under `shortcuts_inhibitor disable`.
    pub fn refresh_shortcuts_inhibitors(&mut self) {
        self.input_protocols
            .inhibitors
            .retain(|i| i.wl_surface().is_alive());
        let enabled = self.input_protocols.applied_input.shortcuts_inhibitor
            == ShortcutsInhibitorPolicy::Enable;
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
        if self.input_protocols.applied_input.shortcuts_inhibitor
            == ShortcutsInhibitorPolicy::Disable
        {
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

    /// The escape combo of a shortcuts inhibitor was pressed: suspend the focused surface's
    /// inhibitor, or resume it. Called from the `forward_key` filter (the keyboard handle is
    /// locked there).
    pub fn toggle_focused_inhibitor(&mut self) {
        let Some(focus) = self.input_protocols.keyboard_focus.clone() else {
            return;
        };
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

    // ---------------------------------------------------------------------------------------
    // Touchpad gestures (bindgesture first, then zwp_pointer_gestures_v1).
    // ---------------------------------------------------------------------------------------

    /// One phase of a touchpad gesture: to the shell first, then to the client under the pointer
    /// (`zwp_pointer_gestures_v1`) when the shell does not take it. While the shell waits for a
    /// swipe's direction, the engine holds the begin and the updates; when the shell lets the
    /// gesture go, they are replayed to the client in order, so no swipe is lost. While the session
    /// is locked the shell gets nothing.
    fn gesture_phase(&mut self, kind: GestureKind, phase: GesturePhase, time: u32) {
        self.pointer_is_back(true);
        if let GesturePhase::Begin { .. } = phase {
            self.idle_notifier_state.notify_activity(&self.seat);
            // A begin without the last end: end that one first.
            self.cancel_shell_gesture(time);
            self.input_protocols.gesture = None;
            if self.is_session_locked() {
                self.input_protocols.gesture = Some((kind, GestureOwner::Client));
                self.send_gesture(kind, phase, time);
                return;
            }
            let owner = match self.ask_shell(kind, phase, time) {
                Handled::Pending => GestureOwner::Held(vec![(phase, time)]),
                Handled::No => {
                    self.send_gesture(kind, phase, time);
                    GestureOwner::Client
                }
                Handled::Yes => GestureOwner::Shell,
            };
            self.input_protocols.gesture = Some((kind, owner));
            return;
        }
        let end = matches!(phase, GesturePhase::End { .. });
        let owner = match self.input_protocols.gesture.take() {
            Some((k, owner)) if k == kind => owner,
            // An update or an end without its begin goes to the client, as before.
            other => {
                self.input_protocols.gesture = other;
                self.send_gesture(kind, phase, time);
                return;
            }
        };
        let next = match owner {
            GestureOwner::Client => {
                self.send_gesture(kind, phase, time);
                GestureOwner::Client
            }
            GestureOwner::Shell => {
                let _ = self.ask_shell(kind, phase, time);
                GestureOwner::Shell
            }
            GestureOwner::Held(mut held) => match self.ask_shell(kind, phase, time) {
                Handled::Pending if !end => {
                    held.push((phase, time));
                    GestureOwner::Held(held)
                }
                Handled::No => {
                    // The shell let it go: the client gets all of it, from the begin.
                    for (p, t) in held {
                        self.send_gesture(kind, p, t);
                    }
                    self.send_gesture(kind, phase, time);
                    GestureOwner::Client
                }
                Handled::Yes | Handled::Pending => GestureOwner::Shell,
            },
        };
        if !end {
            self.input_protocols.gesture = Some((kind, next));
        }
    }

    /// The shell's answer to one phase: it runs what the gesture does itself.
    fn ask_shell(&mut self, kind: GestureKind, phase: GesturePhase, time: u32) -> Handled {
        let kind = match kind {
            GestureKind::Swipe => poise_shell::GestureKind::Swipe,
            GestureKind::Pinch => poise_shell::GestureKind::Pinch,
            GestureKind::Hold => poise_shell::GestureKind::Hold,
        };
        let event = poise_shell::Event::Gesture(Gesture {
            kind,
            phase,
            time_ms: time,
        });
        self.call_shell(|shell, me, fx| shell.event(me, &event, fx))
    }

    /// End a gesture the shell took or holds, as cancelled: the session locks, the VT is switched
    /// away, or a new gesture begins without the last one's end. A held gesture is dropped: the
    /// client never saw its begin.
    pub(crate) fn cancel_shell_gesture(&mut self, time: u32) {
        let Some((kind, owner)) = self.input_protocols.gesture.take() else {
            return;
        };
        if matches!(owner, GestureOwner::Client) {
            self.input_protocols.gesture = Some((kind, owner));
            return;
        }
        let _ = self.ask_shell(kind, GesturePhase::End { cancelled: true }, time);
    }

    /// Send one phase to the client under the pointer.
    fn send_gesture(&mut self, kind: GestureKind, phase: GesturePhase, time: u32) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        match (kind, phase) {
            (GestureKind::Swipe, GesturePhase::Begin { fingers }) => pointer.gesture_swipe_begin(
                self,
                &GestureSwipeBeginEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                    fingers,
                },
            ),
            (GestureKind::Swipe, GesturePhase::Update { delta, .. }) => pointer
                .gesture_swipe_update(
                    self,
                    &GestureSwipeUpdateEvent {
                        time,
                        delta: (f64::from(delta.x), f64::from(delta.y)).into(),
                    },
                ),
            (GestureKind::Swipe, GesturePhase::End { cancelled }) => pointer.gesture_swipe_end(
                self,
                &GestureSwipeEndEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                    cancelled,
                },
            ),
            (GestureKind::Pinch, GesturePhase::Begin { fingers }) => pointer.gesture_pinch_begin(
                self,
                &GesturePinchBeginEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                    fingers,
                },
            ),
            (
                GestureKind::Pinch,
                GesturePhase::Update {
                    delta,
                    scale,
                    rotation,
                },
            ) => pointer.gesture_pinch_update(
                self,
                &GesturePinchUpdateEvent {
                    time,
                    delta: (f64::from(delta.x), f64::from(delta.y)).into(),
                    scale,
                    rotation,
                },
            ),
            (GestureKind::Pinch, GesturePhase::End { cancelled }) => pointer.gesture_pinch_end(
                self,
                &GesturePinchEndEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                    cancelled,
                },
            ),
            (GestureKind::Hold, GesturePhase::Begin { fingers }) => pointer.gesture_hold_begin(
                self,
                &GestureHoldBeginEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                    fingers,
                },
            ),
            (GestureKind::Hold, GesturePhase::End { cancelled }) => pointer.gesture_hold_end(
                self,
                &GestureHoldEndEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                    cancelled,
                },
            ),
            (GestureKind::Hold, GesturePhase::Update { .. }) => return,
        }
        pointer.frame(self);
    }

    pub fn gesture_swipe_begin(&mut self, fingers: u32, time: u32) {
        self.gesture_phase(GestureKind::Swipe, GesturePhase::Begin { fingers }, time);
    }

    pub fn gesture_swipe_update(&mut self, dx: f64, dy: f64, time: u32) {
        let phase = GesturePhase::Update {
            delta: Point::new(dx as f32, dy as f32),
            scale: 1.0,
            rotation: 0.0,
        };
        self.gesture_phase(GestureKind::Swipe, phase, time);
    }

    pub fn gesture_swipe_end(&mut self, cancelled: bool, time: u32) {
        self.gesture_phase(GestureKind::Swipe, GesturePhase::End { cancelled }, time);
    }

    pub fn gesture_pinch_begin(&mut self, fingers: u32, time: u32) {
        self.gesture_phase(GestureKind::Pinch, GesturePhase::Begin { fingers }, time);
    }

    pub fn gesture_pinch_update(&mut self, dx: f64, dy: f64, scale: f64, rotation: f64, time: u32) {
        let phase = GesturePhase::Update {
            delta: Point::new(dx as f32, dy as f32),
            scale,
            rotation,
        };
        self.gesture_phase(GestureKind::Pinch, phase, time);
    }

    pub fn gesture_pinch_end(&mut self, cancelled: bool, time: u32) {
        self.gesture_phase(GestureKind::Pinch, GesturePhase::End { cancelled }, time);
    }

    pub fn gesture_hold_begin(&mut self, fingers: u32, time: u32) {
        self.gesture_phase(GestureKind::Hold, GesturePhase::Begin { fingers }, time);
    }

    pub fn gesture_hold_end(&mut self, cancelled: bool, time: u32) {
        self.gesture_phase(GestureKind::Hold, GesturePhase::End { cancelled }, time);
    }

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
            self.reapply_xkb_numlock(xkb_changed, prev.xkb_numlock);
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
    /// `poise_test_session pause|resume` (a VT switch away and back; DRM on a `noop` seat only),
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
                self.physical_button(nums[0] as u32, nums[1] != 0.0, t);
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
                self.test_session_switch = match tokens.next()? {
                    "pause" => Some(false),
                    "resume" => Some(true),
                    _ => return None,
                };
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
            "cursor_hidden": matches!(self.cursor_status, CursorImageStatus::Hidden),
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

    /// Scene node of a tracked IME popup surface (so its subsurfaces can attach to it).
    #[must_use]
    pub(crate) fn ime_popup_scene_node_for(&self, surface: &ObjectId) -> Option<SceneNodeId> {
        self.input_protocols
            .ime_popups
            .get(surface)
            .map(|p| p.scene_node)
    }

    /// The surface with the text cursor that a tracked IME popup belongs to.
    pub(crate) fn ime_popup_parent_of(&self, surface: &ObjectId) -> Option<WlSurface> {
        let popup = self.input_protocols.ime_popups.get(surface)?;
        popup.surface.get_parent().map(|p| p.surface.clone())
    }

    /// Drop any tracked IME popup whose underlying `wl_surface` was destroyed (client disconnect
    /// or explicit `wl_surface.destroy`).
    pub(crate) fn forget_ime_popup_surface(&mut self, surface: &WlSurface) {
        let key = surface.id();
        if let Some(tracked) = self.input_protocols.ime_popups.remove(&key) {
            if let Some(node) = self.scene.get(tracked.scene_node)
                && node.visible
            {
                self.scene.damage.add_rect(node.local_rect);
            }
            self.scene.remove_node(tracked.scene_node);
            self.forget_surface(&key);
        }
    }

    /// Recompute every tracked `zwp_input_popup_surface_v2` node's rect and visibility from its
    /// parent surface and cursor rectangle, and prune any dead popups.
    pub(crate) fn sync_ime_popup_rects(&mut self) {
        if self.input_protocols.ime_popups.is_empty() {
            return;
        }
        let keys: Vec<ObjectId> = self.input_protocols.ime_popups.keys().cloned().collect();
        let mut dead: Vec<ObjectId> = Vec::new();

        for key in keys {
            let Some(tracked) = self.input_protocols.ime_popups.get(&key) else {
                continue;
            };
            if !tracked.surface.alive() {
                dead.push(key);
                continue;
            }
            let scene_node = tracked.scene_node;
            let sid = tracked.surface_id;
            let popup = tracked.surface.clone();

            let parent_info = popup.get_parent().map(|parent| {
                self.popup_parent_transform_info(&parent.surface)
                    .unwrap_or_else(|| {
                        let loc = parent.location;
                        (
                            Point::new(loc.loc.x as f32, loc.loc.y as f32),
                            true,
                            poise_math::Mat4::IDENTITY,
                            1.0,
                            None,
                        )
                    })
            });

            let size = self.scene.surfaces.get(sid).and_then(|s| {
                s.viewport_dst.or_else(|| {
                    s.live_buffer.map(|b| {
                        let sc = s.buffer_scale.max(1) as f32;
                        (b.width as f32 / sc, b.height as f32 / sc)
                    })
                })
            });

            let placement = match (parent_info, size) {
                (
                    Some((parent_origin, parent_visible, transform, alpha, only_output)),
                    Some((w, h)),
                ) if w > 0.0 && h > 0.0 => {
                    let cr = popup.text_input_rectangle();
                    let cursor = Rect::new(
                        parent_origin.x + cr.loc.x as f32,
                        parent_origin.y + cr.loc.y as f32,
                        cr.size.w.max(0) as f32,
                        cr.size.h.max(0) as f32,
                    );
                    let output = self
                        .output_at(cursor.origin())
                        .or_else(|| self.output_at(parent_origin))
                        .and_then(|id| self.output_rect_for(id))
                        .unwrap_or_else(|| self.output_rect());
                    let placed = place_ime_popup(cursor, (w, h), output);
                    popup.set_location(
                        (
                            (placed.x - parent_origin.x).round() as i32,
                            (placed.y - parent_origin.y).round() as i32,
                        )
                            .into(),
                    );
                    Some((
                        placed,
                        parent_visible && alpha > 0.001,
                        transform,
                        alpha,
                        only_output,
                    ))
                }
                _ => None,
            };

            let unchanged = self
                .scene
                .get(scene_node)
                .is_some_and(|node| match placement {
                    Some((placed, visible, transform, alpha, only_output)) => {
                        node.local_rect.approx_eq(placed, 1e-4)
                            && node.visible == visible
                            && node.transform.approx_eq(transform, 1e-5)
                            && (node.opacity - alpha).abs() <= 1e-5
                            && node.only_output == only_output
                    }
                    None => !node.visible,
                });
            if !unchanged && let Some(node) = self.scene.get_mut(scene_node) {
                if let Some((placed, visible, transform, alpha, only_output)) = placement {
                    node.local_rect = placed;
                    node.visible = visible;
                    node.transform = transform;
                    node.opacity = alpha;
                    node.only_output = only_output;
                } else {
                    node.visible = false;
                }
            }
        }

        for key in dead {
            if let Some(tracked) = self.input_protocols.ime_popups.remove(&key) {
                if let Some(node) = self.scene.get(tracked.scene_node)
                    && node.visible
                {
                    self.scene.damage.add_rect(node.local_rect);
                }
                self.scene.remove_node(tracked.scene_node);
                self.forget_surface(&key);
            }
        }
    }
}

// -------------------------------------------------------------------------------------------
// Smithay handler impls + delegates.
// -------------------------------------------------------------------------------------------

impl InputMethodHandler for PoiseState {
    fn new_popup(&mut self, surface: PopupSurface) {
        debug!("input-method popup created");
        let wl_surface = surface.wl_surface().clone();
        let key = wl_surface.id();

        // Remove any previous scene node if Smithay re-activates the same popup on a new parent.
        if let Some(prev) = self.input_protocols.ime_popups.remove(&key) {
            self.scene.remove_node(prev.scene_node);
        }

        let sid = self.ensure_surface_id(&wl_surface);
        let scene_node = self.scene.add_node(
            self.scene.root,
            SceneNodeKind::SurfaceInstance {
                surface: sid,
                window: None,
                use_frozen_snapshot: false,
            },
            Rect::ZERO,
        );
        if let Some(n) = self.scene.get_mut(scene_node) {
            n.z_index = IME_POPUP_Z;
            n.visible = false;
        }

        self.input_protocols.ime_popups.insert(
            key,
            TrackedImePopup {
                surface,
                surface_id: sid,
                scene_node,
            },
        );
        self.update_surface_output(&wl_surface);
        self.sync_ime_popup_rects();
    }

    fn dismiss_popup(&mut self, surface: PopupSurface) {
        let key = surface.wl_surface().id();
        if let Some(tracked) = self.input_protocols.ime_popups.remove(&key) {
            if let Some(node) = self.scene.get(tracked.scene_node)
                && node.visible
            {
                self.scene.damage.add_rect(node.local_rect);
            }
            self.scene.remove_node(tracked.scene_node);
            // Keep the uploaded surface buffer alive if the popup is merely being moved across
            // focused surfaces; free it when the surface is actually dead.
            if !surface.alive() {
                self.forget_surface(&key);
            }
        }
    }

    fn popup_repositioned(&mut self, surface: PopupSurface) {
        let key = surface.wl_surface().id();
        if let Some(tracked) = self.input_protocols.ime_popups.get_mut(&key) {
            tracked.surface = surface;
        }
        self.sync_ime_popup_rects();
    }

    fn parent_geometry(&self, parent: &WlSurface) -> Rectangle<i32, Logical> {
        let rect = if let Some((origin, ..)) = self.popup_parent_transform_info(parent) {
            let size = self
                .surface_to_window
                .get(&parent.id())
                .and_then(|w| self.window_plan(*w))
                .map(|p| (p.frame.w, p.frame.h))
                .or_else(|| {
                    self.layer_surfaces
                        .get(&parent.id())
                        .map(|l| (l.rect.w, l.rect.h))
                })
                .unwrap_or((0.0, 0.0));
            Rect::new(origin.x, origin.y, size.0, size.1)
        } else {
            self.surface_to_window
                .get(&parent.id())
                .and_then(|w| self.window_plan(*w))
                .map(|p| p.frame)
                .unwrap_or_default()
        };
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
            .or_else(|| self.total_output_bounds())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ime_popup_places_below_flips_above_and_clamps_to_output() {
        let out = Rect::new(0.0, 0.0, 1280.0, 720.0);

        // Normal middle position: directly below cursor, left-aligned.
        let placed = place_ime_popup(Rect::new(100.0, 80.0, 2.0, 20.0), (200.0, 120.0), out);
        assert_eq!(placed, Rect::new(100.0, 100.0, 200.0, 120.0));

        // Near bottom-right edge: flips above cursor and clamps horizontally inside output.
        let flipped = place_ime_popup(Rect::new(1180.0, 660.0, 2.0, 20.0), (200.0, 120.0), out);
        assert_eq!(flipped, Rect::new(1080.0, 540.0, 200.0, 120.0));

        // Cursor near top-left with oversized popup clamps inside output origin.
        let clamped = place_ime_popup(Rect::new(-10.0, 10.0, 2.0, 20.0), (200.0, 800.0), out);
        assert_eq!(clamped, Rect::new(0.0, 0.0, 200.0, 800.0));
    }
}
