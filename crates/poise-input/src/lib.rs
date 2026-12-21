//! Plane 3: unified inverse-transform hit-testing, keybindings and gestures. The composition
//! modes moved to `poise-shell-i3` in v0.8 step 6d.
//!
//! Zero Wayland, Smithay, OS, or GPU dependencies.

pub mod constraint;
pub mod gesture;
pub mod hit_test;
pub mod inhibit;
pub mod keymap;
pub mod peek;

pub use constraint::{RegionOp, confine_point, region_contains};
pub use gesture::{
    GestureBinding, GestureDirection, GestureKind, GestureOutcome, GestureTracker,
    parse_gesture_spec,
};
pub use hit_test::{HitResult, SceneHit, TabHit, hit_test, hit_test_scene};
pub use inhibit::{
    InhibitRoute, InhibitorState, KeyCombo, ShortcutsInhibitorPolicy, route_key_for_inhibitor,
};
pub use peek::AgentPeekStyle;
pub use keymap::{
    InputAction, KeyReading, Keybinding, Keymap, Modifiers, SwitchBinding, keycode_key,
};
