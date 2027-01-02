//! What a key means: xkb, wrapped. Nothing else in the engine names it.

use std::collections::BTreeSet;

use poise_input::{KeyReading, Modifiers, keycode_key};
use poise_shell::KeyReadings;
use poise_shell::input_settings::KeymapSettings;
use poise_wayland::KeyModifiers;
use xkbcommon::xkb;

/// xkb counts the kernel's codes from here.
const FIRST: u32 = 8;

/// A keymap without a key, for a computer without the files of xkb.
const NO_KEYS: &str =
    "xkb_keymap { xkb_keycodes { }; xkb_types { }; xkb_compat { }; xkb_symbols { }; };";

/// The lights of a keyboard. `None`: the keymap has no such light.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LedState {
    pub num: Option<bool>,
    pub caps: Option<bool>,
    pub scroll: Option<bool>,
}

/// A keyboard: its keymap, the keys that are down, and the modifiers that follow from them. Keys are by the
/// kernel's codes.
pub(crate) struct Keys {
    keymap: xkb::Keymap,
    state: xkb::State,
    /// Where the keymap has what it is asked for with every key. xkb looks names up slowly.
    places: Places,
    down: BTreeSet<u32>,
}

/// `INVALID` where the keymap has none.
struct Places {
    /// As in [`Modifiers`]: super, alt, ctrl, shift, mod5.
    modifiers: [xkb::ModIndex; 5],
    /// Caps Lock, Num Lock.
    locks: [xkb::ModIndex; 2],
    /// Num, caps, scroll.
    lights: [xkb::LedIndex; 3],
}

impl Places {
    fn of(keymap: &xkb::Keymap) -> Self {
        let modifier = |name: &str| keymap.mod_get_index(name);
        Self {
            modifiers: [
                xkb::MOD_NAME_LOGO,
                xkb::MOD_NAME_ALT,
                xkb::MOD_NAME_CTRL,
                xkb::MOD_NAME_SHIFT,
                xkb::MOD_NAME_ISO_LEVEL3_SHIFT,
            ]
            .map(modifier),
            locks: [xkb::MOD_NAME_CAPS, xkb::MOD_NAME_NUM].map(modifier),
            lights: [xkb::LED_NAME_NUM, xkb::LED_NAME_CAPS, xkb::LED_NAME_SCROLL]
                .map(|name: &str| keymap.led_get_index(name)),
        }
    }
}

/// The lowercase name that a config can use for `sym`. `None` for uppercase letters: a config
/// always means the lowercase one, so `Mod4+a` must not match a translated `A`.
fn bindable_name(sym: xkb::Keysym) -> Option<String> {
    let name = xkb::keysym_get_name(sym);
    (xkb::keysym_from_name(&name, xkb::KEYSYM_CASE_INSENSITIVE) == sym)
        .then(|| name.to_ascii_lowercase())
}

impl Keys {
    /// `None`: xkb does not take these names.
    pub(crate) fn from_names(names: &KeymapSettings) -> Option<Self> {
        let keymap = xkb::Keymap::new_from_names(
            &xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
            &names.rules,
            &names.model,
            &names.layout,
            &names.variant,
            names.options.clone(),
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        );
        keymap.map(Self::new)
    }

    /// `None`: it is no keymap.
    pub(crate) fn from_text(text: String) -> Option<Self> {
        let keymap = xkb::Keymap::new_from_string(
            &xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
            text,
            xkb::KEYMAP_FORMAT_TEXT_V1,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        );
        keymap.map(Self::new)
    }

    /// What is there when the settings name nothing that works.
    pub(crate) fn fallback() -> Self {
        Self::from_names(&KeymapSettings::default())
            .or_else(|| Self::from_text(NO_KEYS.into()))
            .expect("a keymap without keys compiles")
    }

    fn new(keymap: xkb::Keymap) -> Self {
        Self {
            state: xkb::State::new(&keymap),
            places: Places::of(&keymap),
            keymap,
            down: BTreeSet::new(),
        }
    }

    /// Take the keymap of `new`. What is down stays down.
    pub(crate) fn change_to(&mut self, new: Self) {
        let down = std::mem::take(&mut self.down);
        *self = new;
        for key in down {
            self.key(key, true);
        }
    }

    pub(crate) fn text(&self) -> String {
        self.keymap.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1)
    }

    pub(crate) fn key(&mut self, key: u32, pressed: bool) {
        let direction = if pressed {
            self.down.insert(key);
            xkb::KeyDirection::Down
        } else {
            self.down.remove(&key);
            xkb::KeyDirection::Up
        };
        let code = xkb::Keycode::new(key.saturating_add(FIRST));
        self.state.update_key(code, direction);
    }

    pub(crate) const fn down(&self) -> &BTreeSet<u32> {
        &self.down
    }

    /// As apps are told them.
    pub(crate) fn modifiers(&self) -> KeyModifiers {
        KeyModifiers {
            held: self.state.serialize_mods(xkb::STATE_MODS_DEPRESSED),
            latched: self.state.serialize_mods(xkb::STATE_MODS_LATCHED),
            locked: self.state.serialize_mods(xkb::STATE_MODS_LOCKED),
            layout: self.state.serialize_layout(xkb::STATE_LAYOUT_EFFECTIVE),
        }
    }

    /// An app says which are on.
    pub(crate) fn set_modifiers(&mut self, now: KeyModifiers) {
        (self.state).update_mask(now.held, now.latched, now.locked, 0, 0, now.layout);
    }

    /// As the config names them: those that change what a key does.
    pub(crate) fn on(&self) -> Modifiers {
        self.which(xkb::STATE_MODS_EFFECTIVE)
    }

    /// The same without those that are locked, and not held.
    pub(crate) fn held(&self) -> Modifiers {
        self.which(xkb::STATE_MODS_DEPRESSED | xkb::STATE_MODS_LATCHED)
    }

    fn which(&self, part: xkb::StateComponent) -> Modifiers {
        let [super_key, alt, ctrl, shift, mod5] =
            self.places.modifiers.map(|at| self.is_on(at, part));
        Modifiers {
            super_key,
            alt,
            ctrl,
            shift,
            mod5,
        }
    }

    fn is_on(&self, at: xkb::ModIndex, part: xkb::StateComponent) -> bool {
        at != xkb::MOD_INVALID && self.state.mod_index_is_active(at, part)
    }

    /// Caps Lock and Num Lock.
    pub(crate) fn locks(&self) -> (bool, bool) {
        let [caps, num] = self.places.locks;
        let on = |at| self.is_on(at, xkb::STATE_MODS_EFFECTIVE);
        (on(caps), on(num))
    }

    pub(crate) fn set_locks(&mut self, caps: bool, num: bool) {
        let now = self.modifiers();
        let mut locked = now.locked;
        for (at, on) in self.places.locks.into_iter().zip([caps, num]) {
            if at != xkb::MOD_INVALID {
                locked = locked & !(1 << at) | u32::from(on) << at;
            }
        }
        self.set_modifiers(KeyModifiers { locked, ..now });
    }

    pub(crate) fn lights(&self) -> LedState {
        let [num, caps, scroll] = self
            .places
            .lights
            .map(|at| (at != xkb::LED_INVALID).then(|| self.state.led_index_is_active(at)));
        LedState { num, caps, scroll }
    }

    pub(crate) fn layout(&self) -> u32 {
        self.state.serialize_layout(xkb::STATE_LAYOUT_EFFECTIVE)
    }

    pub(crate) fn set_layout(&mut self, layout: u32) {
        let now = self.modifiers();
        self.set_modifiers(KeyModifiers { layout, ..now });
    }

    /// Their names, in order.
    pub(crate) fn layouts(&self) -> Vec<String> {
        self.keymap.layouts().map(str::to_owned).collect()
    }

    fn first_level(&self, code: xkb::Keycode) -> &[xkb::Keysym] {
        let layout = self.state.key_get_layout(code);
        self.keymap.key_get_syms_by_level(code, layout, 0)
    }

    pub(crate) fn is_modifier(&self, key: u32) -> bool {
        let syms = self.first_level(xkb::Keycode::new(key.saturating_add(FIRST)));
        syms.first().is_some_and(|sym| sym.is_modifier_key())
    }

    /// The ways to read a press of `key`. `modifiers` are the ones held when it went down.
    pub(crate) fn read(&self, key: u32, modifiers: Modifiers) -> KeyReadings {
        let code = xkb::Keycode::new(key.saturating_add(FIRST));
        let consumed = self.state.key_get_consumed_mods(code);
        let unused = |at| at == xkb::MOD_INVALID || consumed & (1u32 << at) == 0;
        let [super_key, alt, ctrl, shift, mod5] = self.places.modifiers.map(unused);
        // What the layout did not use up.
        let translated = Modifiers {
            super_key: modifiers.super_key && super_key,
            alt: modifiers.alt && alt,
            ctrl: modifiers.ctrl && ctrl,
            shift: modifiers.shift && shift,
            mod5: modifiers.mod5 && mod5,
        };
        let mut binding = vec![KeyReading {
            modifiers,
            key: keycode_key(code.raw()),
        }];
        let syms = [
            (self.first_level(code), modifiers),
            (self.state.key_get_syms(code), translated),
        ];
        for (syms, modifiers) in syms {
            binding.extend(
                syms.iter()
                    .filter_map(|s| bindable_name(*s))
                    .map(|key| KeyReading { modifiers, key }),
            );
        }
        let text = xkb::keysym_get_name(self.state.key_get_one_sym(code)).to_ascii_lowercase();
        KeyReadings {
            binding,
            text: KeyReading {
                modifiers,
                key: if text == "iso_left_tab" {
                    "tab".to_string()
                } else {
                    text
                },
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: u32 = 30;
    const SHIFT: u32 = 42;

    fn keys(layout: &str) -> Keys {
        let names = KeymapSettings {
            layout: layout.into(),
            ..KeymapSettings::default()
        };
        Keys::from_names(&names).expect("a keymap")
    }

    #[test]
    fn there_is_a_keymap_without_the_files_of_xkb() {
        let none = Keys::from_text(NO_KEYS.into()).expect("it compiles");
        assert_eq!(none.lights(), LedState::default());
        assert!(!none.is_modifier(A));
    }

    #[test]
    fn what_is_down_stays_down_with_another_keymap() {
        let mut all = keys("us");
        all.key(SHIFT, true);
        all.key(A, true);
        all.change_to(keys("se"));
        assert!(all.on().shift);
        assert_eq!(all.down().iter().copied().collect::<Vec<_>>(), [A, SHIFT]);
        all.key(SHIFT, false);
        assert!(!all.on().shift);
    }

    #[test]
    fn locks_and_layout_leave_each_other_alone() {
        let mut all = keys("us,se");
        all.key(SHIFT, true);
        all.set_layout(1);
        all.set_locks(true, true);
        assert_eq!((all.layout(), all.locks()), (1, (true, true)));
        assert!(all.held().shift);
        all.set_locks(false, true);
        assert_eq!((all.layout(), all.locks()), (1, (false, true)));
        assert_eq!(all.lights().num, Some(true));
        assert_eq!(all.layouts().len(), 2);
    }
}
