//! The settings of somebody who has no config: keys for the programs that are installed, as a
//! text in sway's syntax that `poise --default-config` prints for a config of one's own.

use std::path::Path;

use poise_input::Modifiers;

use crate::{Keymap, PoiseConfig, sway::parse_sway_config};

const TEMPLATE: &str = include_str!("first_run.conf");

/// A command and all that it needs: programs on `PATH`, and files by their full path.
type Choice = (&'static str, &'static [&'static str]);

/// What the template names in braces. The first command that has all it needs is used; a line
/// without one is commented out.
const ROLES: [(&str, &[Choice]); 11] = [
    (
        "terminal",
        &[
            ("foot", &["foot"]),
            ("alacritty", &["alacritty"]),
            ("kitty", &["kitty"]),
            ("ghostty", &["ghostty"]),
            ("wezterm", &["wezterm"]),
            ("konsole", &["konsole"]),
            ("gnome-terminal", &["gnome-terminal"]),
            ("xterm", &["xterm"]),
        ],
    ),
    (
        "launcher",
        &[
            ("fuzzel", &["fuzzel"]),
            ("wofi --show drun", &["wofi"]),
            ("rofi -show drun", &["rofi"]),
            ("tofi-drun --drun-launch=true", &["tofi-drun"]),
            ("bemenu-run", &["bemenu-run"]),
            ("wmenu-run", &["wmenu-run"]),
        ],
    ),
    // Without its PAM file a locker takes no password, and the session cannot be unlocked.
    (
        "lock",
        &[
            ("swaylock -f", &["swaylock", "/etc/pam.d/swaylock"]),
            ("gtklock -d", &["gtklock", "/etc/pam.d/gtklock"]),
        ],
    ),
    (
        "louder",
        &[
            (
                "wpctl set-volume -l 1 @DEFAULT_AUDIO_SINK@ 5%+",
                &["wpctl"],
            ),
            ("pactl set-sink-volume @DEFAULT_SINK@ +5%", &["pactl"]),
        ],
    ),
    (
        "quieter",
        &[
            ("wpctl set-volume @DEFAULT_AUDIO_SINK@ 5%-", &["wpctl"]),
            ("pactl set-sink-volume @DEFAULT_SINK@ -5%", &["pactl"]),
        ],
    ),
    (
        "mute",
        &[
            ("wpctl set-mute @DEFAULT_AUDIO_SINK@ toggle", &["wpctl"]),
            ("pactl set-sink-mute @DEFAULT_SINK@ toggle", &["pactl"]),
        ],
    ),
    (
        "mute_microphone",
        &[
            ("wpctl set-mute @DEFAULT_AUDIO_SOURCE@ toggle", &["wpctl"]),
            ("pactl set-source-mute @DEFAULT_SOURCE@ toggle", &["pactl"]),
        ],
    ),
    (
        "brighter",
        &[
            ("brightnessctl set 5%+", &["brightnessctl"]),
            ("light -A 5", &["light"]),
        ],
    ),
    (
        "darker",
        &[
            // Never quite dark.
            ("brightnessctl --min-value=1 set 5%-", &["brightnessctl"]),
            ("light -U 5", &["light"]),
        ],
    ),
    ("screenshot", &[("grim", &["grim"])]),
    (
        "screenshot_part",
        &[(
            "grim -g \"$(slurp)\" - | wl-copy",
            &["grim", "slurp", "wl-copy"],
        )],
    ),
];

/// The keys that the note on the first screen names, as it writes them, and what they do.
const SHOWN: [(Modifiers, &str, &str, &str); 7] = [
    (Modifiers::SUPER, "return", "Super + Return", "Terminal"),
    (Modifiers::SUPER, "d", "Super + D", "Start a program"),
    (Modifiers::SUPER, "q", "Super + Q", "Close the window"),
    (Modifiers::SUPER, "tab", "Super + Tab", "See all workspaces"),
    (
        Modifiers::SUPER,
        "1",
        "Super + 1 to 9",
        "Go to a workspace",
    ),
    (Modifiers::SUPER, "escape", "Super + Escape", "Lock the screen"),
    (
        Modifiers::SUPER_SHIFT,
        "e",
        "Super + Shift + E",
        "Log out",
    ),
];

/// The key that opens a terminal, by its name in [`SHOWN`].
pub const TERMINAL_KEY: &str = "Super + Return";

fn is_here(what: &str) -> bool {
    if what.starts_with('/') {
        return Path::new(what).exists();
    }
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(what).is_file()))
}

fn command_for(role: &str, has: &impl Fn(&str) -> bool) -> Option<&'static str> {
    let (_, choices) = ROLES.iter().find(|(name, _)| *name == role)?;
    let found = choices
        .iter()
        .find(|(_, needs)| needs.iter().all(|n| has(n)));
    found.map(|(command, _)| *command)
}

/// The config for a computer that `has` these programs and files.
fn text_for(has: &impl Fn(&str) -> bool) -> String {
    let mut out = String::with_capacity(TEMPLATE.len());
    for line in TEMPLATE.lines() {
        let role = line
            .split_once('{')
            .and_then(|(before, rest)| Some((before, rest.split_once('}')?.0)));
        match role.map(|(before, role)| (before, role, command_for(role, has))) {
            None => out.push_str(line),
            Some((before, _, Some(command))) => {
                out.push_str(before);
                out.push_str(command);
            }
            Some((before, role, None)) => {
                let role = role.replace('_', " ");
                out.push_str(&format!("# {before}<no program for: {role}>"));
            }
        }
        out.push('\n');
    }
    out
}

/// What `poise --default-config` prints: the config of somebody without one, on this computer.
#[must_use]
pub fn default_config_text() -> String {
    text_for(&is_here)
}

/// The keys to tell a newcomer about, and what they do: those that `keymap` has.
#[must_use]
pub fn keys_to_show(keymap: &Keymap) -> Vec<(&'static str, &'static str)> {
    let bound = |modifiers: Modifiers, key: &str| {
        let mut bindings = keymap.bindings.iter();
        bindings.any(|b| b.mode == "default" && b.modifiers == modifiers && b.key == key)
    };
    let shown = SHOWN.iter().filter(|(m, key, ..)| bound(*m, key));
    shown.map(|&(_, _, name, does)| (name, does)).collect()
}

impl PoiseConfig {
    /// The settings of somebody who has no config.
    #[must_use]
    pub fn first_run() -> Self {
        Self::first_run_with(&is_here)
    }

    fn first_run_with(has: &impl Fn(&str) -> bool) -> Self {
        let text = text_for(has);
        let mut config = parse_sway_config(&text);
        if let Some(terminal) = command_for("terminal", has) {
            config.terminal = terminal.to_string();
        }
        config.first_run = Some(text);
        config
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::InputAction;

    fn key(config: &PoiseConfig, modifiers: Modifiers, key: &str) -> Option<InputAction> {
        let mut bindings = config.custom_keybindings.iter().rev();
        let found = bindings.find(|b| b.modifiers == modifiers && b.key == key);
        found.map(|b| b.action.clone())
    }

    #[test]
    fn every_line_is_right_with_every_program_and_with_none() {
        for has in [true, false] {
            let config = PoiseConfig::first_run_with(&|_| has);
            assert_eq!(config.parse_warnings, []);
            config.validate().expect("valid");
            assert!(!config.first_run.expect("the text").contains('{'));
        }
        for role in TEMPLATE.split('{').skip(1) {
            let role = role.split_once('}').expect("its end").0;
            assert!(ROLES.iter().any(|(name, _)| *name == role), "{role}");
        }
    }

    #[test]
    fn a_key_starts_what_is_installed() {
        let config = PoiseConfig::first_run_with(&|p| ["kitty", "rofi", "wpctl"].contains(&p));
        let spawns = |m, k| match key(&config, m, k) {
            Some(InputAction::Spawn(command)) => Some(command),
            _ => None,
        };
        assert_eq!(config.terminal, "kitty");
        let terminal = spawns(Modifiers::SUPER, "return");
        assert_eq!(terminal.as_deref(), Some("kitty"));
        let launcher = spawns(Modifiers::SUPER, "d");
        assert_eq!(launcher.as_deref(), Some("rofi -show drun"));
        assert!(spawns(Modifiers::NONE, "xf86audioraisevolume").is_some());
        assert_eq!(spawns(Modifiers::NONE, "xf86monbrightnessup"), None);
        let names: Vec<_> = keys_to_show(&config.build_keymap())
            .iter()
            .map(|(name, _)| *name)
            .collect();
        assert!(names.contains(&TERMINAL_KEY), "{names:?}");
        assert!(!names.contains(&"Super + Escape"), "{names:?}");
    }

    /// Nobody could unlock it.
    #[test]
    fn no_key_locks_the_screen_without_a_way_to_check_the_password() {
        let locks = |has: &dyn Fn(&str) -> bool| {
            key(
                &PoiseConfig::first_run_with(&|p| has(p)),
                Modifiers::SUPER,
                "escape",
            )
        };
        assert_eq!(locks(&|p| p == "swaylock"), None);
        assert!(locks(&|p| p.ends_with("swaylock")).is_some());
    }

    /// Everybody who had no config keeps the look and the settings there were.
    #[test]
    fn only_keys_and_colours_differ_from_the_built_in_settings() {
        let mut config = PoiseConfig::first_run_with(&|_| true);
        let plain = PoiseConfig::default();
        let look = config.appearance.for_look(crate::LookKind::Edge);
        let titles = look.titles.expect("colours");
        let ring = plain.appearance.focused_border.to_linear_rgba().to_srgba();
        let ours = titles.focused.child_border;
        for (ours, ring) in [(ours.r, ring.r), (ours.g, ring.g), (ours.b, ring.b)] {
            assert!((ours - ring).abs() < 1.0 / 255.0, "{ours} is not {ring}");
        }
        config.appearance.titles = None;
        config.custom_keybindings.clear();
        config.first_run = None;
        config.terminal.clone_from(&plain.terminal);
        config.appearance = config.appearance.for_look(crate::LookKind::Edge);
        let mut want = plain;
        want.appearance = want.appearance.for_look(crate::LookKind::Edge);
        want.floating_modifier = config.floating_modifier;
        assert_eq!(config, want);
    }
}
