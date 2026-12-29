//! The keyboard layout that the computer is set to, for somebody without a config: what they chose
//! when they installed the system, and what their login screen uses.

use std::path::Path;

/// Where systems keep it: systemd's `localectl` and NixOS, then Debian and Ubuntu.
const FILES: [&str; 2] = [
    "/etc/X11/xorg.conf.d/00-keyboard.conf",
    "/etc/default/keyboard",
];

/// Each setting in sway's syntax, and its names in `XKB_DEFAULT_*`, the X11 file and Debian's.
const SETTINGS: [(&str, [&str; 3]); 4] = [
    (
        "xkb_layout",
        ["XKB_DEFAULT_LAYOUT", "XkbLayout", "XKBLAYOUT"],
    ),
    (
        "xkb_variant",
        ["XKB_DEFAULT_VARIANT", "XkbVariant", "XKBVARIANT"],
    ),
    ("xkb_model", ["XKB_DEFAULT_MODEL", "XkbModel", "XKBMODEL"]),
    (
        "xkb_options",
        ["XKB_DEFAULT_OPTIONS", "XkbOptions", "XKBOPTIONS"],
    ),
];

/// An `input` block with the layout of this computer; `None` where nothing says which it is.
pub(crate) fn block() -> Option<String> {
    let from_env = |names: &[&str; 3]| std::env::var(names[0]).ok();
    block_of(&from_env).or_else(|| {
        FILES
            .iter()
            .filter_map(|file| std::fs::read_to_string(Path::new(file)).ok())
            .find_map(|text| block_of(&|names| in_file(&text, names)))
    })
}

fn block_of(value: &dyn Fn(&[&str; 3]) -> Option<String>) -> Option<String> {
    let lines: Vec<String> = SETTINGS
        .iter()
        .filter_map(|(setting, names)| Some((setting, value(names)?)))
        .filter(|(_, value)| is_plain(value))
        .map(|(setting, value)| format!("    {setting} {value}\n"))
        .collect();
    // The others mean nothing without a layout.
    lines
        .first()
        .filter(|line| line.contains("xkb_layout"))
        .map(|_| format!("input type:keyboard {{\n{}}}\n", lines.concat()))
}

/// `Option "XkbLayout" "se"` or `XKBLAYOUT="se"`.
fn in_file(text: &str, names: &[&str; 3]) -> Option<String> {
    text.lines().map(str::trim).find_map(|line| {
        if let Some(rest) = line.strip_prefix("Option") {
            let mut quoted = rest.split('"');
            let name = quoted.nth(1)?;
            return name
                .eq_ignore_ascii_case(names[1])
                .then(|| quoted.nth(1).map(str::to_string))?;
        }
        let (name, value) = line.split_once('=')?;
        (name.trim() == names[2]).then(|| value.trim().trim_matches(['"', '\'']).to_string())
    })
}

/// What XKB names consist of. Anything else would be a second word, or a line of its own.
fn is_plain(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_-+,:()/.".contains(c))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn from(text: &str) -> Option<String> {
        block_of(&|names| in_file(text, names))
    }

    #[test]
    fn the_file_of_localectl_and_nixos() {
        let text = r#"
Section "InputClass"
  Identifier "Keyboard catchall"
  MatchIsKeyboard "on"
  Option "XkbModel" "pc104"
  Option "XkbLayout" "se,us"
  Option "XkbOptions" "terminate:ctrl_alt_bksp,caps:escape"
EndSection
"#;
        let want = "input type:keyboard {\n    xkb_layout se,us\n    xkb_model pc104\n    \
                    xkb_options terminate:ctrl_alt_bksp,caps:escape\n}\n";
        assert_eq!(from(text).as_deref(), Some(want));
    }

    #[test]
    fn the_file_of_debian() {
        let text = "# KEYBOARD CONFIGURATION FILE\nXKBMODEL=\"pc105\"\nXKBLAYOUT=\"de\"\nXKBVARIANT=\"nodeadkeys\"\nXKBOPTIONS=\"\"\nBACKSPACE=\"guess\"\n";
        let block = from(text).expect("a layout");
        assert!(block.contains("xkb_layout de\n"), "{block}");
        assert!(block.contains("xkb_variant nodeadkeys\n"), "{block}");
        assert!(!block.contains("xkb_options"), "{block}");
    }

    #[test]
    fn without_a_layout_there_is_no_block() {
        assert_eq!(from(""), None);
        assert_eq!(from("XKBMODEL=\"pc105\"\nXKBLAYOUT=\"\"\n"), None);
        // Not another line of a config.
        assert_eq!(from("XKBLAYOUT=\"se }; exec x\"\n"), None);
    }

    #[test]
    fn the_block_is_a_config_without_errors() {
        let block = from("XKBLAYOUT=\"se\"\nXKBVARIANT=\"nodeadkeys\"\n").expect("a layout");
        let config = crate::sway::parse_sway_config(&block);
        assert_eq!(config.parse_warnings, []);
        assert_eq!(config.input.xkb_layout, "se");
        assert_eq!(config.input.xkb_variant.as_deref(), Some("nodeadkeys"));
    }
}
