//! The window manager: sway's tree, workspaces, rules, layouts and commands, as plain state. The
//! same commands always give the same result.
//!
//! Zero Wayland, Smithay, OS, or GPU dependencies.

mod arrangement;
pub mod command;
pub mod criteria;
pub mod desktop;
pub mod exec;
mod focus;
pub mod frames;
pub mod gaps;
pub mod history;
pub mod homes;
pub mod id;
pub mod idle;
pub mod layout;
pub mod news;
mod no_effect;
mod overrides;
pub mod pins;
pub mod placed;
pub mod placement;
pub mod private;
pub mod put_away;
pub mod recent;
pub mod seams;
pub mod session;
pub mod snap;
pub mod state;
pub mod tabs;
pub mod tiled_drag;
pub mod tiled_drop;
mod title_format;
pub mod tree;
mod tree_layout;
mod tree_ops;
pub mod workspace_ops;
mod world_events;

// These types live in `poise-types`; the old paths keep working.
pub use poise_types::{glass, layer, output, wallpaper, window_effects};

pub use command::{
    Amount, Asked, Beyond, CommandError, CommandOutcome, CursorWarp, Direction, FocusLayer,
    LayoutChoice, LayoutToggle, NotShown, OutputPowerAction, ParseCommandError, PositionTarget,
    ResizeEdge, SplitOrientation, SwapTarget, Unit, WindowRow, WmCommand, is_word_of_sway_only,
    parse_assign_rule, parse_command_list, parse_for_window_rule, parse_no_focus_rule,
    parse_private_layer, parse_sway_commands, parse_workspace_num,
};
pub use criteria::{UrgentPick, WindowCriteria, pattern_matches};
pub use exec::{FLOATING_MIN, FocusWrapping, Grab};
pub use gaps::{GapChange, GapKind, Gaps, OwnGaps, SideGaps, parse_gap, set_gap};
pub use glass::{FillKey, GlassSurfaceKind, LayerEffects, parse_hex_rgb};
pub use history::{
    CommandPreview, DEFAULT_HISTORY_CAPACITY, HistoryEntrySummary, HistoryStepOutcome, LayoutDiff,
    TransactionOutcome, WindowRectDiff, WmCheckpoint, WmHistory, WmSnapshot, WorkspaceChange,
};
pub use homes::OutputRef;
pub use id::{NodeId, OutputId, WindowId, WorkspaceId};
pub use idle::IdleFacts;
pub use layer::{
    LayerAnchor, LayerArrangement, LayerExclusiveZone, LayerKeyboardInteractivity, LayerMargins,
    LayerPlane, LayerSpec, arrange_layers,
};
pub use layout::{
    ALL_LAYOUTS, Adjust, Column, ColumnWidth, DwindleLayout, EngineCommand, EngineState,
    LayoutEngineKind, MasterStackLayout, ScrollCommand, ScrollingLayout, Spot, WidthChange,
    ZoomChange,
};
pub use news::{News, WorkspaceLayout};
pub use no_effect::{
    BACKGROUND_FALLBACK, BORDER_CSD, BORDER_NORMAL, NoEffect, TRANSFORM_DIRECTION,
    layer_effects_without_effect, without_effect,
};
pub use output::{
    AdaptiveSync, DisabledOutput, OutputDirective, OutputModeInfo, OutputTransform,
    is_unsupported_output_setting, parse_output_directive, parse_output_directives,
    split_output_directives,
};
pub use overrides::Overrides;
pub use pins::{
    Pin, PinChange, PinCommand, PinEvent, PinInfo, PinPlace, PinRegion, PinShows, Pins,
    workspace_label,
};
pub use placed::At;
pub use placement::{Placement, WindowHints, initial_placement};
pub use poise_shell::{DeviceSettings, InputDeviceInfo};
pub use seams::{Seam, SeamAxes};
pub use session::{SESSION_FORMAT, SessionOutput, WmSession};
pub use snap::{Snap, SnapPreview, SnapZone};
pub use state::{
    ClosedWindow, ClosedWorkspace, ConfigCheck, ContainerChange, ContainerContext,
    OpenWindowOptions, ShownBorder, WmEvent, WmState,
};
pub use tabs::{TabBarLayout, TabSlotLayout};
pub use tiled_drag::{Over, TiledDrag};
pub use tiled_drop::{Drop, Landing};
pub use tree::{
    AgentAnnotation, BindingEventInfo, Container, ContainerKind, FloatReason, FullscreenMode,
    HideEdgeBorders, LayoutMode, Output, SmartBorders, SmartGaps, WindowAssignRule, WindowMeta,
    WindowRule, WindowShell, Workspace,
};
pub use tree_layout::{DEFAULT_TAB_BAR_HEIGHT, Spacing, tab_bar_metrics_ex};
pub use wallpaper::Wallpaper;
pub use window_effects::{MAX_BLUR_PASSES, WindowBlur, WindowShadow};
pub use workspace_ops::{BoundWorkspace, WorkspaceAssignment};
