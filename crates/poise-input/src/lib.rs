//! Plane 3: Unified inverse-transform hit-testing, keybindings, and non-destructive
//! Composition Mode Stack.
//!
//! Zero Wayland, Smithay, OS, or GPU dependencies.

pub mod constraint;
pub mod gesture;
pub mod hit_test;
pub mod inhibit;
pub mod keymap;
pub mod mode;

pub use constraint::{RegionOp, confine_point, region_contains};
pub use gesture::{
    GestureBinding, GestureDirection, GestureKind, GestureOutcome, GestureTracker,
    parse_gesture_spec,
};
pub use hit_test::{HitResult, SceneHit, TabHit, hit_test, hit_test_scene};
pub use inhibit::{
    InhibitRoute, InhibitorState, KeyCombo, ShortcutsInhibitorPolicy, route_key_for_inhibitor,
};
pub use keymap::{
    InputAction, KeyReading, Keybinding, Keymap, Modifiers, SwitchBinding, keycode_key,
};
pub use mode::{
    AgentHudCard, AgentHudCardKind, AgentHudMode, AgentPeekState, AgentPeekStyle,
    CommandPaletteMode, CompositionMode, CompositionModeStack, InputEvent, LayoutPreviewMode,
    ModeOutcome, NormalMode, OverviewMode, PaletteSuggestion, PointerButton, TimelineScrubKeyframe,
    TimelineScrubMode,
};
