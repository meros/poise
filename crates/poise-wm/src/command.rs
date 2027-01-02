//! The commands of the window manager. [`parse_sway_commands`] reads them in sway's syntax.

mod elsewhere;
mod parse;
mod rules;
mod words;

use poise_shell::input_settings::InputChange;
use poise_types::{
    BadValue, Border, HideCursor, InhibitIdle, LookKind, Privacy, Setting, TitleClass, TitleColors,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::criteria::WindowCriteria;
use crate::gaps::{GapChange, GapKind};
use crate::id::{NodeId, OutputId, WindowId};
use crate::layout::{Adjust, EngineCommand, LayoutEngineKind};
use crate::tree::{AgentAnnotation, LayoutMode, WindowRule};

pub use elsewhere::is_word_of_sway_only;
pub(crate) use parse::parse_commands_with_text;
pub use parse::{
    parse_command_list, parse_private_layer, parse_sway_commands, parse_workspace_num,
};
pub use rules::{parse_assign_rule, parse_for_window_rule, parse_no_focus_rule};
pub(crate) use words::{parse_criteria_prefix, split_shell_tokens, split_unquoted};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

impl Direction {
    #[must_use]
    pub fn parse(word: &str) -> Option<Self> {
        match word.to_ascii_lowercase().as_str() {
            "left" => Some(Self::Left),
            "right" => Some(Self::Right),
            "up" => Some(Self::Up),
            "down" => Some(Self::Down),
            _ => None,
        }
    }

    #[must_use]
    pub const fn is_horizontal(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }

    /// Whether it goes towards the end of a list of siblings.
    #[must_use]
    pub const fn is_forward(self) -> bool {
        matches!(self, Self::Right | Self::Down)
    }

    #[must_use]
    pub const fn opposite(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
            Self::Up => Self::Down,
            Self::Down => Self::Up,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SplitOrientation {
    Horizontal,
    Vertical,
}

impl SplitOrientation {
    #[must_use]
    pub const fn layout(self) -> LayoutMode {
        match self {
            Self::Horizontal => LayoutMode::SplitH,
            Self::Vertical => LayoutMode::SplitV,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OutputPowerAction {
    On,
    Off,
    Toggle,
}

/// Pointer warp from `seat <name> cursor move|set` (logical layout coordinates).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum CursorWarp {
    Relative { dx: f32, dy: f32 },
    Absolute { x: f32, y: f32 },
}

/// Unit of a size or distance in `resize` and `move position`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Unit {
    /// None given: percent for tiled containers, pixels for floating ones.
    #[default]
    Default,
    Px,
    /// Percent of the parent or the workspace.
    Ppt,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Amount {
    pub value: f32,
    #[serde(default)]
    pub unit: Unit,
}

impl Amount {
    #[must_use]
    pub const fn px(value: f32) -> Self {
        Self {
            value,
            unit: Unit::Px,
        }
    }
}

/// Which edges `resize grow|shrink` moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ResizeEdge {
    /// `width`: both the left and the right edge.
    Width,
    /// `height`: both the top and the bottom edge.
    Height,
    Left,
    Right,
    Up,
    Down,
}

/// `focus tiling|floating|mode_toggle`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FocusLayer {
    Tiling,
    Floating,
    Toggle,
}

/// One entry of `layout toggle split tabbed ...`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LayoutChoice {
    /// The split layout that is not shown now, or the last one used.
    Split,
    Mode(LayoutMode),
}

/// `layout toggle ...`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LayoutToggle {
    Split,
    All,
    Cycle(Vec<LayoutChoice>),
}

/// `move [absolute] position ...`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PositionTarget {
    At { x: Amount, y: Amount },
    Center,
    Pointer,
}

/// `swap container with con_id|id|mark <arg>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwapTarget {
    ConId(u64),
    /// An X11 window id. Poise does not know these.
    Id(String),
    Mark(String),
}

/// Where a container goes with `move <direction>` that is at the edge of its workspace.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Beyond {
    /// To what the next output that way shows, and the user goes along.
    #[default]
    Output,
    /// To this workspace, which is in sight, as in the overview. The user stays.
    Workspace(crate::WorkspaceId),
    /// Nothing is in sight there.
    Nothing,
}

/// Which windows `poise_window_switcher` goes through, and until when. It counts for the step that
/// opens it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowRow {
    /// Only those of the workspace that the user is on.
    pub workspace: bool,
    /// It stays without a key that is held, until Enter or Escape.
    pub stay: bool,
}

/// Atomic commands accepted by `WmState`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum WmCommand {
    /// `focus` without arguments: focus the container that criteria selected.
    Focus,
    FocusDirection(Direction),
    /// `focus next|prev [sibling]` along the layout of the parent. `descend` goes on to the last
    /// used window inside, without it (`sibling`) the sibling itself is focused.
    FocusSibling {
        forward: bool,
        descend: bool,
    },
    FocusLayer(FocusLayer),
    FocusParent,
    FocusChild,
    FocusWindow(WindowId),
    /// The pointer goes along to what has the focus, as after `focus`.
    PointerToFocus,
    /// Show `child` of a tabbed or stacked container and focus it (a click on its title).
    ActivateTab {
        container: NodeId,
        child: NodeId,
    },
    /// Show the tab `delta` places after the active one, going round at the ends.
    CycleTab {
        container: NodeId,
        delta: i32,
    },
    /// Ask one window to close, whatever is focused (a middle click on its title).
    CloseWindow(WindowId),
    /// Run the inner command on every container that matches, without moving focus to it.
    WithCriteria {
        criteria: Box<WindowCriteria>,
        /// This command follows another one after a `,`: use the containers that were selected
        /// for that one, even if they no longer match.
        #[serde(default)]
        same_match: bool,
        inner: Box<WmCommand>,
    },
    Split(SplitOrientation),
    /// `split toggle`: split across the direction the parent has now.
    SplitToggle,
    /// `split none`: undo a split around a single container.
    SplitNone,
    SetLayout(LayoutMode),
    /// `layout default`: back to the split layout from before `tabbed` or `stacking`.
    LayoutDefault,
    LayoutToggle(LayoutToggle),
    /// `poise_engine <name>`: how the tiles of the workspace are laid out. Windows open as tiles.
    SetWorkspaceEngine(LayoutEngineKind),
    /// `poise_engine floating`: windows open floating on the workspace.
    FloatWorkspace,
    /// `poise_layout ...`: a command for the engine of the focused workspace.
    Layout(EngineCommand),
    /// `floating_snap toggle`; `on` and `off` are a [`Self::Set`].
    ToggleFloatingSnap,
    MoveDirection(Direction),
    /// `move <direction> <px>`: the distance only matters for floating containers.
    MoveDirectionBy {
        direction: Direction,
        px: f32,
        /// No text command says another one than [`Beyond::Output`].
        #[serde(default)]
        beyond: Beyond,
    },
    MovePosition {
        target: PositionTarget,
        /// Relative to all outputs instead of the workspace.
        #[serde(default)]
        absolute: bool,
    },
    ToggleFloating,
    SetFloating(bool),
    /// `fullscreen [enable|disable|toggle] [global]`; `enable: None` toggles.
    SetFullscreen {
        #[serde(default)]
        enable: Option<bool>,
        #[serde(default)]
        global: bool,
    },
    /// `poise_maximize [enable|disable|toggle]`: a floating window fills the space that the panels
    /// leave. `None` toggles.
    SetMaximised(Option<bool>),
    ToggleSticky,
    SetSticky(bool),
    /// `urgent enable|disable`: the window asks for attention, or no longer.
    SetUrgent(bool),
    /// `border normal|pixel|none [<width>]`.
    SetBorder {
        border: Border,
        width: Option<f32>,
    },
    /// `border toggle`: no border, or what the window has without a rule.
    ToggleBorder,
    /// `opacity [set|plus|minus] <n>`.
    SetOpacity(Adjust),
    /// `dim_inactive <n>`: how much the window is dimmed without focus.
    SetWindowDim(f32),
    /// `poise_private on|always|off|toggle`: keep the window out of shared pictures of the screen.
    /// `None` toggles.
    SetPrivate(Option<Privacy>),
    /// `inhibit_idle focus|fullscreen|open|none|visible`: when the window keeps the screen awake.
    SetInhibitIdle(Option<InhibitIdle>),
    /// `poise_private_layer <namespace> on|off|auto`; `None` is `auto`.
    SetPrivateLayer {
        namespace: String,
        #[serde(default)]
        private: Option<bool>,
    },
    SetTitleFormat(String),
    /// Per-window backdrop blur override (`blur enable|disable|toggle`); `None` toggles.
    SetWindowBlur(Option<bool>),
    /// Per-window drop shadow override (`shadows enable|disable|toggle`); `None` toggles.
    SetWindowShadows(Option<bool>),
    /// `poise_window_scale <factor>|+d|-d|reset`: show the window at another scale than its
    /// layout rect, live and without telling the client.
    SetWindowScale(Adjust),
    /// `poise_window_zoom <percent>|+n|-n|reset`: show the window at this many percent in its place,
    /// with as much more or less room for its app. `None` is `reset`: as its layout has it.
    SetWindowZoom(Option<Adjust>),
    /// Register a `for_window [criteria] <command>` rule at runtime.
    ForWindow(Box<WindowRule>),
    /// `hide_lone_tab toggle`; `on` and `off` are a [`Self::Set`].
    ToggleHideLoneTab,
    /// `poise_reduced_motion reset`: as the config says again. `on` and `off` are a [`Self::Set`].
    ResetReducedMotion,
    /// `poise_style <selector> "<property> <value>; ..."`.
    StylePart {
        selector: String,
        items: String,
    },
    /// `poise_style reset`: what commands styled looks as in the config again.
    ResetPartStyles,
    /// `client.<class> <border> <background> <text> [<indicator> [<child_border>]]`: these colours
    /// from now on.
    SetTitleColors {
        class: TitleClass,
        colors: TitleColors,
    },
    /// A setting of how windows look: for all of them until a reload, or, for the ones that
    /// windows can have too, for the window that criteria select.
    Set(Box<Setting>),
    /// `poise_look edge|retro`: draw the desktop with another look from now on.
    SetLook(LookKind),
    /// `poise_window_menu`: open the menu of the window with the focus, or close it.
    WindowMenu,
    FocusWorkspace(String),
    FocusWorkspaceNumber(String),
    /// `workspace --no-auto-back-and-forth [number] <name>`.
    FocusWorkspaceNoBackAndForth {
        name: String,
        #[serde(default)]
        by_number: bool,
    },
    MoveToWorkspace(String),
    MoveToWorkspaceNumber(String),
    /// `move container to output <name|direction>`.
    MoveToOutput(String),
    /// `move container to mark <mark>`.
    MoveToMark(String),
    MoveWorkspaceToOutput(String),
    RenameWorkspace {
        /// `None` is the focused workspace.
        old: Option<String>,
        /// `rename workspace number <old> to ...`: `old` is matched by its number.
        #[serde(default)]
        old_is_number: bool,
        new: String,
    },
    MoveToScratchpad,
    ToggleScratchpad,
    KillFocused,
    Mark {
        mark: String,
        /// Keep the other marks of the container.
        #[serde(default)]
        add: bool,
        /// Remove the mark if the container has it already.
        #[serde(default)]
        toggle: bool,
    },
    /// `unmark [<mark>]`; `None` removes all marks.
    Unmark(Option<String>),
    FocusMark(String),
    SwapContainer(SwapTarget),
    /// Put a dragged tile where the pointer let it go, and focus it. No text command says this.
    DropWindow {
        window: WindowId,
        to: crate::tiled_drop::Drop,
    },
    /// `resize grow|shrink <edge> [<amount> [or <amount>]]`; shrinking is a negative amount.
    Resize {
        edge: ResizeEdge,
        amount: Amount,
        #[serde(default)]
        or: Option<Amount>,
    },
    ResizeSet {
        width: Option<Amount>,
        height: Option<Amount>,
    },
    /// `gaps <kind> all|current set|plus|minus|toggle <n>`.
    ChangeGaps {
        kind: GapKind,
        /// Only on the focused workspace.
        current: bool,
        change: GapChange,
        amount: f32,
    },
    /// `workspace <name> gaps <kind> <n>`.
    NameGaps {
        workspace: String,
        kind: GapKind,
        value: f32,
    },
    FocusOutput(OutputId),
    FocusOutputName(String),
    OutputPower {
        target: String,
        action: OutputPowerAction,
    },
    OutputBackground {
        target: String,
        path: String,
        mode: String,
    },
    /// `seat <name> cursor move <dx> <dy>` / `seat <name> cursor set <x> <y>` (Sway): move the
    /// pointer like real input, for scripted tests.
    SeatCursor(CursorWarp),
    /// `seat <name> hide_cursor <ms>|when-typing enable|disable`.
    HideCursor(HideCursor),
    /// `input <selector> <setting> ...`.
    Input {
        selector: String,
        change: Box<InputChange>,
    },
    /// `output <target> enable|disable|toggle|mode|pos|scale|transform|adaptive_sync ...`
    OutputConfig {
        target: String,
        directives: Vec<crate::output::OutputDirective>,
    },
    SetBindingMode(String),
    Exec(String),
    ToggleOverview,
    /// `poise_overview open|close`.
    ShowOverview(bool),
    /// `poise_workspace_switcher next|prev`: show the row of the workspaces used last, or go on to
    /// the one used before (`back` false), or to the one used after.
    StepSwitcher {
        back: bool,
    },
    /// `poise_window_switcher next|prev [workspace] [stay]`: go to the window used before (`back`
    /// false), or to the one used after, when the modifier is let go.
    StepWindowSwitcher {
        back: bool,
        row: WindowRow,
    },
    /// `poise_workspace_title <workspace> <text>`: what the overview calls it. `None` (no text)
    /// goes back to its name.
    SetWorkspaceTitle {
        workspace: String,
        title: Option<String>,
    },
    /// `poise_pin ...`: small live pictures that stay in sight.
    Pin(crate::pins::PinCommand),
    /// `poise_put_away_marks <output> ...`: where the panel there shows the windows in the
    /// scratchpad. `None`: it does not say any more.
    PutAwayMarks {
        output: String,
        marks: Option<crate::put_away::Marks>,
    },
    ReloadConfig,
    /// `exit`: end the session (what `swaymsg exit` and logout menus send).
    Exit,
    /// SwayFX / Posture per-namespace glass and blur material update:
    /// `layer_effects "<namespace>" "<semicolon-separated directives>"`.
    LayerEffects {
        namespace: String,
        directives: String,
    },
    /// What Poise reads for the sake of sway's configs and does not do, and why. It fails.
    NoEffect(String),
    /// Take the message about the config off the screen (`poise_config_error close`).
    CloseConfigError,
    /// The user takes the shortcuts back that an app has without focus (`poise_forget_shortcuts
    /// <app>|all`). `None`: those of all apps.
    ForgetShortcuts(Option<String>),
    /// `nop <payload>` (used by Posture keybind hooks such as `nop posture toggle`).
    Nop(Option<String>),
    /// Undo the most recent transactional layout checkpoint (`poise_undo`).
    Undo,
    /// Redo the most recently undone transactional checkpoint (`poise_redo`).
    Redo,
    /// Attach or update structured AI-agent metadata on a managed window.
    AnnotateWindow {
        window: WindowId,
        annotation: AgentAnnotation,
    },
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ParseCommandError {
    #[error("empty command")]
    Empty,
    #[error("unknown or unsupported command: `{0}`")]
    Unknown(String),
    /// Poise had this command before 0.9.
    #[error("`{0}` was removed in Poise 0.9")]
    Removed(String),
    /// Answers to an agent's request, which only the owner's key gives.
    #[error("`{0}` works only alone in a key binding")]
    KeyOnly(String),
    /// Sway knows it and Poise does not. In a config that is a warning, not an error.
    #[error("{0}")]
    Unsupported(String),
    #[error("missing argument for `{0}`")]
    MissingArg(&'static str),
    /// The command is known, but not with these arguments.
    #[error("{0}")]
    Invalid(String),
    /// A setting does not take the value.
    #[error(transparent)]
    Value(#[from] BadValue),
}

/// Why a command that parsed could not be carried out. The text is what the client sees.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum CommandError {
    /// The command makes no sense as given (sway `CMD_INVALID`): the rest of a list is skipped.
    #[error("{0}")]
    Invalid(String),
    /// The command is fine but cannot be done now (sway `CMD_FAILURE`): the list goes on.
    #[error("{0}")]
    Failed(String),
    /// It would only change what the workspace does not show now, so nothing changed.
    #[error("{0}")]
    NotShown(NotShown),
}

/// What a command was about that the layout of its workspace does not show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotShown {
    pub asked: Asked,
    pub layout: LayoutEngineKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Asked {
    Tabs,
    Stacks,
    Splits,
    /// `focus parent`, where no larger group is seen.
    Groups,
    /// A word of `poise_layout` that is for another layout.
    Word(&'static str),
}

impl Asked {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Tabs => "tabs",
            Self::Stacks => "stacks",
            Self::Splits => "splits",
            Self::Groups => "groups",
            Self::Word(word) => word,
        }
    }
}

impl From<LayoutMode> for Asked {
    fn from(mode: LayoutMode) -> Self {
        match mode {
            LayoutMode::Tabbed => Self::Tabs,
            LayoutMode::Stacked => Self::Stacks,
            LayoutMode::SplitH | LayoutMode::SplitV => Self::Splits,
        }
    }
}

impl std::fmt::Display for NotShown {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let here = self.layout.name();
        match self.asked {
            Asked::Tabs | Asked::Stacks | Asked::Splits => write!(
                f,
                "{} are not shown in {here}; poise_engine {} shows them",
                self.asked.name(),
                LayoutEngineKind::ManualTree.name()
            ),
            Asked::Groups => write!(f, "There is no larger group to select in {here}"),
            Asked::Word(_) => write!(f, "The {here} layout has no such command"),
        }
    }
}

/// What came of one command of a list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutcome {
    pub result: Result<(), CommandError>,
    /// What of a command that succeeded has no effect, and why.
    pub warning: Option<String>,
}

impl CommandError {
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::Invalid(message.into())
    }

    pub fn failed(message: impl Into<String>) -> Self {
        Self::Failed(message.into())
    }

    /// Whether the commands after this one in a `;` list must not run.
    #[must_use]
    pub const fn ends_list(&self) -> bool {
        matches!(self, Self::Invalid(_))
    }
}

impl WmCommand {
    /// This, for the container `id` and not for what has the focus.
    #[must_use]
    pub fn on_container(self, id: NodeId) -> Self {
        Self::WithCriteria {
            criteria: Box::new(WindowCriteria {
                con_id: Some(id.raw()),
                ..WindowCriteria::default()
            }),
            same_match: false,
            inner: Box::new(self),
        }
    }
}

#[cfg(test)]
mod tests;
