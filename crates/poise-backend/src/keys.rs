//! Key events: the engine reads a press through the keyboard's XKB state, asks the shell what it
//! means (`poise_shell_i3::bindings`), and forwards it to the client or not.
//!
//! A press is read in up to three ways, tried in this order: the physical key (`bindcode`), the
//! keysym on the key's first level with every held modifier, and the keysym the layout produces
//! with the modifiers it used up removed. So on a Swedish keyboard both `Mod4+Shift+2` and
//! `Mod4+quotedbl` are the same press, with no table of shifted keys.

pub mod emergency;

mod xkb;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

use emergency::EmergencyChord;
use poise_input::{KeyReading, Modifiers};
use poise_shell::{Effects, Event, Handled, Inhibitor, KeyId, KeyReadings, KeySource};
use poise_types::input::DeviceId;
use poise_wayland::{KeyModifiers, KeyboardId};
use serde_json::json;
use tracing::{debug, warn};

use crate::clock::monotonic_now;
use crate::state::PoiseState;

pub(crate) use xkb::Keys;
pub use xkb::LedState;

/// What the backend has to do after a key event from a real keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhysicalKey {
    Done,
    SwitchVt(i32),
    EmergencyExit,
}

/// The keyboards, and what is down on them.
pub(crate) struct KeyRouter {
    /// The one that all real ones share.
    pub(crate) seat: Keys,
    /// Mouse buttons that are down, and whether clients saw the press.
    buttons: HashMap<u32, bool>,
    /// Of the apps that type. Their numbers are those that the shell knows them by.
    virtual_keyboards: BTreeMap<KeyboardId, Keys>,
    /// The key on its way comes from [`PoiseState::command_key`].
    from_command: bool,
    /// The button that goes to the shell now is one of a real mouse.
    pub(crate) on_mouse: bool,
    /// Keys that are down.
    down: HashSet<KeyId>,
    /// Keys whose press the client did not get, so it does not get the release either.
    intercepted: HashSet<KeyId>,
    /// Behind the lock: the locked binding each press used, and the one bound to its release.
    locked_keys: HashMap<KeyId, (Option<usize>, Option<usize>)>,
    /// Key events the shell got (`Event::Key`), for the tests of the lock (none behind it).
    pub(crate) to_shell: u64,
    /// Locked bindings the engine matched (`Event::LockedBinding`).
    pub(crate) locked_bindings: u64,
}

impl KeyRouter {
    pub(crate) fn new(seat: Keys) -> Self {
        Self {
            seat,
            buttons: HashMap::new(),
            virtual_keyboards: BTreeMap::new(),
            from_command: false,
            on_mouse: false,
            down: HashSet::new(),
            intercepted: HashSet::new(),
            locked_keys: HashMap::new(),
            to_shell: 0,
            locked_bindings: 0,
        }
    }

    /// What is down, by the kernel's codes. A key or button that is stuck shows here.
    pub(crate) fn held_json(&self) -> serde_json::Value {
        let seat = self.down.iter().filter(|k| k.source == KeyId::SEAT);
        let mut keys: Vec<u32> = seat.map(|k| k.code.saturating_sub(8)).collect();
        let mut buttons: Vec<u32> = self.buttons.keys().copied().collect();
        keys.sort_unstable();
        buttons.sort_unstable();
        json!({ "keys": keys, "buttons": buttons })
    }

    /// The modifiers that each virtual keyboard holds.
    pub(crate) fn virtual_modifiers(&self) -> impl Iterator<Item = (KeySource, Modifiers)> + '_ {
        let keyboards = self.virtual_keyboards.iter();
        keyboards.map(|(keyboard, keys)| (keyboard.0, keys.held()))
    }
}

/// How the shell calls a key that the kernel calls `key`.
const fn id_of(keyboard: KeyboardId, key: u32) -> KeyId {
    KeyId {
        source: keyboard.0,
        code: key.saturating_add(8),
    }
}

impl PoiseState {
    /// A key of the seat's keyboard, by the kernel's code.
    pub fn forward_key(&mut self, key: u32, pressed: bool, time_msec: u32) {
        self.clients.user_acted(self.now_ms());
        if pressed {
            self.hide_pointer_for_key();
        }
        self.keys.seat.key(key, pressed);
        let seat = &self.keys.seat;
        let before = std::mem::replace(&mut self.current_modifiers, seat.on());
        // A modifier key does not modify itself: `bindsym Super_L` has no modifier.
        let held = if seat.is_modifier(key) {
            before
        } else {
            self.current_modifiers
        };
        let readings = seat.read(key, held);
        self.note_keyboard_leds();
        self.take_key(KeyboardId::SEAT, key, &readings, pressed, time_msec);
        self.tell_layout_switch();
    }

    /// The shell says whether the app gets the key. What else it wants comes after the key.
    fn take_key(
        &mut self,
        keyboard: KeyboardId,
        key: u32,
        readings: &KeyReadings,
        pressed: bool,
        time_msec: u32,
    ) {
        let mut fx = std::mem::take(&mut self.effects);
        if self.route_key(id_of(keyboard, key), readings, pressed, &mut fx) {
            let to = self.clients.keyboard_focus();
            let serial = self.clients.key(keyboard, key, pressed, time_msec);
            if pressed {
                let to = to.and_then(|to| self.clients.surfaces.object(to)).cloned();
                self.user_acted_on(to.as_ref(), serial.raw().into());
            }
        }
        if keyboard == KeyboardId::SEAT {
            self.tell_modifiers();
        }
        self.finish_key(fx);
    }

    /// Who types hears which modifiers are on, also when the shell took the key.
    pub(crate) fn tell_modifiers(&mut self) {
        let now = self.keys.seat.modifiers();
        self.clients.modifiers(KeyboardId::SEAT, now);
    }

    /// A key that a client sent as a command (`poise_key`). The shell hears that nobody pressed it.
    pub(crate) fn command_key(&mut self, key: u32, pressed: bool, time_msec: u32) {
        self.keys.from_command = true;
        self.forward_key(key, pressed, time_msec);
        self.keys.from_command = false;
    }

    /// A key event from a real keyboard, by the kernel's code. The emergency exit comes before
    /// everything else, so it also works while input is held.
    pub fn physical_key(
        &mut self,
        emergency: &mut EmergencyChord,
        keyboard: DeviceId,
        code: u32,
        pressed: bool,
        time_msec: u32,
    ) -> PhysicalKey {
        if pressed {
            self.typed_on(keyboard);
        }
        if emergency.feed(code, pressed) {
            if !self.is_session_locked() {
                return PhysicalKey::EmergencyExit;
            }
            warn!(
                "emergency exit chord ignored while the session is locked \
                 (switch VT and kill poise instead)"
            );
        }
        // The kernel stamps it on the same clock, in milliseconds that wrap around.
        let now = monotonic_now();
        let ago = Duration::from_millis((now.as_millis() as u32).wrapping_sub(time_msec).into());
        let at = (ago < Duration::from_secs(1)).then(|| now.saturating_sub(ago));
        self.resize_times.borrow_mut().input(at);
        self.forward_key(code, pressed, time_msec);
        self.resize_times.borrow_mut().input(None);
        self.pending_vt_switch
            .take()
            .map_or(PhysicalKey::Done, PhysicalKey::SwitchVt)
    }

    /// A button event from a real mouse.
    pub fn physical_button(&mut self, button: u32, pressed: bool, time_msec: u32) {
        self.keys.on_mouse = true;
        self.command_button(button, pressed, time_msec);
        self.keys.on_mouse = false;
    }

    /// As [`Self::physical_button`] for a client's command (`poise_button`), and the shell hears
    /// that nobody pressed it. A press while input is held is dropped with its release.
    pub(crate) fn command_button(&mut self, button: u32, pressed: bool, time_msec: u32) {
        let seen = if pressed {
            self.keys.buttons.insert(button, !self.input_held);
            !self.input_held
        } else {
            self.keys.buttons.remove(&button).unwrap_or(false)
        };
        if seen {
            self.forward_pointer_button(button, pressed, time_msec);
        }
    }

    /// The session goes away. From here until [`Self::resume_input`] nobody sees where input
    /// would go, so it only switches the VT. Everything that is down is let go first.
    pub fn hold_input(&mut self) {
        self.release_held_keys();
        self.let_go_of_screen_input();
        let time = self.now_ms() as u32;
        for (button, seen) in std::mem::take(&mut self.keys.buttons) {
            if seen {
                self.forward_pointer_button(button, false, time);
            }
        }
        self.input_held = true;
    }

    /// The screens show the session again. Keys and buttons that went down during the hold and
    /// come up later stay hidden from clients.
    pub fn resume_input(&mut self) {
        self.input_held = false;
    }

    /// Let go of every key, when the session loses its input devices (VT switch, suspend). Their
    /// releases never arrive, and a Ctrl+Alt that stays down would keep all bindings from matching.
    pub fn release_held_keys(&mut self) {
        // The shell sees them come up while held: no binding runs, no repeat goes on.
        let down: Vec<KeyId> = self.keys.down.iter().copied().collect();
        for key in down {
            self.release_key_held(key);
        }
        // A gesture the shell holds loses its fingers too.
        self.cancel_shell_gesture(self.now_ms() as u32);
        let time = self.now_ms() as u32;
        for key in self.keys.seat.down().clone() {
            self.keys.seat.key(key, false);
            if !self.keys.intercepted.remove(&id_of(KeyboardId::SEAT, key)) {
                self.clients.key(KeyboardId::SEAT, key, false, time);
            }
        }
        self.tell_modifiers();
        self.note_keyboard_leds();
        self.current_modifiers = Modifiers::NONE;
    }

    /// Do what the shell asked for with a key ([`Self::route_key`]), now that the app has it.
    pub fn finish_key(&mut self, mut fx: Effects) {
        self.with_shell(|shell, me| me.finish_shell_call(shell, &mut fx));
        self.effects = fx;
        self.after_shell_call();
    }

    /// Tell the shell of a key. What it asks for stays in `fx`.
    fn tell_shell(&mut self, event: &Event, fx: &mut Effects) -> Handled {
        match event {
            Event::Key { .. } => {
                self.keys.to_shell += 1;
                crate::counters::SHELL_KEYS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            Event::LockedBinding { .. } => self.keys.locked_bindings += 1,
            _ => {}
        }
        self.sync_world_seat();
        self.with_shell(|shell, me| shell.event(me, event, fx))
    }

    /// Decide whether the client gets a key event. The shell decides, except behind the lock:
    /// there no key reaches the shell, and the engine matches the locked bindings itself.
    /// [`Self::finish_key`] has to follow with `fx`.
    pub fn route_key(
        &mut self,
        id: KeyId,
        readings: &KeyReadings,
        pressed: bool,
        fx: &mut Effects,
    ) -> bool {
        if pressed {
            self.keys.down.insert(id);
        } else {
            self.keys.down.remove(&id);
        }
        let held = self.input_held;
        if self.is_session_locked() {
            return self.route_locked_key(id, readings, pressed, held, fx);
        }
        // Escape gives up the drag that an app is in the middle of.
        let escapes = |r: &KeyReading| r.key.eq_ignore_ascii_case("escape");
        if pressed
            && self.app_drag_runs()
            && (escapes(&readings.text) || readings.binding.iter().any(escapes))
        {
            self.keys.intercepted.insert(id);
            self.cancel_app_drag();
            return false;
        }
        let inhibitor = self.focused_inhibitor_state();
        let event = Event::Key {
            key: id,
            readings: readings.clone(),
            pressed,
            time_ms: self.now_ms() as u32,
            inhibitor: Inhibitor {
                present: inhibitor.present,
                active: inhibitor.active,
            },
            from_device: id.source == KeyId::SEAT && !self.keys.from_command,
            held,
        };
        let handled = self.tell_shell(&event, fx).is_handled();
        if pressed {
            if handled {
                self.keys.intercepted.insert(id);
            } else {
                self.keys.intercepted.remove(&id);
            }
            !handled
        } else {
            // A press the client did not get (also one behind the lock) keeps its release.
            let kept = self.keys.intercepted.remove(&id);
            !handled && !kept
        }
    }

    /// A key behind the lock: a locked binding takes it, or the lock surface gets it.
    fn route_locked_key(
        &mut self,
        id: KeyId,
        readings: &KeyReadings,
        pressed: bool,
        held: bool,
        fx: &mut Effects,
    ) -> bool {
        let find = |on_release: bool, readings: &[KeyReading]| {
            readings.iter().find_map(|r| {
                let key = r.key.to_ascii_lowercase();
                self.engine_config.locked_bindings.iter().position(|b| {
                    b.on_release == on_release && b.modifiers == r.modifiers && b.key == key
                })
            })
        };
        if pressed {
            let used = find(false, &readings.binding);
            let release = find(true, &readings.binding);
            self.keys.locked_keys.insert(id, (used, release));
            if let Some(binding) = used {
                self.keys.intercepted.insert(id);
                let event = Event::LockedBinding {
                    binding,
                    pressed: true,
                    held,
                };
                let _ = self.tell_shell(&event, fx);
                return false;
            }
            // While held nobody sees where the key would go, its release included.
            if held {
                self.keys.intercepted.insert(id);
            } else {
                self.keys.intercepted.remove(&id);
            }
            return !held;
        }
        let forward = !self.keys.intercepted.remove(&id);
        let (used, release) = self.keys.locked_keys.remove(&id).unwrap_or_default();
        let release = release.or_else(|| find(true, std::slice::from_ref(&readings.text)));
        for binding in [used, release].into_iter().flatten() {
            let event = Event::LockedBinding {
                binding,
                pressed: false,
                held,
            };
            let _ = self.tell_shell(&event, fx);
        }
        forward
    }

    /// The shell lets go of a key without a release from the keyboard (a VT switch, a virtual
    /// keyboard that went away): it comes up while held, so no binding runs.
    fn release_key_held(&mut self, key: KeyId) {
        self.keys.down.remove(&key);
        if self.is_session_locked() {
            self.keys.locked_keys.remove(&key);
            return;
        }
        let event = Event::Key {
            key,
            readings: KeyReadings {
                binding: Vec::new(),
                text: KeyReading {
                    modifiers: Modifiers::NONE,
                    key: String::new(),
                },
            },
            pressed: false,
            time_ms: self.now_ms() as u32,
            inhibitor: Inhibitor::default(),
            from_device: false,
            held: true,
        };
        self.call_shell(|shell, me, fx| {
            let _ = shell.event(me, &event, fx);
        });
    }

    /// When the shell's next timer is due (the key repeat's, for the i3 shell).
    #[must_use]
    pub fn next_key_repeat_deadline(&self) -> Option<std::time::Duration> {
        let now = self.now_ms();
        let due = self.shell_timers.values().min()?;
        Some(std::time::Duration::from_millis(due.saturating_sub(now)))
    }

    /// Give the shell its timers that are due.
    pub fn tick_key_repeat(&mut self) {
        let now = self.now_ms();
        while let Some((&token, _)) = self.shell_timers.iter().find(|(_, due)| **due <= now) {
            self.shell_timers.remove(&token);
            self.call_shell(|shell, me, fx| {
                let _ = shell.event(me, &Event::Timer(token), fx);
            });
        }
    }

    /// An app types on a keyboard with this keymap.
    pub(crate) fn virtual_keymap(&mut self, keyboard: KeyboardId, keymap: String) {
        let Some(keys) = Keys::from_text(keymap) else {
            debug!(
                ?keyboard,
                "the keymap of a virtual keyboard does not compile"
            );
            return;
        };
        (self.clients).set_keymap(keyboard, &keys.text(), keys.modifiers());
        self.keys.virtual_keyboards.insert(keyboard, keys);
    }

    /// Virtual keyboards (`wtype`, on-screen keyboards) trigger bindings like real ones, as in sway. An input
    /// method hands real keys on this way.
    pub(crate) fn virtual_key(
        &mut self,
        keyboard: KeyboardId,
        key: u32,
        pressed: bool,
        time_msec: u32,
    ) {
        self.clients.user_acted(self.now_ms());
        if pressed {
            self.hide_pointer_for_key();
        }
        let Some(keys) = self.keys.virtual_keyboards.get(&keyboard) else {
            return;
        };
        let readings = keys.read(key, keys.held());
        self.take_key(keyboard, key, &readings, pressed, time_msec);
    }

    pub(crate) fn virtual_modifiers(&mut self, keyboard: KeyboardId, now: KeyModifiers) {
        let Some(keys) = self.keys.virtual_keyboards.get_mut(&keyboard) else {
            return;
        };
        let before = keys.held();
        keys.set_modifiers(now);
        let changed = keys.held() != before;
        let now = keys.modifiers();
        if changed && !self.is_session_locked() {
            self.deliver(&Event::ModifiersChanged);
        }
        self.clients.modifiers(keyboard, now);
    }

    pub(crate) fn virtual_keyboard_gone(&mut self, keyboard: KeyboardId) {
        let Some(keys) = self.keys.virtual_keyboards.remove(&keyboard) else {
            return;
        };
        let down = self.keys.down.iter().copied();
        let gone: Vec<KeyId> = down.filter(|k| k.source == keyboard.0).collect();
        for key in gone {
            self.release_key_held(key);
            self.keys.intercepted.remove(&key);
        }
        self.world.set_modifiers(keyboard.0, Modifiers::NONE);
        if keys.held() != Modifiers::NONE && !self.is_session_locked() {
            self.deliver(&Event::ModifiersChanged);
        }
    }
}

impl PoiseState {
    /// What has the seat keyboard, for `poisectl debug dump`: `keyboard_focus` names the surface
    /// keys go to (a window, a layer surface, a lock surface, a popup).
    pub(crate) fn keyboard_debug_json(&self) -> serde_json::Value {
        let Some(id) = self.clients.keyboard_focus() else {
            return serde_json::Value::Null;
        };
        let Some(surface) = self.clients.surfaces.object(id) else {
            return json!({ "kind": "other", "alive": false });
        };
        if let Some(window) = self.window_of(surface) {
            json!({ "kind": "window", "window": window.raw(), "alive": true })
        } else if let Some(layer) = self.layer_of(surface) {
            json!({
                "kind": "layer",
                "namespace": layer.namespace,
                "layer": format!("{:?}", layer.layer).to_ascii_lowercase(),
                "interactivity": format!("{:?}", layer.keyboard_interactivity).to_ascii_lowercase(),
                "mapped": layer.mapped,
                "alive": true,
            })
        } else if self.lock_screens.shows(id) {
            json!({ "kind": "lock", "alive": true })
        } else if let Some(popup) = self.popups.popups.get(&id) {
            let window = popup.window.map(poise_types::WindowId::raw);
            json!({ "kind": "popup", "window": window, "alive": true })
        } else {
            json!({ "kind": "other", "alive": true })
        }
    }
}
