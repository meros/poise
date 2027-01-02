//! Rules for windows as the config writes them: `for_window`, `assign` and `no_focus`.

use poise_types::Border;

use super::parse::parse_sway_commands;
use super::words::{parse_criteria_prefix, split_shell_tokens};
use super::{ParseCommandError, WmCommand};
use crate::criteria::WindowCriteria;
use crate::tree::{WindowRule, WindowShell};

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
            WmCommand::SetBorder { border, .. } => {
                rule.border_none = Some(*border == Border::None);
            }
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

/// Parse Sway `no_focus [criteria]`. As there, what comes after the criteria is not read.
pub fn parse_no_focus_rule(line: &str) -> Result<WindowCriteria, ParseCommandError> {
    let (name, rest) = line
        .trim()
        .split_once(char::is_whitespace)
        .unwrap_or((line.trim(), ""));
    if !name.eq_ignore_ascii_case("no_focus") {
        return Err(ParseCommandError::Unknown(line.trim().to_string()));
    }
    match parse_criteria_prefix(rest)? {
        Some((criteria, _)) => Ok(criteria),
        None => Err(ParseCommandError::Invalid(
            "Expected 'no_focus [criteria]'".to_string(),
        )),
    }
}
