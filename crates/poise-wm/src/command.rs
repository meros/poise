use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::id::{OutputId, WindowId};
use crate::layout::LayoutEngineKind;
use crate::tree::LayoutMode;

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

/// Atomic commands accepted by `WmState`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum WmCommand {
    FocusDirection(Direction),
    FocusWindow(WindowId),
    Split(SplitOrientation),
    SetLayout(LayoutMode),
    ToggleSplitLayout,
    SetWorkspaceEngine(LayoutEngineKind),
    MoveDirection(Direction),
    ToggleFloating,
    ToggleFullscreen,
    FocusWorkspace(String),
    MoveToWorkspace(String),
    MoveToScratchpad,
    ToggleScratchpad,
    KillFocused,
    MarkFocused(String),
    FocusMark(String),
    ResizeFocused {
        dw: f32,
        dh: f32,
    },
    FocusOutput(OutputId),
    Exec(String),
    ToggleOverview,
    ReloadConfig,
    /// SwayFX / swaypplet per-namespace glass and blur material update:
    /// `layer_effects "<namespace>" "<semicolon-separated directives>"`.
    LayerEffects {
        namespace: String,
        directives: String,
    },
    Nop,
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

/// Parse Sway/i3-compatible command strings (semicolon-separated, respecting double quotes
/// so `layer_effects "swaypplet" "liquid_glass_refraction 1.4; liquid_glass_frost 0.3"` stays intact).
pub fn parse_sway_commands(input: &str) -> Result<Vec<WmCommand>, ParseCommandError> {
    let mut cmds = Vec::new();
    for segment in split_unquoted_semicolons(input) {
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

fn split_unquoted_semicolons(input: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut in_quotes = false;
    let mut escaped = false;
    let mut start = 0;
    for (idx, ch) in input.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_quotes => escaped = true,
            '"' => in_quotes = !in_quotes,
            ';' if !in_quotes => {
                parts.push(&input[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    parts.push(&input[start..]);
    parts
}

fn split_shell_tokens(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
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
            '\\' if in_quotes => escaped = true,
            '"' => {
                in_quotes = !in_quotes;
                has_token = true;
            }
            c if c.is_whitespace() && !in_quotes => {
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

fn parse_single_command(cmd: &str) -> Result<WmCommand, ParseCommandError> {
    let mut parts = cmd.split_whitespace();
    let head = parts.next().ok_or(ParseCommandError::Empty)?;
    let rest: Vec<&str> = parts.collect();

    match head.to_ascii_lowercase().as_str() {
        "nop" => Ok(WmCommand::Nop),
        "kill" => Ok(WmCommand::KillFocused),
        "reload" => Ok(WmCommand::ReloadConfig),
        "exec" | "exec_always" => {
            let prefix_len = head.len();
            let raw_arg = cmd[prefix_len..].trim();
            if raw_arg.is_empty() {
                return Err(ParseCommandError::MissingArg("exec"));
            }
            Ok(WmCommand::Exec(raw_arg.to_string()))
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
        "focus" => match rest.first().copied() {
            Some("left") => Ok(WmCommand::FocusDirection(Direction::Left)),
            Some("right") => Ok(WmCommand::FocusDirection(Direction::Right)),
            Some("up") => Ok(WmCommand::FocusDirection(Direction::Up)),
            Some("down") => Ok(WmCommand::FocusDirection(Direction::Down)),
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
            Some("toggle" | "enable" | "disable") | None => Ok(WmCommand::ToggleFloating),
            _ => Err(ParseCommandError::Unknown(cmd.to_string())),
        },
        "fullscreen" => Ok(WmCommand::ToggleFullscreen),
        "workspace" => {
            let name = match rest.as_slice() {
                ["number", n, ..] => (*n).to_string(),
                [n, ..] => (*n).to_string(),
                [] => return Err(ParseCommandError::MissingArg("workspace")),
            };
            Ok(WmCommand::FocusWorkspace(name))
        }
        "move" => parse_move_command(&rest, cmd),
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
            let tokens = split_shell_tokens(cmd);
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
        "poise_engine" => match rest.first().copied() {
            Some("manual" | "manual-tree") => {
                Ok(WmCommand::SetWorkspaceEngine(LayoutEngineKind::ManualTree))
            }
            Some("master-stack" | "master") => {
                Ok(WmCommand::SetWorkspaceEngine(LayoutEngineKind::MasterStack))
            }
            _ => Err(ParseCommandError::Unknown(cmd.to_string())),
        },
        _ => Err(ParseCommandError::Unknown(cmd.to_string())),
    }
}

fn parse_move_command(rest: &[&str], full: &str) -> Result<WmCommand, ParseCommandError> {
    match rest {
        ["left"] => Ok(WmCommand::MoveDirection(Direction::Left)),
        ["right"] => Ok(WmCommand::MoveDirection(Direction::Right)),
        ["up"] => Ok(WmCommand::MoveDirection(Direction::Up)),
        ["down"] => Ok(WmCommand::MoveDirection(Direction::Down)),
        ["scratchpad"] => Ok(WmCommand::MoveToScratchpad),
        ["container", "to", "workspace", "number", name, ..]
        | ["container", "to", "workspace", name, ..]
        | ["to", "workspace", name, ..]
        | ["workspace", name, ..] => Ok(WmCommand::MoveToWorkspace((*name).to_string())),
        _ => Err(ParseCommandError::Unknown(full.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
