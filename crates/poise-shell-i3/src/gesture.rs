//! Touchpad gestures, as the engine hands them to the shell (contract 1,
//! [`poise_shell::Gesture`]). Routing is the shell's:
//!
//! 1. A `bindgesture` binding that accepts the kind and the finger count takes the gesture at its
//!    begin and fires at its end, as in sway. It wins over everything below.
//! 2. A swipe with the overview's finger count (`poise_overview_gesture`, four by default) is the
//!    shell's. Its first updates decide what it does: vertical opens or closes the overview
//!    ([`crate::overview`]), horizontal switches workspace ([`crate::swipe`]). Both follow the
//!    fingers.
//! 3. On a workspace whose engine scrolls a strip, a swipe with the strip's finger count
//!    (`poise_strip_gesture`, three by default) is the shell's: horizontal scrolls the strip and
//!    lets go with the fingers' speed (`ScrollCommand::Fling`); vertical does nothing.
//! 4. Anything else goes to the client.
//!
//! For 2 and 3 the shell answers the begin with `pending`: the engine holds the begin and the
//! updates back from the client until the first updates show the direction. A direction the shell
//! has a use for is the shell's; any other (vertical on a strip, horizontal while the overview is
//! up) is let go, and the engine replays the begin and the held updates to the client under the
//! pointer, so no swipe is lost. A `bindgesture` binding takes the gesture at the begin, as in
//! sway.

use poise_config::{GestureOutcome, InputAction};
use poise_input::GestureKind as BindKind;
use poise_shell::{Gesture, GestureKind, GesturePhase};
use poise_types::WindowId;
use poise_wm::{EngineCommand, LayoutEngineKind, ScrollCommand, WmCommand, WmState};
use serde_json::json;

use crate::ShellI3;
use crate::overview::Released;
use crate::pointer::{Notice, ShellAction};
use crate::swipe::{Speed, WorkspaceSwipe};

/// Travel, in logical pixels, after which a swipe's direction is decided.
const DECIDE_PX: f32 = 12.0;

/// What the shell made of one phase of a gesture.
#[derive(Debug, Default, PartialEq)]
pub struct GestureRoute {
    /// Forward this phase to the client. The engine pairs updates and the end with the begin's
    /// answer: a gesture taken at its begin stays the shell's, one forwarded stays the client's.
    pub forward: bool,
    /// The shell has not decided yet: hold this phase back from the client. The first answer
    /// that is not pending decides; with `forward`, the engine replays what it held first.
    pub pending: bool,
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

    fn taken(actions: Vec<ShellAction>) -> Self {
        Self {
            actions,
            ..Self::default()
        }
    }

    fn pending() -> Self {
        Self {
            pending: true,
            ..Self::default()
        }
    }
}

/// What a swipe the shell took can be, before its direction is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Use {
    /// The overview's finger count: vertical is the overview, horizontal the workspaces.
    Overview,
    /// The strip's finger count on a strip: horizontal scrolls it.
    Strip,
}

/// The gesture in progress, as the shell routed it.
#[derive(Debug, Clone, Default)]
pub(crate) enum Claim {
    /// The client's, or none.
    #[default]
    None,
    /// The tracker has it: a `bindgesture` binding.
    Bindings,
    /// The shell's, until its first updates show the direction.
    Pending { what: Use, dx: f32, dy: f32 },
    /// The overview follows it.
    Overview,
    /// The workspaces follow it ([`ShellI3::swipe`]).
    Workspace,
    /// The strip scrolls with it: the travel so far, and its speed.
    Strip { travel: f32, speed: Speed },
}

const fn bind_kind(kind: GestureKind) -> BindKind {
    match kind {
        GestureKind::Swipe => BindKind::Swipe,
        GestureKind::Pinch => BindKind::Pinch,
        GestureKind::Hold => BindKind::Hold,
    }
}

fn scroll(cmd: ScrollCommand) -> ShellAction {
    ShellAction::Wm(WmCommand::Layout(EngineCommand::Scroll(cmd)))
}

impl ShellI3 {
    /// One phase of a touchpad gesture. The engine forwards nothing of a gesture whose begin the
    /// shell took, and ends one with `End { cancelled: true }` when the session locks.
    pub fn gesture(&mut self, wm: &WmState, gesture: &Gesture) -> GestureRoute {
        let t = gesture.time_ms;
        match gesture.phase {
            GesturePhase::Begin { fingers } => self.gesture_begin(wm, gesture.kind, fingers, t),
            GesturePhase::Update {
                delta,
                scale,
                rotation,
            } => {
                let claim = std::mem::take(&mut self.gesture_claim);
                let (claim, route) = match claim {
                    Claim::None | Claim::Bindings => {
                        let scale = (gesture.kind == GestureKind::Pinch).then_some(scale);
                        let forward = self.gestures.update(
                            f64::from(delta.x),
                            f64::from(delta.y),
                            scale,
                            rotation,
                        );
                        let route = GestureRoute {
                            forward,
                            ..GestureRoute::default()
                        };
                        (claim, route)
                    }
                    Claim::Pending { what, dx, dy } => {
                        let (dx, dy) = (dx + delta.x, dy + delta.y);
                        if dx.hypot(dy) < DECIDE_PX {
                            (Claim::Pending { what, dx, dy }, GestureRoute::pending())
                        } else {
                            self.decide(wm, what, dx, dy, t)
                        }
                    }
                    Claim::Overview => {
                        if let Some(o) = self.mode_stack.overview_mut() {
                            o.follow(delta.y, t);
                        }
                        (
                            Claim::Overview,
                            GestureRoute::taken(vec![ShellAction::Redraw]),
                        )
                    }
                    Claim::Workspace => {
                        if let Some(s) = self.swipe.as_mut() {
                            s.follow(delta.x, t);
                        }
                        (
                            Claim::Workspace,
                            GestureRoute::taken(vec![ShellAction::Redraw]),
                        )
                    }
                    Claim::Strip { travel, mut speed } => {
                        let travel = travel - delta.x;
                        speed.push(t, travel);
                        (
                            Claim::Strip { travel, speed },
                            GestureRoute::taken(vec![scroll(ScrollCommand::By(-delta.x))]),
                        )
                    }
                };
                self.gesture_claim = claim;
                route
            }
            GesturePhase::End { cancelled } => match std::mem::take(&mut self.gesture_claim) {
                Claim::Overview => self.overview_release(cancelled, t),
                Claim::Workspace => self.swipe_release(cancelled, t),
                Claim::Strip { speed, .. } => {
                    let v = if cancelled { 0.0 } else { speed.at(t) };
                    GestureRoute::taken(vec![scroll(ScrollCommand::Fling(v))])
                }
                // Too short to show a direction: the client gets all of it.
                Claim::Pending { .. } | Claim::None => GestureRoute::forward(),
                Claim::Bindings => {
                    match self.gestures.end(&self.config.gesture_bindings, cancelled) {
                        GestureOutcome::Forward => GestureRoute::forward(),
                        GestureOutcome::Consumed => GestureRoute::default(),
                        GestureOutcome::Action(action) => GestureRoute {
                            binding: Some(action),
                            ..GestureRoute::default()
                        },
                    }
                }
            },
        }
    }

    fn gesture_begin(
        &mut self,
        wm: &WmState,
        kind: GestureKind,
        fingers: u32,
        t: u32,
    ) -> GestureRoute {
        // A gesture that never ended (the engine lost its end) ends now, cancelled.
        match std::mem::take(&mut self.gesture_claim) {
            Claim::Overview => {
                self.overview_release(true, t);
            }
            Claim::Workspace => {
                self.swipe_release(true, t);
            }
            _ => {}
        }
        let outcome = self
            .gestures
            .begin(&self.config.gesture_bindings, bind_kind(kind), fingers);
        if outcome != GestureOutcome::Forward {
            self.gesture_claim = Claim::Bindings;
            return GestureRoute::default();
        }
        // The client's, or the shell's for the swipes it follows: either way the tracker forgets
        // it.
        let _ = self.gestures.end(&self.config.gesture_bindings, true);
        let Some(what) = self.swipe_use(wm, kind, fingers) else {
            return GestureRoute::forward();
        };
        self.gesture_claim = Claim::Pending {
            what,
            dx: 0.0,
            dy: 0.0,
        };
        GestureRoute::pending()
    }

    /// Which of the shell's swipes a gesture with `fingers` can be, if any.
    fn swipe_use(&self, wm: &WmState, kind: GestureKind, fingers: u32) -> Option<Use> {
        if kind != GestureKind::Swipe {
            return None;
        }
        let mode = self.mode_stack.active_mode_name();
        let strip = self.config.strip_swipe_fingers;
        let on_strip = wm
            .active_workspace_id()
            .and_then(|id| wm.workspaces.get(&id))
            .is_some_and(|ws| ws.layout_engine == LayoutEngineKind::Scrolling);
        if strip > 0 && fingers == strip && on_strip && mode == "normal" {
            return Some(Use::Strip);
        }
        let overview = self.config.overview_swipe_fingers;
        (overview > 0 && fingers == overview && (mode == "normal" || mode == "overview"))
            .then_some(Use::Overview)
    }

    /// The first updates of a swipe the shell took showed its direction.
    fn decide(
        &mut self,
        wm: &WmState,
        what: Use,
        dx: f32,
        dy: f32,
        t: u32,
    ) -> (Claim, GestureRoute) {
        let vertical = dy.abs() > dx.abs();
        match (what, vertical) {
            (Use::Overview, true) => {
                let was_open = self.mode_stack.overview().is_some();
                if !self.mode_stack.hold_overview(t) {
                    return (Claim::None, GestureRoute::forward());
                }
                if let Some(o) = self.mode_stack.overview_mut() {
                    o.follow(dy, t);
                }
                let mut actions = vec![ShellAction::Redraw];
                if !was_open {
                    actions.push(ShellAction::DismissPopups);
                    actions.push(ShellAction::Notify(self.overview_notice("gesture_begin")));
                }
                (Claim::Overview, GestureRoute::taken(actions))
            }
            (Use::Overview, false) if self.mode_stack.overview().is_none() => {
                let Some(mut swipe) = WorkspaceSwipe::begin(wm, t) else {
                    return (Claim::None, GestureRoute::forward());
                };
                swipe.follow(dx, t);
                self.swipe = Some(swipe);
                (
                    Claim::Workspace,
                    GestureRoute::taken(vec![ShellAction::Redraw, ShellAction::DismissPopups]),
                )
            }
            (Use::Strip, false) => {
                let mut speed = Speed::default();
                speed.push(t, 0.0);
                speed.push(t, -dx);
                (
                    Claim::Strip { travel: -dx, speed },
                    GestureRoute::taken(vec![scroll(ScrollCommand::By(-dx))]),
                )
            }
            // No use for this direction: the client gets the swipe, from its begin.
            _ => (Claim::None, GestureRoute::forward()),
        }
    }

    /// The fingers let go of a workspace swipe: switch, or stay, and settle either way.
    fn swipe_release(&mut self, cancelled: bool, t: u32) -> GestureRoute {
        let Some(swipe) = self.swipe.as_mut() else {
            return GestureRoute::taken(Vec::new());
        };
        let mut actions = Vec::new();
        if let Some(name) = swipe.release(cancelled, t) {
            actions.push(ShellAction::Wm(WmCommand::FocusWorkspace(name)));
        }
        actions.push(ShellAction::Redraw);
        GestureRoute::taken(actions)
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
        GestureRoute::taken(vec![
            ShellAction::Redraw,
            ShellAction::Notify(self.overview_notice(match released {
                Some(Released::Open) => "gesture_open",
                _ => "gesture_close",
            })),
        ])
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

    /// A workspace swipe is drawn, held or settling: the engine keeps drawing frames until the
    /// look has it at rest.
    #[must_use]
    pub fn swipe_active(&self) -> bool {
        self.swipe.is_some()
    }

    /// The workspace swipe in progress, for diagnostics: how far the shown workspace is moved,
    /// and whether the fingers still hold it.
    #[must_use]
    pub fn swipe_state(&self) -> Option<(f32, bool)> {
        self.swipe.as_ref().map(|s| (s.shift, s.is_held()))
    }
}
