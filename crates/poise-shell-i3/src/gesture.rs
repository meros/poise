//! Touchpad gestures, as the engine hands them to the shell (contract 1,
//! [`poise_shell::Gesture`]). Routing is the shell's: a `bindgesture` binding that accepts the
//! kind and the finger count takes the gesture first, as in sway; then the overview takes a swipe
//! with its finger count and follows it; anything else goes to the client.

use poise_config::{GestureOutcome, InputAction};
use poise_input::GestureKind as BindKind;
use poise_shell::{Gesture, GestureKind, GesturePhase};
use poise_types::WindowId;
use serde_json::json;

use crate::ShellI3;
use crate::overview::Released;
use crate::pointer::{Notice, ShellAction};

/// What the shell made of one phase of a gesture.
#[derive(Debug, Default, PartialEq)]
pub struct GestureRoute {
    /// Forward this phase to the client. Only the answer to the begin counts: the engine pairs
    /// updates and the end with it.
    pub forward: bool,
    /// The `bindgesture` binding that fired at the end.
    pub binding: Option<InputAction>,
    /// What the engine should do besides, in order.
    pub actions: Vec<ShellAction>,
}

impl GestureRoute {
    fn forward() -> Self {
        Self {
            forward: true,
            ..Self::default()
        }
    }
}

/// The gesture in progress, as the shell routed its begin.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Claim {
    #[default]
    None,
    /// The tracker has it: a binding, or the client.
    Bindings,
    /// The overview follows it.
    Overview,
}

const fn bind_kind(kind: GestureKind) -> BindKind {
    match kind {
        GestureKind::Swipe => BindKind::Swipe,
        GestureKind::Pinch => BindKind::Pinch,
        GestureKind::Hold => BindKind::Hold,
    }
}

impl ShellI3 {
    /// One phase of a touchpad gesture. The engine forwards nothing of a gesture whose begin the
    /// shell took, and ends one with `End { cancelled: true }` when the session locks.
    pub fn gesture(&mut self, gesture: &Gesture) -> GestureRoute {
        match gesture.phase {
            GesturePhase::Begin { fingers } => self.gesture_begin(gesture.kind, fingers, gesture.time_ms),
            GesturePhase::Update {
                delta,
                scale,
                rotation,
            } => {
                if self.gesture_claim == Claim::Overview {
                    if let Some(o) = self.mode_stack.overview_mut() {
                        o.follow(delta.y, gesture.time_ms);
                    }
                    return GestureRoute {
                        forward: false,
                        binding: None,
                        actions: vec![ShellAction::Redraw],
                    };
                }
                let scale = (gesture.kind == GestureKind::Pinch).then_some(scale);
                let forward =
                    self.gestures
                        .update(f64::from(delta.x), f64::from(delta.y), scale, rotation);
                GestureRoute {
                    forward,
                    ..GestureRoute::default()
                }
            }
            GesturePhase::End { cancelled } => {
                let claim = std::mem::take(&mut self.gesture_claim);
                if claim == Claim::Overview {
                    return self.overview_release(cancelled, gesture.time_ms);
                }
                match self.gestures.end(&self.config.gesture_bindings, cancelled) {
                    GestureOutcome::Forward => GestureRoute::forward(),
                    GestureOutcome::Consumed => GestureRoute::default(),
                    GestureOutcome::Action(action) => GestureRoute {
                        forward: false,
                        binding: Some(action),
                        actions: Vec::new(),
                    },
                }
            }
        }
    }

    fn gesture_begin(&mut self, kind: GestureKind, fingers: u32, time_ms: u32) -> GestureRoute {
        // A gesture that never ended (the engine lost its end) is dropped.
        if self.gesture_claim == Claim::Overview {
            self.overview_release(true, time_ms);
        }
        let outcome = self
            .gestures
            .begin(&self.config.gesture_bindings, bind_kind(kind), fingers);
        if outcome != GestureOutcome::Forward {
            self.gesture_claim = Claim::Bindings;
            return GestureRoute::default();
        }
        let overview_fingers = self.config.overview_swipe_fingers;
        if kind == GestureKind::Swipe && overview_fingers > 0 && fingers == overview_fingers {
            let was_open = self.mode_stack.overview().is_some();
            if self.mode_stack.hold_overview(time_ms) {
                // The tracker forgets it: the overview follows it now.
                let _ = self.gestures.end(&self.config.gesture_bindings, true);
                self.gesture_claim = Claim::Overview;
                let mut actions = vec![ShellAction::Redraw];
                if !was_open {
                    actions.push(ShellAction::DismissPopups);
                    actions.push(ShellAction::Notify(self.overview_notice("gesture_begin")));
                }
                return GestureRoute {
                    forward: false,
                    binding: None,
                    actions,
                };
            }
        }
        // The client's: the tracker forgets it.
        let _ = self.gestures.end(&self.config.gesture_bindings, true);
        self.gesture_claim = Claim::None;
        GestureRoute::forward()
    }

    /// The fingers let go of the overview: it settles open, or closes.
    fn overview_release(&mut self, cancelled: bool, time_ms: u32) -> GestureRoute {
        let released = self
            .mode_stack
            .overview_mut()
            .map(|o| o.release(cancelled, time_ms));
        if released == Some(Released::Closed) {
            self.mode_stack.close_overview();
        }
        GestureRoute {
            forward: false,
            binding: None,
            actions: vec![
                ShellAction::Redraw,
                ShellAction::Notify(self.overview_notice(match released {
                    Some(Released::Open) => "gesture_open",
                    _ => "gesture_close",
                })),
            ],
        }
    }

    fn overview_notice(&self, action: &str) -> Notice {
        let modes = &self.mode_stack;
        Notice::mode(json!({
            "action": action,
            "composition_mode": modes.active_mode_name(),
            "overview_active": modes.is_overview_active(),
            "pip_window": modes.clone_preview_window().map(WindowId::raw),
            "peek_workspace": modes.peek_workspace(),
        }))
    }
}
