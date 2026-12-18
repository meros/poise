//! Plane 3: Unified inverse-transform hit-testing, keybindings, and non-destructive
//! Composition Mode Stack.
//!
//! Zero Wayland, Smithay, OS, or GPU dependencies.

pub mod hit_test;
pub mod keymap;
pub mod mode;

pub use hit_test::{HitResult, hit_test};
pub use keymap::{InputAction, Keybinding, Keymap, Modifiers, SwitchBinding};
pub use mode::{
    CompositionMode, CompositionModeStack, InputEvent, ModeOutcome, NormalMode, OverviewMode,
    PointerButton,
};
