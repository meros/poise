//! Touchpad gestures: the shell is asked first, and the client gets what the shell lets go.

use poise_input::GestureKind;
use poise_math::Point;
use poise_shell::{Gesture, GesturePhase, Handled};
use smithay::input::pointer::{
    GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent, GesturePinchEndEvent,
    GesturePinchUpdateEvent, GestureSwipeBeginEvent, GestureSwipeEndEvent, GestureSwipeUpdateEvent,
};
use smithay::utils::SERIAL_COUNTER;

use crate::state::PoiseState;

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

impl PoiseState {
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
}
