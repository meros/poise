//! `wl_keyboard`: the app with the keyboard hears the keys.
//!
//! There is the seat's own keyboard, which stands for all real ones, and a virtual one for each app that types
//! ([`virtual_keyboard`](super::virtual_keyboard)). Each has a keymap and modifiers of its own, and an app
//! knows only one of each: it is told those of the keyboard that is typed on, before the key.

use std::collections::BTreeMap;

use poise_types::SurfaceId;
use wayland_server::protocol::wl_keyboard::KeyState;
use wayland_server::protocol::wl_surface::WlSurface;
use wayland_server::{DataInit, Resource as _};

use super::held::Held;
use super::keymap::{For, Keymap};
use crate::dispatch::{Call, Host, Interface, Plain};
use crate::{ClientEvent, ClientId, Clients, Serial};

/// The names that the protocol gives its objects.
pub(crate) mod wire {
    pub use wayland_server::protocol::wl_keyboard::WlKeyboard;
}

/// A keyboard that somebody types on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct KeyboardId(pub u32);

impl KeyboardId {
    /// The seat's own one. Others are virtual.
    pub const SEAT: Self = Self(0);
}

/// Which modifiers are on, as bits of the keymap, and its layout.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KeyModifiers {
    pub held: u32,
    /// For the next key.
    pub latched: u32,
    pub locked: u32,
    pub layout: u32,
}

impl KeyModifiers {
    pub(super) const fn words(self) -> [u32; 4] {
        [self.held, self.latched, self.locked, self.layout]
    }
}

/// A key that the host has for one app, whoever has the keyboard: [`Clients::type_into`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyStroke {
    /// By the kernel's code.
    pub key: u32,
    pub pressed: bool,
    /// The modifiers that are held with it.
    pub held: u32,
    pub time_ms: u32,
}

/// What the app with the keyboard is told when the keyboard goes to another one, in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusStep {
    /// The old app lost the keyboard, and every key with it.
    Leave,
    /// The new app hears what is copied. It hears that before it has the keyboard, as `wl_data_device` says.
    Copies,
    /// The new app has the keyboard, with the keys that are down, and then the modifiers.
    Enter,
    /// Text fields, and the input method that writes into them. A field is in a surface that has the keyboard
    /// by then.
    Text,
}

/// See [`FocusStep`].
pub const FOCUS_STEPS: [FocusStep; 4] = [
    FocusStep::Leave,
    FocusStep::Copies,
    FocusStep::Enter,
    FocusStep::Text,
];

/// One of the keyboards.
#[derive(Debug)]
struct Source {
    keymap: Keymap,
    modifiers: KeyModifiers,
}

#[derive(Debug)]
struct Object {
    wl: wire::WlKeyboard,
    app: ClientId,
    /// What it was sent last.
    keymap: Option<Keymap>,
    /// The number that it got the keyboard with.
    entered: Option<Serial>,
}

impl Object {
    fn keymap(&mut self, now: &Keymap) -> bool {
        if self.keymap.as_ref() == Some(now) {
            return false;
        }
        // Since this version an app knows that it may not write to the file.
        let whom = if self.wl.version() >= 7 {
            For::Readers
        } else {
            For::One
        };
        now.send(whom, |format, fd, size| self.wl.keymap(format, fd, size));
        self.keymap = Some(now.clone());
        true
    }

    fn modifiers(&self, now: KeyModifiers, serial: Serial) {
        let [held, latched, locked, layout] = now.words();
        (self.wl).modifiers(serial.raw(), held, latched, locked, layout);
    }

    fn enter(&mut self, surface: &WlSurface, keys: &[u32], serial: Serial) {
        let keys = keys.iter().flat_map(|key| key.to_ne_bytes()).collect();
        self.wl.enter(serial.raw(), surface, keys);
        self.entered = Some(serial);
    }

    fn leave(&mut self, surface: &WlSurface, serial: Serial) {
        // Without the surface, the app knows.
        if surface.is_alive() {
            self.wl.leave(serial.raw(), surface);
        }
        self.entered = None;
    }
}

/// The app with the keyboard.
#[derive(Debug, Clone)]
struct Focus {
    surface: SurfaceId,
    object: WlSurface,
    app: ClientId,
}

#[derive(Debug)]
pub(crate) struct Keyboard {
    objects: Vec<Object>,
    sources: BTreeMap<KeyboardId, Source>,
    /// Keys in a second, and the milliseconds before the first one.
    repeat: (i32, i32),
    focus: Option<Focus>,
    held: Held,
    /// The keyboard whose modifiers the app with the keyboard has.
    speaks: KeyboardId,
    /// Those modifiers. `None`: it has none for its keymap.
    told: Option<KeyModifiers>,
    /// The last key of the seat's keyboard was for the input method.
    to_method: bool,
}

impl Default for Keyboard {
    fn default() -> Self {
        Self {
            objects: Vec::new(),
            sources: BTreeMap::new(),
            repeat: (0, 0),
            focus: None,
            held: Held::default(),
            speaks: KeyboardId::SEAT,
            told: None,
            to_method: false,
        }
    }
}

impl Keyboard {
    pub(super) const fn repeat(&self) -> (i32, i32) {
        self.repeat
    }

    /// The modifiers of the seat's own one.
    pub(super) fn modifiers(&self) -> KeyModifiers {
        let seat = self.sources.get(&KeyboardId::SEAT);
        seat.map(|s| s.modifiers).unwrap_or_default()
    }

    /// The keymap of the seat's own one.
    pub(super) fn keymap(&self) -> Option<&Keymap> {
        Some(&self.sources.get(&KeyboardId::SEAT)?.keymap)
    }

    pub(super) fn has_keymap(&self, keyboard: KeyboardId) -> bool {
        self.sources.contains_key(&keyboard)
    }

    /// The app with the keyboard, if its surface is there.
    fn app(&self) -> Option<&ClientId> {
        let focus = self.focus.as_ref()?;
        focus.object.is_alive().then_some(&focus.app)
    }

    /// The app with the keyboard knows the keymap and the modifiers of `keyboard`.
    fn speak(&mut self, keyboard: KeyboardId) {
        let Some(app) = self.app().cloned() else {
            return;
        };
        let Some(source) = self.sources.get(&keyboard) else {
            return;
        };
        for object in self.objects.iter_mut().filter(|o| o.app == app) {
            if object.keymap(&source.keymap) {
                self.told = None;
            }
        }
        self.speaks = keyboard;
        let now = source.modifiers;
        if self.told.replace(now) != Some(now) {
            let serial = Serial::next();
            for object in self.objects.iter().filter(|o| o.app == app) {
                object.modifiers(now, serial);
            }
        }
    }

    fn say_key(&self, key: u32, state: KeyState, time_ms: u32) -> Serial {
        let serial = Serial::next();
        if let Some(app) = self.app() {
            for object in self.objects.iter().filter(|o| o.app == *app) {
                object.wl.key(serial.raw(), time_ms, key, state);
            }
        }
        serial
    }

    fn leave(&mut self, serial: Serial) {
        self.held.go_on();
        self.speaks = KeyboardId::SEAT;
        self.told = None;
        if let Some(old) = self.focus.take() {
            for object in self.objects.iter_mut().filter(|o| o.app == old.app) {
                object.leave(&old.object, serial);
            }
        }
    }

    fn enter(&mut self, focus: Focus, serial: Serial) {
        let keys = self.held.keys();
        let source = self.sources.get(&KeyboardId::SEAT);
        let its = || |o: &&mut Object| o.app == focus.app;
        for object in self.objects.iter_mut().filter(its()) {
            if let Some(source) = source {
                object.keymap(&source.keymap);
            }
            object.enter(&focus.object, &keys, serial);
        }
        if let Some(source) = source {
            for object in self.objects.iter_mut().filter(its()) {
                object.modifiers(source.modifiers, serial);
            }
            self.told = Some(source.modifiers);
        }
        self.focus = Some(focus);
    }

    fn add(&mut self, wl: wire::WlKeyboard, app: ClientId) {
        let mut object = Object {
            wl,
            app,
            keymap: None,
            entered: None,
        };
        let has_it = self.app() == Some(&object.app);
        // One that is gone has left its modifiers, but no keymap.
        let speaks = self.sources.get(&self.speaks).filter(|_| has_it);
        let source = speaks.or_else(|| self.sources.get(&KeyboardId::SEAT));
        if let Some(source) = source {
            object.keymap(&source.keymap);
        }
        if object.wl.version() >= 4 {
            object.wl.repeat_info(self.repeat.0, self.repeat.1);
        }
        if let Some(focus) = self.focus.as_ref().filter(|_| has_it) {
            let serial = Serial::next();
            object.enter(&focus.object, &self.held.keys(), serial);
            object.modifiers(self.told.unwrap_or_default(), serial);
        }
        self.objects.push(object);
    }

    /// A virtual one is gone. What it held comes up.
    pub(super) fn drop_source(&mut self, keyboard: KeyboardId, time_ms: u32) {
        for key in self.held.drop_keyboard(keyboard) {
            self.say_key(key, KeyState::Released, time_ms);
        }
        if let Some(source) = self.sources.get_mut(&keyboard)
            && self.speaks == keyboard
        {
            source.modifiers = KeyModifiers::default();
            self.speak(keyboard);
        }
        self.sources.remove(&keyboard);
    }
}

impl<H> Clients<H> {
    /// `keyboard` has this keymap now, in the text format of xkb, and these modifiers in it.
    pub fn set_keymap(&mut self, keyboard: KeyboardId, keymap: &str, modifiers: KeyModifiers) {
        let all = &self.keyboard.sources;
        if all.get(&keyboard).is_some_and(|s| s.keymap.says(keymap)) {
            self.modifiers(keyboard, modifiers);
            return;
        }
        // An input method types with the keymap that it was told. Apps do not get that one twice.
        let known = all.values().find(|s| s.keymap.says(keymap));
        let keymap = known.map_or_else(|| Keymap::new(keymap), |s| s.keymap.clone());
        if keyboard == KeyboardId::SEAT {
            self.input_method.keymap_changed(&keymap, modifiers);
            let app = self.keyboard.app().cloned();
            for object in &mut self.keyboard.objects {
                // The app with the keyboard hears it with the modifiers.
                if app.as_ref() != Some(&object.app) {
                    object.keymap(&keymap);
                }
            }
        }
        let source = Source { keymap, modifiers };
        self.keyboard.sources.insert(keyboard, source);
        if self.keyboard.speaks == keyboard && keyboard == KeyboardId::SEAT {
            self.keyboard.speak(keyboard);
        }
    }

    /// A key that stays down comes `rate` times a second, after `delay_ms`.
    pub fn set_repeat(&mut self, rate: i32, delay_ms: i32) {
        let now = (rate, delay_ms);
        if std::mem::replace(&mut self.keyboard.repeat, now) != now {
            self.input_method.repeat_changed(now);
            for object in &self.keyboard.objects {
                if object.wl.version() >= 4 {
                    object.wl.repeat_info(rate, delay_ms);
                }
            }
        }
    }

    /// These modifiers are on. Who hears the keys hears it: the input method if it has the keyboard, and
    /// otherwise the app.
    pub fn modifiers(&mut self, keyboard: KeyboardId, now: KeyModifiers) {
        let Some(source) = self.keyboard.sources.get_mut(&keyboard) else {
            return;
        };
        if std::mem::replace(&mut source.modifiers, now) == now {
            return;
        }
        if keyboard == KeyboardId::SEAT && !self.is_locked() && self.input_method.has_keys() {
            self.input_method.modifiers_changed(now);
            // An app that knows of a modifier from before hears that it is gone.
            if self.keyboard.to_method {
                return;
            }
        }
        self.keyboard.speak(keyboard);
    }

    /// A key of `keyboard`, by the kernel's code, for the app with the keyboard. Returns the number that it
    /// heard with it.
    ///
    /// A key of the seat's own keyboard goes to the input method instead, if that has the keyboard. Who heard a
    /// key go down hears it come up, and nobody else.
    pub fn key(&mut self, keyboard: KeyboardId, key: u32, pressed: bool, time_ms: u32) -> Serial {
        if keyboard == KeyboardId::SEAT {
            let serial = Serial::next();
            self.keyboard.to_method = self.key_to_input_method(key, pressed, serial, time_ms);
            if self.keyboard.to_method {
                return serial;
            }
        }
        let held = &mut self.keyboard.held;
        let (heard, state) = if pressed {
            (held.press(keyboard, key), KeyState::Pressed)
        } else {
            (held.release(keyboard, key), KeyState::Released)
        };
        if !heard {
            return Serial::next();
        }
        self.keyboard.speak(keyboard);
        self.keyboard.say_key(key, state, time_ms)
    }

    /// Keys for the app of `surface`, whoever has the keyboard: it stays where it is. Returns how many
    /// `wl_keyboard` heard them.
    pub fn type_into(&mut self, surface: SurfaceId, strokes: &[KeyStroke]) -> usize {
        let Some(target) = self.focus_on(surface) else {
            return 0;
        };
        let keyboard = &mut self.keyboard;
        let has_it = (keyboard.focus.as_ref()).is_some_and(|f| f.surface == surface);
        // An app is in one surface at a time.
        let back = keyboard.focus.clone().filter(|f| f.app == target.app);
        let seat = keyboard.keymap().cloned();
        let mut heard = 0;
        for object in keyboard.objects.iter_mut().filter(|o| o.app == target.app) {
            heard += 1;
            if let Some(keymap) = &seat {
                object.keymap(keymap);
            }
            if !has_it {
                if let Some(back) = &back {
                    object.leave(&back.object, Serial::next());
                }
                object.enter(&target.object, &[], Serial::next());
            }
            let mut told = None;
            let with = |held| KeyModifiers {
                held,
                ..KeyModifiers::default()
            };
            for stroke in strokes {
                if told.replace(stroke.held) != Some(stroke.held) {
                    object.modifiers(with(stroke.held), Serial::next());
                }
                let state = if stroke.pressed {
                    KeyState::Pressed
                } else {
                    KeyState::Released
                };
                let serial = Serial::next().raw();
                object.wl.key(serial, stroke.time_ms, stroke.key, state);
            }
            if !has_it {
                if told.unwrap_or_default() != 0 {
                    object.modifiers(with(0), Serial::next());
                }
                object.leave(&target.object, Serial::next());
                if let Some(back) = &back {
                    object.enter(&back.object, &keyboard.held.keys(), Serial::next());
                }
            }
        }
        if back.is_some() {
            keyboard.told = None;
            keyboard.speak(KeyboardId::SEAT);
        }
        heard
    }

    /// The surface with the keyboard. It can be gone.
    #[must_use]
    pub fn keyboard_focus(&self) -> Option<SurfaceId> {
        Some(self.keyboard.focus.as_ref()?.surface)
    }

    /// Whether `app` has the keyboard, and got it with `serial`.
    #[must_use]
    pub fn got_keyboard_with(&self, app: &ClientId, serial: Serial) -> bool {
        let mut all = self.keyboard.objects.iter();
        all.any(|o| o.app == *app && o.entered == Some(serial))
    }

    fn focus_on(&self, surface: SurfaceId) -> Option<Focus> {
        let object = self.surfaces.object(surface)?.clone();
        let app = object.client()?.id();
        Some(Focus {
            surface,
            object,
            app,
        })
    }
}

impl<H: Host> Clients<H> {
    /// The keyboard goes to `to`, or nowhere. Returns whether that is another one than before.
    pub fn focus_keyboard(&mut self, to: Option<SurfaceId>, now_ms: u64) -> bool {
        let to = to.and_then(|surface| self.focus_on(surface));
        if to.as_ref().map(|f| f.surface) == self.keyboard_focus() {
            return false;
        }
        let serial = Serial::next();
        for step in FOCUS_STEPS {
            match step {
                FocusStep::Leave => self.keyboard.leave(serial),
                FocusStep::Copies => {
                    // Who can read the lock screen should not read what was copied before it.
                    let locks = |f: &&Focus| {
                        let surface = self.surfaces.look(f.surface);
                        surface.is_some_and(|s| s.lock.is_some())
                    };
                    let reader = to.as_ref().filter(|f| !locks(f)).map(|f| f.app.clone());
                    self.focus_copies(reader, serial, now_ms);
                }
                FocusStep::Enter => {
                    if let Some(to) = to.clone() {
                        self.keyboard.enter(to, serial);
                    }
                }
                FocusStep::Text => {
                    self.focus_text(to.as_ref().map(|f| (f.surface, f.app.clone())));
                }
            }
        }
        true
    }

    pub(super) fn add_keyboard(&mut self, keyboard: wire::WlKeyboard, app: ClientId) {
        self.keyboard.add(keyboard, app);
    }
}

impl Interface for wire::WlKeyboard {
    type Data = Plain;

    fn request<H: Host>(
        _: Call<'_, Self, H>,
        _: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        None
    }

    fn gone<H: Host>(clients: &mut Clients<H>, object: &Self, (): &Plain) -> Option<ClientEvent> {
        clients.keyboard.objects.retain(|o| o.wl != *object);
        None
    }
}
