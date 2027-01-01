//! Touchpad gestures as the engine hands them to the shell (contract 1).
//!
//! The engine hands every phase of a gesture to the shell. Only the answer to
//! [`GesturePhase::Begin`] counts: when the shell takes the begin, the whole gesture is the
//! shell's and no client sees it (`zwp_pointer_gestures_v1`); otherwise the engine forwards the
//! begin, the updates and the end to the client without asking again. The engine pairs updates
//! and the end with their begin, as it pairs releases with presses, and ends a gesture the shell
//! took with `End { cancelled: true }` when the session locks or the VT is switched away. While
//! the session is locked, the shell gets no gestures.

pub use poise_types::input::{GestureKind, GesturePhase};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Gesture {
    pub kind: GestureKind,
    pub phase: GesturePhase,
    /// Milliseconds, on the clock of button and motion times.
    pub time_ms: u32,
}
