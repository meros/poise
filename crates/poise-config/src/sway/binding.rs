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
            "bindsym"
                | "bindcode"
                | "bindswitch"
                | "bindgesture"
                | "unbindsym"
                | "unbindcode"
                | "unbindswitch"
                | "unbindgesture"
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

/// What must be the same for `unbindsym` and `unbindcode` to take a binding away: all but
/// `--no-repeat` and `--no-warn`, as sway's `binding_key_compare`.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct KeyId {
    mode: String,
    by_code: bool,
    modifiers: Modifiers,
    /// One name for each key, as some have two.
    trigger: String,
    on_release: bool,
    on_tap: bool,
    locked: bool,
    inhibited: bool,
    to_code: bool,
    on: Option<MouseRegion>,
    device: Option<String>,
}

/// A `bindsym`, `bindcode`, `unbindsym` or `unbindcode` line up to the command.
pub(super) struct KeyLine<'a> {
    pub id: KeyId,
    trigger: Trigger,
    /// For a mouse button.
    on: MouseRegion,
    no_repeat: bool,
    /// Empty when the line ends after the keys.
    command: &'a str,
}

pub(super) fn parse_key_line<'a>(line: &'a str, mode: &str) -> Result<KeyLine<'a>, Refused> {
    let (head, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
    let unbind = head.starts_with("unbind");
    let by_code = head.ends_with("code");
    let malformed = || {
        let command = if unbind { "" } else { " <command>" };
        Refused::Wrong(format!("expected `[flags] <keys>{command}`: {line}"))
    };
    let mut cursor = rest.trim();
    let mut on_release = false;
    let mut on_tap = false;
    let mut no_repeat = false;
    let mut locked = false;
    let mut inhibited = false;
    let mut to_code = false;
    let mut device = None;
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
            // `--input-device=...`, or `--no-warn`.
            _ => {
                if let Some(name) = flag.strip_prefix("--input-device=") {
                    let name = name.trim_matches('"');
                    device = (name != "*").then(|| name.to_string());
                }
            }
        }
        cursor = r.trim_start();
    }

    let (combo, command) = cursor
        .split_once(char::is_whitespace)
        .unwrap_or((cursor, ""));
    let command = command.trim();
    if combo.is_empty() || (command.is_empty() && !unbind) {
        return Err(malformed());
    }

    let (modifiers, trigger) = parse_key_combo(combo, by_code)?;
    let (name, region) = match &trigger {
        Trigger::Button(button) => (format!("button {button}"), Some(on)),
        Trigger::Key(key) if by_code => (key.clone(), None),
        Trigger::Key(key) => {
            let sym = xkb::keysym_from_name(key, xkb::KEYSYM_CASE_INSENSITIVE);
            (xkb::keysym_get_name(sym), None)
        }
    };
    Ok(KeyLine {
        id: KeyId {
            mode: mode.to_string(),
            by_code,
            modifiers,
            trigger: name,
            on_release,
            on_tap,
            locked,
            inhibited,
            to_code: to_code && !by_code && region.is_none(),
            on: region,
            device,
        },
        trigger,
        on,
        no_repeat,
        command,
    })
}

impl KeyLine<'_> {
    pub(super) fn bind(self) -> Result<Bound, Refused> {
        let Self {
            id,
            trigger,
            on,
            no_repeat,
            command,
        } = self;
        let action = command_to_action(command)?;
        Ok(match trigger {
            Trigger::Key(key) => Bound::Key(Keybinding {
                mode: id.mode,
                modifiers: id.modifiers,
                key,
                on_release: id.on_release,
                on_tap: id.on_tap,
                no_repeat,
                locked: id.locked,
                inhibited: id.inhibited,
                to_code: id.to_code,
                raw_command: command.to_string(),
                action,
            }),
            Trigger::Button(button) => {
                if id.on_tap {
                    return Err(Refused::Wrong("`--tap` is for keys".into()));
                }
                if matches!(
                    action,
                    InputAction::ApproveRequest | InputAction::RejectRequest
                ) {
                    return Err(Refused::Wrong(format!("only a key can run `{command}`")));
                }
                Bound::Mouse(MouseBinding {
                    mode: id.mode,
                    modifiers: id.modifiers,
                    button,
                    on_release: id.on_release,
                    on,
                    raw_command: command.to_string(),
                    action,
                })
            }
        })
    }
}

/// The bindings of a config while it is read, each with what an `unbind` line must name. One that
/// was refused has only that: sway has the binding, so to take it away is right.
pub(super) struct Bindings<Id, B>(Vec<(Id, Option<B>)>);

impl<Id, B> Default for Bindings<Id, B> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<Id: PartialEq, B> Bindings<Id, B> {
    pub(super) fn add(&mut self, id: Id, binding: Option<B>) {
        self.0.push((id, binding));
    }

    pub(super) fn take_away(&mut self, id: &Id) -> Result<(), Refused> {
        let before = self.0.len();
        self.0.retain(|(other, _)| other != id);
        if self.0.len() < before {
            return Ok(());
        }
        Err(Refused::Wrong(
            "no line before this one binds that with the same flags".into(),
        ))
    }

    pub(super) fn into_bound(self) -> impl Iterator<Item = B> {
        self.0.into_iter().filter_map(|(_, binding)| binding)
    }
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

/// What must be the same for `unbindswitch`: the switch with its state, and `--locked`.
pub(super) type SwitchId = (String, bool);

/// A `bindswitch` or `unbindswitch` line: what it is about, and its command list as written.
pub(super) fn parse_switch_line(line: &str) -> Result<(SwitchId, &str), Refused> {
    let (head, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
    let unbind = head == "unbindswitch";
    let malformed = || {
        let command = if unbind { "" } else { " <command>" };
        let form = format!("expected `[--locked] <lid|tablet>:<on|off|toggle>{command}`");
        Refused::Wrong(format!("{form}: {line}"))
    };
    let mut locked = false;
    let mut cursor = rest.trim();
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
    let (trigger, commands) = cursor
        .split_once(char::is_whitespace)
        .unwrap_or((cursor, ""));
    let commands = commands.trim();
    let known = trigger.split_once(':').is_some_and(|(switch, state)| {
        matches!(switch, "lid" | "tablet") && matches!(state, "on" | "off" | "toggle")
    });
    if !known || (commands.is_empty() && !unbind) {
        return Err(malformed());
    }
    Ok(((trigger.to_string(), locked), commands))
}

pub(super) fn bind_switch(id: SwitchId, commands: &str) -> Result<SwitchBinding, Refused> {
    let commands = parse_sway_commands(commands)?;
    let (trigger, locked) = id;
    Ok(SwitchBinding {
        trigger,
        locked,
        commands,
    })
}
