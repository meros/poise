//! Pure-Rust typed virtual input request/response definitions, Linux evdev keycode mapping,
//! US-layout printable ASCII text encoding, and pointer button/action parsing for `POISE_AI_SOCK`.
//!
//! Strict dependency quarantine: ZERO Smithay, Wayland, DRM, or GPU dependencies.

use serde::{Deserialize, Serialize};

/// Linux evdev pointer button codes (`linux/input-event-codes.h`).
pub const BTN_LEFT: u32 = 0x110;
pub const BTN_RIGHT: u32 = 0x111;
pub const BTN_MIDDLE: u32 = 0x112;

/// Standard XKB modifier bitmasks in the depressed bitfield of `wl_keyboard.modifiers`.
pub const XKB_MOD_SHIFT: u32 = 1 << 0;
pub const XKB_MOD_CTRL: u32 = 1 << 2;
pub const XKB_MOD_ALT: u32 = 1 << 3;
pub const XKB_MOD_SUPER: u32 = 1 << 6;

/// Keyboard key action for `ai.send_key`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyAction {
    #[default]
    Tap,
    Press,
    Release,
}

impl KeyAction {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Tap => "tap",
            Self::Press => "press",
            Self::Release => "release",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "tap" => Ok(Self::Tap),
            "press" | "down" => Ok(Self::Press),
            "release" | "up" => Ok(Self::Release),
            other => Err(format!(
                "invalid key action `{other}` (expected `tap`, `press`, or `release`)"
            )),
        }
    }
}

/// Modifier mask applied to a synthetic keyboard event.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct VirtualModifiers {
    #[serde(default)]
    pub ctrl: bool,
    #[serde(default)]
    pub shift: bool,
    #[serde(default)]
    pub alt: bool,
    #[serde(default)]
    pub super_key: bool,
}

impl VirtualModifiers {
    pub const NONE: Self = Self {
        ctrl: false,
        shift: false,
        alt: false,
        super_key: false,
    };

    pub const SHIFT: Self = Self {
        ctrl: false,
        shift: true,
        alt: false,
        super_key: false,
    };

    /// Parse modifier names (`"ctrl"`, `"shift"`, `"alt"`, `"super"` plus common aliases).
    pub fn from_names(names: &[String]) -> Result<Self, String> {
        let mut mods = Self::NONE;
        for name in names {
            match name.trim().to_ascii_lowercase().as_str() {
                "" => {}
                "ctrl" | "control" => mods.ctrl = true,
                "shift" => mods.shift = true,
                "alt" | "mod1" => mods.alt = true,
                "super" | "meta" | "logo" | "mod4" => mods.super_key = true,
                other => {
                    return Err(format!(
                        "unknown modifier `{other}` (expected one of: ctrl, shift, alt, super)"
                    ));
                }
            }
        }
        Ok(mods)
    }

    /// Encode modifier mask into the standard XKB `mods_depressed` bitfield sent over `wl_keyboard.modifiers`.
    #[must_use]
    pub const fn xkb_depressed_mask(self) -> u32 {
        let mut mask = 0u32;
        if self.shift {
            mask |= XKB_MOD_SHIFT;
        }
        if self.ctrl {
            mask |= XKB_MOD_CTRL;
        }
        if self.alt {
            mask |= XKB_MOD_ALT;
        }
        if self.super_key {
            mask |= XKB_MOD_SUPER;
        }
        mask
    }

    /// Return canonical modifier names in deterministic order.
    #[must_use]
    pub fn as_names(self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.ctrl {
            out.push("ctrl");
        }
        if self.shift {
            out.push("shift");
        }
        if self.alt {
            out.push("alt");
        }
        if self.super_key {
            out.push("super");
        }
        out
    }
}

/// Pointer button supported by `ai.click_window`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VirtualPointerButton {
    #[default]
    Left,
    Right,
    Middle,
}

impl VirtualPointerButton {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
            Self::Middle => "middle",
        }
    }

    #[must_use]
    pub const fn linux_button_code(self) -> u32 {
        match self {
            Self::Left => BTN_LEFT,
            Self::Right => BTN_RIGHT,
            Self::Middle => BTN_MIDDLE,
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "left" | "primary" | "btn_left" => Ok(Self::Left),
            "right" | "secondary" | "btn_right" => Ok(Self::Right),
            "middle" | "btn_middle" => Ok(Self::Middle),
            other => Err(format!(
                "invalid pointer button `{other}` (expected `left`, `right`, or `middle`)"
            )),
        }
    }
}

/// Pointer action supported by `ai.click_window`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PointerAction {
    #[default]
    Click,
    DoubleClick,
    Press,
    Release,
    Move,
}

impl PointerAction {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Click => "click",
            Self::DoubleClick => "double_click",
            Self::Press => "press",
            Self::Release => "release",
            Self::Move => "move",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "click" => Ok(Self::Click),
            "double_click" | "double-click" | "doubleclick" => Ok(Self::DoubleClick),
            "press" | "down" => Ok(Self::Press),
            "release" | "up" => Ok(Self::Release),
            "move" => Ok(Self::Move),
            other => Err(format!(
                "invalid pointer action `{other}` (expected `click`, `double_click`, `press`, `release`, or `move`)"
            )),
        }
    }
}

/// Single resolved Linux evdev keystroke with modifiers and press/release/tap action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct KeyStroke {
    /// Linux evdev keycode (`linux/input-event-codes.h`, i.e. the exact key value sent on `wl_keyboard.key`).
    pub evdev_code: u32,
    pub modifiers: VirtualModifiers,
    pub action: KeyAction,
}

/// Request parameters for `ai.send_key`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendKeyParams {
    pub window_id: u64,
    pub key: String,
    #[serde(default)]
    pub modifiers: Vec<String>,
    #[serde(default)]
    pub action: KeyAction,
}

/// Request parameters for `ai.type_text`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TypeTextParams {
    pub window_id: u64,
    pub text: String,
}

/// Request parameters for `ai.click_window`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClickWindowParams {
    pub window_id: u64,
    pub x: f64,
    pub y: f64,
    #[serde(default)]
    pub button: VirtualPointerButton,
    #[serde(default)]
    pub action: PointerAction,
}

/// Request parameters for `ai.scroll_window`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScrollWindowParams {
    pub window_id: u64,
    pub x: f64,
    pub y: f64,
    #[serde(default)]
    pub dx: f64,
    pub dy: f64,
}

/// Validated, backend-ready virtual input command passed to [`crate::AiControlBackend::inject_virtual_input`].
#[derive(Debug, Clone, PartialEq)]
pub enum VirtualInputCommand {
    SendKey {
        key: String,
        stroke: KeyStroke,
    },
    TypeText {
        text: String,
        strokes: Vec<KeyStroke>,
    },
    ClickWindow {
        x: f64,
        y: f64,
        button: VirtualPointerButton,
        action: PointerAction,
    },
    ScrollWindow {
        x: f64,
        y: f64,
        dx: f64,
        dy: f64,
    },
}

impl VirtualInputCommand {
    #[must_use]
    pub const fn method_name(&self) -> &'static str {
        match self {
            Self::SendKey { .. } => "ai.send_key",
            Self::TypeText { .. } => "ai.type_text",
            Self::ClickWindow { .. } => "ai.click_window",
            Self::ScrollWindow { .. } => "ai.scroll_window",
        }
    }
}

/// Structured result returned by `ai.send_key`, `ai.type_text`, `ai.click_window`, and `ai.scroll_window`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VirtualInputResult {
    pub window_id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    pub method: String,
    pub delivered_events: usize,
    pub target_resources: usize,
    pub focus_stolen: bool,
}

/// Parse a logical key name (e.g. `"a"`, `"Return"`, `"Tab"`, `"Escape"`, `"F5"`, `"Up"`,
/// `"space"`, `"slash"`, or `"evdev:30"`) into its Linux evdev keycode (`linux/input-event-codes.h`).
pub fn parse_key_name(raw: &str) -> Result<u32, String> {
    if raw == " " {
        return Ok(57); // KEY_SPACE
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("key name must not be empty".to_string());
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(num) = lower
        .strip_prefix("evdev:")
        .or_else(|| lower.strip_prefix("keycode:"))
    {
        return num
            .parse::<u32>()
            .map_err(|_| format!("invalid evdev keycode `{trimmed}`"));
    }

    let code = match lower.as_str() {
        "esc" | "escape" => 1,
        "1" => 2,
        "2" => 3,
        "3" => 4,
        "4" => 5,
        "5" => 6,
        "6" => 7,
        "7" => 8,
        "8" => 9,
        "9" => 10,
        "0" => 11,
        "-" | "minus" => 12,
        "=" | "equal" => 13,
        "backspace" | "bs" => 14,
        "tab" => 15,
        "q" => 16,
        "w" => 17,
        "e" => 18,
        "r" => 19,
        "t" => 20,
        "y" => 21,
        "u" => 22,
        "i" => 23,
        "o" => 24,
        "p" => 25,
        "[" | "bracketleft" | "leftbrace" => 26,
        "]" | "bracketright" | "rightbrace" => 27,
        "return" | "enter" | "kp_enter" => 28,
        "ctrl" | "control" | "control_l" | "leftctrl" => 29,
        "a" => 30,
        "s" => 31,
        "d" => 32,
        "f" => 33,
        "g" => 34,
        "h" => 35,
        "j" => 36,
        "k" => 37,
        "l" => 38,
        ";" | "semicolon" => 39,
        "'" | "apostrophe" | "quote" => 40,
        "`" | "grave" | "backtick" => 41,
        "shift" | "shift_l" | "leftshift" => 42,
        "\\" | "backslash" => 43,
        "z" => 44,
        "x" => 45,
        "c" => 46,
        "v" => 47,
        "b" => 48,
        "n" => 49,
        "m" => 50,
        "," | "comma" => 51,
        "." | "period" | "dot" => 52,
        "/" | "slash" => 53,
        "shift_r" | "rightshift" => 54,
        "alt" | "alt_l" | "leftalt" => 56,
        "space" => 57,
        "capslock" | "caps_lock" => 58,
        "f1" => 59,
        "f2" => 60,
        "f3" => 61,
        "f4" => 62,
        "f5" => 63,
        "f6" => 64,
        "f7" => 65,
        "f8" => 66,
        "f9" => 67,
        "f10" => 68,
        "f11" => 87,
        "f12" => 88,
        "control_r" | "rightctrl" => 97,
        "alt_r" | "rightalt" => 100,
        "home" => 102,
        "up" => 103,
        "pageup" | "page_up" | "prior" => 104,
        "left" => 105,
        "right" => 106,
        "end" => 107,
        "down" => 108,
        "pagedown" | "page_down" | "next" => 109,
        "insert" => 110,
        "delete" | "del" => 111,
        "super" | "super_l" | "meta" | "logo" | "leftmeta" => 125,
        "super_r" | "rightmeta" => 126,
        _ => return Err(format!("unknown key name `{trimmed}`")),
    };
    Ok(code)
}

/// Deterministically map one printable ASCII character (plus `\n`, `\r`, `\t`) to a US-layout
/// Linux evdev [`KeyStroke`] (`KeyAction::Tap` with `shift` when required).
pub fn char_to_keystroke(ch: char) -> Result<KeyStroke, String> {
    let (code, shift) = match ch {
        'a' => (30, false),
        'b' => (48, false),
        'c' => (46, false),
        'd' => (32, false),
        'e' => (18, false),
        'f' => (33, false),
        'g' => (34, false),
        'h' => (35, false),
        'i' => (23, false),
        'j' => (36, false),
        'k' => (37, false),
        'l' => (38, false),
        'm' => (50, false),
        'n' => (49, false),
        'o' => (24, false),
        'p' => (25, false),
        'q' => (16, false),
        'r' => (19, false),
        's' => (31, false),
        't' => (20, false),
        'u' => (22, false),
        'v' => (47, false),
        'w' => (17, false),
        'x' => (45, false),
        'y' => (21, false),
        'z' => (44, false),

        'A' => (30, true),
        'B' => (48, true),
        'C' => (46, true),
        'D' => (32, true),
        'E' => (18, true),
        'F' => (33, true),
        'G' => (34, true),
        'H' => (35, true),
        'I' => (23, true),
        'J' => (36, true),
        'K' => (37, true),
        'L' => (38, true),
        'M' => (50, true),
        'N' => (49, true),
        'O' => (24, true),
        'P' => (25, true),
        'Q' => (16, true),
        'R' => (19, true),
        'S' => (31, true),
        'T' => (20, true),
        'U' => (22, true),
        'V' => (47, true),
        'W' => (17, true),
        'X' => (45, true),
        'Y' => (21, true),
        'Z' => (44, true),

        '1' => (2, false),
        '2' => (3, false),
        '3' => (4, false),
        '4' => (5, false),
        '5' => (6, false),
        '6' => (7, false),
        '7' => (8, false),
        '8' => (9, false),
        '9' => (10, false),
        '0' => (11, false),

        '!' => (2, true),
        '@' => (3, true),
        '#' => (4, true),
        '$' => (5, true),
        '%' => (6, true),
        '^' => (7, true),
        '&' => (8, true),
        '*' => (9, true),
        '(' => (10, true),
        ')' => (11, true),

        '-' => (12, false),
        '_' => (12, true),
        '=' => (13, false),
        '+' => (13, true),
        '[' => (26, false),
        '{' => (26, true),
        ']' => (27, false),
        '}' => (27, true),
        ';' => (39, false),
        ':' => (39, true),
        '\'' => (40, false),
        '"' => (40, true),
        '`' => (41, false),
        '~' => (41, true),
        '\\' => (43, false),
        '|' => (43, true),
        ',' => (51, false),
        '<' => (51, true),
        '.' => (52, false),
        '>' => (52, true),
        '/' => (53, false),
        '?' => (53, true),

        ' ' => (57, false),
        '\t' => (15, false),
        '\n' | '\r' => (28, false),
        other => {
            return Err(format!(
                "unsupported character U+{:04X} in type_text (only printable ASCII, space, tab, and newline are supported)",
                other as u32
            ));
        }
    };

    Ok(KeyStroke {
        evdev_code: code,
        modifiers: if shift {
            VirtualModifiers::SHIFT
        } else {
            VirtualModifiers::NONE
        },
        action: KeyAction::Tap,
    })
}

/// Encode an ASCII text string into a deterministic sequence of [`KeyStroke`] taps (normalizing
/// `\r\n` to a single Enter tap).
pub fn encode_text_to_keystrokes(text: &str) -> Result<Vec<KeyStroke>, String> {
    let mut strokes = Vec::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' && chars.peek() == Some(&'\n') {
            continue;
        }
        strokes.push(char_to_keystroke(ch)?);
    }
    Ok(strokes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_name_and_modifier_parsing_maps_standard_evdev_codes() {
        assert_eq!(parse_key_name("Return").unwrap(), 28);
        assert_eq!(parse_key_name("enter").unwrap(), 28);
        assert_eq!(parse_key_name("Escape").unwrap(), 1);
        assert_eq!(parse_key_name("a").unwrap(), 30);
        assert_eq!(parse_key_name("A").unwrap(), 30);
        assert_eq!(parse_key_name("space").unwrap(), 57);
        assert_eq!(parse_key_name(" ").unwrap(), 57);
        assert_eq!(parse_key_name("F12").unwrap(), 88);
        assert_eq!(parse_key_name("Up").unwrap(), 103);
        assert_eq!(parse_key_name("evdev:42").unwrap(), 42);
        assert!(parse_key_name("not_a_real_key").is_err());

        let mods = VirtualModifiers::from_names(&["ctrl".into(), "shift".into()]).unwrap();
        assert!(mods.ctrl && mods.shift && !mods.alt && !mods.super_key);
        assert_eq!(mods.xkb_depressed_mask(), XKB_MOD_CTRL | XKB_MOD_SHIFT);
        assert!(VirtualModifiers::from_names(&["bogus".into()]).is_err());
    }

    #[test]
    fn type_text_encodes_ascii_and_crlf_deterministically() {
        let strokes = encode_text_to_keystrokes("Hi!\r\n").unwrap();
        assert_eq!(strokes.len(), 4);
        // 'H' -> KEY_H (35) + shift
        assert_eq!(strokes[0].evdev_code, 35);
        assert!(strokes[0].modifiers.shift);
        // 'i' -> KEY_I (23), no shift
        assert_eq!(strokes[1].evdev_code, 23);
        assert!(!strokes[1].modifiers.shift);
        // '!' -> KEY_1 (2) + shift
        assert_eq!(strokes[2].evdev_code, 2);
        assert!(strokes[2].modifiers.shift);
        // '\r\n' -> single KEY_ENTER (28)
        assert_eq!(strokes[3].evdev_code, 28);
        assert!(!strokes[3].modifiers.shift);

        assert!(encode_text_to_keystrokes("café").is_err());
    }

    #[test]
    fn pointer_buttons_and_actions_parse_cleanly() {
        assert_eq!(
            VirtualPointerButton::parse("left")
                .unwrap()
                .linux_button_code(),
            BTN_LEFT
        );
        assert_eq!(
            VirtualPointerButton::parse("right")
                .unwrap()
                .linux_button_code(),
            BTN_RIGHT
        );
        assert_eq!(
            VirtualPointerButton::parse("middle")
                .unwrap()
                .linux_button_code(),
            BTN_MIDDLE
        );
        assert_eq!(
            PointerAction::parse("double_click").unwrap(),
            PointerAction::DoubleClick
        );
        assert_eq!(PointerAction::parse("move").unwrap(), PointerAction::Move);
        assert!(VirtualPointerButton::parse("extra").is_err());
        assert!(PointerAction::parse("hover").is_err());
    }
}
