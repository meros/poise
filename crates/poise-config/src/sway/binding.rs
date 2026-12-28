//! What `bindsym`, `bindcode` and `bindswitch` bind: a key, a mouse button or a switch, and
//! what it runs.

use poise_input::Modifiers;
use poise_wm::{NoEffect, ParseCommandError, parse_sway_commands};
use xkbcommon::xkb;

use super::Refused;
use crate::bindings::{
    InputAction, Keybinding, MouseBinding, MouseRegion, SwitchBinding, mouse_button,
};

pub(super) fn is_binding(line: &str) -> bool {
    let head = line.split_whitespace().next();
    head.is_some_and(|h| {
        matches!(
            h,
            "bindsym" | "bindcode" | "bindswitch" | "bindgesture" | "unbindgesture"
        )
    })
}

/// What a `bindsym` or `bindcode` line binds.
pub(super) enum Bound {
    Key(Keybinding),
    Mouse(MouseBinding),
}

enum Trigger {
    Key(String),
    Button(u32),
}

pub(super) fn parse_bindsym(line: &str, mode: &str) -> Result<Bound, Refused> {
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
    // Without a flag a mouse binding is for title bars.
    let mut on = MouseRegion {
        title: true,
        border: false,
        contents: false,
    };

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
            "--whole-window" => (on.border, on.contents) = (true, true),
            "--border" => on.border = true,
            "--exclude-titlebar" => on.title = false,
            // `--no-warn` and `--input-device=...`.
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

    let (modifiers, trigger) = parse_key_combo(combo, by_code)?;
    let action = command_to_action(cmd_str)?;
    let key = match trigger {
        Trigger::Key(key) => key,
        Trigger::Button(button) => {
            if on_tap {
                return Err(Refused::Wrong("`--tap` is for keys".into()));
            }
            if matches!(
                action,
                InputAction::ApproveRequest | InputAction::RejectRequest
            ) {
                return Err(Refused::Wrong(format!("only a key can run `{cmd_str}`")));
            }
            return Ok(Bound::Mouse(MouseBinding {
                mode: mode.to_string(),
                modifiers,
                button,
                on_release,
                on,
                raw_command: cmd_str.to_string(),
                action,
            }));
        }
    };

    Ok(Bound::Key(Keybinding {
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
    }))
}

/// The modifiers and the key or mouse button of a binding. A name that is neither is an error, so that a slip in
/// a modifier does not bind the key alone.
fn parse_key_combo(combo: &str, by_code: bool) -> Result<(Modifiers, Trigger), Refused> {
    let mut mods = Modifiers::NONE;
    let mut keys: Vec<Trigger> = Vec::new();
    for part in combo.split('+').filter(|p| !p.is_empty()) {
        if !mods.add_named(part) {
            keys.push(parse_trigger(part, by_code)?);
        }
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

fn parse_trigger(part: &str, by_code: bool) -> Result<Trigger, Refused> {
    let unknown = || Refused::Wrong(format!("no key and no modifier has the name `{part}`"));
    if by_code {
        let code = part.parse::<u32>().map_err(|_| unknown())?;
        // BTN_LEFT and the buttons after it.
        return Ok(if (0x110..0x118).contains(&code) {
            Trigger::Button(code)
        } else {
            Trigger::Key(poise_input::keycode_key(code))
        });
    }
    let name = part.to_ascii_lowercase();
    if let Some(button) = mouse_button(&name) {
        return Ok(Trigger::Button(button));
    }
    if name.starts_with("btn_") || name.starts_with("button") {
        return Err(Refused::Wrong(format!(
            "no mouse button has the name `{part}`: there are `button1` to `button9`, and names \
             such as `BTN_FORWARD`"
        )));
    }
    match xkb::keysym_from_name(&name, xkb::KEYSYM_CASE_INSENSITIVE) {
        xkb::Keysym::NoSymbol => Err(unknown()),
        _ => Ok(Trigger::Key(name)),
    }
}

/// What the flags of a binding ask for and do not get.
pub(super) fn binding_without_effect(options: &str) -> Vec<NoEffect> {
    let mut found = Vec::new();
    if options.contains(" --input-device=") {
        found.push(NoEffect {
            what: "--input-device",
            instead: "the binding is for every device",
        });
    }
    found
}

/// Turn a Sway command string into the `InputAction` a binding runs.
pub(super) fn command_to_action(cmd_str: &str) -> Result<InputAction, ParseCommandError> {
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
