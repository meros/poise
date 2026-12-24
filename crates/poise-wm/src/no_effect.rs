//! Commands that sway configs have and Poise reads without an error, but does not (fully) do.
//!
//! The command still succeeds, because the config or script around it must go on. This says what
//! to write in the log, so that nobody looks for an effect that is not there.

use crate::LayerEffects;
use crate::command::{parse_criteria_prefix, split_shell_tokens, split_unquoted};
use crate::output::{parse_output_directive, split_output_directives};

/// One thing that is read and has no effect. Say it once per `what`, not per line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoEffect {
    /// The setting or command, as the user writes it.
    pub what: &'static str,
    /// What Poise does instead.
    pub instead: &'static str,
}

impl std::fmt::Display for NoEffect {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "has no effect in Poise: {}", self.instead)
    }
}

/// `border normal|csd`, also in `default_border` and `default_floating_border`.
pub const BORDER_NORMAL: NoEffect = NoEffect {
    what: "border normal",
    instead: "`normal` and `csd` are read as `pixel`",
};

/// `output <name> bg <file> <mode> <colour>`.
pub const BACKGROUND_FALLBACK: NoEffect = NoEffect {
    what: "fallback colour of output bg",
    instead: "the space that the picture leaves free keeps the default colour",
};

/// `output <name> transform <angle> clockwise|anticlockwise`.
pub const TRANSFORM_DIRECTION: NoEffect = NoEffect {
    what: "output transform clockwise|anticlockwise",
    instead: "the angle is set as it is, not added to the current one",
};

/// `[instance=...]` and `[id=...]`.
const X11_CRITERIA: NoEffect = NoEffect {
    what: "[instance] and [id]",
    instead: "X11 instances and window ids are not known, so these criteria match no window",
};

const CONFIG_ONLY: &str = "it is read from the config file only, so change it there and reload";
const UNSUPPORTED: &str = "it is not supported, ignored";

/// What in the effects of a `layer_effects` is read and dropped, when it is turned on.
#[must_use]
pub fn layer_effects_without_effect(effects: &str) -> Vec<NoEffect> {
    const OFF: [&str; 6] = ["disable", "disabled", "off", "no", "false", "0"];
    let dropped = |item: &str| {
        let mut words = item.split_whitespace();
        let what = match words.next()? {
            "shadows" => "layer_effects shadows",
            "blur_xray" => "layer_effects blur_xray",
            "liquid_glass_debug" => "layer_effects liquid_glass_debug",
            _ => return None,
        };
        (!OFF.contains(&words.next()?)).then_some(NoEffect {
            what,
            instead: "it is not supported for layer surfaces, ignored",
        })
    };
    effects.split(';').filter_map(dropped).collect()
}

/// The placeholders that sway fills in in a `title_format`.
const PLACEHOLDERS: [&str; 6] = [
    "%title",
    "%app_id",
    "%class",
    "%instance",
    "%shell",
    "%sandbox",
];

/// Whether a `title_format` asks for more than a fixed text.
pub(crate) fn has_title_placeholder(format: &str) -> bool {
    PLACEHOLDERS.iter().any(|p| format.contains(p))
}

/// What in `commands` (a command list, also with `for_window` or `assign` before it) has no
/// effect.
#[must_use]
pub fn without_effect(commands: &str) -> Vec<NoEffect> {
    let mut found = Vec::new();
    for group in split_unquoted(commands, ';') {
        let group = group.trim();
        let (keyword, after) = group.split_once(char::is_whitespace).unwrap_or((group, ""));
        let assign = keyword.eq_ignore_ascii_case("assign");
        let group = if assign || keyword.eq_ignore_ascii_case("for_window") {
            after
        } else {
            group
        };
        let rest = match parse_criteria_prefix(group) {
            Ok(Some((criteria, rest))) => {
                if criteria.instance.is_some() || criteria.id.is_some() {
                    found.push(X11_CRITERIA);
                }
                rest
            }
            Ok(None) => group,
            Err(_) => continue,
        };
        if keyword.eq_ignore_ascii_case("layer_effects") {
            let words = split_shell_tokens(group);
            let effects = words.get(2..).unwrap_or_default().join(" ");
            found.extend(layer_effects_without_effect(&effects));
        }
        if !assign {
            found.extend(split_unquoted(rest, ',').into_iter().filter_map(command));
        }
    }
    found
}

fn command(segment: &str) -> Option<NoEffect> {
    let tokens = split_shell_tokens(segment);
    let words: Vec<&str> = tokens.iter().map(String::as_str).collect();
    let (head, args) = words.split_first()?;
    let of = |what, instead| Some(NoEffect { what, instead });
    match (head.to_ascii_lowercase().as_str(), args) {
        ("border", ["normal" | "csd", ..]) => Some(BORDER_NORMAL),
        ("border", ["pixel", _, ..]) => of(
            "border pixel <width>",
            "the width is that of default_border or default_floating_border",
        ),
        ("border", ["toggle", ..]) => of("border toggle", "it only turns the border on"),
        ("title_format", format) if has_title_placeholder(&format.join(" ")) => of(
            "title_format with %title and the like",
            "only a fixed text is used, so the window keeps its own title",
        ),
        ("urgent", ["deny"]) => of("urgent deny", "every window may ask for attention"),
        ("workspace", ["--no-auto-back-and-forth", _, "output", _, ..] | [_, "output", _, ..])
            if args[0] != "number" =>
        {
            of("workspace <name> output", CONFIG_ONLY)
        }
        ("seat", [_, "cursor", "move" | "set", ..]) => None,
        ("seat", _) => of(
            "seat",
            "only `cursor move` and `cursor set` work as commands",
        ),
        ("output", [_, setting, args @ ..]) => match (*setting, args) {
            ("bg" | "background", [_, _, _, ..]) => Some(BACKGROUND_FALLBACK),
            ("bg" | "background" | "power" | "dpms", _) => None,
            ("transform", [_, "clockwise" | "anticlockwise", ..]) => Some(TRANSFORM_DIRECTION),
            _ => split_output_directives(&words[2..])
                .iter()
                .any(|group| parse_output_directive(group).is_none())
                .then_some(NoEffect {
                    what: "part of an output command",
                    instead: "a setting in it is not known or not supported; the others are used",
                }),
        },
        ("layer_effects", [_, effects @ ..])
            if LayerEffects::default()
                .apply_directives(&effects.join(" "))
                .is_err() =>
        {
            of(
                "layer_effects",
                "an effect in the command is not known, so none of them is used",
            )
        }
        ("input", _) => of("input", CONFIG_ONLY),
        ("corner_radius", _) => of("corner_radius", CONFIG_ONLY),
        ("shadow_blur_radius", _) => of("shadow_blur_radius", CONFIG_ONLY),
        ("shadow_color", _) => of("shadow_color", CONFIG_ONLY),
        ("shadow_inactive_color", _) => of("shadow_inactive_color", CONFIG_ONLY),
        ("shadow_offset", _) => of("shadow_offset", CONFIG_ONLY),
        ("blur_passes", _) => of("blur_passes", CONFIG_ONLY),
        ("blur_radius", _) => of("blur_radius", CONFIG_ONLY),
        ("blur_xray", _) => of("blur_xray", CONFIG_ONLY),
        ("blur_noise", _) => of("blur_noise", CONFIG_ONLY),
        ("blur_brightness", _) => of("blur_brightness", CONFIG_ONLY),
        ("blur_contrast", _) => of("blur_contrast", CONFIG_ONLY),
        ("blur_saturation", _) => of("blur_saturation", CONFIG_ONLY),
        ("animation_duration_ms", _) => of("animation_duration_ms", CONFIG_ONLY),
        ("default_border", _) => of("default_border", CONFIG_ONLY),
        ("default_floating_border", _) => of("default_floating_border", CONFIG_ONLY),
        (
            "client.focused" | "client.focused_inactive" | "client.unfocused" | "client.urgent",
            _,
        ) => of("client.*", CONFIG_ONLY),
        ("inhibit_idle", _) => of("inhibit_idle", UNSUPPORTED),
        ("opacity", _) => of("opacity", UNSUPPORTED),
        ("max_render_time", _) => of("max_render_time", UNSUPPORTED),
        ("shortcuts_inhibitor", _) => of(
            "shortcuts_inhibitor for one window",
            "it is set for all windows, with `seat * shortcuts_inhibitor` in the config file",
        ),
        // `client.placeholder` and `client.background` have no effect in sway either.
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::{WmCommand, parse_command_list, parse_sway_commands};

    fn whats(commands: &str) -> Vec<&'static str> {
        without_effect(commands).iter().map(|n| n.what).collect()
    }

    #[test]
    fn a_command_that_does_nothing_succeeds_and_is_reported() {
        for (line, what) in [
            ("border pixel 3", "border pixel <width>"),
            ("border normal", "border normal"),
            ("border csd", "border normal"),
            ("border toggle", "border toggle"),
            ("urgent deny", "urgent deny"),
            ("workspace 2 output DP-1", "workspace <name> output"),
            ("seat * hide_cursor 3000", "seat"),
            ("input * xkb_switch_layout next", "input"),
            ("opacity 0.9", "opacity"),
            ("inhibit_idle fullscreen", "inhibit_idle"),
            ("layer_effects bar 'shadows on'", "layer_effects shadows"),
            (
                "output X transform 90 clockwise",
                "output transform clockwise|anticlockwise",
            ),
            (
                "output X bg /a.png fit #102030",
                "fallback colour of output bg",
            ),
            ("output X scale 2 subpixel rgb", "part of an output command"),
            (
                "layer_effects bar 'blur enable; sparkle 3'",
                "layer_effects",
            ),
            ("[app_id=x instance=y] kill", "[instance] and [id]"),
            ("for_window [instance=y] border none", "[instance] and [id]"),
            (
                "for_window [shell=xwayland] title_format \"[X] %title\"",
                "title_format with %title and the like",
            ),
        ] {
            assert!(parse_sway_commands(line).is_ok(), "{line}");
            assert_eq!(whats(line), [what], "{line}");
        }
        assert_eq!(whats("assign [instance=y] 3"), ["[instance] and [id]"]);
    }

    #[test]
    fn a_command_that_works_is_not_reported() {
        for line in [
            "border none",
            "border pixel",
            "urgent allow",
            "title_format \"🎵 Spotify\"",
            "for_window [title=\"Picture in picture\"] floating enable, sticky enable, border none",
            "seat - cursor move 10 0",
            "workspace number 3 output x",
            "exec 'notify; border normal, opacity 1'",
            "output * power off",
            "output X scale 2 position 0 0",
            "output X transform 90",
            "layer_effects bar 'shadows disable; liquid_glass_debug 0'",
            "layer_effects bar 'blur enable; corner_radius 8'",
            "blur enable, shadows disable",
        ] {
            assert_eq!(whats(line), [""; 0], "{line}");
        }
    }

    /// A fixed text stands in for the title; `%title` would be shown as it is written.
    #[test]
    fn a_title_format_with_a_placeholder_leaves_the_title() {
        let mut wm = crate::WmState::new();
        wm.add_output("O", poise_math::Rect::new(0.0, 0.0, 800.0, 600.0), 1.0);
        let format = |wm: &crate::WmState| {
            let leaf = |c: &crate::Container| c.as_leaf().and_then(|w| w.title_format.clone());
            wm.containers.values().find_map(leaf)
        };
        wm.run_commands("for_window [app_id=\"a\"] title_format \"[X] %title\"");
        wm.open_window("a", "Own title");
        assert_eq!(format(&wm), None);
        wm.run_commands("title_format \"🎵 Spotify\"");
        assert_eq!(format(&wm).as_deref(), Some("🎵 Spotify"));
        wm.run_commands("title_format \"%title\"");
        assert_eq!(format(&wm), None);
    }

    /// The parser gives `Nop(None)` for what it reads and drops, so each of those is reported.
    #[test]
    fn nothing_is_dropped_in_silence() {
        for head in crate::command::READ_AND_DROPPED {
            let line = format!("{head} x");
            let (commands, error) = parse_command_list(&line);
            assert_eq!((commands, error), (vec![WmCommand::Nop(None)], None));
            let in_sway_too = ["client.placeholder", "client.background"].contains(&head);
            assert_eq!(without_effect(&line).is_empty(), in_sway_too, "{head}");
        }
    }
}
