//! Hit-testing through transforms, key bindings and gestures.
//!
//! Zero Wayland, Smithay, OS, or GPU dependencies.

pub mod constraint;
pub mod gesture;
pub mod hit_test;
pub mod inhibit;
pub mod keymap;
pub mod screens;

pub use constraint::{RegionOp, confine_point, region_contains};
pub use gesture::{
    GestureBinding, GestureDirection, GestureKind, GestureOutcome, GestureTracker,
    parse_gesture_spec,
};
pub use hit_test::{HitResult, SceneHit, hit_test, hit_test_scene};
pub use inhibit::{
    InhibitRoute, InhibitorState, KeyCombo, ShortcutsInhibitorPolicy, route_key_for_inhibitor,
};
pub use keymap::{
    BindingAction, KeyReading, Keybinding, Keymap, Modifiers, SwitchBinding, TAP_MS, keycode_key,
};
pub use screens::{move_on_screens, nearest_on_screens};
