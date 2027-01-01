//! Key events: the engine reads a press through the keyboard's XKB state, asks the shell what it
//! means (`poise_shell_i3::bindings`), and forwards it to the client or not.
//!
//! A press is read in up to three ways, tried in this order: the physical key (`bindcode`), the
//! keysym on the key's first level with every held modifier, and the keysym the layout produces
//! with the modifiers it used up removed. So on a Swedish keyboard both `Mod4+Shift+2` and
//! `Mod4+quotedbl` are the same press, with no table of shifted keys.

pub mod emergency;

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use poise_input::{KeyReading, Modifiers, keycode_key};
use poise_shell::{Effects, Event, Handled, Inhibitor, KeyId, KeyReadings, KeySource};
use emergency::EmergencyChord;
use serde_json::json;
use poise_types::input::DeviceId;
use smithay::backend::input::{KeyState, Keycode};
use smithay::input::keyboard::{FilterResult, Keysym, xkb};
use smithay::reexports::wayland_protocols_misc::zwp_virtual_keyboard_v1::server::zwp_virtual_keyboard_v1::{
    self, ZwpVirtualKeyboardV1,
};
use smithay::reexports::wayland_server::backend::{ClientId, ObjectId};
use smithay::reexports::wayland_server::protocol::wl_keyboard::KeymapFormat;
use smithay::reexports::wayland_server::{Client, DataInit, Dispatch, DisplayHandle, Resource};
use smithay::utils::SERIAL_COUNTER;
use smithay::wayland::virtual_keyboard::{
    VirtualKeyboardManagerState, VirtualKeyboardUserData, read_keymap,
};
use tracing::{debug, warn};

use crate::desktop_compat::monotonic_now;
use crate::state::PoiseState;
use crate::take_input::key_state;

/// What the backend has to do after a key event from a real keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhysicalKey {
    Done,
    SwitchVt(i32),
    EmergencyExit,
}

/// The virtual keyboards, each with its own keymap and a source number for the shell.
#[derive(Default)]
pub(crate) struct KeyRouter {
    /// Mouse buttons that are down, and whether clients saw the press.
    buttons: HashMap<u32, bool>,
    virtual_keyboards: HashMap<ObjectId, VirtualKeyboard>,
    /// The key on its way comes from [`PoiseState::command_key`].
    from_command: bool,
    /// The button that goes to the shell now is one of a real mouse.
    pub(crate) on_mouse: bool,
    /// The source number the next virtual keyboard gets; the seat keyboard is `KeyId::SEAT`.
    last_source: KeySource,
    /// Keys that are down.
    down: HashSet<KeyId>,
    /// Keys whose press the client did not get, so it does not get the release either.
    intercepted: HashSet<KeyId>,
    /// Escape was pressed during a drag of an app; [`PoiseState::finish_key`] ends it.
    gives_up_drag: bool,
    /// Behind the lock: the locked binding each press used, and the one bound to its release.
    locked_keys: HashMap<KeyId, (Option<usize>, Option<usize>)>,
    /// What the shell asked for on a key event inside the keyboard's filter, where keyboard focus
    /// cannot change: it runs once the filter returns ([`PoiseState::finish_key`]).
    pub(crate) pending_fx: Effects,
    /// A key event is inside the keyboard's filter.
    pub(crate) in_filter: bool,
    /// Key events the shell got (`Event::Key`), for the tests of the lock (none behind it).
    pub(crate) to_shell: u64,
    /// Locked bindings the engine matched (`Event::LockedBinding`).
    pub(crate) locked_bindings: u64,
}

struct VirtualKeyboard {
    state: xkb::State,
    modifiers: Modifiers,
    source: KeySource,
}

impl KeyRouter {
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
        let keyboards = self.virtual_keyboards.values();
        keyboards.map(|kbd| (kbd.source, kbd.modifiers))
    }
}

/// The lowercase name that a config can use for `sym`. `None` for uppercase letters: a config
/// always means the lowercase one, so `Mod4+a` must not match a translated `A`.
fn bindable_name(sym: Keysym) -> Option<String> {
    let name = xkb::keysym_get_name(sym);
    (xkb::keysym_from_name(&name, xkb::KEYSYM_CASE_INSENSITIVE) == sym)
        .then(|| name.to_ascii_lowercase())
}

/// Read a key press. `modifiers` are the ones held when the key went down.
fn read_key(state: &xkb::State, keycode: Keycode, modifiers: Modifiers) -> KeyReadings {
    let keymap = state.get_keymap();
    let consumed_mask = state.key_get_consumed_mods(keycode);
    let unused = |name: &str| {
        let idx = keymap.mod_get_index(name);
        idx == xkb::MOD_INVALID || consumed_mask & (1 << idx) == 0
    };
    let translated = Modifiers {
        super_key: modifiers.super_key && unused(xkb::MOD_NAME_LOGO),
        alt: modifiers.alt && unused(xkb::MOD_NAME_ALT),
        ctrl: modifiers.ctrl && unused(xkb::MOD_NAME_CTRL),
        shift: modifiers.shift && unused(xkb::MOD_NAME_SHIFT),
        mod5: modifiers.mod5 && unused(xkb::MOD_NAME_ISO_LEVEL3_SHIFT),
    };
    let mut binding = vec![KeyReading {
        modifiers,
        key: keycode_key(keycode.raw()),
    }];
    let raw = keymap.key_get_syms_by_level(keycode, state.key_get_layout(keycode), 0);
    for (syms, modifiers) in [(raw, modifiers), (state.key_get_syms(keycode), translated)] {
        binding.extend(
            syms.iter()
                .filter_map(|s| bindable_name(*s))
                .map(|key| KeyReading { modifiers, key }),
        );
    }
    let text = xkb::keysym_get_name(state.key_get_one_sym(keycode)).to_ascii_lowercase();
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

fn is_modifier_key(state: &xkb::State, keycode: Keycode) -> bool {
    state
        .get_keymap()
        .key_get_syms_by_level(keycode, state.key_get_layout(keycode), 0)
        .first()
        .is_some_and(|s| s.is_modifier_key())
}

impl PoiseState {
    pub fn forward_key(&mut self, keycode: Keycode, state: KeyState, time_msec: u32) {
        self.clients.user_acted(self.now_ms());
        if state == KeyState::Pressed {
            self.hide_pointer_for_key();
        }
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        let serial = SERIAL_COUNTER.next_serial();
        let pressed = state == KeyState::Pressed;
        let to = keyboard.current_focus();

        let kept = keyboard.input::<(), _>(
            self,
            keycode,
            state,
            serial,
            time_msec,
            |poise, mods, handle| {
                let after = Modifiers {
                    super_key: mods.logo,
                    alt: mods.alt,
                    ctrl: mods.ctrl,
                    shift: mods.shift,
                    mod5: mods.iso_level3_shift,
                };
                let before = std::mem::replace(&mut poise.current_modifiers, after);
                let readings = {
                    let xkb = handle.xkb().lock().unwrap();
                    // SAFETY: the state is only read, while its lock is held.
                    let xkb_state = unsafe { xkb.state() };
                    // A modifier key does not modify itself: `bindsym Super_L` has no modifier.
                    let held = if is_modifier_key(xkb_state, keycode) {
                        before
                    } else {
                        after
                    };
                    read_key(xkb_state, keycode, held)
                };
                if poise.route_key(KeyId::seat(keycode.raw()), &readings, pressed) {
                    FilterResult::Forward
                } else {
                    FilterResult::Intercept(())
                }
            },
        );
        if pressed && kept.is_none() {
            self.user_acted_on(to.as_ref(), serial);
        }
        self.finish_key();
        self.tell_layout_switch();
    }

    /// A key that a client sent as a command (`poise_key`). The shell hears that nobody pressed it.
    pub(crate) fn command_key(&mut self, keycode: Keycode, state: KeyState, time_msec: u32) {
        self.keys.from_command = true;
        self.forward_key(keycode, state, time_msec);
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
        self.forward_key((code + 8).into(), key_state(pressed), time_msec);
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
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        let time = self.now_ms() as u32;
        for keycode in keyboard.pressed_keys() {
            let forward = !self.keys.intercepted.remove(&KeyId::seat(keycode.raw()));
            keyboard.input::<(), _>(
                self,
                keycode,
                KeyState::Released,
                SERIAL_COUNTER.next_serial(),
                time,
                |_, _, _| {
                    if forward {
                        FilterResult::Forward
                    } else {
                        FilterResult::Intercept(())
                    }
                },
            );
        }
        self.current_modifiers = Modifiers::NONE;
    }

    /// Run what the shell asked for on the last key event, now that the keyboard's filter is
    /// done (contract 1).
    pub(crate) fn finish_key(&mut self) {
        self.with_shell(|shell, me| {
            let mut fx = std::mem::take(&mut me.keys.pending_fx);
            me.finish_shell_call(shell, &mut fx);
            me.keys.pending_fx = fx;
        });
        self.after_shell_call();
        if std::mem::take(&mut self.keys.gives_up_drag) {
            self.cancel_app_drag();
        }
    }

    /// Give the shell an event from inside the keyboard's filter; its effects wait for
    /// [`Self::finish_key`].
    fn shell_event_in_filter(&mut self, event: &Event) -> Handled {
        match event {
            Event::Key { .. } => {
                self.keys.to_shell += 1;
                crate::counters::SHELL_KEYS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            Event::LockedBinding { .. } => self.keys.locked_bindings += 1,
            _ => {}
        }
        self.sync_world_seat();
        self.keys.in_filter = true;
        let handled = self.with_shell(|shell, me| {
            let mut fx = std::mem::take(&mut me.keys.pending_fx);
            let handled = shell.event(me, event, &mut fx);
            me.keys.pending_fx = fx;
            handled
        });
        self.keys.in_filter = false;
        handled
    }

    /// Decide whether the client gets a key event. The shell decides, except behind the lock:
    /// there no key reaches the shell, and the engine matches the locked bindings itself.
    pub(crate) fn route_key(&mut self, id: KeyId, readings: &KeyReadings, pressed: bool) -> bool {
        if pressed {
            self.keys.down.insert(id);
        } else {
            self.keys.down.remove(&id);
        }
        let held = self.input_held;
        if self.is_session_locked() {
            return self.route_locked_key(id, readings, pressed, held);
        }
        // Escape gives up the drag that an app is in the middle of.
        let escapes = |r: &KeyReading| r.key.eq_ignore_ascii_case("escape");
        if pressed
            && self.app_drag_runs()
            && (escapes(&readings.text) || readings.binding.iter().any(escapes))
        {
            self.keys.gives_up_drag = true;
            self.keys.intercepted.insert(id);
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
        let handled = self.shell_event_in_filter(&event).is_handled();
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
                let _ = self.shell_event_in_filter(&event);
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
            let _ = self.shell_event_in_filter(&event);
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

    fn update_virtual_keymap(&mut self, id: ObjectId, request: &zwp_virtual_keyboard_v1::Request) {
        let zwp_virtual_keyboard_v1::Request::Keymap { format, fd, size } = request else {
            return;
        };
        let Ok(fd) = fd.try_clone() else {
            return;
        };
        if *format != KeymapFormat::XkbV1 as u32 {
            return;
        }
        match read_keymap(fd, *size as usize) {
            Ok(keymap) => {
                let source = match self.keys.virtual_keyboards.get(&id) {
                    Some(old) => old.source,
                    None => {
                        self.keys.last_source += 1;
                        self.keys.last_source
                    }
                };
                let keyboard = VirtualKeyboard {
                    state: xkb::State::new(&keymap),
                    modifiers: Modifiers::NONE,
                    source,
                };
                self.keys.virtual_keyboards.insert(id, keyboard);
            }
            Err(err) => debug!("the keymap of a virtual keyboard: {err}"),
        }
    }
}

/// Virtual keyboards (`wtype`, on-screen keyboards) trigger bindings like real ones, as in sway.
/// Smithay's own handler only sends their keys to the focused client, so it runs after this one,
/// for the keys no binding took.
impl Dispatch<ZwpVirtualKeyboardV1, VirtualKeyboardUserData<Self>> for PoiseState {
    fn request(
        state: &mut Self,
        client: &Client,
        keyboard: &ZwpVirtualKeyboardV1,
        request: zwp_virtual_keyboard_v1::Request,
        data: &VirtualKeyboardUserData<Self>,
        dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let id = keyboard.id();
        let mut routed = false;
        match &request {
            zwp_virtual_keyboard_v1::Request::Keymap { .. } => {
                state.update_virtual_keymap(id, &request);
            }
            zwp_virtual_keyboard_v1::Request::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
            } => {
                let mut changed = false;
                if let Some(kbd) = state.keys.virtual_keyboards.get_mut(&id) {
                    kbd.state.update_mask(
                        *mods_depressed,
                        *mods_latched,
                        *mods_locked,
                        0,
                        0,
                        *group,
                    );
                    let held = |name: &str| {
                        kbd.state.mod_name_is_active(
                            name,
                            xkb::STATE_MODS_DEPRESSED | xkb::STATE_MODS_LATCHED,
                        )
                    };
                    let now = Modifiers {
                        super_key: held(xkb::MOD_NAME_LOGO),
                        alt: held(xkb::MOD_NAME_ALT),
                        ctrl: held(xkb::MOD_NAME_CTRL),
                        shift: held(xkb::MOD_NAME_SHIFT),
                        mod5: held(xkb::MOD_NAME_ISO_LEVEL3_SHIFT),
                    };
                    changed = std::mem::replace(&mut kbd.modifiers, now) != now;
                }
                if changed && !state.is_session_locked() {
                    state.deliver(&Event::ModifiersChanged);
                }
            }
            zwp_virtual_keyboard_v1::Request::Key {
                key, state: down, ..
            } => {
                state.clients.user_acted(state.now_ms());
                if *down == 1 {
                    state.hide_pointer_for_key();
                }
                if let Some(kbd) = state.keys.virtual_keyboards.get(&id) {
                    // evdev code -> XKB keycode (+8).
                    let keycode = Keycode::new(key.saturating_add(8));
                    let readings = read_key(&kbd.state, keycode, kbd.modifiers);
                    let key = KeyId {
                        source: kbd.source,
                        code: keycode.raw(),
                    };
                    routed = true;
                    if !state.route_key(key, &readings, *down == 1) {
                        state.finish_key();
                        return;
                    }
                }
            }
            _ => {}
        }
        if let zwp_virtual_keyboard_v1::Request::Key { state: 1, .. } = &request
            && let Some(keyboard) = state.seat.get_keyboard()
        {
            // An input method hands real keys on this way. Smithay gives the key a later serial.
            let to = keyboard.current_focus();
            state.user_acted_on(to.as_ref(), SERIAL_COUNTER.next_serial());
        }
        <VirtualKeyboardManagerState as Dispatch<_, _, Self>>::request(
            state, client, keyboard, request, data, dh, data_init,
        );
        if routed {
            state.finish_key();
        }
    }

    fn destroyed(
        state: &mut Self,
        client: ClientId,
        keyboard: &ZwpVirtualKeyboardV1,
        data: &VirtualKeyboardUserData<Self>,
    ) {
        if let Some(kbd) = state.keys.virtual_keyboards.remove(&keyboard.id()) {
            let gone: Vec<KeyId> = state
                .keys
                .down
                .iter()
                .copied()
                .filter(|k| k.source == kbd.source)
                .collect();
            for key in gone {
                state.release_key_held(key);
                state.keys.intercepted.remove(&key);
            }
            state.world.set_modifiers(kbd.source, Modifiers::NONE);
            if kbd.modifiers != Modifiers::NONE && !state.is_session_locked() {
                state.deliver(&Event::ModifiersChanged);
            }
        }
        <VirtualKeyboardManagerState as Dispatch<_, _, Self>>::destroyed(
            state, client, keyboard, data,
        );
    }
}

impl PoiseState {
    /// What has the seat keyboard, for `poisectl debug dump`: `keyboard_focus` names the surface
    /// keys go to (a window, a layer surface, a lock surface, a popup), `keyboard_grab` a grab
    /// that decides that instead of Poise.
    pub(crate) fn keyboard_debug_json(&self) -> (serde_json::Value, serde_json::Value) {
        let Some(keyboard) = self.seat.get_keyboard() else {
            return (serde_json::Value::Null, serde_json::Value::Null);
        };
        let focus = keyboard.current_focus().map_or(serde_json::Value::Null, |surface| {
            let id = self.clients.surfaces.id(&surface);
            if let Some(window) = self.window_of(&surface) {
                json!({ "kind": "window", "window": window.raw(), "alive": surface.is_alive() })
            } else if let Some(layer) = self.layer_of(&surface) {
                json!({
                    "kind": "layer",
                    "namespace": layer.namespace,
                    "layer": format!("{:?}", layer.layer).to_ascii_lowercase(),
                    "interactivity": format!("{:?}", layer.keyboard_interactivity).to_ascii_lowercase(),
                    "mapped": layer.mapped,
                    "alive": surface.is_alive(),
                })
            } else if self
                .session_lock
                .surfaces()
                .is_some_and(|m| m.values().any(|e| e.lock_surface.wl_surface() == &surface))
            {
                json!({ "kind": "lock", "alive": surface.is_alive() })
            } else if let Some(popup) = id.and_then(|id| self.popups.popups.get(&id)) {
                let window = popup.window.map(poise_types::WindowId::raw);
                json!({ "kind": "popup", "window": window, "alive": surface.is_alive() })
            } else {
                json!({ "kind": "other", "alive": surface.is_alive() })
            }
        });
        let grab = keyboard
            .with_grab(|serial, grab| {
                json!({
                    "serial": u32::from(serial),
                    "start_focus_alive": grab.start_data().focus.as_ref().map(|s| s.is_alive()),
                })
            })
            .unwrap_or(serde_json::Value::Null);
        (focus, grab)
    }
}
