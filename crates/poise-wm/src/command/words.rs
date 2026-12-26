//! From the text of a command to words: lists, quotes and `[criteria]`, and answers that are the
//! same for many commands.

use poise_types::BadValue;

use super::{ParseCommandError, WmCommand};
use crate::criteria::WindowCriteria;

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

pub(super) fn strip_outer_quotes(s: &str) -> &str {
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

/// Keywords in sway do not care about case; arguments that are names do.
pub(super) fn lower<'a>(args: &[&'a str]) -> Vec<&'a str> {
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
pub(super) fn parse_toggle(args: &[&str], syntax: &str) -> Result<Option<bool>, ParseCommandError> {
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

pub(super) fn expected(syntax: &str) -> ParseCommandError {
    ParseCommandError::Invalid(format!("Expected '{syntax}'"))
}

pub(super) fn no_args(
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

pub(super) fn bad_value(name: &str, args: &[&str], expects: &str) -> ParseCommandError {
    ParseCommandError::Value(BadValue {
        name: name.to_string(),
        written: [&[name], args].concat().join(" "),
        expects: expects.to_string(),
    })
}
