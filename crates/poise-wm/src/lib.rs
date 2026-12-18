//! Plane 1: Pure deterministic i3/Sway window management core.
//!
//! Zero Wayland, Smithay, OS, or GPU dependencies.

pub mod command;
pub mod glass;
pub mod id;
pub mod layout;
pub mod state;
pub mod transaction;
pub mod tree;

pub use command::{Direction, ParseCommandError, SplitOrientation, WmCommand, parse_sway_commands};
pub use glass::{GlassSurfaceKind, LayerEffects};
pub use id::{NodeId, OutputId, WindowId, WorkspaceId};
pub use layout::{LayoutEngine, LayoutEngineKind, ManualTreeLayout, MasterStackLayout};
pub use state::{WmEvent, WmState};
pub use transaction::{ConfigureTracker, PendingConfigure};
pub use tree::{Container, ContainerKind, LayoutMode, Output, WindowMeta, Workspace};
