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
    AgentHudCard, AgentHudCardKind, AgentHudMode, AgentPeekState, AgentPeekStyle, CompositionMode,
    CompositionModeStack, InputEvent, LayoutPreviewMode, ModeOutcome, NormalMode, OverviewMode,
    PointerButton, TimelineScrubKeyframe, TimelineScrubMode,
};
