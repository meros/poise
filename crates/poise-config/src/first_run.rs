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
            ("wpctl set-volume -l 1 @DEFAULT_AUDIO_SINK@ 5%+", &["wpctl"]),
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

const SUPER_CTRL: Modifiers = Modifiers {
    ctrl: true,
    ..Modifiers::SUPER
};

/// The keys that the note on the first screen may name, as it writes them.
const SHOWN: [(Modifiers, &str, &str); 8] = [
    (Modifiers::SUPER, "return", TERMINAL_KEY),
    (Modifiers::SUPER, "d", "Super + D"),
    (Modifiers::SUPER, "q", "Super + Q"),
    (Modifiers::SUPER, "tab", "Super + Tab"),
    (Modifiers::SUPER, "1", "Super + 1 to 9"),
    (SUPER_CTRL, "l", "Super + Ctrl + L"),
    (Modifiers::SUPER_SHIFT, "e", "Super + Shift + E"),
    (Modifiers::SUPER, "f1", "Super + F1"),
];

/// What the command of a key does, by how it starts; the words for a newcomer. The last ones are
/// of Posture, the desktop shell that is made with Poise: its key file takes some of these keys.
const SAYS: [(&str, &str); 10] = [
    ("kill", "Close the window"),
    ("poise_overview", "See all workspaces"),
    ("workspace", "Go to a workspace"),
    ("exit", "Log out"),
    ("exec loginctl lock-session", "Lock the screen"),
    ("nop posture toggle", "Start a program"),
    ("nop posture launcher", "Start a program"),
    ("nop posture jump step", "Switch workspace"),
    ("nop posture page logout", "Log out"),
    ("nop posture keybinds", "See all keys"),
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

/// Stands for the `input` block of [`crate::system_keyboard`] in the template.
const KEYBOARD: &str = "<keyboard>";

/// The config for a computer that `has` these programs and files, and this `keyboard`.
fn text_for(has: &impl Fn(&str) -> bool, keyboard: Option<&str>) -> String {
    let keyboard = keyboard.unwrap_or("# input type:keyboard xkb_layout us\n");
    let mut out = String::with_capacity(TEMPLATE.len());
    for line in TEMPLATE.lines() {
        if line == KEYBOARD {
            out.push_str(keyboard);
            continue;
        }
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
    text_for(&is_here, crate::system_keyboard::block().as_deref())
}

/// What a key with this command does, in words for a newcomer; `None` for a command without any.
fn what_it_does(command: &str) -> Option<String> {
    let begins = |with: &str| {
        let rest = command.strip_prefix(with);
        rest.is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
    };
    if let Some((_, says)) = SAYS.iter().find(|(with, _)| begins(with)) {
        return Some((*says).to_string());
    }
    let program = command.strip_prefix("exec ")?.trim_start();
    for (role, says) in [
        ("terminal", "Terminal"),
        ("launcher", "Start a program"),
        ("lock", "Lock the screen"),
    ] {
        let choices = ROLES.iter().find(|(name, _)| *name == role);
        if choices.is_some_and(|(_, all)| all.iter().any(|(c, _)| *c == program)) {
            return Some(says.to_string());
        }
    }
    let name = program.split_whitespace().find(|w| !w.starts_with('-'))?;
    let name = name.rsplit('/').next().unwrap_or(name);
    Some(format!("Start {name}"))
}

/// The keys to tell a newcomer about, and what they do in `keymap`, which may have the keys of
/// another package too (`/etc/poise/config.d`).
#[must_use]
pub fn keys_to_show(keymap: &Keymap) -> Vec<(&'static str, String)> {
    let does = |modifiers: Modifiers, key: &str| {
        // The last binding of a key counts.
        let mut bindings = keymap.bindings.iter().rev();
        let found =
            bindings.find(|b| b.mode == "default" && b.modifiers == modifiers && b.key == key)?;
        what_it_does(&found.raw_command)
    };
    let shown = SHOWN.iter();
    shown
        .filter_map(|&(modifiers, key, name)| Some((name, does(modifiers, key)?)))
        .collect()
}

impl PoiseConfig {
    /// The settings of somebody who has no config.
    #[must_use]
    pub fn first_run() -> Self {
        Self::first_run_from(default_config_text(), &is_here)
    }

    fn first_run_from(text: String, has: &impl Fn(&str) -> bool) -> Self {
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

    impl PoiseConfig {
        fn first_run_with(has: &impl Fn(&str) -> bool) -> Self {
            Self::first_run_from(text_for(has, None), has)
        }
    }

    #[test]
    fn the_layout_of_the_computer_is_in_the_text() {
        let text = text_for(
            &|_| true,
            Some("input type:keyboard {\n    xkb_layout se\n}\n"),
        );
        let config = PoiseConfig::first_run_from(text, &|_| true);
        assert_eq!(config.parse_warnings, []);
        assert_eq!(config.input.xkb_layout, "se");
        assert!(
            config
                .first_run
                .expect("the text")
                .contains("xkb_layout se")
        );
    }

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
            let text = config.first_run.expect("the text");
            assert!(!text.contains('{') && !text.contains(KEYBOARD));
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
        assert!(!names.contains(&"Super + Ctrl + L"), "{names:?}");
    }

    /// The keys of the note, with `more` lines after those of Poise.
    fn note(more: &str) -> Vec<(&'static str, String)> {
        let text = format!("{}\n{more}", text_for(&|_| true, None));
        keys_to_show(&parse_sway_config(&text).build_keymap())
    }

    fn says(note: &[(&'static str, String)], key: &str) -> Option<String> {
        let row = note.iter().find(|(name, _)| *name == key);
        row.map(|(_, does)| does.clone())
    }

    #[test]
    fn the_note_says_what_poises_own_keys_do() {
        let note = note("");
        let rows: Vec<_> = note.iter().map(|(key, does)| (*key, &**does)).collect();
        let want = [
            ("Super + Return", "Terminal"),
            ("Super + D", "Start a program"),
            ("Super + Q", "Close the window"),
            ("Super + Tab", "See all workspaces"),
            ("Super + 1 to 9", "Go to a workspace"),
            ("Super + Ctrl + L", "Lock the screen"),
            ("Super + Shift + E", "Log out"),
        ];
        assert_eq!(rows, want);
    }

    #[test]
    fn the_note_follows_the_keys_of_another_package() {
        // As in the key file that Posture installs.
        let with_posture = note(
            "bindsym --no-warn Mod4+d nop posture toggle
             bindsym --no-warn Mod4+F1 nop posture keybinds
             bindsym --no-warn --no-repeat Mod4+Tab nop posture jump step
             bindsym --no-warn --inhibited Mod4+Ctrl+l exec loginctl lock-session
             bindsym --no-warn Mod4+Shift+e nop posture page logout",
        );
        let row = |key| says(&with_posture, key);
        assert_eq!(row("Super + Tab").as_deref(), Some("Switch workspace"));
        assert_eq!(row("Super + F1").as_deref(), Some("See all keys"));
        assert_eq!(row("Super + D").as_deref(), Some("Start a program"));
        assert_eq!(row("Super + Ctrl + L").as_deref(), Some("Lock the screen"));
        assert_eq!(row("Super + Shift + E").as_deref(), Some("Log out"));
        // One that Poise does not know: the program's name, or no row, and never a guess.
        let other = note(
            "bindsym Mod4+Return exec /opt/bin/my-terminal --new
             bindsym Mod4+Tab nop other shell",
        );
        assert_eq!(
            says(&other, TERMINAL_KEY).as_deref(),
            Some("Start my-terminal")
        );
        assert_eq!(says(&other, "Super + Tab"), None);
    }

    /// Nobody could unlock it.
    #[test]
    fn no_key_locks_the_screen_without_a_way_to_check_the_password() {
        let locks = |has: &dyn Fn(&str) -> bool| {
            key(&PoiseConfig::first_run_with(&|p| has(p)), SUPER_CTRL, "l")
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
        // The same ring, as checked above, written as a hex colour.
        want.appearance.focused_border = config.appearance.focused_border;
        assert_eq!(config, want);
    }
}
