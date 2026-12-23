//! Key events: the engine reads a press through the keyboard's XKB state, asks the shell what it
//! means (`poise_shell_i3::bindings`), and forwards it to the client or not.
//!
//! A press is read in up to three ways, tried in this order: the physical key (`bindcode`), the
//! keysym on the key's first level with every held modifier, and the keysym the layout produces
//! with the modifiers it used up removed. So on a Swedish keyboard both `Mod4+Shift+2` and
//! `Mod4+quotedbl` are the same press, with no table of shifted keys.

use std::collections::HashMap;

use poise_config::InputAction;
use poise_input::{KeyReading, Modifiers, keycode_key};
use poise_shell_i3::{KeyContext, KeyId, KeyReadings, KeySource};
use crate::drm::health::EmergencyChord;
use serde_json::json;
use smithay::backend::input::{KeyState, Keycode};
use smithay::input::keyboard::{FilterResult, Keysym, xkb};
use smithay::reexports::wayland_protocols_misc::zwp_virtual_keyboard_v1::server::zwp_virtual_keyboard_v1::{
    self, ZwpVirtualKeyboardV1,
};
use smithay::reexports::wayland_server::backend::{ClientId, ObjectId};
use smithay::reexports::wayland_server::protocol::wl_keyboard::KeymapFormat;
use smithay::reexports::wayland_server::{Client, DataInit, Dispatch, DisplayHandle, Resource};
use smithay::utils::SERIAL_COUNTER;
use smithay::wayland::virtual_keyboard::{VirtualKeyboardManagerState, VirtualKeyboardUserData};
use tracing::{debug, warn};

use crate::state::PoiseState;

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
    /// The source number the next virtual keyboard gets; the seat keyboard is `KeyId::SEAT`.
    last_source: KeySource,
}

struct VirtualKeyboard {
    state: xkb::State,
    modifiers: Modifiers,
    source: KeySource,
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
        self.idle_notifier_state.notify_activity(&self.seat);
        let now_ms = self.now_ms();
        self.shell.ai.record_human_input(now_ms);
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        let serial = SERIAL_COUNTER.next_serial();
        let pressed = state == KeyState::Pressed;
        let mut action: Option<InputAction> = None;

        keyboard.input::<(), _>(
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
                let forward;
                (forward, action) = poise.route_key(KeyId::seat(keycode.raw()), &readings, pressed);
                if forward {
                    FilterResult::Forward
                } else {
                    FilterResult::Intercept(())
                }
            },
        );
        self.finish_key(action);
    }

    /// A key event from a real keyboard. The emergency exit comes before everything else, so it
    /// also works while input is held.
    pub fn physical_key(
        &mut self,
        emergency: &mut EmergencyChord,
        keycode: Keycode,
        state: KeyState,
        time_msec: u32,
    ) -> PhysicalKey {
        let evdev = keycode.raw().saturating_sub(8);
        if emergency.feed(evdev, state == KeyState::Pressed) {
            if !self.is_session_locked() {
                return PhysicalKey::EmergencyExit;
            }
            warn!(
                "emergency exit chord ignored while the session is locked \
                 (switch VT and kill poise instead)"
            );
        }
        self.forward_key(keycode, state, time_msec);
        self.pending_vt_switch
            .take()
            .map_or(PhysicalKey::Done, PhysicalKey::SwitchVt)
    }

    /// A button event from a real mouse. A press while input is held is dropped with its release.
    pub fn physical_button(&mut self, button: u32, pressed: bool, time_msec: u32) {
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
        self.shell.release_held_keys();
        // A gesture the shell holds loses its fingers too.
        self.cancel_shell_gesture(self.now_ms() as u32);
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        let time = self.now_ms() as u32;
        for keycode in keyboard.pressed_keys() {
            let forward = !self.shell.take_intercepted(KeyId::seat(keycode.raw()));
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

    fn finish_key(&mut self, action: Option<InputAction>) {
        if let Some(action) = action {
            self.execute_input_action(action);
        } else {
            self.refresh_command_palette_preview();
            self.sync_scene(0.0);
        }
        self.shell.wm.active_binding_trigger = None;
    }

    /// Decide what a key event does: whether clients get it, and the action to run. The shell
    /// decides; the engine toggles the inhibitor, and runs what the shell returns now.
    fn route_key(
        &mut self,
        id: KeyId,
        readings: &KeyReadings,
        pressed: bool,
    ) -> (bool, Option<InputAction>) {
        let cx = KeyContext {
            scene: &self.scene,
            locked: self.is_session_locked(),
            inhibitor: self.focused_inhibitor_state(),
            now_ms: self.now_ms(),
            input_held: self.input_held,
        };
        let decision = self.shell.route_key(id, readings, pressed, &cx);
        if decision.toggle_inhibitor {
            self.toggle_focused_inhibitor();
        }
        self.run_shell_actions(decision.actions);
        if decision.trigger.is_some() {
            self.shell.wm.active_binding_trigger = decision.trigger;
        }
        (decision.forward, decision.action)
    }

    #[must_use]
    pub fn next_key_repeat_deadline(&self) -> Option<std::time::Duration> {
        self.shell
            .next_key_repeat_deadline(self.is_session_locked(), self.now_ms())
    }

    pub fn tick_key_repeat(&mut self) {
        let (locked, now) = (self.is_session_locked(), self.now_ms());
        let action = self.shell.tick_key_repeat(locked, now);
        if let Some(action) = action {
            self.execute_input_action(action);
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
        // SAFETY: libxkbcommon maps the client's fd privately and copies what it needs.
        let keymap = unsafe {
            xkb::Keymap::new_from_fd(
                &xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
                fd,
                *size as usize,
                xkb::KEYMAP_FORMAT_TEXT_V1,
                xkb::KEYMAP_COMPILE_NO_FLAGS,
            )
        };
        match keymap {
            Ok(Some(keymap)) => {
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
            _ => debug!("virtual keyboard sent a keymap that does not compile"),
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
        let mut action = None;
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
                    kbd.modifiers = Modifiers {
                        super_key: held(xkb::MOD_NAME_LOGO),
                        alt: held(xkb::MOD_NAME_ALT),
                        ctrl: held(xkb::MOD_NAME_CTRL),
                        shift: held(xkb::MOD_NAME_SHIFT),
                        mod5: held(xkb::MOD_NAME_ISO_LEVEL3_SHIFT),
                    };
                }
            }
            zwp_virtual_keyboard_v1::Request::Key {
                key, state: down, ..
            } => {
                state.idle_notifier_state.notify_activity(&state.seat);
                if let Some(kbd) = state.keys.virtual_keyboards.get(&id) {
                    // evdev code -> XKB keycode (+8).
                    let keycode = Keycode::new(key.saturating_add(8));
                    let readings = read_key(&kbd.state, keycode, kbd.modifiers);
                    let key = KeyId {
                        source: kbd.source,
                        code: keycode.raw(),
                    };
                    let forward;
                    (forward, action) = state.route_key(key, &readings, *down == 1);
                    if !forward {
                        state.finish_key(action);
                        return;
                    }
                }
            }
            _ => {}
        }
        <VirtualKeyboardManagerState as Dispatch<_, _, Self>>::request(
            state, client, keyboard, request, data, dh, data_init,
        );
        if action.is_some() {
            state.finish_key(action);
        }
    }

    fn destroyed(
        state: &mut Self,
        client: ClientId,
        keyboard: &ZwpVirtualKeyboardV1,
        data: &VirtualKeyboardUserData<Self>,
    ) {
        if let Some(kbd) = state.keys.virtual_keyboards.remove(&keyboard.id()) {
            state.shell.forget_key_source(kbd.source);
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
            let key = surface.id();
            if let Some(window) = self.surface_to_window.get(&key) {
                json!({ "kind": "window", "window": window.raw(), "alive": surface.is_alive() })
            } else if let Some(layer) = self.layer_surfaces.get(&key) {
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
