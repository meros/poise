use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::id::{NodeId, OutputId, WindowId};
use crate::layout::LayoutEngineKind;
use crate::solver::SolvedLayout;
use crate::tree::{AgentAnnotation, LayoutMode};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SplitOrientation {
    Horizontal,
    Vertical,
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

/// Optional Sway command target criteria prefix (`[con_id=100002]`, `[app_id="foot"]`, `[title="..."]`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowCriteria {
    pub con_id: Option<u64>,
    pub app_id: Option<String>,
    pub title: Option<String>,
    /// X11 `WM_CLASS` class (`[class="Steam"]`).
    #[serde(default)]
    pub class: Option<String>,
    /// `[shell="xwayland"]` / `[shell="xdg_shell"]`.
    #[serde(default)]
    pub shell: Option<crate::tree::WindowShell>,
}

/// Atomic commands accepted by `WmState`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum WmCommand {
    FocusDirection(Direction),
    FocusParent,
    FocusChild,
    FocusWindow(WindowId),
    /// Activate a specific child tab/slot inside a `Tabbed`/`Stacked` branch container and focus it.
    ActivateTab {
        container: NodeId,
        child: NodeId,
    },
    /// Cycle the active child of a `Tabbed`/`Stacked` container by `delta` (wraps around).
    CycleTab {
        container: NodeId,
        delta: i32,
    },
    /// Focus the next/previous sibling of the focused node in its parent container (wraps around).
    FocusSibling {
        delta: i32,
    },
    /// Request close on a specific managed window (e.g. middle-click on a leaf tab).
    CloseWindow(WindowId),
    /// Focus/target a container matching criteria, then execute the inner command.
    WithCriteria {
        criteria: WindowCriteria,
        inner: Box<WmCommand>,
    },
    Split(SplitOrientation),
    SetLayout(LayoutMode),
    ToggleSplitLayout,
    SetWorkspaceEngine(LayoutEngineKind),
    MoveDirection(Direction),
    ToggleFloating,
    SetFloating(bool),
    ToggleFullscreen,
    ToggleSticky,
    SetSticky(bool),
    SetBorderNone(bool),
    SetTitleFormat(String),
    FocusWorkspace(String),
    FocusWorkspaceNumber(String),
    MoveToWorkspace(String),
    MoveToWorkspaceNumber(String),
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
    MarkFocused(String),
    FocusMark(String),
    ResizeFocused {
        dw: f32,
        dh: f32,
    },
    SetGaps {
        inner: Option<f32>,
        outer: Option<f32>,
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
    /// `output <target> enable|disable|toggle|mode|pos|scale|transform|adaptive_sync ...`
    OutputConfig {
        target: String,
        directives: Vec<crate::output::OutputDirective>,
    },
    SetBindingMode(String),
    Exec(String),
    ToggleOverview,
    /// Toggle the native Liquid Glass Agent Command Deck HUD (`poise_agent_hud`).
    ToggleAgentHud,
    /// Toggle the non-destructive Interactive Timeline Scrubbing Mode (`poise_timeline_scrub`).
    ToggleTimelineScrub,
    /// Toggle the native Liquid Glass Command Palette Mode (`poise_command_palette`).
    ToggleCommandPalette,
    ReloadConfig,
    /// `exit`: end the session (what `swaymsg exit` and logout menus send).
    Exit,
    /// SwayFX / swaypplet per-namespace glass and blur material update:
    /// `layer_effects "<namespace>" "<semicolon-separated directives>"`.
    LayerEffects {
        namespace: String,
        directives: String,
    },
    /// `nop <payload>` (used by swaypplet keybind hooks such as `nop swaypplet toggle`).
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
    /// Create (or resize) a sandboxed offscreen Agent Workspace decoupled from physical outputs.
    CreateAgentWorkspace {
        name: String,
        owner: String,
        width: f32,
        height: f32,
    },
    /// Destroy a sandboxed offscreen Agent Workspace without disturbing the user's active workspace.
    DestroyAgentWorkspace {
        name: String,
    },
    /// Assign a specific managed window to a target workspace (user or agent) without switching
    /// the user's active workspace or stealing human focus.
    AssignWindowToWorkspace {
        window: WindowId,
        workspace: String,
    },
    /// Materialize a constraint-solved spatial layout tree onto `workspace` without stealing
    /// human focus when targeting an inactive or offscreen Agent Workspace.
    ApplySolvedLayout {
        workspace: String,
        layout: SolvedLayout,
    },
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ParseCommandError {
    #[error("empty command")]
    Empty,
    #[error("unknown or unsupported command: `{0}`")]
    Unknown(String),
    #[error("missing argument for `{0}`")]
    MissingArg(&'static str),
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

/// Parse Sway/i3-compatible command strings (semicolon-separated, respecting double/single quotes
/// so `layer_effects "swaypplet" "liquid_glass_refraction 1.4; liquid_glass_frost 0.3"` stays intact).
pub fn parse_sway_commands(input: &str) -> Result<Vec<WmCommand>, ParseCommandError> {
    let mut cmds = Vec::new();
    for segment in split_unquoted(input, ';') {
        let trimmed = segment.trim();
        if trimmed.is_empty() {
            continue;
        }
        cmds.push(parse_single_command(trimmed)?);
    }
    if cmds.is_empty() {
        return Err(ParseCommandError::Empty);
    }
    Ok(cmds)
}

fn split_unquoted(input: &str, delim: char) -> Vec<&str> {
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

fn parse_criteria_prefix(cmd: &str) -> Option<(WindowCriteria, &str)> {
    let trimmed = cmd.trim_start();
    if !trimmed.starts_with('[') {
        return None;
    }
    let mut quote: Option<char> = None;
    let mut close_idx = None;
    for (i, ch) in trimmed.char_indices() {
        match ch {
            '"' | '\'' => match quote {
                Some(q) if q == ch => quote = None,
                None => quote = Some(ch),
                _ => {}
            },
            ']' if quote.is_none() => {
                close_idx = Some(i);
                break;
            }
            _ => {}
        }
    }
    let end = close_idx?;
    let body = &trimmed[1..end];
    let rest = trimmed[end + 1..].trim();
    let mut criteria = WindowCriteria::default();
    for tok in split_shell_tokens(body) {
        if let Some((k, v)) = tok.split_once('=') {
            let v = v.trim_matches('"').trim_matches('\'');
            match k {
                "con_id" => criteria.con_id = v.parse::<u64>().ok(),
                "app_id" => criteria.app_id = Some(v.to_string()),
                "title" => criteria.title = Some(v.to_string()),
                "class" => criteria.class = Some(v.to_string()),
                "shell" => criteria.shell = crate::tree::WindowShell::parse(v),
                _ => {}
            }
        }
    }
    Some((criteria, rest))
}

fn parse_single_command(cmd: &str) -> Result<WmCommand, ParseCommandError> {
    if let Some((criteria, rest)) = parse_criteria_prefix(cmd) {
        if rest.is_empty() {
            return Err(ParseCommandError::MissingArg("criteria command"));
        }
        let inner = parse_single_command(rest)?;
        return Ok(WmCommand::WithCriteria {
            criteria,
            inner: Box::new(inner),
        });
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
            let name = rest.first().ok_or(ParseCommandError::MissingArg("mode"))?;
            Ok(WmCommand::SetBindingMode((*name).to_string()))
        }
        "split" => match rest.first().copied() {
            Some("h" | "horizontal" | "splith") => {
                Ok(WmCommand::Split(SplitOrientation::Horizontal))
            }
            Some("v" | "vertical" | "splitv") => Ok(WmCommand::Split(SplitOrientation::Vertical)),
            Some("t" | "toggle") => Ok(WmCommand::ToggleSplitLayout),
            _ => Err(ParseCommandError::MissingArg("split")),
        },
        "splith" => Ok(WmCommand::Split(SplitOrientation::Horizontal)),
        "splitv" => Ok(WmCommand::Split(SplitOrientation::Vertical)),
        "focus" => match rest.as_slice() {
            [] => Ok(WmCommand::Nop(None)),
            ["left"] => Ok(WmCommand::FocusDirection(Direction::Left)),
            ["right"] => Ok(WmCommand::FocusDirection(Direction::Right)),
            ["up"] => Ok(WmCommand::FocusDirection(Direction::Up)),
            ["down"] => Ok(WmCommand::FocusDirection(Direction::Down)),
            ["parent"] => Ok(WmCommand::FocusParent),
            ["child"] => Ok(WmCommand::FocusChild),
            ["next"] | ["next", "sibling"] => Ok(WmCommand::FocusSibling { delta: 1 }),
            ["prev"] | ["prev", "sibling"] => Ok(WmCommand::FocusSibling { delta: -1 }),
            ["output", name, ..] => Ok(WmCommand::FocusOutputName((*name).to_string())),
            _ => Err(ParseCommandError::Unknown(cmd.to_string())),
        },
        "layout" => match rest.as_slice() {
            ["splith"] => Ok(WmCommand::SetLayout(LayoutMode::SplitH)),
            ["splitv"] => Ok(WmCommand::SetLayout(LayoutMode::SplitV)),
            ["tabbed"] => Ok(WmCommand::SetLayout(LayoutMode::Tabbed)),
            ["stacking" | "stacked"] => Ok(WmCommand::SetLayout(LayoutMode::Stacked)),
            ["toggle", "split"] | ["toggle"] => Ok(WmCommand::ToggleSplitLayout),
            _ => Err(ParseCommandError::Unknown(cmd.to_string())),
        },
        "floating" => match rest.first().copied() {
            Some("enable") => Ok(WmCommand::SetFloating(true)),
            Some("disable") => Ok(WmCommand::SetFloating(false)),
            Some("toggle") | None => Ok(WmCommand::ToggleFloating),
            _ => Err(ParseCommandError::Unknown(cmd.to_string())),
        },
        "sticky" => match rest.first().copied() {
            Some("enable") => Ok(WmCommand::SetSticky(true)),
            Some("disable") => Ok(WmCommand::SetSticky(false)),
            Some("toggle") | None => Ok(WmCommand::ToggleSticky),
            _ => Err(ParseCommandError::Unknown(cmd.to_string())),
        },
        "border" => match rest.first().copied() {
            Some("none") => Ok(WmCommand::SetBorderNone(true)),
            Some("pixel" | "normal" | "csd" | "toggle") => Ok(WmCommand::SetBorderNone(false)),
            _ => Err(ParseCommandError::Unknown(cmd.to_string())),
        },
        "title_format" => {
            let fmt = rest.join(" ");
            Ok(WmCommand::SetTitleFormat(fmt))
        }
        "fullscreen" => Ok(WmCommand::ToggleFullscreen),
        "workspace" => {
            let args = match rest.as_slice() {
                ["--no-auto-back-and-forth", args @ ..] => args,
                args => args,
            };
            match args {
                [] => Err(ParseCommandError::MissingArg("workspace")),
                ["number"] => Err(ParseCommandError::MissingArg("workspace number")),
                ["number", name @ ..] => Ok(WmCommand::FocusWorkspaceNumber(name.join(" "))),
                // `workspace <name> output <outputs...>` is configuration, not a switch.
                [_, "output", _, ..] => Ok(WmCommand::Nop(None)),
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
        "resize" => parse_resize_command(&rest, cmd),
        "gaps" => parse_gaps_command(&rest, cmd),
        "output" => parse_output_command(&rest, cmd),
        "scratchpad" => match rest.first().copied() {
            Some("show") | None => Ok(WmCommand::ToggleScratchpad),
            _ => Err(ParseCommandError::Unknown(cmd.to_string())),
        },
        "mark" => {
            let Some(mark) = rest.first() else {
                return Err(ParseCommandError::MissingArg("mark"));
            };
            Ok(WmCommand::MarkFocused((*mark).to_string()))
        }
        "layer_effects" => {
            if tokens.len() < 3 {
                return Err(ParseCommandError::MissingArg("layer_effects"));
            }
            let namespace = tokens[1].clone();
            let directives = tokens[2..].join(" ");
            Ok(WmCommand::LayerEffects {
                namespace,
                directives,
            })
        }
        "poise_overview" | "overview" => Ok(WmCommand::ToggleOverview),
        "poise_agent_hud" | "agent_hud" => Ok(WmCommand::ToggleAgentHud),
        "poise_timeline_scrub" | "timeline_scrub" => Ok(WmCommand::ToggleTimelineScrub),
        "poise_command_palette" | "command_palette" => Ok(WmCommand::ToggleCommandPalette),
        "poise_undo" => Ok(WmCommand::Undo),
        "poise_redo" => Ok(WmCommand::Redo),
        "poise_engine" => match rest.first().copied() {
            Some("manual" | "manual-tree") => {
                Ok(WmCommand::SetWorkspaceEngine(LayoutEngineKind::ManualTree))
            }
            Some("master-stack" | "master") => {
                Ok(WmCommand::SetWorkspaceEngine(LayoutEngineKind::MasterStack))
            }
            _ => Err(ParseCommandError::Unknown(cmd.to_string())),
        },
        // Accept harmless sway styling/config commands passed over IPC cleanly.
        "corner_radius"
        | "shadows"
        | "shadow_blur_radius"
        | "shadow_color"
        | "blur"
        | "blur_passes"
        | "blur_radius"
        | "animation_duration_ms"
        | "default_border"
        | "default_floating_border"
        | "client.focused"
        | "client.focused_inactive"
        | "client.unfocused"
        | "client.urgent"
        | "client.placeholder"
        | "client.background"
        | "input" => Ok(WmCommand::Nop(None)),
        "seat" => Ok(parse_seat_cursor(&rest).map_or(WmCommand::Nop(None), WmCommand::SeatCursor)),
        _ => Err(ParseCommandError::Unknown(cmd.to_string())),
    }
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

fn parse_move_command(rest: &[&str], full: &str) -> Result<WmCommand, ParseCommandError> {
    match rest {
        ["left"] => Ok(WmCommand::MoveDirection(Direction::Left)),
        ["right"] => Ok(WmCommand::MoveDirection(Direction::Right)),
        ["up"] => Ok(WmCommand::MoveDirection(Direction::Up)),
        ["down"] => Ok(WmCommand::MoveDirection(Direction::Down)),
        ["scratchpad"] => Ok(WmCommand::MoveToScratchpad),
        ["workspace", "to", "output", target, ..] | ["workspace", "output", target, ..] => {
            Ok(WmCommand::MoveWorkspaceToOutput((*target).to_string()))
        }
        ["container", "to", "workspace", "number", name, ..]
        | ["to", "workspace", "number", name, ..]
        | ["workspace", "number", name, ..] => {
            Ok(WmCommand::MoveToWorkspaceNumber((*name).to_string()))
        }
        ["container", "to", "workspace", name, ..]
        | ["to", "workspace", name, ..]
        | ["workspace", name, ..] => Ok(WmCommand::MoveToWorkspace((*name).to_string())),
        _ => Err(ParseCommandError::Unknown(full.to_string())),
    }
}

fn parse_resize_command(rest: &[&str], full: &str) -> Result<WmCommand, ParseCommandError> {
    if rest.len() < 2 {
        return Err(ParseCommandError::Unknown(full.to_string()));
    }
    let sign = match rest[0] {
        "grow" => 1.0_f32,
        "shrink" => -1.0_f32,
        _ => return Err(ParseCommandError::Unknown(full.to_string())),
    };
    let amount = rest
        .get(2)
        .and_then(|raw| {
            raw.trim_end_matches("px")
                .trim_end_matches("ppt")
                .parse::<f32>()
                .ok()
        })
        .unwrap_or(20.0);
    match rest[1] {
        "width" => Ok(WmCommand::ResizeFocused {
            dw: sign * amount,
            dh: 0.0,
        }),
        "height" => Ok(WmCommand::ResizeFocused {
            dw: 0.0,
            dh: sign * amount,
        }),
        _ => Err(ParseCommandError::Unknown(full.to_string())),
    }
}

fn parse_gaps_command(rest: &[&str], full: &str) -> Result<WmCommand, ParseCommandError> {
    match rest {
        ["inner", "all", "set", val] | ["inner", "current", "set", val] | ["inner", val] => {
            let n = val
                .parse::<f32>()
                .map_err(|_| ParseCommandError::Unknown(full.to_string()))?;
            Ok(WmCommand::SetGaps {
                inner: Some(n),
                outer: None,
            })
        }
        ["outer", "all", "set", val] | ["outer", "current", "set", val] | ["outer", val] => {
            let n = val
                .parse::<f32>()
                .map_err(|_| ParseCommandError::Unknown(full.to_string()))?;
            Ok(WmCommand::SetGaps {
                inner: None,
                outer: Some(n),
            })
        }
        _ => Err(ParseCommandError::Unknown(full.to_string())),
    }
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
        [target, rest @ ..] => {
            let directives = crate::output::parse_output_directives(rest);
            if directives.is_empty() {
                Err(ParseCommandError::Unknown(full.to_string()))
            } else {
                Ok(WmCommand::OutputConfig {
                    target: (*target).to_string(),
                    directives,
                })
            }
        }
        _ => Err(ParseCommandError::Unknown(full.to_string())),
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
        assert_eq!(
            parse_sway_commands("seat seat0 xcursor_theme Adwaita 24").expect("valid"),
            vec![WmCommand::Nop(None)]
        );
        assert_eq!(
            parse_sway_commands("seat seat0 cursor move nan 1").expect("valid"),
            vec![WmCommand::Nop(None)]
        );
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
        let cmd = r#"layer_effects "swaypplet-bar" "liquid_glass_refraction 1.45; liquid_glass_frost 0.35"; layer_effects "swaypplet" "liquid_glass enable; liquid_glass_surface droplet""#;
        let cmds = parse_sway_commands(cmd).expect("valid layer_effects");
        assert_eq!(
            cmds,
            vec![
                WmCommand::LayerEffects {
                    namespace: "swaypplet-bar".to_string(),
                    directives: "liquid_glass_refraction 1.45; liquid_glass_frost 0.35".to_string(),
                },
                WmCommand::LayerEffects {
                    namespace: "swaypplet".to_string(),
                    directives: "liquid_glass enable; liquid_glass_surface droplet".to_string(),
                },
            ]
        );
    }

    #[test]
    fn parses_daily_driver_commands() {
        let cmds = parse_sway_commands(
            r#"workspace number 17:w3; resize grow width 10px; [con_id=42] focus; mode default; nop swaypplet toggle; output * power off"#,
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
}
