//! The keys that an app may have, and whether the config has them already.

use poise_config::{Keymap, PoiseConfig};
use poise_input::{KeyReading, Modifiers};
use xkbcommon::xkb;

use crate::bindings::{compile_layout, typed_char};

/// Keys that an app may have without Ctrl, Alt or Super: those that nobody writes or edits with.
const ALONE: &[&str] = &["pause", "scroll_lock", "print", "menu", "insert"];

/// A key with the modifiers held, under the name that presses are read as.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct Keys {
    modifiers: Modifiers,
    key: String,
}

impl Keys {
    /// Read `CTRL+SHIFT+a`, as the freedesktop shortcuts specification has it. `None` for what is
    /// no key, or one that an app must not take: a modifier alone, or a key that writes.
    pub fn parse(trigger: &str) -> Option<Self> {
        let mut parts: Vec<&str> = trigger.split('+').map(str::trim).collect();
        let name = parts.pop()?;
        let mut modifiers = Modifiers::NONE;
        if !parts.into_iter().all(|part| modifiers.add_named(part)) {
            return None;
        }
        Self::with(modifiers, name)
    }

    /// The keys of a press, if an app may have them.
    pub fn pressed(readings: &[KeyReading]) -> Option<Self> {
        let mut usable = readings.iter().map(|r| Self::with(r.modifiers, &r.key));
        usable.find_map(|keys| keys)
    }

    fn with(modifiers: Modifiers, name: &str) -> Option<Self> {
        let sym = xkb::keysym_from_name(name, xkb::KEYSYM_CASE_INSENSITIVE);
        if sym == xkb::Keysym::NoSymbol || sym.is_modifier_key() {
            return None;
        }
        let key = xkb::keysym_get_name(sym).to_ascii_lowercase();
        let function_key = key
            .strip_prefix('f')
            .is_some_and(|n| n.parse::<u8>().is_ok());
        let free = function_key || key.starts_with("xf86") || ALONE.contains(&key.as_str());
        let chord = modifiers.ctrl || modifiers.alt || modifiers.super_key;
        (free || chord).then_some(Self { modifiers, key })
    }

    /// What [`Self::parse`] reads as these keys.
    pub fn trigger(&self) -> String {
        let m = self.modifiers;
        let held = [
            (m.super_key, "LOGO+"),
            (m.ctrl, "CTRL+"),
            (m.alt, "ALT+"),
            (m.shift, "SHIFT+"),
            (m.mod5, "MOD5+"),
        ];
        let held: String = held.iter().filter(|(on, _)| *on).map(|(_, n)| *n).collect();
        format!("{held}{}", self.key)
    }

    pub fn matches(&self, reading: &KeyReading) -> bool {
        self.modifiers == reading.modifiers && self.key.eq_ignore_ascii_case(&reading.key)
    }

    /// As one writes it: `Ctrl+Shift+A`.
    pub fn text(&self) -> String {
        let key = match (typed_char(&self.key), self.key.as_str()) {
            (Some(c), _) if !c.is_whitespace() => c.to_uppercase().collect(),
            (_, "space") => "Space".to_owned(),
            (_, "prior") => "Page Up".to_owned(),
            (_, "next") => "Page Down".to_owned(),
            // In its own capitals: `XF86AudioPlay`.
            _ => xkb::keysym_get_name(xkb::keysym_from_name(
                &self.key,
                xkb::KEYSYM_CASE_INSENSITIVE,
            ))
            .replace('_', " "),
        };
        format!("{}{key}", held(self.modifiers))
    }
}

/// Whether the key called `name` only changes others.
pub(crate) fn is_modifier(name: &str) -> bool {
    xkb::keysym_from_name(name, xkb::KEYSYM_CASE_INSENSITIVE).is_modifier_key()
}

/// `Ctrl+Shift+` for those that are held.
pub(crate) fn held(m: Modifiers) -> String {
    [
        (m.super_key, "Super+"),
        (m.ctrl, "Ctrl+"),
        (m.alt, "Alt+"),
        (m.shift, "Shift+"),
        (m.mod5, "AltGr+"),
    ]
    .iter()
    .filter(|(on, _)| *on)
    .map(|(_, name)| *name)
    .collect()
}

/// The keys that the config's bindings have on the desktop, to tell a conflict before a press.
#[derive(Debug, Default)]
pub(crate) struct ConfigKeys(Vec<Keys>);

impl ConfigKeys {
    pub fn new(keymap: &Keymap, config: &PoiseConfig) -> Self {
        let mut layout = None;
        let bound = keymap.bindings.iter().filter(|b| b.mode == "default");
        let mut keys: Vec<Keys> = bound
            .filter_map(|b| {
                let key = match b.key.strip_prefix("code:") {
                    None => b.key.clone(),
                    // A physical key: what it is called in the first layout.
                    Some(code) => {
                        let layout = layout.get_or_insert_with(|| compile_layout(config));
                        let code = xkb::Keycode::new(code.parse().ok()?);
                        let sym = *layout.as_ref()?.key_get_syms_by_level(code, 0, 0).first()?;
                        xkb::keysym_get_name(sym).to_ascii_lowercase()
                    }
                };
                Some(Keys {
                    modifiers: b.modifiers,
                    key,
                })
            })
            .collect();
        let escape = config.shortcuts_inhibit_escape();
        keys.push(Keys {
            modifiers: escape.modifiers,
            key: escape.key.to_ascii_lowercase(),
        });
        // These work whatever the config says.
        keys.extend((1..=12).map(|n| Keys {
            modifiers: Modifiers::CTRL_ALT,
            key: format!("f{n}"),
        }));
        Self(keys)
    }

    pub fn has(&self, keys: &Keys) -> bool {
        self.0.contains(keys)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_trigger_reads_as_the_specification_has_it() {
        let text = |trigger: &str| Keys::parse(trigger).map(|k| k.text());
        assert_eq!(text("CTRL+SHIFT+a").as_deref(), Some("Ctrl+Shift+A"));
        assert_eq!(text("LOGO+Page_Up").as_deref(), Some("Super+Page Up"));
        assert_eq!(text("ALT+space").as_deref(), Some("Alt+Space"));
        assert_eq!(text("CTRL+plus").as_deref(), Some("Ctrl++"));
        assert_eq!(text("F9").as_deref(), Some("F9"));
        assert_eq!(text("XF86AudioPlay").as_deref(), Some("XF86AudioPlay"));
    }

    #[test]
    fn a_press_reads_as_what_is_remembered() {
        let ctrl = Modifiers {
            ctrl: true,
            ..Modifiers::NONE
        };
        let ctrl_shift = Modifiers {
            shift: true,
            ..ctrl
        };
        let reading = |modifiers, key: &str| KeyReading {
            modifiers,
            key: key.to_owned(),
        };
        let pressed = [
            reading(ctrl_shift, "code:38"),
            reading(ctrl_shift, "a"),
            reading(ctrl, "a"),
        ];
        let keys = Keys::pressed(&pressed).expect("keys");
        assert_eq!(keys.text(), "Ctrl+Shift+A");
        assert_eq!(Keys::parse(&keys.trigger()), Some(keys));
        assert_eq!(Keys::pressed(&[reading(Modifiers::NONE, "a")]), None);
    }

    #[test]
    fn no_app_gets_a_key_that_one_writes_with() {
        for trigger in [
            "",
            "a",
            "SHIFT+a",
            "space",
            "Return",
            "Escape",
            "Tab",
            "BackSpace",
            "Left",
            "Delete",
            "Control_R",
            "CTRL+Shift_L",
            "CTRL+",
            "HYPER+a",
            "CTRL+nothing",
            "f",
            "SHIFT+f",
        ] {
            assert_eq!(Keys::parse(trigger), None, "{trigger}");
        }
    }

    #[test]
    fn the_config_has_its_keys_also_by_code() {
        // 38 is the key of `a`.
        let config = PoiseConfig::from_sway_config(
            "bindsym Mod4+q kill\nbindcode Ctrl+38 kill\nbindsym --release Ctrl+b kill\n\
             mode m bindsym Ctrl+c kill\n",
        );
        let keymap = crate::resolve_keymap(&config);
        let taken = ConfigKeys::new(&keymap, &config);
        let has = |trigger: &str| taken.has(&Keys::parse(trigger).unwrap());
        assert!(has("LOGO+q") && has("CTRL+a") && has("CTRL+b"));
        assert!(has("CTRL+ALT+F3"), "another console");
        assert!(
            !has("CTRL+q") && !has("CTRL+c"),
            "another mode does not count"
        );
    }
}
