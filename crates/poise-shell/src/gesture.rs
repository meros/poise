//! Touchpad gestures (contract 1). The shape M3b proposed and step 8 agreed; M3b owns this file.

use poise_math::Point;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GestureKind {
    Swipe,
    Pinch,
    Hold,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GesturePhase {
    Begin {
        fingers: u32,
    },
    /// `delta` in logical pixels, unaccelerated as libinput gives it; `scale` absolute (pinch);
    /// `rotation` in degrees, relative.
    Update {
        delta: Point,
        scale: f64,
        rotation: f64,
    },
    End {
        cancelled: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Gesture {
    pub kind: GestureKind,
    pub phase: GesturePhase,
    pub time_ms: u32,
}
