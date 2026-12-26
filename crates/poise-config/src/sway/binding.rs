//! What `bindsym`, `bindcode`, `bindgesture` and `bindswitch` bind: a key, a gesture or a switch,
//! and what it runs.

use poise_input::{Modifiers, parse_gesture_spec};
use poise_wm::{NoEffect, ParseCommandError, parse_sway_commands};
use xkbcommon::xkb;

use super::Refused;
use crate::bindings::{GestureBinding, InputAction, Keybinding, SwitchBinding};

pub(super) fn is_binding(line: &str) -> bool {
    let head = line.split_whitespace().next();
    head.is_some_and(|h| matches!(h, "bindsym" | "bindcode" | "bindswitch" | "bindgesture"))
}

pub(super) fn parse_bindsym(line: &str, mode: &str) -> Result<Keybinding, Refused> {
    let malformed = || Refused::Wrong(format!("expected `[flags] <keys> <command>`: {line}"));
    let (by_code, rest) = match line.strip_prefix("bindcode") {
        Some(rest) => (true, rest),
        None => (false, line.strip_prefix("bindsym").ok_or_else(malformed)?),
    };
    if !rest.starts_with(char::is_whitespace) {
        return Err(malformed());
    }
    let mut cursor = rest.trim();
    let mut on_release = false;
    let mut on_tap = false;
    let mut no_repeat = false;
    let mut locked = false;
    let mut inhibited = false;
    let mut to_code = false;

    while cursor.starts_with("--") {
        let (flag, r) = cursor
            .split_once(char::is_whitespace)
            .ok_or_else(malformed)?;
        match flag {
            "--release" => on_release = true,
            "--tap" => on_tap = true,
            "--no-repeat" => no_repeat = true,
            "--locked" => locked = true,
            "--inhibited" => inhibited = true,
            "--to-code" => to_code = true,
            // `--no-warn`, `--input-device=...` and the mouse-only flags.
            _ => {}
        }
        cursor = r.trim_start();
    }

    let (combo, cmd_str) = cursor
        .split_once(char::is_whitespace)
        .ok_or_else(malformed)?;
    let cmd_str = cmd_str.trim();
    if cmd_str.is_empty() {
        return Err(malformed());
    }

    let (modifiers, key) = parse_key_combo(combo, by_code)?;
    let action = command_to_action(cmd_str)?;

    Ok(Keybinding {
        mode: mode.to_string(),
        modifiers,
        key,
        on_release,
        on_tap,
        no_repeat,
        locked,
        inhibited,
        to_code: to_code && !by_code,
        raw_command: cmd_str.to_string(),
        action,
    })
}

/// The modifiers and the key of a binding. A name that is neither is an error, so that a slip in
/// a modifier does not bind the key alone.
fn parse_key_combo(combo: &str, by_code: bool) -> Result<(Modifiers, String), Refused> {
    let mut mods = Modifiers::NONE;
    let mut keys: Vec<String> = Vec::new();
    for part in combo.split('+').filter(|p| !p.is_empty()) {
        if mods.add_named(part) {
            continue;
        }
        let key = if by_code {
            keycode_key(part)
        } else {
            let name = part.to_ascii_lowercase();
            let sym = xkb::keysym_from_name(&name, xkb::KEYSYM_CASE_INSENSITIVE);
            (sym != xkb::Keysym::NoSymbol || is_mouse_button(&name)).then_some(name)
        };
        keys.push(key.ok_or_else(|| {
            Refused::Wrong(format!("no key and no modifier has the name `{part}`"))
        })?);
    }
    match keys.len() {
        1 => Ok((mods, keys.remove(0))),
        0 => Err(Refused::Wrong(format!(
            "`{combo}` has no key besides modifiers"
        ))),
        _ => Err(Refused::Without(format!(
            "`{combo}` has more than one key, and Poise takes one with its modifiers, ignored"
        ))),
    }
}

/// The key of a `bindcode`: an XKB keycode, written so that it cannot clash with a keysym name.
pub(super) fn keycode_key(code: &str) -> Option<String> {
    code.parse::<u32>().ok().map(poise_input::keycode_key)
}

fn is_mouse_button(name: &str) -> bool {
    name.starts_with("btn_")
        || name
            .strip_prefix("button")
            .is_some_and(|n| n.parse::<u32>().is_ok())
}

/// What the flags and the key of a binding ask for and do not get.
pub(super) fn binding_without_effect(options: &str) -> Vec<NoEffect> {
    let mut found = Vec::new();
    if options.contains(" --input-device=") {
        found.push(NoEffect {
            what: "--input-device",
            instead: "the binding is for every device",
        });
    }
    let by_code = options.starts_with("bindcode");
    let combo = options.split_whitespace().last().unwrap_or_default();
    let mouse_button = combo.split('+').any(|part| {
        if by_code {
            // BTN_LEFT and the buttons after it.
            part.parse::<u32>()
                .is_ok_and(|code| (0x110..0x118).contains(&code))
        } else {
            is_mouse_button(&part.to_ascii_lowercase())
        }
    });
    if mouse_button {
        found.push(NoEffect {
            what: "bindings to mouse buttons",
            instead: "only keys, gestures and switches run a command",
        });
    }
    found
}

/// Turn a Sway command string into the `InputAction` a binding runs.
fn command_to_action(cmd_str: &str) -> Result<InputAction, ParseCommandError> {
    // Not commands, so that no socket and no list of commands can run them.
    match cmd_str.trim() {
        "poise_approve" => return Ok(InputAction::ApproveRequest),
        "poise_reject" => return Ok(InputAction::RejectRequest),
        _ => {}
    }
    Ok(match parse_sway_commands(cmd_str) {
        Ok(mut cmds) if cmds.len() == 1 => match cmds.remove(0) {
            poise_wm::WmCommand::Exec(s) => InputAction::Spawn(s),
            poise_wm::WmCommand::ToggleOverview => InputAction::ToggleOverview,
            poise_wm::WmCommand::ReloadConfig => InputAction::ReloadConfig,
            poise_wm::WmCommand::Exit => InputAction::Quit,
            other => InputAction::Wm(other),
        },
        Ok(cmds) => InputAction::WmSequence {
            commands: cmds,
            raw_command: cmd_str.to_string(),
        },
        Err(err) => return Err(err),
    })
}

/// `bindgesture [--exact] [--no-warp] [--input-device=<id>] <type>[:<fingers>][:<dirs>] <cmd>`.
pub(super) fn parse_bindgesture(line: &str) -> Result<GestureBinding, Refused> {
    let malformed = || Refused::Wrong(format!("expected `[flags] <gesture> <command>`: {line}"));
    let rest = line.strip_prefix("bindgesture").ok_or_else(malformed)?;
    if !rest.starts_with(char::is_whitespace) {
        return Err(malformed());
    }
    let mut cursor = rest.trim();
    let mut exact = false;
    while let Some(r) = cursor.strip_prefix("--") {
        let (flag, tail) = r.split_once(char::is_whitespace).ok_or_else(malformed)?;
        if flag == "exact" {
            exact = true;
        }
        cursor = tail.trim_start();
    }
    let (spec, cmd_str) = cursor
        .split_once(char::is_whitespace)
        .ok_or_else(malformed)?;
    let cmd_str = cmd_str.trim();
    let (kind, fingers, directions) = parse_gesture_spec(spec)
        .ok_or_else(|| Refused::Wrong(format!("no such gesture: `{spec}`")))?;
    let action = command_to_action(cmd_str)?;
    if matches!(
        action,
        InputAction::ApproveRequest | InputAction::RejectRequest
    ) {
        return Err(ParseCommandError::KeyOnly(cmd_str.to_string()).into());
    }
    Ok(GestureBinding {
        kind,
        fingers,
        directions,
        exact,
        raw_command: cmd_str.to_string(),
        action,
    })
}

/// The binding, and its command list as written.
pub(super) fn parse_bindswitch(line: &str) -> Result<(SwitchBinding, &str), Refused> {
    let malformed = || {
        let form = "expected `[--locked] <lid|tablet>:<on|off|toggle> <command>`";
        Refused::Wrong(format!("{form}: {line}"))
    };
    let rest = line
        .strip_prefix("bindswitch")
        .ok_or_else(malformed)?
        .trim();
    let mut locked = false;
    let mut cursor = rest;
    // Flags: `--locked`, `--reload` (re-run on reload; Poise always re-applies the lid
    // state after a reload), `--no-warn`, `--inhibited`.
    while cursor.starts_with("--") {
        let (flag, r) = cursor
            .split_once(char::is_whitespace)
            .unwrap_or((cursor, ""));
        if flag == "--locked" {
            locked = true;
        }
        cursor = r.trim_start();
    }
    let (trigger, cmd_str) = cursor
        .split_once(char::is_whitespace)
        .ok_or_else(malformed)?;
    let commands = parse_sway_commands(cmd_str.trim())?;
    let known = trigger.split_once(':').is_some_and(|(switch, state)| {
        matches!(switch, "lid" | "tablet") && matches!(state, "on" | "off" | "toggle")
    });
    if !known {
        return Err(malformed());
    }
    let binding = SwitchBinding {
        trigger: trigger.to_string(),
        locked,
        commands,
    };
    Ok((binding, cmd_str))
}
