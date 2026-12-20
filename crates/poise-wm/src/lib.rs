//! Plane 1: Pure deterministic i3/Sway window management core.
//!
//! Zero Wayland, Smithay, OS, or GPU dependencies.

pub mod command;
pub mod criteria;
pub mod exec;
mod focus;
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
pub mod tabs;
pub mod transaction;
pub mod tree;
mod tree_ops;
pub mod wallpaper;
pub mod window_effects;
pub mod workspace_ops;
pub mod workspace_transform;

pub use command::{
    Amount, CommandError, CursorWarp, Direction, FocusLayer, LayoutChoice, LayoutToggle,
    OutputPowerAction, ParseCommandError, PositionTarget, ResizeEdge, SplitOrientation, SwapTarget,
    Unit, WmCommand, parse_assign_rule, parse_command_list, parse_for_window_rule,
    parse_sway_commands, parse_workspace_num,
};
pub use criteria::{WindowCriteria, criteria_match, pattern_matches};
pub use exec::{FLOATING_MIN, FocusWrapping};
pub use focus_guard::{
    DEFAULT_FOCUS_GUARD_COOLDOWN_MS, FocusGuard, FocusGuardStatus, FocusGuardVerdict,
};
pub use glass::{FillKey, GlassSurfaceKind, LayerEffects, parse_hex_rgb};
pub use history::{
    CommandPreview, DEFAULT_HISTORY_CAPACITY, HistoryEntrySummary, HistoryStepOutcome, LayoutDiff,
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
    Spacing, arrange_workspace, tab_bar_metrics, tab_bar_metrics_ex,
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
pub use state::{
    ClosedWindow, ClosedWorkspace, ContainerChange, ContainerContext, WmEvent, WmState,
};
pub use tabs::{TabBarLayout, TabSlotLayout};
pub use transaction::{ConfigureTracker, PendingConfigure};
pub use tree::{
    AgentAnnotation, BindingEventInfo, Container, ContainerKind, FullscreenMode, HideEdgeBorders,
    InputDeviceInfo, LayoutMode, Output, SmartBorders, SmartGaps, WindowAssignRule, WindowMeta,
    WindowRule, WindowShell, Workspace, WorkspaceKind,
};
pub use wallpaper::Wallpaper;
pub use window_effects::{MAX_BLUR_PASSES, WindowBlur, WindowShadow};
pub use workspace_ops::{BoundWorkspace, WorkspaceAssignment};
pub use workspace_transform::{WorkspaceTransform, WorkspaceTransformTarget};
