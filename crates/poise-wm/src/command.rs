use poise_shell::input_settings::{InputChange, InputProblem};
use poise_types::setting::{border_width, number};
use poise_types::{BadValue, HideCursor, LookKind, Privacy, Setting, TitleClass, TitleColors};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::criteria::WindowCriteria;
use crate::gaps::{GapChange, GapKind, parse_gap};
use crate::glass::LayerEffectsError;
use crate::id::{NodeId, OutputId, WindowId};
use crate::layout::{
    Adjust, ColumnWidth, EngineCommand, LayoutEngineKind, ScrollCommand, WidthChange,
};
use crate::tree::{AgentAnnotation, LayoutMode, WindowRule, WindowShell};
use crate::workspace_transform::WorkspaceTransformTarget;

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
    SetWorkspaceEngine(LayoutEngineKind),
    /// `poise_layout ...`: a command for the engine of the focused workspace.
    Layout(EngineCommand),
    /// `floating_snap on|off|toggle`: snap dragged floating windows to output edges and corners.
    /// `None` toggles.
    SetFloatingSnap(Option<bool>),
    MoveDirection(Direction),
    /// `move <direction> <px>`: the distance only matters for floating containers.
    MoveDirectionBy {
        direction: Direction,
        px: f32,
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
    ToggleSticky,
    SetSticky(bool),
    /// `urgent enable|disable`: the window asks for attention, or no longer.
    SetUrgent(bool),
    SetBorderNone(bool),
    /// `border toggle`: a border, or none.
    ToggleBorder,
    /// `border pixel <n>`: a border of this width around the window.
    SetBorderWidth(f32),
    /// `opacity [set|plus|minus] <n>`.
    SetOpacity(Adjust),
    /// `dim_inactive <n>`: how much the window is dimmed without focus.
    SetWindowDim(f32),
    /// `poise_private on|always|off|toggle`: keep the window out of shared pictures of the screen.
    /// `None` toggles.
    SetPrivate(Option<Privacy>),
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
    /// Register a `for_window [criteria] <command>` rule at runtime.
    ForWindow(Box<WindowRule>),
    /// Toggle or set `hide_lone_tab` (`hide_lone_tab on|off|enable|disable|toggle`).
    SetHideLoneTab(Option<bool>),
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
        target: crate::tiled_drop::DropTarget,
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
    SetGaps {
        inner: Option<f32>,
        outer: Option<f32>,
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
    /// `poise_workspace_title <workspace> <text>`: what the overview calls it. `None` (no text)
    /// goes back to its name.
    SetWorkspaceTitle {
        workspace: String,
        title: Option<String>,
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
    /// SwayFX / Posture workspace presentation transform:
    /// `workspace_transform <name|current> <scale> <alpha> [<dx> <dy>]`.
    WorkspaceTransform {
        target: WorkspaceTransformTarget,
        scale: f32,
        alpha: f32,
        dx: f32,
        dy: f32,
    },
    /// What Poise reads for the sake of sway's configs and does not do, and why. It fails.
    NoEffect(String),
    /// Take the message about the config off the screen (`poise_config_error close`).
    CloseConfigError,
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

/// Extract a leading i3/Sway workspace number from `"17:w3"` -> `Some(17)` or `"2"` -> `Some(2)`.
#[must_use]
pub fn parse_workspace_num(name: &str) -> Option<i32> {
    let prefix: String = name
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '-')
        .collect();
    if prefix.is_empty() || prefix == "-" {
        return None;
    }
    prefix.parse::<i32>().ok()
}

/// Parse a list of commands as sway and i3 write them.
///
/// `;` separates commands and ends the scope of `[criteria]`; `,` separates commands that share
/// the criteria before them. Neither counts inside quotes or brackets, so
/// `layer_effects "posture" "liquid_glass_refraction 1.4; liquid_glass_frost 0.3"` is one.
pub fn parse_sway_commands(input: &str) -> Result<Vec<WmCommand>, ParseCommandError> {
    let (cmds, error) = parse_command_list(input);
    match error {
        Some(error) => Err(error),
        None if cmds.is_empty() => Err(ParseCommandError::Empty),
        None => Ok(cmds),
    }
}

/// Parse a `for_window [criteria] <command>` directive (from Sway config or Sway IPC).
///
/// Accepts any valid Sway criteria inside `[...]` and any valid Sway command list (`,` or `;`
/// separated) after it.
pub fn parse_for_window_rule(line: &str) -> Result<WindowRule, ParseCommandError> {
    let trimmed = line.trim();
    let rest = trimmed
        .strip_prefix("for_window")
        .or_else(|| {
            let prefix = trimmed.get(..10)?;
            prefix
                .eq_ignore_ascii_case("for_window")
                .then_some(&trimmed[10..])
        })
        .ok_or_else(|| ParseCommandError::Unknown(trimmed.to_string()))?;
    if !rest.starts_with(char::is_whitespace) {
        return Err(ParseCommandError::Unknown(trimmed.to_string()));
    }
    let Some((criteria, actions_rest)) = parse_criteria_prefix(rest)? else {
        return Err(ParseCommandError::Invalid(
            "Expected 'for_window [criteria] <command>'".to_string(),
        ));
    };
    let actions_body = actions_rest.trim();
    if actions_body.is_empty() {
        return Err(ParseCommandError::MissingArg("for_window"));
    }
    let parsed = parse_sway_commands(actions_body)?;

    let mut rule = WindowRule {
        app_id: criteria.app_id.clone(),
        title: criteria.title.clone(),
        class: criteria.class.clone(),
        shell: criteria.shell.as_deref().and_then(WindowShell::parse),
        criteria: Some(criteria),
        command: Some(actions_body.to_string()),
        ..WindowRule::default()
    };
    for cmd in &parsed {
        match cmd {
            WmCommand::SetFloating(v) => rule.floating = Some(*v),
            WmCommand::SetSticky(v) => rule.sticky = Some(*v),
            WmCommand::SetBorderNone(v) => rule.border_none = Some(*v),
            WmCommand::SetBorderWidth(_) => rule.border_none = Some(false),
            WmCommand::SetTitleFormat(fmt) => {
                rule.title_format = (fmt != "%title").then(|| fmt.clone());
            }
            _ => {}
        }
    }
    rule.precompile();
    Ok(rule)
}

/// Parse Sway `assign [criteria] [→|->] [number] <workspace>`.
pub fn parse_assign_rule(line: &str) -> Result<crate::tree::WindowAssignRule, ParseCommandError> {
    let trimmed = line.trim();
    let rest = trimmed
        .strip_prefix("assign")
        .or_else(|| {
            let prefix = trimmed.get(..6)?;
            prefix
                .eq_ignore_ascii_case("assign")
                .then_some(&trimmed[6..])
        })
        .ok_or_else(|| ParseCommandError::Unknown(trimmed.to_string()))?;
    if !rest.starts_with(char::is_whitespace) {
        return Err(ParseCommandError::Unknown(trimmed.to_string()));
    }
    let Some((mut criteria, target_rest)) = parse_criteria_prefix(rest)? else {
        return Err(ParseCommandError::Invalid(
            "Expected 'assign [criteria] [→] [number] <workspace>'".to_string(),
        ));
    };
    let mut target = target_rest.trim();
    // Optional Sway arrow separator (`→` or `->`).
    if let Some(after) = target
        .strip_prefix('→')
        .or_else(|| target.strip_prefix("->"))
    {
        target = after.trim();
    }
    if target.is_empty() {
        return Err(ParseCommandError::MissingArg("assign"));
    }
    let tokens = split_shell_tokens(target);
    let (by_number, ws_tokens) = match tokens.first().map(String::as_str) {
        Some("number") => (true, &tokens[1..]),
        Some("workspace") => match tokens.get(1).map(String::as_str) {
            Some("number") => (true, &tokens[2..]),
            _ => (false, &tokens[1..]),
        },
        _ => (false, tokens.as_slice()),
    };
    if ws_tokens.is_empty() {
        return Err(ParseCommandError::MissingArg("assign"));
    }
    criteria.precompile();
    Ok(crate::tree::WindowAssignRule {
        criteria,
        workspace: ws_tokens.join(" "),
        by_number,
    })
}

/// Like [`parse_sway_commands`], but also returns the commands before the first error: sway runs
/// those.
#[must_use]
pub fn parse_command_list(input: &str) -> (Vec<WmCommand>, Option<ParseCommandError>) {
    let (cmds, error) = parse_commands_with_text(input);
    (cmds.into_iter().map(|(cmd, _)| cmd).collect(), error)
}

/// [`parse_command_list`], and what each command is as it was written, without its criteria.
pub(crate) fn parse_commands_with_text(
    input: &str,
) -> (Vec<(WmCommand, &str)>, Option<ParseCommandError>) {
    let mut cmds = Vec::new();
    for group in split_unquoted(input, ';') {
        let trimmed_group = group.trim();
        if let Some(prefix) = trimmed_group.get(..10)
            && prefix.eq_ignore_ascii_case("for_window")
            && trimmed_group[10..].starts_with(char::is_whitespace)
        {
            match parse_for_window_rule(trimmed_group) {
                Ok(rule) => {
                    cmds.push((WmCommand::ForWindow(Box::new(rule)), trimmed_group));
                    continue;
                }
                Err(error) => return (cmds, Some(error)),
            }
        }
        let (criteria, rest) = match parse_criteria_prefix(group) {
            Ok(Some((criteria, rest))) => (Some(criteria), rest),
            Ok(None) => (None, group),
            Err(error) => return (cmds, Some(error)),
        };
        let mut same_match = false;
        for segment in split_unquoted(rest, ',') {
            let segment = segment.trim();
            if segment.is_empty() {
                continue;
            }
            let cmd = match parse_single_command(segment) {
                Ok(cmd) => cmd,
                Err(error) => return (cmds, Some(error)),
            };
            let cmd = match &criteria {
                Some(criteria) => WmCommand::WithCriteria {
                    criteria: Box::new(criteria.clone()),
                    same_match: std::mem::replace(&mut same_match, true),
                    inner: Box::new(cmd),
                },
                None => cmd,
            };
            cmds.push((cmd, segment));
        }
        if criteria.is_some() && !same_match {
            return (cmds, Some(ParseCommandError::MissingArg("criteria")));
        }
    }
    (cmds, None)
}

pub(crate) fn split_unquoted(input: &str, delim: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut bracket_depth = 0usize;
    let mut start = 0;
    for (idx, ch) in input.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if quote.is_some() => escaped = true,
            '"' | '\'' => match quote {
                Some(q) if q == ch => quote = None,
                None => quote = Some(ch),
                _ => {}
            },
            '[' if quote.is_none() => bracket_depth += 1,
            ']' if quote.is_none() => bracket_depth = bracket_depth.saturating_sub(1),
            c if c == delim && quote.is_none() && bracket_depth == 0 => {
                parts.push(&input[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    parts.push(&input[start..]);
    parts
}

pub(crate) fn split_shell_tokens(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut has_token = false;

    for ch in input.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            has_token = true;
            continue;
        }
        match ch {
            '\\' if quote == Some('"') => escaped = true,
            '"' | '\'' => match quote {
                Some(q) if q == ch => {
                    quote = None;
                    has_token = true;
                }
                None => {
                    quote = Some(ch);
                    has_token = true;
                }
                _ => {
                    current.push(ch);
                    has_token = true;
                }
            },
            c if c.is_whitespace() && quote.is_none() => {
                if has_token {
                    tokens.push(std::mem::take(&mut current));
                    has_token = false;
                }
            }
            c => {
                current.push(c);
                has_token = true;
            }
        }
    }
    if has_token {
        tokens.push(current);
    }
    tokens
}

/// A leading `[criteria]` and what comes after it.
pub(crate) fn parse_criteria_prefix(
    cmd: &str,
) -> Result<Option<(WindowCriteria, &str)>, ParseCommandError> {
    let Some(inside) = cmd.trim_start().strip_prefix('[') else {
        return Ok(None);
    };
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (i, ch) in inside.char_indices() {
        if std::mem::take(&mut escaped) {
            continue;
        }
        match ch {
            '\\' if quote == Some('"') => escaped = true,
            '"' | '\'' => match quote {
                Some(q) if q == ch => quote = None,
                None => quote = Some(ch),
                _ => {}
            },
            ']' if quote.is_none() => {
                let criteria = WindowCriteria::parse(&inside[..i]).map_err(|message| {
                    if message.ends_with(crate::criteria::UNSUPPORTED) {
                        ParseCommandError::Unsupported(message)
                    } else {
                        ParseCommandError::Invalid(message)
                    }
                })?;
                return Ok(Some((criteria, &inside[i + 1..])));
            }
            _ => {}
        }
    }
    Err(ParseCommandError::Invalid(
        "Unable to parse criteria: no closing bracket".to_string(),
    ))
}

/// Words of sway and SwayFX that work as commands there and that Poise reads in the config only.
const CONFIG_ONLY: [&str; 25] = [
    "assign",
    "bindcode",
    "bindgesture",
    "bindswitch",
    "bindsym",
    "floating_maximum_size",
    "floating_minimum_size",
    "floating_modifier",
    "focus_follows_mouse",
    "focus_on_window_activation",
    "focus_wrapping",
    "hide_edge_borders",
    "include",
    "mouse_warping",
    "poise_ai_socket",
    "poise_overview_gesture",
    "poise_strip_gesture",
    "set",
    "settle_hold_ms",
    "smart_borders",
    "smart_gaps",
    "titlebar_border_thickness",
    "workspace_auto_back_and_forth",
    "workspace_layout",
    "xwayland",
];

/// Words of sway and SwayFX, in a config or as a command, that Poise does not have.
const NOT_HERE: [&str; 27] = [
    "allow_tearing",
    "bar",
    "blur_ignore_transparent",
    "client.focused_tab_title",
    "create_output",
    "default_orientation",
    "force_display_urgency_hint",
    "force_focus_wrapping",
    "inhibit_idle",
    "max_render_time",
    "new_float",
    "new_window",
    "no_focus",
    "popup_during_fullscreen",
    "primary_selection",
    "scratchpad_minimize",
    "shadows_on_csd",
    "show_marks",
    "swaybg_command",
    "swaynag_command",
    "tiling_drag",
    "tiling_drag_threshold",
    "titlebar_separator",
    "unbindcode",
    "unbindgesture",
    "unbindswitch",
    "unbindsym",
];

/// Whether sway or SwayFX has the word and Poise does not.
#[must_use]
pub fn is_word_of_sway_only(word: &str) -> bool {
    NOT_HERE.contains(&word)
}

fn parse_single_command(cmd: &str) -> Result<WmCommand, ParseCommandError> {
    if let Some(found) = crate::no_effect::nothing_of(cmd) {
        return Ok(WmCommand::NoEffect(found.as_error()));
    }
    let tokens = split_shell_tokens(cmd);
    let head = tokens.first().ok_or(ParseCommandError::Empty)?;
    let rest: Vec<&str> = tokens[1..].iter().map(String::as_str).collect();

    match head.to_ascii_lowercase().as_str() {
        "nop" => {
            let payload = cmd[head.len()..].trim();
            Ok(WmCommand::Nop(
                (!payload.is_empty()).then(|| payload.to_string()),
            ))
        }
        "kill" => Ok(WmCommand::KillFocused),
        "reload" => Ok(WmCommand::ReloadConfig),
        "exit" => Ok(WmCommand::Exit),
        "exec" | "exec_always" => {
            let raw_arg = cmd[head.len()..].trim();
            let raw_arg = raw_arg
                .strip_prefix("--no-startup-id")
                .map_or(raw_arg, str::trim);
            let unquoted = strip_outer_quotes(raw_arg);
            if unquoted.is_empty() {
                return Err(ParseCommandError::MissingArg("exec"));
            }
            Ok(WmCommand::Exec(unquoted.to_string()))
        }
        "mode" => {
            let mut words = rest.iter().filter(|w| **w != "--pango_markup");
            let name = words.next().ok_or(ParseCommandError::MissingArg("mode"))?;
            Ok(WmCommand::SetBindingMode((*name).to_string()))
        }
        "split" => match lower(&rest).as_slice() {
            ["h" | "horizontal"] => Ok(WmCommand::Split(SplitOrientation::Horizontal)),
            ["v" | "vertical"] => Ok(WmCommand::Split(SplitOrientation::Vertical)),
            ["t" | "toggle"] => Ok(WmCommand::SplitToggle),
            ["n" | "none"] => Ok(WmCommand::SplitNone),
            _ => Err(expected("split horizontal|vertical|toggle|none")),
        },
        "splith" => no_args(
            &rest,
            "splith",
            WmCommand::Split(SplitOrientation::Horizontal),
        ),
        "splitv" => no_args(
            &rest,
            "splitv",
            WmCommand::Split(SplitOrientation::Vertical),
        ),
        "splitt" => no_args(&rest, "splitt", WmCommand::SplitToggle),
        "focus" => parse_focus_command(&rest),
        "layout" => parse_layout_command(&lower(&rest)),
        "floating" => Ok(
            match parse_toggle(&rest, "floating enable|disable|toggle")? {
                Some(on) => WmCommand::SetFloating(on),
                None => WmCommand::ToggleFloating,
            },
        ),
        // As sway's `cmd_urgent`; `allow` and `deny` decide whether a client may make itself
        // urgent, and Poise lets every client: `deny` has no effect ([`crate::no_effect`]).
        "urgent" => match rest.as_slice() {
            ["enable"] => Ok(WmCommand::SetUrgent(true)),
            ["disable"] => Ok(WmCommand::SetUrgent(false)),
            ["allow"] => Ok(WmCommand::Nop(None)),
            _ => Err(expected("urgent enable|disable|allow|deny")),
        },
        "sticky" => Ok(match parse_toggle(&rest, "sticky enable|disable|toggle")? {
            Some(on) => WmCommand::SetSticky(on),
            None => WmCommand::ToggleSticky,
        }),
        "border" => match rest.first().copied() {
            Some("none") => Ok(WmCommand::SetBorderNone(true)),
            Some("pixel" | "normal" | "csd") if rest.len() > 1 => border_width(&rest)
                .map(WmCommand::SetBorderWidth)
                .ok_or_else(|| bad_value("border", &rest, "must be 0 to 20")),
            Some("pixel" | "normal" | "csd") => Ok(WmCommand::SetBorderNone(false)),
            Some("toggle") => Ok(WmCommand::ToggleBorder),
            _ => Err(ParseCommandError::Unknown(cmd.to_string())),
        },
        "title_format" => {
            let fmt = rest.join(" ");
            Ok(WmCommand::SetTitleFormat(fmt))
        }
        "blur" => Ok(WmCommand::SetWindowBlur(parse_toggle(
            &rest,
            "blur enable|disable|toggle",
        )?)),
        "shadows" => Ok(WmCommand::SetWindowShadows(parse_toggle(
            &rest,
            "shadows enable|disable|toggle",
        )?)),
        "opacity" => parse_opacity(&rest),
        "dim_inactive" => match rest.as_slice() {
            [word] => number(word, 0.0, 1.0).map(WmCommand::SetWindowDim),
            _ => None,
        }
        .ok_or_else(|| bad_value("dim_inactive", &rest, "must be 0 to 1")),
        "poise_private" => match rest.as_slice() {
            ["on"] => Ok(Some(Privacy::On)),
            ["always"] => Ok(Some(Privacy::Always)),
            ["off"] => Ok(Some(Privacy::Off)),
            ["toggle"] => Ok(None),
            _ => Err(expected("poise_private on|always|off|toggle")),
        }
        .map(WmCommand::SetPrivate),
        "poise_private_layer" => parse_private_layer(&rest)
            .map(|(namespace, private)| WmCommand::SetPrivateLayer { namespace, private })
            .ok_or_else(|| expected("poise_private_layer <namespace> on|off|auto")),
        "hide_lone_tab" => Ok(WmCommand::SetHideLoneTab(parse_toggle(
            &rest,
            "hide_lone_tab on|off|enable|disable|toggle",
        )?)),
        "poise_look" => match rest.as_slice() {
            [name] => LookKind::parse(name).map(WmCommand::SetLook),
            _ => None,
        }
        .ok_or_else(|| expected("poise_look edge|retro")),
        directive @ ("client.focused"
        | "client.focused_inactive"
        | "client.unfocused"
        | "client.urgent") => TitleClass::from_directive(directive)
            .ok_or_else(|| ParseCommandError::Unknown(cmd.to_string()))
            .and_then(|class| {
                TitleColors::parse(class, &rest)
                    .map(|colors| WmCommand::SetTitleColors { class, colors })
                    .map_err(|message| {
                        ParseCommandError::Invalid(format!("{directive}: {message}"))
                    })
            }),
        "fullscreen" => {
            const SYNTAX: &str = "fullscreen [enable|disable|toggle] [global]";
            let args = lower(&rest);
            let (args, global) = match args.as_slice() {
                [args @ .., "global"] => (args, true),
                args => (args, false),
            };
            let enable = if args.is_empty() {
                None
            } else {
                parse_toggle(args, SYNTAX)?
            };
            Ok(WmCommand::SetFullscreen { enable, global })
        }
        "workspace" => {
            let (no_back_and_forth, args) = match rest.as_slice() {
                ["--no-auto-back-and-forth", args @ ..] => (true, args),
                args => (false, args),
            };
            match args {
                [] => Err(ParseCommandError::MissingArg("workspace")),
                ["number"] => Err(ParseCommandError::MissingArg("workspace number")),
                ["number", name @ ..] if no_back_and_forth => {
                    Ok(WmCommand::FocusWorkspaceNoBackAndForth {
                        name: name.join(" "),
                        by_number: true,
                    })
                }
                ["number", name @ ..] => Ok(WmCommand::FocusWorkspaceNumber(name.join(" "))),
                [name, "gaps", gap @ ..] => parse_gap(gap)
                    .map(|(kind, value)| WmCommand::NameGaps {
                        workspace: (*name).to_string(),
                        kind,
                        value,
                    })
                    .map_err(|bad| {
                        ParseCommandError::Value(BadValue {
                            name: format!("workspace {name} {}", bad.name),
                            written: format!("workspace {name} {}", bad.written),
                            ..bad
                        })
                    }),
                name if no_back_and_forth => Ok(WmCommand::FocusWorkspaceNoBackAndForth {
                    name: name.join(" "),
                    by_number: false,
                }),
                name => Ok(WmCommand::FocusWorkspace(name.join(" "))),
            }
        }
        "rename" => {
            let ["workspace", args @ ..] = rest.as_slice() else {
                return Err(ParseCommandError::Unknown(cmd.to_string()));
            };
            let (old_is_number, args) = match args {
                ["number", tail @ ..] if tail.first() != Some(&"to") => (true, tail),
                _ => (false, args),
            };
            let to = args.iter().position(|a| *a == "to");
            let (old, new) = match to {
                Some(at) if at + 1 < args.len() => (&args[..at], &args[at + 1..]),
                _ => return Err(ParseCommandError::Unknown(cmd.to_string())),
            };
            Ok(WmCommand::RenameWorkspace {
                old: (!old.is_empty()).then(|| old.join(" ")),
                old_is_number,
                new: new.join(" "),
            })
        }
        "move" => parse_move_command(&rest, cmd),
        "resize" => parse_resize_command(&rest),
        "gaps" => parse_gaps_command(&rest),
        "output" => parse_output_command(&rest, cmd),
        "scratchpad" => match rest.first().copied() {
            Some("show") if rest.len() == 1 => Ok(WmCommand::ToggleScratchpad),
            _ => Err(expected("scratchpad show")),
        },
        "mark" => {
            const SYNTAX: &str = "mark [--add|--replace] [--toggle] <identifier>";
            let (mut add, mut toggle) = (false, false);
            let mut args = rest.as_slice();
            while let [flag, tail @ ..] = args
                && flag.starts_with("--")
            {
                match *flag {
                    "--add" => add = true,
                    "--replace" => add = false,
                    "--toggle" => toggle = true,
                    _ => return Err(expected(SYNTAX)),
                }
                args = tail;
            }
            if args.is_empty() {
                return Err(expected(SYNTAX));
            }
            Ok(WmCommand::Mark {
                mark: args.join(" "),
                add,
                toggle,
            })
        }
        "unmark" => Ok(WmCommand::Unmark(
            (!rest.is_empty()).then(|| rest.join(" ")),
        )),
        "swap" => parse_swap_command(&rest),
        "layer_effects" => {
            if tokens.len() < 3 {
                return Err(ParseCommandError::MissingArg("layer_effects"));
            }
            let namespace = tokens[1].clone();
            let directives = tokens[2..].join(" ");
            // An effect with a name that nobody has is taken, with a warning: see `no_effect`.
            if let Err(err @ LayerEffectsError::Value(_)) =
                crate::LayerEffects::default().apply_directives(&directives)
            {
                return Err(ParseCommandError::Invalid(format!("layer_effects: {err}")));
            }
            Ok(WmCommand::LayerEffects {
                namespace,
                directives,
            })
        }
        "workspace_transform" => parse_workspace_transform(&tokens[1..]),
        "poise_overview" | "overview" => match rest.as_slice() {
            [] | ["toggle"] => Ok(WmCommand::ToggleOverview),
            ["open"] => Ok(WmCommand::ShowOverview(true)),
            ["close"] => Ok(WmCommand::ShowOverview(false)),
            _ => Err(ParseCommandError::Invalid(
                "Expected 'poise_overview [toggle|open|close]'".to_string(),
            )),
        },
        "poise_workspace_title" => match rest.as_slice() {
            [workspace, text @ ..] => {
                let text = text.join(" ");
                Ok(WmCommand::SetWorkspaceTitle {
                    workspace: (*workspace).to_string(),
                    title: (!text.trim().is_empty()).then(|| text.trim().to_string()),
                })
            }
            [] => Err(ParseCommandError::MissingArg("poise_workspace_title")),
        },
        name @ ("poise_command_palette"
        | "command_palette"
        | "poise_agent_hud"
        | "agent_hud"
        | "poise_timeline_scrub"
        | "timeline_scrub") => Err(ParseCommandError::Removed(name.to_string())),
        name @ ("poise_approve" | "poise_reject") => {
            Err(ParseCommandError::KeyOnly(name.to_string()))
        }
        "poise_undo" => Ok(WmCommand::Undo),
        "poise_redo" => Ok(WmCommand::Redo),
        "poise_engine" => match rest.first().copied() {
            Some("manual" | "manual-tree") => {
                Ok(WmCommand::SetWorkspaceEngine(LayoutEngineKind::ManualTree))
            }
            Some("master-stack" | "master") => {
                Ok(WmCommand::SetWorkspaceEngine(LayoutEngineKind::MasterStack))
            }
            Some("scrolling" | "scroll" | "strip") => {
                Ok(WmCommand::SetWorkspaceEngine(LayoutEngineKind::Scrolling))
            }
            _ => Err(ParseCommandError::Unknown(cmd.to_string())),
        },
        "floating_snap" => match rest.first().map(|w| w.to_ascii_lowercase()).as_deref() {
            Some("on" | "yes" | "enable" | "true" | "1") => {
                Ok(WmCommand::SetFloatingSnap(Some(true)))
            }
            Some("off" | "no" | "disable" | "false" | "0") => {
                Ok(WmCommand::SetFloatingSnap(Some(false)))
            }
            Some("toggle") => Ok(WmCommand::SetFloatingSnap(None)),
            _ => Err(ParseCommandError::Unknown(cmd.to_string())),
        },
        "poise_window_scale" => match rest.as_slice() {
            ["reset"] => Ok(WmCommand::SetWindowScale(Adjust::Set(1.0))),
            [word] => {
                let value = word.parse::<f32>().ok().filter(|v| v.is_finite());
                match value {
                    Some(d) if word.starts_with(['+', '-']) => {
                        Ok(WmCommand::SetWindowScale(Adjust::By(d)))
                    }
                    Some(v) if v > 0.0 => Ok(WmCommand::SetWindowScale(Adjust::Set(v))),
                    _ => Err(ParseCommandError::Unknown(cmd.to_string())),
                }
            }
            _ => Err(ParseCommandError::Unknown(cmd.to_string())),
        },
        "poise_layout" => parse_engine_command(&rest)
            .map(WmCommand::Layout)
            .ok_or_else(|| ParseCommandError::Unknown(cmd.to_string())),
        name if Setting::NAMES.contains(&name) => match Setting::parse(name, &rest) {
            Some(setting) => Ok(WmCommand::Set(Box::new(setting?))),
            None => Err(ParseCommandError::Unknown(cmd.to_string())),
        },
        "poise_config_error" => match rest.as_slice() {
            ["close"] => Ok(WmCommand::CloseConfigError),
            ["on" | "off"] => Err(ParseCommandError::Unsupported(config_only(head))),
            _ => Err(expected("poise_config_error close")),
        },
        // They do nothing in sway either; there for i3 configs.
        "client.placeholder" | "client.background" => Ok(WmCommand::Nop(None)),
        "input" => {
            let (selector, words) = rest
                .split_first()
                .ok_or_else(|| expected("input <device> <setting> <value>"))?;
            let change = InputChange::parse(selector, words).map_err(|problem| match problem {
                InputProblem::Wrong(why) => ParseCommandError::Invalid(why),
                InputProblem::Without(why) => ParseCommandError::Unsupported(why),
            })?;
            Ok(WmCommand::Input {
                selector: (*selector).to_string(),
                change: Box::new(change),
            })
        }
        "seat" if rest.get(1) == Some(&"hide_cursor") => HideCursor::parse(&rest[2..])
            .map(WmCommand::HideCursor)
            .map_err(ParseCommandError::Invalid),
        "seat" => parse_seat_cursor(&rest)
            .map(WmCommand::SeatCursor)
            .ok_or_else(|| expected("seat <name> cursor move|set <x> <y>|hide_cursor ...")),
        word if CONFIG_ONLY.contains(&word) => {
            Err(ParseCommandError::Unsupported(config_only(word)))
        }
        word if is_word_of_sway_only(word) => Err(ParseCommandError::Unsupported(format!(
            "`{word}` is not supported by Poise"
        ))),
        _ => Err(ParseCommandError::Unknown(cmd.to_string())),
    }
}

fn config_only(word: &str) -> String {
    format!("`{word}` is read from the config file only, so change it there and reload")
}

fn strip_outer_quotes(s: &str) -> &str {
    let bytes = s.as_bytes();
    if bytes.len() >= 2
        && ((bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"')
            || (bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\''))
    {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

fn expected(syntax: &str) -> ParseCommandError {
    ParseCommandError::Invalid(format!("Expected '{syntax}'"))
}

fn no_args(
    rest: &[&str],
    name: &'static str,
    cmd: WmCommand,
) -> Result<WmCommand, ParseCommandError> {
    if rest.is_empty() {
        Ok(cmd)
    } else {
        Err(ParseCommandError::Invalid(format!(
            "Invalid {name} command (expected 0 arguments, got {})",
            rest.len()
        )))
    }
}

/// Keywords in sway do not care about case; arguments that are names do.
fn lower<'a>(args: &[&'a str]) -> Vec<&'a str> {
    const KEYWORDS: [&str; 50] = [
        "left",
        "right",
        "up",
        "down",
        "parent",
        "child",
        "next",
        "prev",
        "sibling",
        "floating",
        "tiling",
        "mode_toggle",
        "output",
        "splith",
        "splitv",
        "tabbed",
        "stacking",
        "stacked",
        "default",
        "toggle",
        "split",
        "all",
        "h",
        "v",
        "t",
        "n",
        "horizontal",
        "vertical",
        "none",
        "workspace",
        "container",
        "window",
        "to",
        "mark",
        "scratchpad",
        "position",
        "absolute",
        "center",
        "cursor",
        "mouse",
        "pointer",
        "global",
        "enable",
        "disable",
        "grow",
        "shrink",
        "set",
        "width",
        "height",
        "number",
    ];
    args.iter()
        .map(|arg| {
            KEYWORDS
                .into_iter()
                .find(|k| k.eq_ignore_ascii_case(arg))
                .unwrap_or(arg)
        })
        .collect()
}

/// A sway boolean, or `None` for `toggle`.
fn parse_toggle(args: &[&str], syntax: &str) -> Result<Option<bool>, ParseCommandError> {
    let [arg] = args else {
        return Err(expected(syntax));
    };
    match arg.to_ascii_lowercase().as_str() {
        "toggle" => Ok(None),
        "enable" | "enabled" | "on" | "yes" | "true" | "1" | "active" => Ok(Some(true)),
        "disable" | "disabled" | "off" | "no" | "false" | "0" | "inactive" => Ok(Some(false)),
        _ => Err(expected(syntax)),
    }
}

fn parse_focus_command(rest: &[&str]) -> Result<WmCommand, ParseCommandError> {
    let args = lower(rest);
    if let [dir] = args.as_slice()
        && let Some(dir) = Direction::parse(dir)
    {
        return Ok(WmCommand::FocusDirection(dir));
    }
    match args.as_slice() {
        [] => Ok(WmCommand::Focus),
        ["output", _, ..] => Ok(WmCommand::FocusOutputName(rest[1..].join(" "))),
        ["parent"] => Ok(WmCommand::FocusParent),
        ["child"] => Ok(WmCommand::FocusChild),
        ["tiling"] => Ok(WmCommand::FocusLayer(FocusLayer::Tiling)),
        ["floating"] => Ok(WmCommand::FocusLayer(FocusLayer::Floating)),
        ["mode_toggle"] => Ok(WmCommand::FocusLayer(FocusLayer::Toggle)),
        [which @ ("next" | "prev")] => Ok(WmCommand::FocusSibling {
            forward: *which == "next",
            descend: true,
        }),
        [which @ ("next" | "prev"), "sibling"] => Ok(WmCommand::FocusSibling {
            forward: *which == "next",
            descend: false,
        }),
        _ => Err(ParseCommandError::Invalid(
            "Expected 'focus <direction|next|prev|parent|child|mode_toggle|floating|tiling>' \
             or 'focus output <direction|name>'"
                .to_string(),
        )),
    }
}

fn parse_layout_choice(arg: &str) -> Option<LayoutChoice> {
    Some(match arg {
        "split" => LayoutChoice::Split,
        "splith" => LayoutChoice::Mode(LayoutMode::SplitH),
        "splitv" => LayoutChoice::Mode(LayoutMode::SplitV),
        "tabbed" => LayoutChoice::Mode(LayoutMode::Tabbed),
        "stacking" | "stacked" => LayoutChoice::Mode(LayoutMode::Stacked),
        _ => return None,
    })
}

fn parse_layout_command(args: &[&str]) -> Result<WmCommand, ParseCommandError> {
    let error = || {
        ParseCommandError::Invalid(
            "Expected 'layout default|tabbed|stacking|splitv|splith' or 'layout toggle \
             [split|all]' or 'layout toggle [split|tabbed|stacking|splitv|splith] \
             [split|tabbed|stacking|splitv|splith]...'"
                .to_string(),
        )
    };
    match args {
        ["default"] => Ok(WmCommand::LayoutDefault),
        ["toggle"] | ["toggle", "split"] => Ok(WmCommand::LayoutToggle(LayoutToggle::Split)),
        ["toggle", "all"] => Ok(WmCommand::LayoutToggle(LayoutToggle::All)),
        ["toggle", choices @ ..] if choices.len() > 1 => {
            // Sway skips the words it does not know here.
            let choices: Vec<_> = choices
                .iter()
                .filter_map(|c| parse_layout_choice(c))
                .collect();
            if choices.is_empty() {
                return Err(error());
            }
            Ok(WmCommand::LayoutToggle(LayoutToggle::Cycle(choices)))
        }
        [mode] => match parse_layout_choice(mode) {
            Some(LayoutChoice::Mode(mode)) => Ok(WmCommand::SetLayout(mode)),
            _ => Err(error()),
        },
        _ => Err(error()),
    }
}

/// Take `10`, `10px`, `10 px`, `10ppt` or `10 ppt` from the front of `args`.
fn take_amount(args: &mut &[&str]) -> Option<Amount> {
    let unit_of = |s: &str| match s.to_ascii_lowercase().as_str() {
        "px" => Some(Unit::Px),
        "ppt" => Some(Unit::Ppt),
        _ => None,
    };
    let (&first, rest) = args.split_first()?;
    let digits = first
        .char_indices()
        .find(|(i, c)| !(c.is_ascii_digit() || (*i == 0 && matches!(c, '-' | '+'))))
        .map_or(first.len(), |(i, _)| i);
    let value = first[..digits].parse::<i32>().ok()? as f32;
    *args = rest;
    if digits < first.len() {
        let unit = unit_of(&first[digits..])?;
        return Some(Amount { value, unit });
    }
    let unit = rest.first().and_then(|u| unit_of(u));
    if unit.is_some() {
        *args = &rest[1..];
    }
    Some(Amount {
        value,
        unit: unit.unwrap_or_default(),
    })
}

fn parse_move_command(rest: &[&str], full: &str) -> Result<WmCommand, ParseCommandError> {
    let args = lower(rest);
    if let Some(direction) = args.first().and_then(|a| Direction::parse(a)) {
        let mut tail = &args[1..];
        if tail.is_empty() {
            return Ok(WmCommand::MoveDirection(direction));
        }
        return match take_amount(&mut tail) {
            Some(Amount {
                value,
                unit: Unit::Px | Unit::Default,
            }) if tail.is_empty() => Ok(WmCommand::MoveDirectionBy {
                direction,
                px: value,
            }),
            _ => Err(ParseCommandError::Invalid(
                "Invalid distance specified".to_string(),
            )),
        };
    }
    // `move workspace [to] [output] <output>`.
    if let ["workspace", "to" | "output", ..] = args.as_slice() {
        let skip = if args.get(2) == Some(&"output") { 3 } else { 2 };
        return match rest.get(skip..) {
            Some(name @ [_, ..]) => Ok(WmCommand::MoveWorkspaceToOutput(name.join(" "))),
            _ => Err(expected("move workspace to [output] <output>")),
        };
    }

    let mut skip = usize::from(args.first() == Some(&"--no-auto-back-and-forth"));
    let only_workspace = skip == 1;
    skip += usize::from(matches!(args.get(skip), Some(&("window" | "container"))));
    skip += usize::from(args.get(skip) == Some(&"to"));
    let (args, rest) = (&args[skip..], &rest[skip..]);
    let name = |from: usize| rest[from..].join(" ");
    if only_workspace && args.first() != Some(&"workspace") {
        return Err(ParseCommandError::Unknown(full.to_string()));
    }
    match args {
        ["workspace", "number", _, ..] => Ok(WmCommand::MoveToWorkspaceNumber(name(2))),
        ["workspace", "number"] => Err(expected("move container to workspace number <number>")),
        ["workspace", _, ..] => Ok(WmCommand::MoveToWorkspace(name(1))),
        ["output", _, ..] => Ok(WmCommand::MoveToOutput(name(1))),
        ["mark", _, ..] => Ok(WmCommand::MoveToMark(name(1))),
        ["scratchpad"] => Ok(WmCommand::MoveToScratchpad),
        ["absolute", "position", tail @ ..] => parse_move_position(tail, true),
        ["position", tail @ ..] => parse_move_position(tail, false),
        _ => Err(ParseCommandError::Unknown(full.to_string())),
    }
}

fn parse_move_position(mut args: &[&str], absolute: bool) -> Result<WmCommand, ParseCommandError> {
    const SYNTAX: &str = "move [absolute] position <x> [px|ppt] <y> [px|ppt]' or \
                          'move [absolute] position center' or \
                          'move position cursor|mouse|pointer";
    let target = match args {
        ["center"] => PositionTarget::Center,
        ["cursor" | "mouse" | "pointer"] if !absolute => PositionTarget::Pointer,
        _ => {
            let x = take_amount(&mut args).ok_or_else(|| expected(SYNTAX))?;
            let y = take_amount(&mut args).ok_or_else(|| expected(SYNTAX))?;
            if !args.is_empty() {
                return Err(expected(SYNTAX));
            }
            PositionTarget::At { x, y }
        }
    };
    Ok(WmCommand::MovePosition { target, absolute })
}

fn parse_swap_command(rest: &[&str]) -> Result<WmCommand, ParseCommandError> {
    const SYNTAX: &str = "swap container with id|con_id|mark <arg>";
    let [container, with, kind, value @ ..] = rest else {
        return Err(expected(SYNTAX));
    };
    if !container.eq_ignore_ascii_case("container")
        || !with.eq_ignore_ascii_case("with")
        || value.is_empty()
    {
        return Err(expected(SYNTAX));
    }
    let value = value.join(" ");
    Ok(WmCommand::SwapContainer(
        match kind.to_ascii_lowercase().as_str() {
            "con_id" => SwapTarget::ConId(value.parse().map_err(|_| expected(SYNTAX))?),
            "id" => SwapTarget::Id(value),
            "mark" => SwapTarget::Mark(value),
            _ => return Err(expected(SYNTAX)),
        },
    ))
}

fn parse_resize_command(rest: &[&str]) -> Result<WmCommand, ParseCommandError> {
    const SYNTAX: &str = "resize grow|shrink <width|height|up|down|left|right> \
                          [<amount> px|ppt [or <amount> px|ppt]]' or \
                          'resize set [width] <width> [px|ppt] [height] <height> [px|ppt]";
    let args = lower(rest);
    let (sign, mut tail) = match args.as_slice() {
        ["set", tail @ ..] => return parse_resize_set(tail).ok_or_else(|| expected(SYNTAX)),
        ["grow", tail @ ..] => (1.0, tail),
        ["shrink", tail @ ..] => (-1.0, tail),
        _ => return Err(expected(SYNTAX)),
    };
    let edge = match tail.first() {
        Some(&("width" | "horizontal")) => ResizeEdge::Width,
        Some(&("height" | "vertical")) => ResizeEdge::Height,
        Some(&"up") => ResizeEdge::Up,
        Some(&"down") => ResizeEdge::Down,
        Some(&"left") => ResizeEdge::Left,
        Some(&"right") => ResizeEdge::Right,
        _ => return Err(expected(SYNTAX)),
    };
    tail = &tail[1..];
    let signed = |tail: &mut &[&str]| {
        take_amount(tail)
            .map(|a| Amount {
                value: a.value * sign,
                ..a
            })
            .ok_or_else(|| expected(SYNTAX))
    };
    let amount = if tail.is_empty() {
        Amount {
            value: 10.0 * sign,
            unit: Unit::Default,
        }
    } else {
        signed(&mut tail)?
    };
    let or = match tail {
        [] => None,
        ["or", ..] => {
            tail = &tail[1..];
            Some(signed(&mut tail)?)
        }
        _ => return Err(expected(SYNTAX)),
    };
    if !tail.is_empty() {
        return Err(expected(SYNTAX));
    }
    Ok(WmCommand::Resize { edge, amount, or })
}

fn parse_resize_set(mut args: &[&str]) -> Option<WmCommand> {
    if args.is_empty() {
        return None;
    }
    let mut width = None;
    if args[0] != "height" {
        if args[0] == "width" {
            args = &args[1..];
        }
        width = Some(take_amount(&mut args)?);
    }
    let mut height = None;
    if !args.is_empty() {
        if args[0] == "height" {
            args = &args[1..];
        }
        height = Some(take_amount(&mut args)?);
    }
    // Nothing is asked of a dimension that is not positive.
    let positive = |a: &Amount| a.value > 0.0;
    args.is_empty().then(|| WmCommand::ResizeSet {
        width: width.filter(positive),
        height: height.filter(positive),
    })
}

fn bad_value(name: &str, args: &[&str], expects: &str) -> ParseCommandError {
    ParseCommandError::Value(BadValue {
        name: name.to_string(),
        written: [&[name], args].concat().join(" "),
        expects: expects.to_string(),
    })
}

/// The arguments of `poise_private_layer`.
#[must_use]
pub fn parse_private_layer(args: &[&str]) -> Option<(String, Option<bool>)> {
    let [namespace, how] = args else {
        return None;
    };
    let private = match *how {
        "on" => Some(true),
        "off" => Some(false),
        "auto" => None,
        _ => return None,
    };
    Some(((*namespace).to_string(), private))
}

fn parse_opacity(rest: &[&str]) -> Result<WmCommand, ParseCommandError> {
    let amount = |word: &str| number(word, 0.0, 1.0);
    match rest {
        [word] | ["set", word] => amount(word).map(Adjust::Set),
        ["plus", word] => amount(word).map(Adjust::By),
        ["minus", word] => amount(word).map(|n| Adjust::By(-n)),
        _ => None,
    }
    .map(WmCommand::SetOpacity)
    .ok_or_else(|| bad_value("opacity", rest, "must be `[set|plus|minus]` with 0 to 1"))
}

/// `gaps <kind> all|current set|plus|minus|toggle <n>`, and `gaps <kind> <n>` as in a config.
fn parse_gaps_command(rest: &[&str]) -> Result<WmCommand, ParseCommandError> {
    let (scope, change, gap) = match rest {
        [kind, scope, change, amount] => (*scope, *change, [*kind, *amount]),
        [kind, amount] => ("all", "set", [*kind, *amount]),
        _ => ("", "", ["", ""]),
    };
    let current = match scope {
        "all" => Some(false),
        "current" => Some(true),
        _ => None,
    };
    let (Some(current), Some(change)) = (current, GapChange::parse(change)) else {
        return Err(expected(
            "gaps inner|outer|horizontal|vertical|top|right|bottom|left all|current \
             set|plus|minus|toggle <amount>",
        ));
    };
    let (kind, amount) = parse_gap(&gap).map_err(|bad| BadValue {
        written: format!("gaps {}", rest.join(" ")),
        ..bad
    })?;
    Ok(WmCommand::ChangeGaps {
        kind,
        current,
        change,
        amount,
    })
}

/// `seat <name> cursor move|set <x> <y>`; other seat subcommands (config-time) are no-ops.
fn parse_seat_cursor(rest: &[&str]) -> Option<CursorWarp> {
    let [_seat, "cursor", verb, x, y] = rest else {
        return None;
    };
    let (x, y) = (x.parse::<f32>().ok()?, y.parse::<f32>().ok()?);
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    match *verb {
        "move" => Some(CursorWarp::Relative { dx: x, dy: y }),
        "set" => Some(CursorWarp::Absolute { x, y }),
        _ => None,
    }
}

fn parse_output_command(rest: &[&str], full: &str) -> Result<WmCommand, ParseCommandError> {
    match rest {
        [target, "power", "on"] | [target, "dpms", "on"] => Ok(WmCommand::OutputPower {
            target: (*target).to_string(),
            action: OutputPowerAction::On,
        }),
        [target, "power", "off"] | [target, "dpms", "off"] => Ok(WmCommand::OutputPower {
            target: (*target).to_string(),
            action: OutputPowerAction::Off,
        }),
        [target, "power", "toggle"] | [target, "dpms", "toggle"] => Ok(WmCommand::OutputPower {
            target: (*target).to_string(),
            action: OutputPowerAction::Toggle,
        }),
        [_, "bg" | "background", source, mode, ..]
            if crate::Wallpaper::from_background(source, mode).is_none() =>
        {
            Err(ParseCommandError::Unknown(full.to_string()))
        }
        [target, "bg" | "background", path, mode, ..] => Ok(WmCommand::OutputBackground {
            target: (*target).to_string(),
            path: (*path).to_string(),
            mode: (*mode).to_string(),
        }),
        [target, rest @ ..] if !rest.is_empty() => {
            let mut directives = Vec::new();
            for group in crate::output::split_output_directives(rest) {
                match crate::output::parse_output_directive(&group) {
                    Some(directive) => directives.push(directive),
                    // The rest counts, and the reply has a warning ([`crate::without_effect`]).
                    None if crate::output::is_unsupported_output_setting(group[0]) => {}
                    None => {
                        return Err(ParseCommandError::Invalid(format!(
                            "output {target}: cannot read `{}`",
                            group.join(" ")
                        )));
                    }
                }
            }
            Ok(WmCommand::OutputConfig {
                target: (*target).to_string(),
                directives,
            })
        }
        _ => Err(ParseCommandError::Unknown(full.to_string())),
    }
}

fn parse_workspace_transform(args: &[String]) -> Result<WmCommand, ParseCommandError> {
    if args.len() < 3 {
        return Err(ParseCommandError::MissingArg("workspace_transform"));
    }
    if args.len() != 3 && args.len() != 5 {
        return Err(ParseCommandError::Invalid(
            "workspace_transform <name|current> <scale> <alpha> [<dx> <dy>]".to_string(),
        ));
    }
    let target = if args[0] == "current" {
        WorkspaceTransformTarget::Current
    } else {
        WorkspaceTransformTarget::Name(args[0].clone())
    };
    let scale: f32 = args[1]
        .parse()
        .ok()
        .filter(|v: &f32| v.is_finite() && *v > 0.0 && *v <= 4.0)
        .ok_or_else(|| {
            ParseCommandError::Invalid(format!("workspace_transform: bad scale '{}'", args[1]))
        })?;
    let alpha: f32 = args[2]
        .parse()
        .ok()
        .filter(|v: &f32| v.is_finite() && (0.0..=1.0).contains(v))
        .ok_or_else(|| {
            ParseCommandError::Invalid(format!("workspace_transform: bad alpha '{}'", args[2]))
        })?;
    let (dx, dy) = if args.len() == 5 {
        let dx: f32 = args[3]
            .parse()
            .ok()
            .filter(|v: &f32| v.is_finite() && (-100_000.0..=100_000.0).contains(v))
            .ok_or_else(|| {
                ParseCommandError::Invalid(format!("workspace_transform: bad dx '{}'", args[3]))
            })?;
        let dy: f32 = args[4]
            .parse()
            .ok()
            .filter(|v: &f32| v.is_finite() && (-100_000.0..=100_000.0).contains(v))
            .ok_or_else(|| {
                ParseCommandError::Invalid(format!("workspace_transform: bad dy '{}'", args[4]))
            })?;
        (dx, dy)
    } else {
        (0.0, 0.0)
    };
    Ok(WmCommand::WorkspaceTransform {
        target,
        scale,
        alpha,
        dx,
        dy,
    })
}

/// `poise_layout master_count +1|-1|<n>`, `master_ratio +5|-5|<percent>`,
/// `column_width cycle|+10|-10|<n>ppt|<n>px`, `scroll <px>|end|center`, `center`,
/// `consume left|right`, `expel`.
fn parse_engine_command(words: &[&str]) -> Option<EngineCommand> {
    let adjust = |word: &str| -> Option<Adjust> {
        let value: f32 = word.trim_end_matches("ppt").parse().ok()?;
        value.is_finite().then_some(())?;
        Some(if word.starts_with(['+', '-']) {
            Adjust::By(value)
        } else {
            Adjust::Set(value)
        })
    };
    match (words.first()?.to_ascii_lowercase().as_str(), &words[1..]) {
        ("master_count", [n]) => adjust(n).map(EngineCommand::MasterCount),
        ("master_ratio", [n]) => adjust(n).map(EngineCommand::MasterRatio),
        ("column_width", [w]) => {
            let w = w.to_ascii_lowercase();
            let change = if w == "cycle" {
                WidthChange::Cycle
            } else if let Some(px) = w.strip_suffix("px") {
                WidthChange::Set(ColumnWidth::Fixed(
                    px.parse().ok().filter(|v: &f32| *v > 0.0)?,
                ))
            } else {
                match adjust(&w)? {
                    Adjust::By(ppt) => WidthChange::Grow(ppt),
                    Adjust::Set(ppt) if ppt > 0.0 && ppt <= 100.0 => {
                        WidthChange::Set(ColumnWidth::Proportion(ppt / 100.0))
                    }
                    Adjust::Set(_) => return None,
                }
            };
            Some(EngineCommand::ColumnWidth(change))
        }
        ("scroll", [w, v]) if matches!(w.to_ascii_lowercase().as_str(), "end" | "fling") => v
            .trim_end_matches("px/s")
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite())
            .map(|v| EngineCommand::Scroll(ScrollCommand::Fling(v))),
        ("scroll", [w]) => match w.to_ascii_lowercase().as_str() {
            "end" | "release" => Some(EngineCommand::Scroll(ScrollCommand::End)),
            "center" => Some(EngineCommand::Scroll(ScrollCommand::Center)),
            px => px
                .trim_end_matches("px")
                .parse::<f32>()
                .ok()
                .filter(|v| v.is_finite())
                .map(|v| EngineCommand::Scroll(ScrollCommand::By(v))),
        },
        ("center", []) => Some(EngineCommand::Scroll(ScrollCommand::Center)),
        ("consume", [dir]) => Direction::parse(dir).map(EngineCommand::Consume),
        ("expel", []) => Some(EngineCommand::Expel),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_seat_cursor_commands() {
        assert_eq!(
            parse_sway_commands("seat seat0 cursor move 10 -5; seat - cursor set 100 200.5")
                .expect("valid commands"),
            vec![
                WmCommand::SeatCursor(CursorWarp::Relative { dx: 10.0, dy: -5.0 }),
                WmCommand::SeatCursor(CursorWarp::Absolute { x: 100.0, y: 200.5 }),
            ]
        );
        assert!(parse_sway_commands("seat seat0 cursor move nan 1").is_err());
    }

    #[test]
    fn parses_sway_commands() {
        let cmds = parse_sway_commands(
            "split v; focus left; move container to workspace 2; floating toggle",
        )
        .expect("valid commands");
        assert_eq!(
            cmds,
            vec![
                WmCommand::Split(SplitOrientation::Vertical),
                WmCommand::FocusDirection(Direction::Left),
                WmCommand::MoveToWorkspace("2".to_string()),
                WmCommand::ToggleFloating,
            ]
        );
    }

    #[test]
    fn parses_quoted_layer_effects_sequences() {
        let cmd = r#"layer_effects "posture-bar" "liquid_glass_refraction 1.45; liquid_glass_frost 0.35"; layer_effects "posture" "liquid_glass enable; liquid_glass_surface droplet""#;
        let cmds = parse_sway_commands(cmd).expect("valid layer_effects");
        assert_eq!(
            cmds,
            vec![
                WmCommand::LayerEffects {
                    namespace: "posture-bar".to_string(),
                    directives: "liquid_glass_refraction 1.45; liquid_glass_frost 0.35".to_string(),
                },
                WmCommand::LayerEffects {
                    namespace: "posture".to_string(),
                    directives: "liquid_glass enable; liquid_glass_surface droplet".to_string(),
                },
            ]
        );
    }

    #[test]
    fn parses_daily_driver_commands() {
        let cmds = parse_sway_commands(
            r#"workspace number 17:w3; resize grow width 10px; [con_id=42] focus; mode default; nop posture toggle; output * power off"#,
        )
        .expect("daily commands");
        assert_eq!(cmds.len(), 6);
        assert_eq!(parse_workspace_num("17:w3"), Some(17));
        assert_eq!(parse_workspace_num("scratch"), None);
    }

    #[test]
    fn parses_exit() {
        assert_eq!(parse_sway_commands("exit"), Ok(vec![WmCommand::Exit]));
        let mut wm = crate::WmState::new();
        assert_eq!(
            wm.apply(WmCommand::Exit),
            vec![crate::WmEvent::ExitRequested]
        );
    }

    #[test]
    fn parses_poise_undo_and_redo() {
        let cmds = parse_sway_commands("poise_undo; poise_redo").expect("undo/redo commands");
        assert_eq!(cmds, vec![WmCommand::Undo, WmCommand::Redo]);
    }

    #[test]
    fn parses_workspace_transform_commands() {
        let cmds = parse_sway_commands(
            r#"workspace_transform "2" 0.8 0 1061 0; workspace_transform "1" 0.8 0.85 -1061 0; workspace_transform current 1 1"#,
        )
        .expect("workspace_transform must parse");
        assert_eq!(
            cmds,
            vec![
                WmCommand::WorkspaceTransform {
                    target: WorkspaceTransformTarget::Name("2".to_string()),
                    scale: 0.8,
                    alpha: 0.0,
                    dx: 1061.0,
                    dy: 0.0,
                },
                WmCommand::WorkspaceTransform {
                    target: WorkspaceTransformTarget::Name("1".to_string()),
                    scale: 0.8,
                    alpha: 0.85,
                    dx: -1061.0,
                    dy: 0.0,
                },
                WmCommand::WorkspaceTransform {
                    target: WorkspaceTransformTarget::Current,
                    scale: 1.0,
                    alpha: 1.0,
                    dx: 0.0,
                    dy: 0.0,
                },
            ]
        );
        // Validation errors match SwayFX's bounds and arity checks.
        assert!(parse_sway_commands("workspace_transform 1 0 1").is_err());
        assert!(parse_sway_commands("workspace_transform 1 4.5 1").is_err());
        assert!(parse_sway_commands("workspace_transform 1 0.8 -0.1").is_err());
        assert!(parse_sway_commands("workspace_transform 1 0.8 1.1").is_err());
        assert!(parse_sway_commands("workspace_transform 1 0.8 1 100").is_err());
        assert!(parse_sway_commands("workspace_transform 1 0.8 1 200000 0").is_err());
    }
}
