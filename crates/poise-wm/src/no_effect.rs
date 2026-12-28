//! Commands that sway configs have and that Poise does not, or not fully, do.
//!
//! In a config they are a warning, because the config was written for sway too. As a command, what
//! does nothing at all fails, and what does a part succeeds with a `warning` in the reply, so that
//! nobody looks for an effect that is not there.

use crate::command::{parse_criteria_prefix, split_shell_tokens, split_unquoted};
use crate::glass::{LayerEffects, LayerEffectsError};
use poise_types::PartStyles;

use crate::output::{is_unsupported_output_setting, split_output_directives};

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

impl NoEffect {
    /// As the reply to a command.
    #[must_use]
    pub fn as_error(&self) -> String {
        format!("`{}` {self}", self.what)
    }
}

/// `default_border normal`.
pub const BORDER_NORMAL: NoEffect = NoEffect {
    what: "default_border normal",
    instead: "a tile has no title bar, but in the look `retro`",
};

/// `border csd`, also in `default_border` and `default_floating_border`.
pub const BORDER_CSD: NoEffect = NoEffect {
    what: "border csd",
    instead: "it is read as `normal`, and the app says who draws its title bar",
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
pub(crate) const X11_CRITERIA: NoEffect = NoEffect {
    what: "[instance] and [id]",
    instead: "X11 instances and window ids are not known, so these criteria match no window",
};

/// `layer_effects <namespace>` with a name that is no effect. It succeeds, as in SwayFX: Posture
/// takes a failure for "the compositor knows `motion`" and then leaves its panels still.
const UNKNOWN_EFFECT: NoEffect = NoEffect {
    what: "layer_effects",
    instead: "an effect in the command is not known, so none of them is used",
};

/// `poise_style` with a part or a property that is not known: a panel may be newer than Poise.
pub const UNKNOWN_STYLE: NoEffect = NoEffect {
    what: "poise_style",
    instead: "a part or a property in the command is not known, so it is skipped",
};

const PART_OF_OUTPUT: NoEffect = NoEffect {
    what: "part of an output command",
    instead: "a setting in it is not supported",
};

const CONFIG_ONLY: &str = "it is read from the config file only, so change it there and reload";
const UNSUPPORTED: &str = "it is not supported";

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

/// Whether a `title_format` asks for more than a fixed text. `%title` alone is the window's own
/// title, which it has without one.
pub(crate) fn has_title_placeholder(format: &str) -> bool {
    format != "%title" && PLACEHOLDERS.iter().any(|p| format.contains(p))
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
        if !assign {
            let of = |segment: &str| nothing_of(segment).or_else(|| part_of(segment));
            found.extend(split_unquoted(rest, ',').into_iter().filter_map(of));
        }
    }
    found
}

/// What makes the command do nothing at all. It is then [`crate::WmCommand::NoEffect`], which
/// fails: in a config it is a warning.
pub(crate) fn nothing_of(segment: &str) -> Option<NoEffect> {
    let tokens = split_shell_tokens(segment);
    let words: Vec<&str> = tokens.iter().map(String::as_str).collect();
    let (head, args) = words.split_first()?;
    let of = |what, instead| Some(NoEffect { what, instead });
    match (head.to_ascii_lowercase().as_str(), args) {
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
        ("seat", [_, "xcursor_theme" | "shortcuts_inhibitor", ..]) => of("seat", CONFIG_ONLY),
        (
            "seat",
            [
                _,
                "attach" | "fallback" | "idle_inhibit" | "idle_wake" | "keyboard_grouping"
                | "pointer_constraint",
                ..,
            ]
            | [_, "cursor", "press" | "release", ..],
        ) => of(
            "seat",
            "only `cursor move`, `cursor set` and `hide_cursor` work as commands",
        ),
        ("output", [_, settings @ ..])
            if !settings.is_empty()
                && split_output_directives(settings)
                    .iter()
                    .all(|group| is_unsupported_output_setting(group[0])) =>
        {
            Some(PART_OF_OUTPUT)
        }
        ("layer_effects", [_, effects @ ..]) => {
            let effects = effects.join(" ");
            let items = effects.split(';').filter(|item| !item.trim().is_empty());
            let dropped = layer_effects_without_effect(&effects);
            dropped
                .first()
                .copied()
                .filter(|_| dropped.len() == items.count())
        }
        ("inhibit_idle", _) => of("inhibit_idle", UNSUPPORTED),
        ("max_render_time", _) => of("max_render_time", UNSUPPORTED),
        ("allow_tearing", _) => of("allow_tearing", UNSUPPORTED),
        ("shortcuts_inhibitor", _) => of(
            "shortcuts_inhibitor for one window",
            "it is set for all windows, with `seat * shortcuts_inhibitor` in the config file",
        ),
        // `client.placeholder` and `client.background` have no effect in sway either.
        _ => None,
    }
}

/// What in a command has no effect, while the rest of it has.
pub(crate) fn part_of(segment: &str) -> Option<NoEffect> {
    let tokens = split_shell_tokens(segment);
    let words: Vec<&str> = tokens.iter().map(String::as_str).collect();
    let (head, args) = words.split_first()?;
    match (head.to_ascii_lowercase().as_str(), args) {
        ("border", ["csd", ..]) => Some(BORDER_CSD),
        ("output", [_, "bg" | "background", _, _, _, ..]) => Some(BACKGROUND_FALLBACK),
        ("output", [_, "bg" | "background" | "power" | "dpms", ..]) => None,
        ("output", [_, "transform", _, "clockwise" | "anticlockwise", ..]) => {
            Some(TRANSFORM_DIRECTION)
        }
        ("output", [_, settings @ ..]) => split_output_directives(settings)
            .iter()
            .any(|group| is_unsupported_output_setting(group[0]))
            .then_some(PART_OF_OUTPUT),
        ("layer_effects", [_, effects @ ..]) => {
            let effects = effects.join(" ");
            match LayerEffects::default().apply_directives(&effects) {
                Err(LayerEffectsError::Unknown(_)) => Some(UNKNOWN_EFFECT),
                _ => layer_effects_without_effect(&effects).first().copied(),
            }
        }
        ("poise_style", [selector, items @ ..]) if !items.is_empty() => {
            let read = PartStyles::default().apply(selector, &items.join(" "));
            matches!(read, Ok(Some(_))).then_some(UNKNOWN_STYLE)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::parse_sway_commands;

    fn whats(commands: &str) -> Vec<&'static str> {
        without_effect(commands).iter().map(|n| n.what).collect()
    }

    #[test]
    fn a_command_with_no_or_only_part_of_its_effect_is_reported() {
        for (line, what) in [
            ("border csd", "border csd"),
            ("urgent deny", "urgent deny"),
            ("workspace 2 output DP-1", "workspace <name> output"),
            ("seat * idle_inhibit keyboard", "seat"),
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
            "border normal 3",
            "border pixel 3, opacity 0.9, corner_radius 4",
            "poise_edge lines off",
            "urgent allow",
            "title_format \"🎵 Spotify\"",
            "for_window [title=\"Picture in picture\"] floating enable, sticky enable, border none",
            "seat - cursor move 10 0",
            "input type:touchpad tap enabled",
            "input * xkb_switch_layout next",
            "workspace number 3 output x",
            "exec 'notify; border csd, opacity 1'",
            "output * power off",
            "output X scale 2 position 0 0",
            "output X transform 90",
            "layer_effects bar 'shadows disable; liquid_glass_debug 0'",
            "layer_effects bar 'blur enable; corner_radius 8'",
            "blur enable, shadows disable",
            "client.focused #112233 #112233 #ffffff",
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

    /// What does nothing fails and says why, and the commands after it run.
    #[test]
    fn what_does_nothing_is_a_failure() {
        for line in [
            "inhibit_idle open",
            "max_render_time 5",
            "allow_tearing yes",
            "shortcuts_inhibitor disable",
            "urgent deny",
            "title_format \"[X] %title\"",
            "seat * idle_inhibit keyboard",
            "seat * xcursor_theme Adwaita",
            "workspace 2 output DP-1",
            "output X subpixel rgb",
            "layer_effects bar 'shadows on'",
        ] {
            let mut wm = crate::WmState::new();
            wm.add_output("O", poise_math::Rect::new(0.0, 0.0, 800.0, 600.0), 1.0);
            wm.open_window("a", "a");
            let outcomes = wm
                .run_commands_told(&format!("{line}; gaps inner current set 5"))
                .1;
            assert_eq!(outcomes.len(), 2, "{line}");
            let error = outcomes[0].result.as_ref().expect_err(line).to_string();
            assert!(
                error.contains("has no effect in Poise: "),
                "{line}: {error}"
            );
            assert_eq!(outcomes[1].result, Ok(()), "{line}");
        }
    }

    #[test]
    fn what_does_a_part_succeeds_with_a_warning() {
        let mut wm = crate::WmState::new();
        wm.add_output("O", poise_math::Rect::new(0.0, 0.0, 800.0, 600.0), 1.0);
        wm.open_window("a", "a");
        let mut told = |line: &str| wm.run_commands_told(line).1.remove(0);
        for (line, part) in [
            ("border csd 3", "read as `normal`"),
            ("output O scale 1 subpixel rgb", "not supported"),
            ("output O bg /dev/null fit #102030", "default colour"),
            ("layer_effects bar 'blur on; shadows on'", "layer surfaces"),
            ("for_window [app_id=x] inhibit_idle open", "`inhibit_idle`"),
        ] {
            let outcome = told(line);
            assert_eq!(outcome.result, Ok(()), "{line}");
            let warning = outcome.warning.expect(line);
            assert!(warning.contains(part), "{line}: {warning}");
        }
        assert_eq!(told("border none").warning, None);
        // Nothing of a command with a mistake is done.
        for line in [
            "output O scale 2 sparkle 1",
            "layer_effects bar 'blur perhaps'",
        ] {
            assert!(told(line).result.is_err(), "{line}");
        }
    }

    /// Posture's question, word for word: a failure means that the compositor slides the panels.
    #[test]
    fn an_unknown_layer_effect_succeeds_with_a_warning_and_changes_nothing() {
        let mut wm = crate::WmState::new();
        wm.run_commands("layer_effects bar 'blur on'");
        let before = wm.layer_effects.clone();
        for line in [
            "layer_effects \"posture-motion-probe\" \"motion probe\"",
            "layer_effects bar 'blur off; motion slide top 40'",
        ] {
            let (events, outcomes) = wm.run_commands_told(line);
            assert_eq!(outcomes[0].result, Ok(()), "{line}");
            let warning = outcomes[0].warning.as_deref().expect(line);
            assert!(warning.contains("not known"), "{line}: {warning}");
            assert!(events.is_empty(), "{line}: {events:?}");
            assert_eq!(wm.layer_effects, before, "{line}");
        }
    }
}
