//! Touchpad gestures, as the engine hands them to the shell (contract 1,
//! [`poise_shell::Gesture`]). Routing is the shell's:
//!
//! 1. A swipe that something follows (`poise_follow`, or Poise's own swipes where the config has no
//!    line: [`poise_config::PoiseConfig::swipe_follow`]) is the shell's. Its first updates decide
//!    what it does: open or close the overview ([`crate::overview`]), switch workspace
//!    ([`crate::swipe`]), or scroll the strip, which lets go with the fingers' speed
//!    (`ScrollCommand::Fling`).
//! 2. A `bindgesture` command that accepts the kind and the finger count takes the gesture at its
//!    begin and fires at its end, as in sway. When something follows the same fingers the other
//!    way, the direction decides between the two.
//! 3. Anything else goes to the client.
//!
//! For 1 the shell answers the begin with `pending`: the engine holds the begin and the updates
//! back from the client until the first updates show the direction. A direction that neither
//! something that follows nor a command has a use for is let go, and the engine replays the begin
//! and the held updates to the client under the pointer, so no swipe is lost.

use poise_config::{Axis, Follow, GestureOutcome, InputAction};
use poise_input::GestureKind as BindKind;
use poise_shell::{Gesture, GestureKind, GesturePhase};
use poise_types::WindowId;
use poise_wm::{EngineCommand, LayoutEngineKind, ScrollCommand, WmCommand};
use serde_json::json;

use crate::ShellI3;
use crate::fingers::{Ends, Fingers};
use crate::overview::Released;
use crate::pointer::{Notice, ShellAction};
use crate::swipe::WorkspaceSwipe;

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

/// The gesture in progress, as the shell routed it.
#[derive(Debug, Clone, Default)]
pub(crate) enum Claim {
    /// The client's, or none.
    #[default]
    None,
    /// The tracker has it: a `bindgesture` binding.
    Bindings,
    /// The shell's, until its first updates show the direction. `bound`: a `bindgesture` command
    /// takes the directions that nothing follows, and the tracker has the way so far.
    Pending {
        fingers: u32,
        dx: f32,
        dy: f32,
        bound: bool,
    },
    /// The overview follows it.
    Overview,
    /// The workspaces follow it ([`crate::swipe`]).
    Workspace,
    /// The strip scrolls with it.
    Strip(Fingers),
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
    pub fn gesture(&mut self, gesture: &Gesture) -> GestureRoute {
        let t = gesture.time_ms;
        match gesture.phase {
            GesturePhase::Begin { fingers } => self.gesture_begin(gesture.kind, fingers, t),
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
                    Claim::Pending {
                        fingers,
                        dx,
                        dy,
                        bound,
                    } => {
                        let (dx, dy) = (dx + delta.x, dy + delta.y);
                        if bound {
                            let (dx, dy) = (f64::from(delta.x), f64::from(delta.y));
                            self.gestures.update(dx, dy, None, rotation);
                        }
                        if dx.hypot(dy) < DECIDE_PX {
                            let claim = Claim::Pending {
                                fingers,
                                dx,
                                dy,
                                bound,
                            };
                            (claim, GestureRoute::pending())
                        } else {
                            self.decide(fingers, dx, dy, bound, t)
                        }
                    }
                    Claim::Overview => {
                        if let Some(o) = self.stage.overview_mut() {
                            o.follow(delta.y, t);
                        }
                        (
                            Claim::Overview,
                            GestureRoute::taken(vec![ShellAction::Redraw]),
                        )
                    }
                    Claim::Workspace => {
                        if let Some(s) = self.stage.swipe_mut() {
                            s.follow(delta.x, t);
                        }
                        (
                            Claim::Workspace,
                            GestureRoute::taken(vec![ShellAction::Redraw]),
                        )
                    }
                    Claim::Strip(mut fingers) => {
                        fingers.follow(-delta.x, t);
                        (
                            Claim::Strip(fingers),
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
                Claim::Strip(fingers) => {
                    let v = if cancelled { 0.0 } else { fingers.speed(t) };
                    GestureRoute::taken(vec![scroll(ScrollCommand::Fling(v))])
                }
                Claim::Bindings | Claim::Pending { bound: true, .. } => {
                    match self.gestures.end(&self.config.gesture_bindings, cancelled) {
                        GestureOutcome::Forward => GestureRoute::forward(),
                        GestureOutcome::Consumed => GestureRoute::default(),
                        GestureOutcome::Action(action) => GestureRoute {
                            binding: Some(action),
                            ..GestureRoute::default()
                        },
                    }
                }
                // Too short to show a direction: the client gets all of it.
                Claim::Pending { .. } | Claim::None => GestureRoute::forward(),
            },
        }
    }

    fn gesture_begin(&mut self, kind: GestureKind, fingers: u32, t: u32) -> GestureRoute {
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
        let bound = outcome != GestureOutcome::Forward;
        if !bound {
            // The client's, or the shell's for what follows the fingers: either way the tracker
            // forgets it.
            let _ = self.gestures.end(&self.config.gesture_bindings, true);
        }
        let follows = kind == GestureKind::Swipe
            && [Axis::Horizontal, Axis::Vertical]
                .into_iter()
                .any(|axis| self.follow_now(fingers, axis).is_some());
        if follows {
            self.gesture_claim = Claim::Pending {
                fingers,
                dx: 0.0,
                dy: 0.0,
                bound,
            };
            GestureRoute::pending()
        } else if bound {
            self.gesture_claim = Claim::Bindings;
            GestureRoute::default()
        } else {
            GestureRoute::forward()
        }
    }

    /// What follows a swipe with `fingers` along `axis` now: the first choice there is a use for.
    fn follow_now(&self, fingers: u32, axis: Axis) -> Option<Follow> {
        let on_desktop = self.stage.overview().is_none();
        let on_strip = || {
            self.wm
                .active_workspace_id()
                .and_then(|id| self.wm.workspaces.get(&id))
                .is_some_and(|ws| ws.layout_engine == LayoutEngineKind::Scrolling)
        };
        let follow = self.config.swipe_follow(fingers, axis);
        follow.into_iter().find(|what| match what {
            Follow::Overview => true,
            Follow::Workspace => on_desktop,
            Follow::Strip => on_desktop && on_strip(),
        })
    }

    /// The first updates of a swipe showed its direction.
    fn decide(
        &mut self,
        fingers: u32,
        dx: f32,
        dy: f32,
        bound: bool,
        t: u32,
    ) -> (Claim, GestureRoute) {
        let axis = if dy.abs() > dx.abs() {
            Axis::Vertical
        } else {
            Axis::Horizontal
        };
        let taken = match self.follow_now(fingers, axis) {
            Some(Follow::Overview) => {
                let was_open = self.stage.overview().is_some();
                self.stage.hold_overview(t);
                if let Some(o) = self.stage.overview_mut() {
                    o.follow(dy, t);
                }
                let mut actions = vec![ShellAction::Redraw];
                if !was_open {
                    actions.push(ShellAction::DismissPopups);
                    actions.push(ShellAction::Notify(self.overview_notice("gesture_begin")));
                }
                Some((Claim::Overview, actions))
            }
            Some(Follow::Workspace) => WorkspaceSwipe::begin(&self.wm, t).map(|mut swipe| {
                swipe.follow(dx, t);
                self.stage.begin_swipe(swipe);
                let actions = vec![ShellAction::Redraw, ShellAction::DismissPopups];
                (Claim::Workspace, actions)
            }),
            Some(Follow::Strip) => {
                let mut fingers = Fingers::hold(0.0, Ends::Free, t);
                fingers.follow(-dx, t);
                let actions = vec![scroll(ScrollCommand::By(-dx))];
                Some((Claim::Strip(fingers), actions))
            }
            None => None,
        };
        match taken {
            Some((claim, actions)) => {
                if bound {
                    let _ = self.gestures.end(&self.config.gesture_bindings, true);
                }
                (claim, GestureRoute::taken(actions))
            }
            // A command may want this direction: it fires at the end.
            None if bound => (Claim::Bindings, GestureRoute::default()),
            // Nobody has a use for it: the client gets the swipe, from its begin.
            None => (Claim::None, GestureRoute::forward()),
        }
    }

    /// The fingers let go of a workspace swipe: switch, or stay, and settle either way.
    fn swipe_release(&mut self, cancelled: bool, t: u32) -> GestureRoute {
        let Some(swipe) = self.stage.swipe_mut() else {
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
        let released = self.stage.release_overview(cancelled, time_ms);
        GestureRoute::taken(vec![
            ShellAction::Redraw,
            ShellAction::Notify(self.overview_notice(match released {
                Some(Released::Open) => "gesture_open",
                _ => "gesture_close",
            })),
        ])
    }

    fn overview_notice(&self, action: &str) -> Notice {
        Notice::mode(json!({
            "action": action,
            "composition_mode": self.stage.mode_name(),
            "overview_active": self.stage.overview().is_some(),
            "pip_window": self.mode.clone_preview_window.map(WindowId::raw),
        }))
    }

    /// The workspace swipe in progress, for diagnostics: how far the shown workspace is moved,
    /// and whether the fingers still hold it.
    #[must_use]
    pub fn swipe_state(&self) -> Option<(f32, bool)> {
        self.stage.swipe().map(|s| (s.shift, s.is_held()))
    }
}
