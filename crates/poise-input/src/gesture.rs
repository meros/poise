//! Sway-compatible touchpad gesture bindings (`bindgesture`) and the gesture tracker that decides
//! whether a gesture belongs to the compositor or to the focused client.
//!
//! Semantics follow Sway's `gesture.c`:
//! - At gesture *begin*, the compositor claims the gesture when any binding of the same type
//!   accepts that finger count. A claimed gesture is never forwarded to clients
//!   (`zwp_pointer_gestures_v1`); an unclaimed one is forwarded untouched.
//! - At gesture *end*, the accumulated motion is turned into a set of directions
//!   (swipe: up/down/left/right; pinch: inward/outward/clockwise/counterclockwise) and the most
//!   specific matching binding fires. Without `--exact`, a binding matches every gesture that
//!   contains its directions; with `--exact` the direction sets must be equal.

use serde::{Deserialize, Serialize};

use crate::keymap::InputAction;

/// Minimum accumulated swipe distance (logical px) before a direction counts.
pub const SWIPE_THRESHOLD: f64 = 30.0;
/// Minimum pinch scale change (relative to 1.0) before inward/outward counts.
pub const PINCH_SCALE_THRESHOLD: f64 = 0.15;
/// Minimum accumulated rotation (degrees) before clockwise/counterclockwise counts.
pub const PINCH_ROTATION_THRESHOLD: f64 = 20.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum GestureKind {
    Hold,
    Pinch,
    Swipe,
}

impl GestureKind {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hold => "hold",
            Self::Pinch => "pinch",
            Self::Swipe => "swipe",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum GestureDirection {
    Up,
    Down,
    Left,
    Right,
    Inward,
    Outward,
    Clockwise,
    Counterclockwise,
}

impl GestureDirection {
    fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "up" => Self::Up,
            "down" => Self::Down,
            "left" => Self::Left,
            "right" => Self::Right,
            "inward" => Self::Inward,
            "outward" => Self::Outward,
            "clockwise" => Self::Clockwise,
            "counterclockwise" => Self::Counterclockwise,
            _ => return None,
        })
    }
}

/// One `bindgesture [--exact] <type>[:<fingers>][:<directions>] <command>` binding.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GestureBinding {
    pub kind: GestureKind,
    /// `None` means any finger count.
    pub fingers: Option<u32>,
    /// Sorted, deduplicated. Empty means any direction.
    pub directions: Vec<GestureDirection>,
    pub exact: bool,
    pub raw_command: String,
    pub action: InputAction,
}

impl GestureBinding {
    fn accepts_fingers(&self, fingers: u32) -> bool {
        self.fingers.is_none_or(|f| f == fingers)
    }

    fn matches(&self, kind: GestureKind, fingers: u32, dirs: &[GestureDirection]) -> bool {
        if self.kind != kind || !self.accepts_fingers(fingers) {
            return false;
        }
        if self.exact {
            self.directions == dirs
        } else {
            self.directions.iter().all(|d| dirs.contains(d))
        }
    }

    /// Higher is more specific: exact > explicit fingers > more directions.
    fn specificity(&self) -> (bool, bool, usize) {
        (self.exact, self.fingers.is_some(), self.directions.len())
    }
}

/// Parse the gesture spec part of a `bindgesture` line (`swipe:3:left+up`, `pinch:inward`,
/// `hold:4`, `swipe`). Returns `(kind, fingers, directions)`.
#[must_use]
pub fn parse_gesture_spec(spec: &str) -> Option<(GestureKind, Option<u32>, Vec<GestureDirection>)> {
    let spec = spec.to_ascii_lowercase();
    let mut parts = spec.split(':');
    let kind = match parts.next()? {
        "hold" => GestureKind::Hold,
        "pinch" => GestureKind::Pinch,
        "swipe" => GestureKind::Swipe,
        _ => return None,
    };
    let mut fingers = None;
    let mut directions = Vec::new();
    for part in parts {
        if let Ok(n) = part.parse::<u32>() {
            if fingers.is_some() || !(1..=10).contains(&n) {
                return None;
            }
            fingers = Some(n);
        } else {
            for d in part.split('+') {
                directions.push(GestureDirection::parse(d)?);
            }
        }
    }
    // Sway rejects directions that the gesture type can never produce.
    let valid = directions.iter().all(|d| match kind {
        GestureKind::Hold => false,
        GestureKind::Swipe => matches!(
            d,
            GestureDirection::Up
                | GestureDirection::Down
                | GestureDirection::Left
                | GestureDirection::Right
        ),
        GestureKind::Pinch => true,
    });
    if !valid {
        return None;
    }
    directions.sort();
    directions.dedup();
    Some((kind, fingers, directions))
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct ActiveGesture {
    kind: GestureKind,
    fingers: u32,
    dx: f64,
    dy: f64,
    scale: f64,
    rotation: f64,
    claimed: bool,
}

/// Result of feeding a gesture event to the tracker.
#[derive(Debug, Clone, PartialEq)]
pub enum GestureOutcome {
    /// Forward the event to the focused client (`zwp_pointer_gestures_v1`).
    Forward,
    /// The compositor owns this gesture; swallow the event.
    Consumed,
    /// The compositor owned the gesture and it ended on a matching binding.
    Action(InputAction),
}

/// Tracks the gesture in progress on the seat.
#[derive(Debug, Clone, Default)]
pub struct GestureTracker {
    active: Option<ActiveGesture>,
}

impl GestureTracker {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// `true` while a compositor-claimed gesture is in progress.
    #[must_use]
    pub fn is_claimed(&self) -> bool {
        self.active.is_some_and(|g| g.claimed)
    }

    pub fn begin(
        &mut self,
        bindings: &[GestureBinding],
        kind: GestureKind,
        fingers: u32,
    ) -> GestureOutcome {
        let claimed = bindings
            .iter()
            .any(|b| b.kind == kind && b.accepts_fingers(fingers));
        self.active = Some(ActiveGesture {
            kind,
            fingers,
            dx: 0.0,
            dy: 0.0,
            scale: 1.0,
            rotation: 0.0,
            claimed,
        });
        if claimed {
            GestureOutcome::Consumed
        } else {
            GestureOutcome::Forward
        }
    }

    /// Swipe update (`dx`, `dy`) or pinch update (`dx`, `dy`, absolute `scale`, relative
    /// `rotation` in degrees).
    pub fn update(
        &mut self,
        dx: f64,
        dy: f64,
        scale: Option<f64>,
        rotation: f64,
    ) -> GestureOutcome {
        let Some(g) = self.active.as_mut() else {
            return GestureOutcome::Forward;
        };
        g.dx += dx;
        g.dy += dy;
        if let Some(s) = scale {
            g.scale = s;
        }
        g.rotation += rotation;
        if g.claimed {
            GestureOutcome::Consumed
        } else {
            GestureOutcome::Forward
        }
    }

    pub fn end(&mut self, bindings: &[GestureBinding], cancelled: bool) -> GestureOutcome {
        let Some(g) = self.active.take() else {
            return GestureOutcome::Forward;
        };
        if !g.claimed {
            return GestureOutcome::Forward;
        }
        if cancelled {
            return GestureOutcome::Consumed;
        }
        let dirs = directions_of(&g);
        bindings
            .iter()
            .filter(|b| b.matches(g.kind, g.fingers, &dirs))
            .max_by_key(|b| b.specificity())
            .map_or(GestureOutcome::Consumed, |b| {
                GestureOutcome::Action(b.action.clone())
            })
    }
}

fn directions_of(g: &ActiveGesture) -> Vec<GestureDirection> {
    let mut dirs = Vec::new();
    match g.kind {
        GestureKind::Hold => {}
        GestureKind::Swipe => {
            if g.dx.abs() >= SWIPE_THRESHOLD {
                dirs.push(if g.dx < 0.0 {
                    GestureDirection::Left
                } else {
                    GestureDirection::Right
                });
            }
            if g.dy.abs() >= SWIPE_THRESHOLD {
                dirs.push(if g.dy < 0.0 {
                    GestureDirection::Up
                } else {
                    GestureDirection::Down
                });
            }
        }
        GestureKind::Pinch => {
            if g.scale >= 1.0 + PINCH_SCALE_THRESHOLD {
                dirs.push(GestureDirection::Outward);
            } else if g.scale <= 1.0 - PINCH_SCALE_THRESHOLD {
                dirs.push(GestureDirection::Inward);
            }
            if g.rotation >= PINCH_ROTATION_THRESHOLD {
                dirs.push(GestureDirection::Clockwise);
            } else if g.rotation <= -PINCH_ROTATION_THRESHOLD {
                dirs.push(GestureDirection::Counterclockwise);
            }
        }
    }
    dirs.sort();
    dirs
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binding(spec: &str, exact: bool, tag: &str) -> GestureBinding {
        let (kind, fingers, directions) = parse_gesture_spec(spec).expect("valid spec");
        GestureBinding {
            kind,
            fingers,
            directions,
            exact,
            raw_command: tag.to_string(),
            action: InputAction::Spawn(tag.to_string()),
        }
    }

    #[test]
    fn parses_sway_gesture_specs() {
        assert_eq!(
            parse_gesture_spec("swipe:3:left"),
            Some((GestureKind::Swipe, Some(3), vec![GestureDirection::Left]))
        );
        assert_eq!(
            parse_gesture_spec("swipe:up+right:4"),
            Some((
                GestureKind::Swipe,
                Some(4),
                vec![GestureDirection::Up, GestureDirection::Right]
            ))
        );
        assert_eq!(
            parse_gesture_spec("pinch:inward"),
            Some((GestureKind::Pinch, None, vec![GestureDirection::Inward]))
        );
        assert_eq!(
            parse_gesture_spec("hold:4"),
            Some((GestureKind::Hold, Some(4), vec![]))
        );
        assert_eq!(parse_gesture_spec("swipe:inward"), None);
        assert_eq!(parse_gesture_spec("hold:left"), None);
        assert_eq!(parse_gesture_spec("tap:3"), None);
        assert_eq!(parse_gesture_spec("swipe:3:4"), None);
    }

    #[test]
    fn unbound_finger_count_is_forwarded_to_clients() {
        let bindings = vec![binding("swipe:3:left", false, "ws-next")];
        let mut t = GestureTracker::new();
        assert_eq!(
            t.begin(&bindings, GestureKind::Swipe, 2),
            GestureOutcome::Forward
        );
        assert_eq!(t.update(-80.0, 0.0, None, 0.0), GestureOutcome::Forward);
        assert_eq!(t.end(&bindings, false), GestureOutcome::Forward);
        // Pinch is a different type even with 3 fingers.
        assert_eq!(
            t.begin(&bindings, GestureKind::Pinch, 3),
            GestureOutcome::Forward
        );
    }

    #[test]
    fn claimed_swipe_fires_matching_direction() {
        let bindings = vec![
            binding("swipe:3:left", false, "left"),
            binding("swipe:3:right", false, "right"),
        ];
        let mut t = GestureTracker::new();
        assert_eq!(
            t.begin(&bindings, GestureKind::Swipe, 3),
            GestureOutcome::Consumed
        );
        assert!(t.is_claimed());
        t.update(-20.0, 3.0, None, 0.0);
        t.update(-40.0, 2.0, None, 0.0);
        assert_eq!(
            t.end(&bindings, false),
            GestureOutcome::Action(InputAction::Spawn("left".into()))
        );
        assert!(!t.is_claimed());
    }

    #[test]
    fn short_or_cancelled_claimed_swipe_is_swallowed() {
        let bindings = vec![binding("swipe:3:left", false, "left")];
        let mut t = GestureTracker::new();
        t.begin(&bindings, GestureKind::Swipe, 3);
        t.update(-5.0, 0.0, None, 0.0);
        assert_eq!(t.end(&bindings, false), GestureOutcome::Consumed);
        t.begin(&bindings, GestureKind::Swipe, 3);
        t.update(-100.0, 0.0, None, 0.0);
        assert_eq!(t.end(&bindings, true), GestureOutcome::Consumed);
    }

    #[test]
    fn exact_and_specific_bindings_win() {
        let bindings = vec![
            binding("swipe:left", false, "any-left"),
            binding("swipe:4:left", false, "four-left"),
            binding("swipe:4:left+up", true, "four-diag"),
        ];
        let mut t = GestureTracker::new();
        // Diagonal 4-finger swipe: exact diagonal binding is most specific.
        t.begin(&bindings, GestureKind::Swipe, 4);
        t.update(-60.0, -60.0, None, 0.0);
        assert_eq!(
            t.end(&bindings, false),
            GestureOutcome::Action(InputAction::Spawn("four-diag".into()))
        );
        // Pure-left 4-finger swipe: exact diagonal no longer matches.
        t.begin(&bindings, GestureKind::Swipe, 4);
        t.update(-60.0, 0.0, None, 0.0);
        assert_eq!(
            t.end(&bindings, false),
            GestureOutcome::Action(InputAction::Spawn("four-left".into()))
        );
        // 3-finger left falls back to the any-finger binding.
        t.begin(&bindings, GestureKind::Swipe, 3);
        t.update(-60.0, 10.0, None, 0.0);
        assert_eq!(
            t.end(&bindings, false),
            GestureOutcome::Action(InputAction::Spawn("any-left".into()))
        );
    }

    #[test]
    fn pinch_directions_and_hold() {
        let bindings = vec![
            binding("pinch:2:inward", false, "in"),
            binding("pinch:2:clockwise", false, "cw"),
            binding("hold:3", false, "hold"),
        ];
        let mut t = GestureTracker::new();
        t.begin(&bindings, GestureKind::Pinch, 2);
        t.update(0.0, 0.0, Some(0.6), 0.0);
        assert_eq!(
            t.end(&bindings, false),
            GestureOutcome::Action(InputAction::Spawn("in".into()))
        );
        t.begin(&bindings, GestureKind::Pinch, 2);
        t.update(0.0, 0.0, Some(1.0), 15.0);
        t.update(0.0, 0.0, Some(1.0), 15.0);
        assert_eq!(
            t.end(&bindings, false),
            GestureOutcome::Action(InputAction::Spawn("cw".into()))
        );
        t.begin(&bindings, GestureKind::Hold, 3);
        assert_eq!(
            t.end(&bindings, false),
            GestureOutcome::Action(InputAction::Spawn("hold".into()))
        );
    }
}
