//! From sway's words to a [`WmCommand`].

use poise_shell::input_settings::{InputChange, InputProblem};
use poise_types::setting::{border_width, number};
use poise_types::{
    BadValue, Border, HideCursor, InhibitIdle, LookKind, PartStyles, Privacy, Setting, TitleClass,
    TitleColors,
};

use super::elsewhere::{CONFIG_ONLY, config_only, is_word_of_sway_only};
use super::rules::parse_for_window_rule;
use super::words::{
    bad_value, expected, lower, no_args, parse_criteria_prefix, parse_toggle, split_shell_tokens,
    split_unquoted, strip_outer_quotes,
};
use super::{
    Amount, Beyond, CursorWarp, Direction, FocusLayer, LayoutChoice, LayoutToggle,
    OutputPowerAction, ParseCommandError, PositionTarget, ResizeEdge, SplitOrientation, SwapTarget,
    Unit, WindowRow, WmCommand,
};
use crate::gaps::{GapChange, parse_gap};
use crate::glass::LayerEffectsError;
use crate::layout::{
    ALL_LAYOUTS, Adjust, ColumnWidth, EngineCommand, LayoutEngineKind, ScrollCommand, WidthChange,
    ZoomChange,
};
use crate::tree::LayoutMode;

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

/// One command, by its first word. What takes more than a few lines to read has a function below.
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
        "exec" | "exec_always" => parse_exec(cmd[head.len()..].trim()),
        "mode" => {
            let mut words = rest.iter().filter(|w| **w != "--pango_markup");
            let name = words.next().ok_or(ParseCommandError::MissingArg("mode"))?;
            Ok(WmCommand::SetBindingMode((*name).to_string()))
        }
        "split" => parse_split(&rest),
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
        "border" => parse_border(&rest, cmd),
        "title_format" => {
            if rest.is_empty() {
                return Err(expected("title_format <format>"));
            }
            let format = crate::title_format::without_markup(&rest.join(" "));
            Ok(WmCommand::SetTitleFormat(format))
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
        "inhibit_idle" => match rest.as_slice() {
            ["none"] => Some(None),
            [word] => InhibitIdle::parse(word).map(Some),
            _ => None,
        }
        .map(WmCommand::SetInhibitIdle)
        .ok_or_else(|| expected("inhibit_idle focus|fullscreen|open|none|visible")),
        "poise_private_layer" => parse_private_layer(&rest)
            .map(|(namespace, private)| WmCommand::SetPrivateLayer { namespace, private })
            .ok_or_else(|| expected("poise_private_layer <namespace> on|off|auto")),
        "floating_snap" if rest == ["toggle"] => Ok(WmCommand::ToggleFloatingSnap),
        "hide_lone_tab" if rest == ["toggle"] => Ok(WmCommand::ToggleHideLoneTab),
        "poise_reduced_motion" if rest == ["reset"] => Ok(WmCommand::ResetReducedMotion),
        "poise_look" => match rest.as_slice() {
            [name] => LookKind::parse(name).map(WmCommand::SetLook),
            _ => None,
        }
        .ok_or_else(|| expected("poise_look edge|retro")),
        directive @ ("client.focused"
        | "client.focused_inactive"
        | "client.unfocused"
        | "client.urgent") => parse_title_colors(directive, &rest, cmd),
        "fullscreen" => parse_fullscreen(&rest),
        "poise_maximize" => match rest.as_slice() {
            [] | ["toggle"] => Ok(WmCommand::SetMaximised(None)),
            ["enable"] => Ok(WmCommand::SetMaximised(Some(true))),
            ["disable"] => Ok(WmCommand::SetMaximised(Some(false))),
            _ => Err(expected("poise_maximize [enable|disable|toggle]")),
        },
        "workspace" => parse_workspace(&rest),
        "rename" => parse_rename(&rest, cmd),
        "move" => parse_move_command(&rest, cmd),
        "resize" => parse_resize_command(&rest),
        "gaps" => parse_gaps_command(&rest),
        "output" => parse_output_command(&rest, cmd),
        "scratchpad" => match rest.first().copied() {
            Some("show") if rest.len() == 1 => Ok(WmCommand::ToggleScratchpad),
            _ => Err(expected("scratchpad show")),
        },
        "mark" => parse_mark(&rest),
        "unmark" => Ok(WmCommand::Unmark(
            (!rest.is_empty()).then(|| rest.join(" ")),
        )),
        "swap" => parse_swap_command(&rest),
        "layer_effects" => parse_layer_effects(&rest),
        "poise_style" => parse_part_style(&rest),
        "poise_overview" | "overview" => match rest.as_slice() {
            [] | ["toggle"] => Ok(WmCommand::ToggleOverview),
            ["open"] => Ok(WmCommand::ShowOverview(true)),
            ["close"] => Ok(WmCommand::ShowOverview(false)),
            _ => Err(ParseCommandError::Invalid(
                "Expected 'poise_overview [toggle|open|close]'".to_string(),
            )),
        },
        "poise_workspace_switcher" => match rest.as_slice() {
            ["next"] => Ok(WmCommand::StepSwitcher { back: false }),
            ["prev"] => Ok(WmCommand::StepSwitcher { back: true }),
            _ => Err(ParseCommandError::Invalid(
                "Expected 'poise_workspace_switcher next|prev'".to_string(),
            )),
        },
        "poise_window_switcher" => parse_window_switcher(&rest),
        "poise_workspace_title" => parse_workspace_title(&rest),
        "poise_pin" => crate::pins::parse_pin(&rest)
            .map(WmCommand::Pin)
            .ok_or_else(|| {
                expected(
                    "poise_pin [on|off|toggle [<workspace>]] | region <x> <y> <w> <h> (0 to 1) \
                     | remove|go|follow <key> | tuck [on|off|toggle]",
                )
            }),
        "poise_put_away_marks" => crate::put_away::parse(&rest).ok_or_else(|| {
            expected(
                "poise_put_away_marks <output> [<x> <y> <w> <h> [<con_id> <x> <y> <w> <h>]...]",
            )
        }),
        name @ ("poise_command_palette"
        | "command_palette"
        | "poise_agent_hud"
        | "agent_hud"
        | "poise_timeline_scrub"
        | "timeline_scrub") => Err(ParseCommandError::Removed(name.to_string())),
        name @ ("poise_approve" | "poise_reject") => {
            Err(ParseCommandError::KeyOnly(name.to_string()))
        }
        "poise_window_menu" => match rest.as_slice() {
            [] => Ok(WmCommand::WindowMenu),
            _ => Err(expected("poise_window_menu")),
        },
        "poise_undo" => Ok(WmCommand::Undo),
        "poise_redo" => Ok(WmCommand::Redo),
        "poise_engine" => parse_workspace_engine(&rest, cmd),
        "poise_window_zoom" => parse_window_zoom(&rest, cmd),
        "poise_window_scale" => parse_window_scale(&rest, cmd),
        "poise_layout" => parse_engine_command(&rest)
            .map(WmCommand::Layout)
            .ok_or_else(|| ParseCommandError::Unknown(cmd.to_string())),
        name if Setting::NAMES.contains(&name) => match Setting::parse(name, &rest) {
            Some(setting) => Ok(WmCommand::Set(Box::new(setting?))),
            None => Err(ParseCommandError::Unknown(cmd.to_string())),
        },
        "poise_forget_shortcuts" => match rest.as_slice() {
            ["all"] => Ok(WmCommand::ForgetShortcuts(None)),
            [app] => Ok(WmCommand::ForgetShortcuts(Some((*app).to_owned()))),
            _ => Err(expected("poise_forget_shortcuts <app>|all")),
        },
        "poise_config_error" => match rest.as_slice() {
            ["close"] => Ok(WmCommand::CloseConfigError),
            ["on" | "off"] => Err(ParseCommandError::Unsupported(config_only(head))),
            _ => Err(expected("poise_config_error close")),
        },
        // They do nothing in sway either; there for i3 configs.
        "client.placeholder" | "client.background" => Ok(WmCommand::Nop(None)),
        "input" => parse_input(&rest),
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

fn parse_exec(command: &str) -> Result<WmCommand, ParseCommandError> {
    let command = command
        .strip_prefix("--no-startup-id")
        .map_or(command, str::trim);
    let unquoted = strip_outer_quotes(command);
    if unquoted.is_empty() {
        return Err(ParseCommandError::MissingArg("exec"));
    }
    Ok(WmCommand::Exec(unquoted.to_string()))
}

fn parse_split(rest: &[&str]) -> Result<WmCommand, ParseCommandError> {
    match lower(rest).as_slice() {
        ["h" | "horizontal"] => Ok(WmCommand::Split(SplitOrientation::Horizontal)),
        ["v" | "vertical"] => Ok(WmCommand::Split(SplitOrientation::Vertical)),
        ["t" | "toggle"] => Ok(WmCommand::SplitToggle),
        ["n" | "none"] => Ok(WmCommand::SplitNone),
        _ => Err(expected("split horizontal|vertical|toggle|none")),
    }
}

fn parse_border(rest: &[&str], full: &str) -> Result<WmCommand, ParseCommandError> {
    let word = rest.first().copied().unwrap_or_default();
    if word == "toggle" {
        return Ok(WmCommand::ToggleBorder);
    }
    let border = Border::parse(word).ok_or_else(|| ParseCommandError::Unknown(full.to_string()))?;
    let width = if border != Border::None && rest.len() > 1 {
        let width = border_width(rest);
        Some(width.ok_or_else(|| bad_value("border", rest, "must be 0 to 20"))?)
    } else {
        None
    };
    Ok(WmCommand::SetBorder { border, width })
}

fn parse_title_colors(
    directive: &str,
    rest: &[&str],
    full: &str,
) -> Result<WmCommand, ParseCommandError> {
    TitleClass::from_directive(directive)
        .ok_or_else(|| ParseCommandError::Unknown(full.to_string()))
        .and_then(|class| {
            TitleColors::parse(class, rest)
                .map(|colors| WmCommand::SetTitleColors { class, colors })
                .map_err(|message| ParseCommandError::Invalid(format!("{directive}: {message}")))
        })
}

fn parse_fullscreen(rest: &[&str]) -> Result<WmCommand, ParseCommandError> {
    const SYNTAX: &str = "fullscreen [enable|disable|toggle] [global]";
    let args = lower(rest);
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

fn parse_workspace(rest: &[&str]) -> Result<WmCommand, ParseCommandError> {
    let (no_back_and_forth, args) = match rest {
        ["--no-auto-back-and-forth", args @ ..] => (true, args),
        args => (false, args),
    };
    match args {
        [] => Err(ParseCommandError::MissingArg("workspace")),
        ["number"] => Err(ParseCommandError::MissingArg("workspace number")),
        ["number", name @ ..] if no_back_and_forth => Ok(WmCommand::FocusWorkspaceNoBackAndForth {
            name: name.join(" "),
            by_number: true,
        }),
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

fn parse_rename(rest: &[&str], full: &str) -> Result<WmCommand, ParseCommandError> {
    let ["workspace", args @ ..] = rest else {
        return Err(ParseCommandError::Unknown(full.to_string()));
    };
    let (old_is_number, args) = match args {
        ["number", tail @ ..] if tail.first() != Some(&"to") => (true, tail),
        _ => (false, args),
    };
    let to = args.iter().position(|a| *a == "to");
    let (old, new) = match to {
        Some(at) if at + 1 < args.len() => (&args[..at], &args[at + 1..]),
        _ => return Err(ParseCommandError::Unknown(full.to_string())),
    };
    Ok(WmCommand::RenameWorkspace {
        old: (!old.is_empty()).then(|| old.join(" ")),
        old_is_number,
        new: new.join(" "),
    })
}

fn parse_mark(rest: &[&str]) -> Result<WmCommand, ParseCommandError> {
    const SYNTAX: &str = "mark [--add|--replace] [--toggle] <identifier>";
    let (mut add, mut toggle) = (false, false);
    let mut args = rest;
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

fn parse_layer_effects(rest: &[&str]) -> Result<WmCommand, ParseCommandError> {
    if rest.len() < 2 {
        return Err(ParseCommandError::MissingArg("layer_effects"));
    }
    let namespace = rest[0].to_string();
    let directives = rest[1..].join(" ");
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

fn parse_part_style(rest: &[&str]) -> Result<WmCommand, ParseCommandError> {
    let (selector, items) = match rest {
        ["reset"] => return Ok(WmCommand::ResetPartStyles),
        [selector, items @ ..] if !items.is_empty() => (*selector, items.join(" ")),
        _ => {
            return Err(expected(
                "poise_style <part> <property> <value>; ... | reset",
            ));
        }
    };
    PartStyles::default()
        .apply(selector, &items)
        .map_err(|err| ParseCommandError::Invalid(format!("poise_style {selector}: {err}")))?;
    Ok(WmCommand::StylePart {
        selector: selector.to_string(),
        items,
    })
}

/// The words after the direction may come in any order.
fn parse_window_switcher(rest: &[&str]) -> Result<WmCommand, ParseCommandError> {
    let wrong = || {
        ParseCommandError::Invalid(
            "Expected 'poise_window_switcher next|prev [workspace] [stay]'".to_string(),
        )
    };
    let (direction, words) = rest.split_first().ok_or_else(wrong)?;
    let back = match *direction {
        "next" => false,
        "prev" => true,
        _ => return Err(wrong()),
    };
    let mut row = WindowRow::default();
    for word in words {
        match *word {
            "workspace" => row.workspace = true,
            "stay" => row.stay = true,
            _ => return Err(wrong()),
        }
    }
    Ok(WmCommand::StepWindowSwitcher { back, row })
}

fn parse_workspace_title(rest: &[&str]) -> Result<WmCommand, ParseCommandError> {
    match rest {
        [workspace, text @ ..] => {
            let text = text.join(" ");
            Ok(WmCommand::SetWorkspaceTitle {
                workspace: (*workspace).to_string(),
                title: (!text.trim().is_empty()).then(|| text.trim().to_string()),
            })
        }
        [] => Err(ParseCommandError::MissingArg("poise_workspace_title")),
    }
}

fn parse_workspace_engine(rest: &[&str], full: &str) -> Result<WmCommand, ParseCommandError> {
    if matches!(rest.first(), Some(&("floating" | "float"))) {
        return Ok(WmCommand::FloatWorkspace);
    }
    let named = |kind: &LayoutEngineKind| rest.first().is_some_and(|w| kind.words().contains(w));
    let kind = ALL_LAYOUTS.into_iter().find(named);
    kind.map(WmCommand::SetWorkspaceEngine)
        .ok_or_else(|| ParseCommandError::Unknown(full.to_string()))
}

fn parse_window_zoom(rest: &[&str], full: &str) -> Result<WmCommand, ParseCommandError> {
    let unknown = || ParseCommandError::Unknown(full.to_string());
    let [word] = rest else {
        return Err(unknown());
    };
    if *word == "reset" {
        return Ok(WmCommand::SetWindowZoom(None));
    }
    let number = word.trim_end_matches('%').parse::<f32>();
    let value = number.ok().filter(|v| v.is_finite()).ok_or_else(unknown)?;
    let change = if word.starts_with(['+', '-']) {
        Adjust::By(value)
    } else {
        Adjust::Set(value)
    };
    Ok(WmCommand::SetWindowZoom(Some(change)))
}

fn parse_window_scale(rest: &[&str], full: &str) -> Result<WmCommand, ParseCommandError> {
    match rest {
        ["reset"] => Ok(WmCommand::SetWindowScale(Adjust::Set(1.0))),
        [word] => {
            let value = word.parse::<f32>().ok().filter(|v| v.is_finite());
            match value {
                Some(d) if word.starts_with(['+', '-']) => {
                    Ok(WmCommand::SetWindowScale(Adjust::By(d)))
                }
                Some(v) if v > 0.0 => Ok(WmCommand::SetWindowScale(Adjust::Set(v))),
                _ => Err(ParseCommandError::Unknown(full.to_string())),
            }
        }
        _ => Err(ParseCommandError::Unknown(full.to_string())),
    }
}

fn parse_input(rest: &[&str]) -> Result<WmCommand, ParseCommandError> {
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
                beyond: Beyond::Output,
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

/// `poise_layout master_count +1|-1|<n>`, `master_ratio +5|-5|<percent>`,
/// `stack_zoom toggle|on|off|+10|-10|<percent>`, `promote`,
/// `column_width cycle|+10|-10|<n>ppt|<n>px`, `scroll <px>|end|center`, `center`,
/// `consume left|right`, `expel`, `toggle_split`, `swap_split`, `balance`,
/// `preselect left|right|up|down|off`.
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
        ("stack_zoom", [w]) => Some(EngineCommand::StackZoom(
            match w.to_ascii_lowercase().as_str() {
                "toggle" => ZoomChange::Toggle,
                "on" => ZoomChange::On,
                "off" => ZoomChange::Off,
                w => {
                    ZoomChange::To(adjust(w).filter(|a| !matches!(a, Adjust::Set(v) if *v <= 0.0))?)
                }
            },
        )),
        ("promote", []) => Some(EngineCommand::Promote),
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
        ("toggle_split", []) => Some(EngineCommand::ToggleSplit),
        ("swap_split", []) => Some(EngineCommand::SwapSplit),
        ("balance", []) => Some(EngineCommand::Balance),
        ("preselect", [w]) if w.eq_ignore_ascii_case("off") => Some(EngineCommand::Preselect(None)),
        ("preselect", [dir]) => Direction::parse(dir).map(|d| EngineCommand::Preselect(Some(d))),
        _ => None,
    }
}
