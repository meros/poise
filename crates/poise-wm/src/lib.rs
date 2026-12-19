//! Plane 1: Pure deterministic i3/Sway window management core.
//!
//! Zero Wayland, Smithay, OS, or GPU dependencies.

pub mod command;
pub mod focus_guard;
pub mod glass;
pub mod history;
pub mod id;
pub mod layer;
pub mod layout;
pub mod output;
pub mod placement;
pub mod profile;
pub mod rules;
pub mod solver;
pub mod state;
pub mod transaction;
pub mod tree;
pub mod wallpaper;
pub mod workspace_ops;

pub use command::{
    CommandError, CursorWarp, Direction, OutputPowerAction, ParseCommandError, SplitOrientation,
    WindowCriteria, WmCommand, parse_sway_commands, parse_workspace_num,
};
pub use focus_guard::{
    DEFAULT_FOCUS_GUARD_COOLDOWN_MS, FocusGuard, FocusGuardStatus, FocusGuardVerdict,
};
pub use glass::{FillKey, GlassSurfaceKind, LayerEffects, parse_hex_rgb};
pub use history::{
    DEFAULT_HISTORY_CAPACITY, HistoryEntrySummary, HistoryStepOutcome, LayoutDiff,
    TransactionOutcome, WindowRectDiff, WmCheckpoint, WmHistory, WmRollbackToken, WmSnapshot,
    WorkspaceChange,
};
pub use id::{NodeId, OutputId, WindowId, WorkspaceId};
pub use layer::{
    LayerAnchor, LayerArrangement, LayerExclusiveZone, LayerKeyboardInteractivity, LayerMargins,
    LayerPlane, LayerSpec, arrange_layers,
};
pub use layout::{
    DEFAULT_TAB_BAR_HEIGHT, LayoutEngine, LayoutEngineKind, ManualTreeLayout, MasterStackLayout,
    TabBarLayout, TabSlotLayout, arrange_workspace, arrange_workspace_with_tab_bar,
    tab_bar_metrics,
};
pub use output::{
    DisabledOutput, OutputDirective, OutputModeInfo, OutputTransform, parse_output_directive,
    parse_output_directives, split_output_directives,
};
pub use placement::{Placement, WindowHints, X11WindowType, initial_placement};
pub use profile::{DesktopProfile, ProfileError, ProfilePlan, ProfileStore, WindowProfileSlot};
pub use rules::{
    EvaluatedRuleAction, FocusPolicy, RuleAction, RuleError, RuleMatcher, SemanticRule,
    SemanticRuleEngine, glob_match,
};
pub use solver::{
    PaneConstraint, PaneRole, PinnedEdge, SolvedLayout, SolvedNode, SolvedPane,
    solve_spatial_constraints,
};
pub use state::{WmEvent, WmState};
pub use transaction::{ConfigureTracker, PendingConfigure};
pub use tree::{
    AgentAnnotation, Container, ContainerKind, LayoutMode, Output, WindowMeta, WindowRule,
    WindowShell, Workspace, WorkspaceKind, criteria_match,
};
pub use wallpaper::Wallpaper;
pub use workspace_ops::{BoundWorkspace, WorkspaceAssignment};
