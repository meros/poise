//! What changed in the window manager, for the shell to act on and for IPC to tell.

use poise_math::Rect;
use poise_shell::input_settings::InputChange;
use poise_shell::{InputDeviceInfo, InputEvent};

use crate::command::{CursorWarp, WindowRow};
use crate::id::{NodeId, OutputId, WindowId, WorkspaceId};
use crate::tree::{BindingEventInfo, Container, LayoutMode, Workspace};

/// Events emitted by `WmState` mutations for downstream planes (Scene, IPC, Backend).
#[derive(Debug, Clone, PartialEq)]
pub enum WmEvent {
    OutputAdded(OutputId),
    OutputRemoved(OutputId),
    OutputPowerChanged {
        output: OutputId,
        power: bool,
    },
    /// Runtime `output <target> enable|disable|mode|...` request for the backend reconciler.
    OutputConfigRequested {
        target: String,
        directives: Vec<crate::output::OutputDirective>,
    },
    WindowOpened {
        window: WindowId,
        workspace: WorkspaceId,
    },
    WindowClosed {
        window: WindowId,
        /// The window as it was, since the tree no longer has it.
        last: Box<ClosedWindow>,
    },
    WindowCloseRequested {
        window: WindowId,
    },
    /// A window's title changed (Sway IPC `window` event, change `title`).
    WindowTitleChanged {
        window: WindowId,
    },
    FocusChanged {
        window: Option<WindowId>,
    },
    WorkspaceChanged {
        workspace: WorkspaceId,
        name: String,
    },
    LayoutChanged {
        workspace: WorkspaceId,
    },
    /// `window` gets a new size; the engine sends the configure and tracks its answer.
    ConfigureRequested {
        window: WindowId,
        rect: Rect,
    },
    BindingModeChanged {
        mode: String,
    },
    NopTriggered {
        payload: String,
        /// Trigger metadata for keyboard/gesture bindings (`None` when invoked via IPC).
        binding: Option<BindingEventInfo>,
        /// When `true`, encodes as a Sway IPC `tick` event (`SEND_TICK`) rather than `binding`.
        is_tick: bool,
    },
    /// Something about a container that the events about windows do not say (Sway IPC `window`
    /// events `move`, `floating`, `fullscreen_mode`, `mark` and `urgent`).
    ContainerChanged {
        node: NodeId,
        change: ContainerChange,
    },
    SpawnRequested(String),
    /// `poise_overview` was run: open or close it, or the other of what it is.
    OverviewRequested(Option<bool>),
    /// `poise_workspace_switcher` was run.
    SwitcherStepped {
        back: bool,
    },
    /// `poise_window_switcher` was run.
    WindowSwitcherStepped {
        back: bool,
        row: WindowRow,
    },
    /// The overview opened or closed, by whatever way.
    OverviewShown(bool),
    /// `poise_workspace_title` gave the workspace another title.
    WorkspaceTitleChanged {
        workspace: WorkspaceId,
    },
    /// Pins came, went or moved. `pin` is the one it is about, as it is now or was last.
    PinsChanged {
        change: crate::pins::PinEvent,
        pin: Option<Box<crate::pins::PinInfo>>,
    },
    /// Somebody's command did something, or nothing, that the screen may not say by itself.
    News {
        workspace: WorkspaceId,
        news: crate::news::News,
        /// A key, a button or a gesture ran the command.
        by_binding: bool,
    },
    ReloadRequested,
    /// The user has read what is wrong with the config.
    ConfigErrorClosed,
    /// The user takes back the shortcuts of an app, or of all.
    ShortcutsForgotten {
        app: Option<String>,
    },
    /// `reload` of a config with errors: the shell tells what is wrong, and nothing changes.
    ReloadRefused,
    /// The shell read the config, at start or for a reload (it adds this one itself).
    ConfigRead(Box<poise_types::ConfigReport>),
    /// A command changed [`WmState::overrides`](crate::WmState::overrides): the shell lets it take
    /// effect.
    SettingsChanged,
    /// `poise_window_menu`: the menu of this window, in a look that has one.
    WindowMenuRequested(WindowId),
    /// `exit` was run: the compositor should shut down cleanly.
    ExitRequested,
    /// `seat <name> cursor move|set`: the backend moves the pointer as if by input.
    CursorWarpRequested(CursorWarp),
    /// Something else than the pointer gave the focus: the pointer goes along as `mouse_warping`
    /// says (sway's `seat_consider_warp_to_focus`). `other_layer`: from tiles to floating windows
    /// or back, which can be in the same place.
    PointerFollowsFocus {
        other_layer: bool,
    },
    /// `input <selector> ...` was run.
    InputRequested {
        selector: String,
        change: Box<InputChange>,
    },
    /// An input device came, went or changed (the shell adds this one itself).
    InputChanged {
        change: InputEvent,
        device: Box<InputDeviceInfo>,
    },
    LayerEffectsUpdated {
        namespace: String,
    },
    WindowAnnotated {
        window: WindowId,
    },
    WindowMetadataChanged {
        window: WindowId,
    },
    WindowMoved {
        window: WindowId,
        from_workspace: WorkspaceId,
        to_workspace: WorkspaceId,
    },
    WorkspaceCreated {
        workspace: WorkspaceId,
        name: String,
    },
    WorkspaceDestroyed {
        workspace: WorkspaceId,
        name: String,
        /// The workspace as it was, since the tree no longer has it.
        last: Box<ClosedWorkspace>,
    },
    /// `rename workspace`; `name` is the new name.
    WorkspaceRenamed {
        workspace: WorkspaceId,
        name: String,
    },
    /// A workspace went to another output.
    WorkspaceMoved {
        workspace: WorkspaceId,
        name: String,
    },
    /// A workspace got its first urgent window, or lost its last.
    WorkspaceUrgent {
        workspace: WorkspaceId,
    },
    TransactionCommitted {
        label: String,
        checkpoint_id: Option<u64>,
    },
    HistoryRestored {
        label: String,
        is_redo: bool,
    },
}

/// What [`WmEvent::ContainerChanged`] is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerChange {
    Move,
    Floating,
    FullscreenMode,
    Mark,
    Urgent,
}

impl WmEvent {
    /// [`Self::PointerFollowsFocus`] within a layer.
    pub(crate) const POINTER_FOLLOWS: Self = Self::PointerFollowsFocus { other_layer: false };
}

impl ContainerChange {
    #[must_use]
    pub const fn sway_name(self) -> &'static str {
        match self {
            Self::Move => "move",
            Self::Floating => "floating",
            Self::FullscreenMode => "fullscreen_mode",
            Self::Mark => "mark",
            Self::Urgent => "urgent",
        }
    }
}

/// What the tree around a container says about it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ContainerContext {
    /// Rect of the parent container, or the area of the workspace.
    pub parent_rect: Rect,
    /// Title bar in a tabbed or stacked parent.
    pub deco_rect: Option<Rect>,
    pub focused: bool,
    pub in_scratchpad: bool,
    /// Windows only.
    pub visible: bool,
    /// Effective border width in logical pixels (`0` when border is `none` or suppressed).
    pub border_width: i32,
    /// Width of the border when it is shown: the theme's, or the floating one for a floating
    /// container. Sway keeps it as `current_border_width` under `border none`.
    pub border_thickness: i32,
    /// Windows only.
    pub border: ShownBorder,
    /// Height of the title bar on a floating window, at the top of its rect.
    pub title_bar: f32,
}

/// The border of a window, in the words of sway's IPC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShownBorder {
    /// `border none`.
    None,
    Pixel,
    /// With a title bar of Poise's.
    Normal,
    /// The app draws the title bar of a floating window.
    Csd,
}

/// A window just before it left the tree.
#[derive(Debug, Clone, PartialEq)]
pub struct ClosedWindow {
    pub container: Container,
    pub context: ContainerContext,
}

/// A workspace just before it was removed. It was empty and not focused.
#[derive(Debug, Clone, PartialEq)]
pub struct ClosedWorkspace {
    pub workspace: Workspace,
    pub layout: LayoutMode,
    pub area: Rect,
    /// Name of the output it was on.
    pub output: Option<String>,
}
