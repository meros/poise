//! Sway / SwayFX configuration file parser (`~/.config/sway/config`).
//!
//! Lets users dogfood Poise directly with their existing Sway/SwayFX config:
//! `bindsym`, `bindswitch`, `mode { ... }`, `input { ... }`, `output { bg ... }`,
//! `gaps`, `corner_radius`, `blur*`, `shadow*`, `for_window`, `workspace ... output ...`, `layer_effects { ... }`,
//! `exec` / `exec_always`, `client.focused` colors, `bindgesture`, and
//! `seat * shortcuts_inhibitor enable|disable`.

use std::path::PathBuf;

use poise_input::{
    GestureBinding, InputAction, Keybinding, Modifiers, ShortcutsInhibitorPolicy, SwitchBinding,
    parse_gesture_spec,
};
use poise_math::Srgba;
use poise_wm::{
    FocusWrapping, LayerEffects, LayoutMode, WindowRule, WorkspaceAssignment,
    parse_for_window_rule, parse_output_directive, parse_sway_commands, split_output_directives,
};

use crate::{AccelProfile, PoiseConfig};

enum BlockKind {
    Mode(String),
    Input(String),
    Output(String),
    Seat,
    LayerEffects(String),
    Ignored,
}

/// Parse a Sway/SwayFX configuration string into a `PoiseConfig`.
pub fn parse_sway_config(src: &str) -> PoiseConfig {
    let mut cfg = PoiseConfig::default();
    // A sway config expects SwayFX's round corners.
    cfg.appearance.corner_exponent = 2.0;
    let mut custom_bindings: Vec<Keybinding> = Vec::new();
    let mut switch_bindings: Vec<SwitchBinding> = Vec::new();
    let mut gesture_bindings: Vec<GestureBinding> = Vec::new();
    let mut block: Option<BlockKind> = None;
    let mut layer_fx_buf = String::new();

    for raw_line in src.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        // Handle closing brace of a block.
        if line == "}" {
            if let Some(BlockKind::LayerEffects(ns)) = block.take() {
                let entry = cfg.layer_effects.entry(ns).or_default();
                let _ = entry.apply_directives(&layer_fx_buf);
                layer_fx_buf.clear();
            } else {
                block = None;
            }
            continue;
        }

        // Inside a block?
        if let Some(active) = &block {
            match active {
                BlockKind::Mode(mode_name) => {
                    if let Some(b) = parse_bindsym(line, mode_name) {
                        custom_bindings.push(b);
                    }
                }
                BlockKind::Input(selector) => {
                    apply_input_directive(&mut cfg, selector, line);
                }
                BlockKind::Output(selector) => {
                    apply_output_directive(&mut cfg, selector, &split_tokens(line));
                }
                BlockKind::Seat => {
                    apply_seat_directive(&mut cfg, &split_tokens(line));
                }
                BlockKind::LayerEffects(_) => {
                    layer_fx_buf.push_str(line);
                    if !line.ends_with(';') {
                        layer_fx_buf.push(';');
                    }
                    layer_fx_buf.push(' ');
                }
                BlockKind::Ignored => {}
            }
            continue;
        }

        // Opening a block (`{` at end of line)?
        if let Some(header) = line.strip_suffix('{').map(str::trim) {
            let tokens = split_tokens(header);
            match tokens.first().map(String::as_str) {
                Some("mode") => {
                    let name = tokens.get(1).cloned().unwrap_or_else(|| "default".into());
                    block = Some(BlockKind::Mode(name));
                }
                Some("input") => {
                    let sel = tokens.get(1).cloned().unwrap_or_else(|| "*".into());
                    block = Some(BlockKind::Input(sel));
                }
                Some("output") => {
                    let sel = tokens.get(1).cloned().unwrap_or_else(|| "*".into());
                    block = Some(BlockKind::Output(sel));
                }
                Some("seat") => {
                    block = Some(BlockKind::Seat);
                }
                Some("layer_effects") => {
                    let ns = tokens.get(1).cloned().unwrap_or_default();
                    layer_fx_buf.clear();
                    block = Some(BlockKind::LayerEffects(ns));
                }
                _ => {
                    block = Some(BlockKind::Ignored);
                }
            }
            continue;
        }

        // Single-line top-level directives.
        if let Some(b) = parse_bindsym(line, "default") {
            custom_bindings.push(b);
            continue;
        }
        if let Some(sb) = parse_bindswitch(line) {
            switch_bindings.push(sb);
            continue;
        }
        if let Some(gb) = parse_bindgesture(line) {
            gesture_bindings.push(gb);
            continue;
        }

        let tokens = split_tokens(line);
        let Some(head) = tokens.first().map(String::as_str) else {
            continue;
        };
        match head {
            "gaps" => match (
                tokens.get(1).map(String::as_str),
                tokens.get(2).and_then(|v| v.parse::<f32>().ok()),
            ) {
                (Some("inner"), Some(v)) => cfg.layout.inner_gap = v.max(0.0),
                (Some("outer"), Some(v)) => cfg.layout.outer_gap = v.max(0.0),
                _ => {}
            },
            "corner_radius" => {
                if let Some(r) = tokens.get(1).and_then(|v| v.parse::<f32>().ok()) {
                    cfg.appearance.corner_radius = r.max(0.0);
                }
            }
            name if name.starts_with("blur") || name.starts_with("shadow") => {
                apply_window_effect(&mut cfg, name, &tokens[1..]);
            }
            "default_border" => {
                if tokens.get(1).map(String::as_str) == Some("none") {
                    cfg.appearance.border_width = 0.0;
                } else if let Some(w) = tokens.get(2).and_then(|v| v.parse::<f32>().ok()) {
                    cfg.appearance.border_width = w.max(0.0);
                }
            }
            "xwayland" => {
                if let Some(mode) = tokens.get(1).and_then(|v| crate::XwaylandMode::parse(v)) {
                    cfg.xwayland = mode;
                }
            }
            "focus_follows_mouse" => {
                cfg.focus_follows_mouse = tokens.get(1).map(String::as_str) != Some("no");
            }
            "focus_wrapping" => {
                if let Some(wrapping) = tokens.get(1).and_then(|v| FocusWrapping::parse(v)) {
                    cfg.focus_wrapping = wrapping;
                }
            }
            // Layout of the containers that windows open in at the top of a workspace.
            "workspace_layout" => {
                cfg.layout.default_layout = match tokens.get(1).map(String::as_str) {
                    Some("tabbed") => LayoutMode::Tabbed,
                    Some("stacking" | "stacked") => LayoutMode::Stacked,
                    _ => LayoutMode::SplitH,
                };
            }
            "hide_lone_tab" => {
                cfg.appearance.hide_lone_tab = matches!(
                    tokens.get(1).map(String::as_str),
                    Some("1" | "yes" | "on" | "true" | "enable" | "enabled" | "active")
                );
            }
            "focus_on_window_activation" => {
                cfg.focus_on_window_activation =
                    matches!(tokens.get(1).map(String::as_str), Some("focus" | "smart"));
            }
            "animation_duration_ms" => {
                if let Some(ms) = tokens.get(1).and_then(|v| v.parse::<f32>().ok()) {
                    cfg.appearance.animation_duration_ms = ms.max(0.0);
                    cfg.appearance.animate_layout = ms > 0.0;
                }
            }
            "client.focused" => {
                if let Some(c) = child_border(&tokens) {
                    cfg.appearance.focused_border = c.to_linear().to_oklab().to_oklch();
                }
            }
            "client.unfocused" => {
                if let Some(c) = child_border(&tokens) {
                    cfg.appearance.unfocused_border = c.to_linear().to_oklab().to_oklch();
                }
            }
            "output" if tokens.len() >= 3 => {
                apply_output_directive(&mut cfg, &tokens[1], &tokens[2..]);
            }
            "workspace" => {
                if tokens.len() >= 4 && tokens[2] == "output" {
                    let workspace = tokens[1].clone();
                    cfg.workspace_outputs.retain(|a| a.workspace != workspace);
                    cfg.workspace_outputs.push(WorkspaceAssignment {
                        workspace,
                        outputs: tokens[3..].to_vec(),
                    });
                }
            }
            "for_window" => {
                if let Some(rule) = parse_for_window(line) {
                    cfg.window_rules.push(rule);
                }
            }
            "layer_effects" => {
                if tokens.len() >= 3 {
                    let ns = tokens[1].clone();
                    let directives = tokens[2..].join(" ");
                    let entry = cfg
                        .layer_effects
                        .entry(ns)
                        .or_insert_with(LayerEffects::default);
                    let _ = entry.apply_directives(&directives);
                }
            }
            "seat" if tokens.len() >= 3 => {
                apply_seat_directive(&mut cfg, &tokens[2..]);
            }
            "exec" => {
                let arg = strip_exec_prefix(line, "exec");
                if !arg.is_empty() {
                    cfg.startup_exec.push(arg);
                }
            }
            "exec_always" => {
                let arg = strip_exec_prefix(line, "exec_always");
                if !arg.is_empty() {
                    cfg.startup_exec_always.push(arg);
                }
            }
            _ => {}
        }
    }

    if !custom_bindings.is_empty() {
        cfg.custom_keybindings = custom_bindings;
    }
    cfg.switch_bindings = switch_bindings;
    cfg.gesture_bindings = gesture_bindings;
    cfg
}

fn strip_exec_prefix(line: &str, keyword: &str) -> String {
    let rest = line.strip_prefix(keyword).unwrap_or(line).trim();
    let rest = rest.strip_prefix("--no-startup-id").map_or(rest, str::trim);
    let bytes = rest.as_bytes();
    if bytes.len() >= 2
        && ((bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"')
            || (bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\''))
    {
        rest[1..rest.len() - 1].to_string()
    } else {
        rest.to_string()
    }
}

fn parse_bindsym(line: &str, mode: &str) -> Option<Keybinding> {
    let (by_code, rest) = match line.strip_prefix("bindcode") {
        Some(rest) => (true, rest),
        None => (false, line.strip_prefix("bindsym")?),
    };
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let mut cursor = rest.trim();
    let mut on_release = false;
    let mut no_repeat = false;
    let mut locked = false;
    let mut inhibited = false;
    let mut to_code = false;

    while cursor.starts_with("--") {
        let (flag, r) = cursor.split_once(char::is_whitespace)?;
        match flag {
            "--release" => on_release = true,
            "--no-repeat" => no_repeat = true,
            "--locked" => locked = true,
            "--inhibited" => inhibited = true,
            "--to-code" => to_code = true,
            // `--no-warn`, `--input-device=...` and the mouse-only flags.
            _ => {}
        }
        cursor = r.trim_start();
    }

    let (combo, cmd_str) = cursor.split_once(char::is_whitespace)?;
    let cmd_str = cmd_str.trim();
    if cmd_str.is_empty() {
        return None;
    }

    let (modifiers, mut key) = parse_key_combo(combo)?;
    if by_code {
        key = keycode_key(&key)?;
    }
    let action = command_to_action(cmd_str)?;

    Some(Keybinding {
        mode: mode.to_string(),
        modifiers,
        key,
        on_release,
        no_repeat,
        locked,
        inhibited,
        to_code: to_code && !by_code,
        raw_command: cmd_str.to_string(),
        action,
    })
}

/// The key of a `bindcode`: an XKB keycode, written so that it cannot clash with a keysym name.
fn keycode_key(code: &str) -> Option<String> {
    code.parse::<u32>().ok().map(poise_input::keycode_key)
}

/// Turn a Sway command string into the `InputAction` a binding runs.
fn command_to_action(cmd_str: &str) -> Option<InputAction> {
    Some(match parse_sway_commands(cmd_str) {
        Ok(mut cmds) if cmds.len() == 1 => match cmds.remove(0) {
            poise_wm::WmCommand::Exec(s) => InputAction::Spawn(s),
            poise_wm::WmCommand::ToggleOverview => InputAction::ToggleOverview,
            poise_wm::WmCommand::ToggleAgentHud => InputAction::ToggleAgentHud,
            poise_wm::WmCommand::ToggleTimelineScrub => InputAction::ToggleTimelineScrub,
            poise_wm::WmCommand::ToggleCommandPalette => InputAction::ToggleCommandPalette,
            poise_wm::WmCommand::ReloadConfig => InputAction::ReloadConfig,
            poise_wm::WmCommand::Exit => InputAction::Quit,
            other => InputAction::Wm(other),
        },
        Ok(cmds) => InputAction::WmSequence {
            commands: cmds,
            raw_command: cmd_str.to_string(),
        },
        Err(_) => return None,
    })
}

/// `bindgesture [--exact] [--no-warp] [--input-device=<id>] <type>[:<fingers>][:<dirs>] <cmd>`.
fn parse_bindgesture(line: &str) -> Option<GestureBinding> {
    let rest = line.strip_prefix("bindgesture")?;
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let mut cursor = rest.trim();
    let mut exact = false;
    while let Some(r) = cursor.strip_prefix("--") {
        let (flag, tail) = r.split_once(char::is_whitespace)?;
        if flag == "exact" {
            exact = true;
        }
        cursor = tail.trim_start();
    }
    let (spec, cmd_str) = cursor.split_once(char::is_whitespace)?;
    let cmd_str = cmd_str.trim();
    let (kind, fingers, directions) = parse_gesture_spec(spec)?;
    Some(GestureBinding {
        kind,
        fingers,
        directions,
        exact,
        raw_command: cmd_str.to_string(),
        action: command_to_action(cmd_str)?,
    })
}

/// `seat <name> <directive...>` (only `shortcuts_inhibitor` affects Poise today).
fn apply_seat_directive(cfg: &mut PoiseConfig, tokens: &[String]) {
    if let [key, val, ..] = tokens
        && key == "shortcuts_inhibitor"
        && let Some(policy) = ShortcutsInhibitorPolicy::parse(val)
    {
        cfg.input.shortcuts_inhibitor = policy;
    }
}

fn parse_bindswitch(line: &str) -> Option<SwitchBinding> {
    let rest = line.strip_prefix("bindswitch")?.trim();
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
    let (trigger, cmd_str) = cursor.split_once(char::is_whitespace)?;
    let commands = parse_sway_commands(cmd_str.trim()).ok()?;
    Some(SwitchBinding {
        trigger: trigger.to_string(),
        locked,
        commands,
    })
}

fn parse_key_combo(combo: &str) -> Option<(Modifiers, String)> {
    let mut mods = Modifiers::NONE;
    let mut key: Option<String> = None;
    for part in combo.split('+').filter(|p| !p.is_empty()) {
        if !mods.add_named(part) {
            key = Some(part.to_ascii_lowercase());
        }
    }
    Some((mods, key?))
}

fn apply_input_directive(cfg: &mut PoiseConfig, selector: &str, line: &str) {
    let tokens = split_tokens(line);
    let Some(key) = tokens.first().map(String::as_str) else {
        return;
    };
    let val = tokens.get(1).map(String::as_str);
    let is_touchpad = selector.contains("touchpad");

    match key {
        "xkb_layout" => {
            if let Some(v) = val {
                cfg.input.xkb_layout = v.to_string();
            }
        }
        "xkb_variant" => {
            cfg.input.xkb_variant = val.map(ToOwned::to_owned);
        }
        "xkb_options" => {
            cfg.input.xkb_options = val.map(ToOwned::to_owned);
        }
        "xkb_numlock" => {
            cfg.input.xkb_numlock = matches!(val, Some("enabled" | "on" | "true"));
        }
        "repeat_delay" => {
            if let Some(v) = val.and_then(|s| s.parse::<i32>().ok()) {
                cfg.input.repeat_delay = v.max(50);
            }
        }
        "repeat_rate" => {
            if let Some(v) = val.and_then(|s| s.parse::<i32>().ok()) {
                cfg.input.repeat_rate = v.max(1);
            }
        }
        "natural_scroll" => {
            let enabled = matches!(val, Some("enabled" | "on" | "true"));
            if is_touchpad {
                cfg.input.touchpad.natural_scroll = enabled;
            } else {
                cfg.input.pointer.natural_scroll = enabled;
            }
        }
        "accel_profile" => {
            let prof = match val {
                Some("flat") => AccelProfile::Flat,
                _ => AccelProfile::Adaptive,
            };
            if is_touchpad {
                cfg.input.touchpad.accel_profile = prof;
            } else {
                cfg.input.pointer.accel_profile = prof;
            }
        }
        "pointer_accel" => {
            if let Some(v) = val.and_then(|s| s.parse::<f64>().ok()) {
                if is_touchpad {
                    cfg.input.touchpad.pointer_accel = v.clamp(-1.0, 1.0);
                } else {
                    cfg.input.pointer.pointer_accel = v.clamp(-1.0, 1.0);
                }
            }
        }
        "dwt" => {
            cfg.input.touchpad.dwt = matches!(val, Some("enabled" | "on" | "true"));
        }
        "tap" => {
            cfg.input.touchpad.tap = matches!(val, Some("enabled" | "on" | "true"));
        }
        "middle_emulation" => {
            cfg.input.touchpad.middle_emulation = matches!(val, Some("enabled" | "on" | "true"));
        }
        "click_method" => {
            if let Some(v) = val {
                cfg.input.touchpad.click_method = v.to_string();
            }
        }
        "scroll_factor" => {
            if let Some(v) = val.and_then(|s| s.parse::<f64>().ok()) {
                cfg.input.touchpad.scroll_factor = v.max(0.05);
            }
        }
        _ => {}
    }
}

/// Apply `output <selector> <directives...>` (single line or inside an `output <sel> { }` block).
fn apply_output_directive(cfg: &mut PoiseConfig, selector: &str, tokens: &[String]) {
    let toks: Vec<&str> = tokens.iter().map(String::as_str).collect();
    for group in split_output_directives(&toks) {
        if matches!(group.first(), Some(&("bg" | "background"))) && group.len() >= 3 {
            cfg.wallpaper.path = Some(PathBuf::from(group[1]));
            cfg.wallpaper.mode = group[2].to_string();
            continue;
        }
        if let Some(directive) = parse_output_directive(&group) {
            let entry = cfg.output_entry_mut(selector);
            let enabled = entry.is_enabled();
            entry.apply_directive(&directive, enabled);
        }
    }
}

fn parse_for_window(line: &str) -> Option<WindowRule> {
    parse_for_window_rule(line).ok()
}

/// SwayFX's `blur*` and `shadow*` directives. As there, a value out of range is ignored.
fn apply_window_effect(cfg: &mut PoiseConfig, name: &str, args: &[String]) {
    let blur = &mut cfg.appearance.blur;
    let shadow = &mut cfg.appearance.shadow;
    let arg = args.first().map_or("", String::as_str);
    let number = |index: usize, min: f32, max: f32| {
        args.get(index)
            .and_then(|v| v.parse::<f32>().ok())
            .filter(|v| (min..=max).contains(v))
    };
    let switch = matches!(
        arg,
        "1" | "yes" | "on" | "true" | "enable" | "enabled" | "active"
    );
    let set = |field: &mut f32, value: Option<f32>| {
        if let Some(v) = value {
            *field = v;
        }
    };
    match name {
        "blur" => blur.enabled = switch,
        "blur_xray" => blur.xray = switch,
        "blur_passes" => {
            if let Some(n) = arg.parse().ok().filter(|n| *n <= 10) {
                blur.passes = n;
            }
        }
        "blur_radius" => set(&mut blur.radius, number(0, 0.0, 10.0)),
        "blur_noise" => set(&mut blur.noise, number(0, 0.0, 1.0)),
        "blur_brightness" => set(&mut blur.brightness, number(0, 0.0, 2.0)),
        "blur_contrast" => set(&mut blur.contrast, number(0, 0.0, 2.0)),
        "blur_saturation" => set(&mut blur.saturation, number(0, 0.0, 2.0)),
        "shadows" => shadow.enabled = switch,
        "shadow_blur_radius" => set(&mut shadow.blur_radius, number(0, 0.0, 99.0)),
        "shadow_offset" => {
            if let (Some(x), Some(y)) = (number(0, -99.9, 99.9), number(1, -99.9, 99.9)) {
                shadow.offset = [x, y];
            }
        }
        "shadow_color" => {
            if let Some(c) = parse_hex_rgba(arg) {
                shadow.color = c;
            }
        }
        "shadow_inactive_color" => {
            if let Some(c) = parse_hex_rgba(arg) {
                shadow.inactive_color = Some(c);
            }
        }
        _ => {}
    }
}

fn parse_hex_rgba(s: &str) -> Option<Srgba> {
    let hex = s.strip_prefix('#')?;
    if hex.len() != 6 && hex.len() != 8 {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    let a = if hex.len() == 8 {
        u8::from_str_radix(&hex[6..8], 16).ok()?
    } else {
        255
    };
    Some(Srgba::from_u8(r, g, b, a))
}

fn split_tokens(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut has_tok = false;
    for ch in input.chars() {
        match ch {
            '"' | '\'' => match quote {
                Some(q) if q == ch => {
                    quote = None;
                    has_tok = true;
                }
                None => {
                    quote = Some(ch);
                    has_tok = true;
                }
                _ => {
                    cur.push(ch);
                    has_tok = true;
                }
            },
            c if c.is_whitespace() && quote.is_none() => {
                if has_tok {
                    tokens.push(std::mem::take(&mut cur));
                    has_tok = false;
                }
            }
            c => {
                cur.push(c);
                has_tok = true;
            }
        }
    }
    if has_tok {
        tokens.push(cur);
    }
    tokens
}

/// The colour around a window in a `client.*` line: `<class> <border> <background> <text>
/// [<indicator> [<child_border>]]`. Sway uses the background when there is no child border.
fn child_border(tokens: &[String]) -> Option<Srgba> {
    parse_hex_rgba(tokens.get(5).or_else(|| tokens.get(2))?)
}

#[cfg(test)]
mod tests {
    use poise_wm::{WindowBlur, WindowShadow};

    use super::*;

    #[test]
    fn window_effects_keep_swayfx_defaults_and_survive_toml() {
        let cfg = parse_sway_config(
            "blur enable\nblur_xray on\nblur_passes 11\nblur_radius x\nblur_noise 0\n\
             shadows enable\nshadow_offset 0 -3\nshadow_inactive_color #11223344",
        );
        let blur = cfg.appearance.blur;
        assert!(blur.enabled && blur.xray);
        assert_eq!((blur.passes, blur.radius, blur.noise), (3, 5.0, 0.0));
        let shadow = cfg.appearance.shadow;
        assert_eq!((shadow.blur_radius, shadow.offset), (20.0, [0.0, -3.0]));
        assert_eq!(shadow.color_for(true), WindowShadow::default().color);
        assert_eq!(
            shadow.color_for(false),
            Srgba::from_u8(0x11, 0x22, 0x33, 0x44)
        );

        let again = PoiseConfig::from_toml(&cfg.to_toml_string()).expect("round trip");
        assert_eq!(again.appearance, cfg.appearance);
        assert!(!PoiseConfig::default().appearance.blur.enabled);
        assert!(!parse_sway_config("blur disable").appearance.blur.enabled);
    }

    #[test]
    fn parses_real_swayfx_swaypplet_config_subset() {
        let sample = r#"
gaps inner 4
gaps outer 0
corner_radius 14
shadows enable
shadow_blur_radius 4
shadow_color #00000033
blur enable
blur_passes 1
blur_radius 5
default_border pixel 1
focus_follows_mouse yes
client.focused #689d6a99 #689d6a59 #ebdbb2 #689d6a #689d6a
client.unfocused #00000000 #00000000 #a89984 #32302f #3c3836
client.focused_inactive #ebdbb22e #ebdbb214 #ebdbb2 #a89984 #a89984
bindsym --no-repeat Mod4+Tab exec swaypplet-jump step
bindsym Mod4+space nop swaypplet toggle
bindsym Mod4+3 workspace number 17:w3
bindsym --locked Mod4+Shift+o exec 'swaymsg "output * power on"'
bindswitch --locked lid:on exec 'swaymsg -q "output * power off"; loginctl lock-session'
input "type:keyboard" {
  xkb_layout se
  xkb_numlock enabled
  repeat_delay 200
  repeat_rate 40
}
input "type:touchpad" {
  accel_profile flat
  natural_scroll enabled
  pointer_accel 0.2
  scroll_factor 0.25
  tap disabled
}
output "*" {
  bg /home/meros/Pictures/wallpapers/beach-waves-4k.jpg fill
}
mode "swaypplet-jump" {
  bindsym Escape mode default; exec swaypplet-jump cancel
}
for_window [app_id="pwvucontrol"] floating enable
for_window [title="Picture in picture"] floating enable, sticky enable, border none
for_window [class="steam"] floating enable
for_window [shell="xwayland"] border none
xwayland force
workspace "33:wp" output "eDP-1"
layer_effects "swaypplet-bar" {
  liquid_glass enable;
  liquid_glass_bezel 18;
  liquid_glass_surface droplet;
  liquid_glass_fill_key #32302f;
  liquid_glass_fill_key_alpha 0.500000;
  corner_radius 19;
}
"#;
        let cfg = parse_sway_config(sample);
        assert_eq!(cfg.layout.inner_gap, 4.0);
        assert_eq!(cfg.appearance.corner_radius, 14.0);
        assert_eq!(cfg.appearance.corner_exponent, 2.0, "SwayFX draws arcs");
        let blur = WindowBlur {
            enabled: true,
            passes: 1,
            radius: 5.0,
            ..WindowBlur::default()
        };
        assert_eq!(cfg.appearance.blur, blur);
        assert_eq!(blur.reach(), 20.0);
        let shadow = cfg.appearance.shadow;
        assert!(shadow.enabled);
        assert_eq!(shadow.blur_radius, 4.0);
        assert_eq!(shadow.color_for(false), Srgba::from_u8(0, 0, 0, 0x33));
        let hex = |h| parse_hex_rgba(h).unwrap().to_linear().to_oklab().to_oklch();
        assert_eq!(cfg.appearance.focused_border, hex("#689d6a"));
        assert_eq!(cfg.appearance.unfocused_border, hex("#3c3836"));
        assert_eq!(cfg.appearance.border_width, 1.0);
        assert_eq!(cfg.input.xkb_layout, "se");
        assert_eq!(cfg.input.repeat_delay, 200);
        assert_eq!(cfg.input.repeat_rate, 40);
        assert!(cfg.input.touchpad.natural_scroll);
        assert_eq!(cfg.input.touchpad.accel_profile, AccelProfile::Flat);
        assert!(!cfg.input.touchpad.tap);
        assert_eq!(
            cfg.wallpaper.path.as_deref(),
            Some(std::path::Path::new(
                "/home/meros/Pictures/wallpapers/beach-waves-4k.jpg"
            ))
        );
        assert_eq!(cfg.window_rules.len(), 4);
        assert_eq!(cfg.window_rules[2].class.as_deref(), Some("steam"));
        assert_eq!(cfg.window_rules[2].floating, Some(true));
        assert_eq!(
            cfg.window_rules[3].shell,
            Some(poise_wm::WindowShell::Xwayland)
        );
        assert_eq!(cfg.xwayland, crate::XwaylandMode::Force);
        assert_eq!(cfg.switch_bindings.len(), 1);
        assert_eq!(
            cfg.workspace_outputs,
            vec![WorkspaceAssignment {
                workspace: "33:wp".into(),
                outputs: vec!["eDP-1".into()],
            }]
        );
        let bar_fx = cfg.layer_effects.get("swaypplet-bar").expect("bar glass");
        assert!(bar_fx.liquid_glass);
        assert_eq!(bar_fx.bezel, 18.0);
        assert_eq!(bar_fx.corner_radius, 19.0);
        assert_eq!(bar_fx.fill_key, "#32302f");

        assert!(cfg.output_config("eDP-1").is_none());

        let keymap = cfg.build_keymap();
        assert!(
            keymap
                .lookup_full(
                    "swaypplet-jump",
                    Modifiers::NONE,
                    "escape",
                    true,
                    false,
                    false
                )
                .is_some()
        );
        assert!(
            keymap
                .lookup_full("default", Modifiers::SUPER, "space", true, false, false)
                .is_some()
        );
        assert!(
            keymap
                .lookup_full("default", Modifiers::SUPER_SHIFT, "o", true, false, true)
                .is_some()
        );
    }

    #[test]
    fn parses_bindcode_flags_and_workspace_assignments() {
        let cfg = parse_sway_config(
            r#"
bindcode --release Mod4+38 exec one
bindsym --to-code --input-device=1:1:kbd Mod5+Mod4+a exec two
bindcode Mod4+a exec not-a-code
workspace 3 output DP-1 eDP-1
bindsym Mod4+1 workspace number 1:web
mode "x" {
  bindsym 2 workspace 2
}
"#,
        );
        let [code, sym, _, _] = &cfg.custom_keybindings[..] else {
            panic!("{:?}", cfg.custom_keybindings);
        };
        assert_eq!(code.key, poise_input::keycode_key(38));
        assert!(code.on_release && !code.to_code);
        assert_eq!(sym.key, "a");
        assert!(sym.to_code && sym.modifiers.mod5 && sym.modifiers.super_key);
        assert_eq!(cfg.workspace_outputs[0].outputs, ["DP-1", "eDP-1"]);
        let bound = cfg.bound_workspaces();
        assert_eq!(bound.len(), 1, "only the default mode names workspaces");
        assert_eq!(bound[0].name, "1:web");
    }

    #[test]
    fn parses_bindgesture_seat_inhibitor_and_inhibited_bindsym() {
        let sample = r#"
bindgesture swipe:3:right workspace prev
bindgesture --exact swipe:4:left+up exec notify-send diag
bindgesture pinch:inward exec overview
bindgesture hold:3 nop
bindgesture swipe:3:sideways workspace next
bindsym --inhibited Mod4+Shift+l exec swaylock
bindsym Mod4+q kill
seat * shortcuts_inhibitor disable
"#;
        let cfg = parse_sway_config(sample);
        assert_eq!(cfg.gesture_bindings.len(), 4, "invalid spec is skipped");
        let g = &cfg.gesture_bindings[0];
        assert_eq!(g.kind, poise_input::GestureKind::Swipe);
        assert_eq!(g.fingers, Some(3));
        assert_eq!(g.directions, vec![poise_input::GestureDirection::Right]);
        assert!(!g.exact);
        assert!(cfg.gesture_bindings[1].exact);
        assert_eq!(cfg.gesture_bindings[2].fingers, None);
        assert!(matches!(
            cfg.gesture_bindings[2].action,
            InputAction::Spawn(ref s) if s == "overview"
        ));
        assert_eq!(
            cfg.input.shortcuts_inhibitor,
            ShortcutsInhibitorPolicy::Disable
        );
        let lock = cfg
            .custom_keybindings
            .iter()
            .find(|b| b.key == "l")
            .unwrap();
        assert!(lock.inhibited);
        let kill = cfg
            .custom_keybindings
            .iter()
            .find(|b| b.key == "q")
            .unwrap();
        assert!(!kill.inhibited);

        let block = parse_sway_config("seat seat0 {\n  shortcuts_inhibitor enable\n}\n");
        assert_eq!(
            block.input.shortcuts_inhibitor,
            ShortcutsInhibitorPolicy::Enable
        );
    }

    #[test]
    fn parses_sway_output_directives_single_line_and_block() {
        let cfg = parse_sway_config(
            r#"
output eDP-1 mode 2880x1800@120Hz scale 1.75 pos 0 0
output "DP-1" {
  mode 3840x2160@60.000Hz
  position 1646 0
  transform 90
  adaptive_sync on
  bg /tmp/wall.png fill
}
output HDMI-A-1 disable
output * scale 1
bindswitch --reload --locked lid:on output eDP-1 disable
bindswitch --reload --locked lid:off output eDP-1 enable
"#,
        );
        let edp = cfg.output_config("eDP-1").expect("eDP-1");
        assert_eq!(edp.scale, Some(1.75));
        assert_eq!(edp.position, Some((0, 0)));
        let mode = edp.mode.expect("mode");
        assert_eq!(
            (mode.width, mode.height, mode.refresh_mhz),
            (2880, 1800, Some(120_000))
        );
        let dp = cfg.output_config("DP-1").expect("DP-1");
        assert_eq!(dp.position, Some((1646, 0)));
        assert_eq!(dp.transform, Some(poise_wm::OutputTransform::Rotate90));
        assert_eq!(dp.adaptive_sync, Some(true));
        assert_eq!(dp.scale, Some(1.0));
        assert!(!cfg.output_config("HDMI-A-1").expect("hdmi").is_enabled());
        assert_eq!(
            cfg.wallpaper.path.as_deref(),
            Some(std::path::Path::new("/tmp/wall.png"))
        );
        assert_eq!(cfg.switch_bindings.len(), 2);
        let lid_on = cfg
            .build_keymap()
            .lookup_switch("lid:on", false)
            .into_iter()
            .next()
            .map(|b| b.commands.clone())
            .expect("lid:on binding");
        assert_eq!(
            lid_on,
            vec![poise_wm::WmCommand::OutputConfig {
                target: "eDP-1".into(),
                directives: vec![poise_wm::OutputDirective::Disable],
            }]
        );
    }

    #[test]
    fn parses_arbitrary_for_window_hide_lone_tab_and_glass_tab_strip() {
        let cfg = parse_sway_config(
            r#"
hide_lone_tab on
for_window [app_id="foot" floating] resize set 800 600, move position center, blur disable, shadows disable
for_window [title="^PiP$"] move container to workspace 3, sticky enable, mark pip
layer_effects "tab-strip" {
  liquid_glass enable;
  liquid_glass_surface squircle;
  liquid_glass_fill_key #32302f;
  liquid_glass_fill_key_alpha 0.50;
  corner_radius 14;
}
"#,
        );
        assert!(cfg.appearance.hide_lone_tab);
        let roundtrip = PoiseConfig::from_toml(&cfg.to_toml_string()).expect("toml round trip");
        assert!(roundtrip.appearance.hide_lone_tab);

        assert_eq!(cfg.window_rules.len(), 2);
        let r0 = &cfg.window_rules[0];
        assert_eq!(r0.app_id.as_deref(), Some("foot"));
        assert!(r0.criteria.as_ref().is_some_and(|c| c.floating));
        assert_eq!(
            r0.command.as_deref(),
            Some("resize set 800 600, move position center, blur disable, shadows disable")
        );

        let r1 = &cfg.window_rules[1];
        assert_eq!(r1.title.as_deref(), Some("^PiP$"));
        assert_eq!(r1.sticky, Some(true));
        assert_eq!(
            r1.command.as_deref(),
            Some("move container to workspace 3, sticky enable, mark pip")
        );

        let tab_fx = cfg
            .layer_effects
            .get("tab-strip")
            .expect("tab-strip glass material");
        assert!(tab_fx.liquid_glass);
        assert_eq!(tab_fx.corner_radius, 14.0);
        assert_eq!(tab_fx.fill_key, "#32302f");

        assert!(
            !parse_sway_config("hide_lone_tab off")
                .appearance
                .hide_lone_tab
        );
    }
}
