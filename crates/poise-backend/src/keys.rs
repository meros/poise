//! Key events: which binding a key press means, as sway decides it, and what clients get to see.
//!
//! A press is read in up to three ways, tried in this order: the physical key (`bindcode`), the
//! keysym on the key's first level with every held modifier, and the keysym the layout produces
//! with the modifiers it used up removed. So on a Swedish keyboard both `Mod4+Shift+2` and
//! `Mod4+quotedbl` are the same press, with no table of shifted keys.

use std::collections::{HashMap, HashSet};

use crate::ai_bridge::EventTopic;
use crate::drm::health::EmergencyChord;
use poise_config::PoiseConfig;
use poise_input::{
    InhibitRoute, InputAction, InputEvent, KeyReading, Keybinding, Keymap, ModeOutcome, Modifiers,
    keycode_key,
};
use poise_wm::WmCommand;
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

/// A key on the seat keyboard (`None`) or on one virtual keyboard.
type KeyId = (Option<ObjectId>, u32);

struct Repeat {
    key: KeyId,
    action: InputAction,
    /// Also runs while the session is locked.
    locked: bool,
    due_ms: u64,
}

/// What the backend has to do after a key event from a real keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhysicalKey {
    Done,
    SwitchVt(i32),
    EmergencyExit,
}

/// What happened to the keys that are down.
#[derive(Default)]
pub(crate) struct KeyRouter {
    /// Keys whose press a binding took, so that clients must not see the release either.
    intercepted: HashSet<KeyId>,
    /// The `--release` binding of the last press. Any other press cancels it.
    awaiting_release: Option<(KeyId, KeyReading)>,
    repeat: Option<Repeat>,
    /// Mouse buttons that are down, and whether clients saw the press.
    buttons: HashMap<u32, bool>,
    virtual_keyboards: HashMap<ObjectId, VirtualKeyboard>,
}

struct VirtualKeyboard {
    state: xkb::State,
    modifiers: Modifiers,
}

/// Every way to read one key press.
struct KeyReadings {
    /// Readings that can match a binding, in order of precedence.
    binding: Vec<KeyReading>,
    /// The reading for overlays, which take text and navigation keys.
    text: KeyReading,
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

/// The configured keymap with every key under the name that key presses are read as: keysym
/// aliases resolved (`Page_Up` is `Prior`), `--to-code` bindings turned into physical keys, and
/// of two bindings for the same press only the last one, as in sway.
pub(crate) fn resolve_keymap(config: &PoiseConfig) -> Keymap {
    let mut keymap = config.build_keymap();
    let layout = keymap
        .bindings
        .iter()
        .any(|b| b.to_code)
        .then(|| compile_layout(config))
        .flatten();
    for binding in &mut keymap.bindings {
        if binding.key.starts_with("code:") {
            continue;
        }
        let sym = xkb::keysym_from_name(&binding.key, xkb::KEYSYM_CASE_INSENSITIVE);
        if sym == Keysym::NoSymbol {
            warn!(key = %binding.key, command = %binding.raw_command, "binding has an unknown key");
            continue;
        }
        let code = layout
            .as_ref()
            .filter(|_| binding.to_code)
            .and_then(|l| only_key_with(l, sym));
        binding.key = match code {
            Some(code) => keycode_key(code.raw()),
            None => {
                if binding.to_code {
                    warn!(key = %binding.key, "--to-code: not exactly one key has this keysym");
                }
                xkb::keysym_get_name(sym).to_ascii_lowercase()
            }
        };
    }
    let mut seen = HashSet::new();
    let mut unique: Vec<Keybinding> = keymap
        .bindings
        .drain(..)
        .rev()
        .filter(|b| {
            let trigger = (b.mode.clone(), b.modifiers, b.key.clone());
            seen.insert((trigger, b.on_release, b.locked))
        })
        .collect();
    unique.reverse();
    keymap.bindings = unique;
    keymap
}

fn compile_layout(config: &PoiseConfig) -> Option<xkb::Keymap> {
    xkb::Keymap::new_from_names(
        &xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
        "",
        "",
        &config.input.xkb_layout,
        config.input.xkb_variant.as_deref().unwrap_or(""),
        config.input.xkb_options.clone(),
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
}

/// The key that has `sym` on the first level of the first layout, if exactly one does.
fn only_key_with(keymap: &xkb::Keymap, sym: Keysym) -> Option<Keycode> {
    let mut found = Vec::new();
    keymap.key_for_each(|keymap, key| {
        if keymap.key_get_syms_by_level(key, 0, 0) == [sym] {
            found.push(key);
        }
    });
    match found[..] {
        [key] => Some(key),
        _ => None,
    }
}

/// Holding a key repeats window management and launch bindings, but not toggles of Poise's own
/// overlays, VT switches or a config reload.
fn repeats(action: &InputAction) -> bool {
    match action {
        InputAction::Wm(WmCommand::ReloadConfig) => false,
        InputAction::Wm(_) | InputAction::WmSequence { .. } | InputAction::Spawn(_) => true,
        _ => false,
    }
}

impl PoiseState {
    pub fn forward_key(&mut self, keycode: Keycode, state: KeyState, time_msec: u32) {
        self.idle_notifier_state.notify_activity(&self.seat);
        let now_ms = self.now_ms();
        self.ai.record_human_input(now_ms);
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
                (forward, action) = poise.route_key((None, keycode.raw()), &readings, pressed);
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
        self.keys.awaiting_release = None;
        self.keys.repeat = None;
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        let time = self.now_ms() as u32;
        for keycode in keyboard.pressed_keys() {
            let forward = !self.keys.intercepted.remove(&(None, keycode.raw()));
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
        self.wm.active_binding_trigger = None;
    }

    /// Decide what a key event does: whether clients get it, and the action to run.
    fn route_key(
        &mut self,
        id: KeyId,
        readings: &KeyReadings,
        pressed: bool,
    ) -> (bool, Option<InputAction>) {
        let locked = self.is_session_locked();
        let mode = self.wm.active_binding_mode.clone();
        if pressed || self.keys.repeat.as_ref().is_some_and(|r| r.key == id) {
            self.keys.repeat = None;
        }

        if !pressed {
            // A client that saw the press always sees the release, or the key sticks there.
            let forward = !self.keys.intercepted.remove(&id);
            if self.input_held {
                // Real keys were all let go when the hold began. One that comes up now went down
                // while nobody could see where it goes.
                return (forward && id.0.is_some(), None);
            }
            let reading = match &self.keys.awaiting_release {
                Some((key, reading)) if *key == id => {
                    let reading = reading.clone();
                    self.keys.awaiting_release = None;
                    reading
                }
                _ => {
                    let text = readings.text.clone();
                    let is_release_binding = self
                        .keymap
                        .lookup_full(&mode, text.modifiers, &text.key, false, false, locked)
                        .is_some();
                    if is_release_binding {
                        return (forward, None);
                    }
                    text
                }
            };
            let (_, action) = self.dispatch_key(&reading, false, locked);
            if action.is_some() {
                self.wm.active_binding_trigger = Some(binding_trigger_from_reading(&reading));
            }
            return (forward, action);
        }

        if self.input_held {
            self.keys.awaiting_release = None;
            let action = [mode.as_str(), "default"]
                .into_iter()
                .find_map(|mode| {
                    self.keymap
                        .bound_reading(mode, &readings.binding, true, locked)
                })
                .map(|(_, binding)| binding.action.clone())
                .filter(|action| matches!(action, InputAction::SwitchVt(_)));
            self.keys.intercepted.insert(id);
            return (false, action);
        }

        self.keys.awaiting_release = self
            .keymap
            .bound_reading(&mode, &readings.binding, false, locked)
            .map(|(reading, _)| (id.clone(), reading.clone()));
        let bound = self
            .keymap
            .bound_reading(&mode, &readings.binding, true, locked)
            .map(|(reading, binding)| (reading.clone(), binding.clone()));
        let reading = match &bound {
            Some((reading, _)) => reading.clone(),
            None => {
                let escape = self.config.shortcuts_inhibit_escape();
                readings
                    .binding
                    .iter()
                    .find(|r| escape.matches(r.modifiers, &r.key))
                    .or_else(|| {
                        // Overlays close on their own default-mode binding.
                        self.keymap
                            .bound_reading("default", &readings.binding, true, locked)
                            .map(|(reading, _)| reading)
                            .filter(|_| self.mode_stack.active_mode_name() != "normal")
                    })
                    .unwrap_or(&readings.text)
                    .clone()
            }
        };
        let (forward, action) = self.dispatch_key(&reading, true, locked);
        if action.is_some() {
            self.wm.active_binding_trigger = Some(binding_trigger_from_reading(&reading));
        }
        if forward {
            self.keys.intercepted.remove(&id);
        } else {
            self.keys.intercepted.insert(id.clone());
        }
        if let Some((_, binding)) = bound
            && !binding.no_repeat
            && action.as_ref() == Some(&binding.action)
            && repeats(&binding.action)
        {
            let delay = u64::try_from(self.config.input.repeat_delay.max(50)).unwrap_or(200);
            self.keys.repeat = Some(Repeat {
                key: id,
                action: binding.action,
                locked: binding.locked,
                due_ms: self.now_ms() + delay,
            });
        }
        (forward, action)
    }

    /// Time until the next held-key repeat fires, or `None` when no key binding is repeating.
    #[must_use]
    pub fn next_key_repeat_deadline(&self) -> Option<std::time::Duration> {
        let repeat = self.keys.repeat.as_ref()?;
        if self.is_session_locked() && !repeat.locked {
            return None;
        }
        let now = self.now_ms();
        Some(std::time::Duration::from_millis(
            repeat.due_ms.saturating_sub(now),
        ))
    }

    /// Run a held binding again when it is time. Called on every turn of the event loop.
    pub fn tick_key_repeat(&mut self) {
        let now = self.now_ms();
        let interval = 1000 / u64::try_from(self.config.input.repeat_rate.max(1)).unwrap_or(25);
        let session_locked = self.is_session_locked();
        let Some(repeat) = &mut self.keys.repeat else {
            return;
        };
        if session_locked && !repeat.locked {
            self.keys.repeat = None;
            return;
        }
        if now < repeat.due_ms {
            return;
        }
        repeat.due_ms = now + interval.max(1);
        let action = repeat.action.clone();
        self.execute_input_action(action);
    }

    /// Give one reading of a key to the lock screen rules, the shortcuts inhibitor and the active
    /// composition mode. Returns whether the key goes on to the client, and the action to run.
    fn dispatch_key(
        &mut self,
        reading: &KeyReading,
        pressed: bool,
        locked: bool,
    ) -> (bool, Option<InputAction>) {
        // When locked, only `--locked` bindings (media, brightness, VT switch) work; all other
        // keys go to the lock surface.
        if locked {
            let action = self
                .keymap
                .lookup_full(
                    &self.wm.active_binding_mode,
                    reading.modifiers,
                    &reading.key,
                    pressed,
                    false,
                    true,
                )
                .map(|b| b.action.clone());
            return (action.is_none(), action);
        }

        // Keyboard-shortcuts inhibitor (VMs, remote desktops, games).
        match self.route_key_through_inhibitor(reading.modifiers, &reading.key, pressed) {
            InhibitRoute::Normal => {}
            InhibitRoute::ForwardToClient => return (true, None),
            InhibitRoute::ToggleInhibitor | InhibitRoute::Swallow => return (false, None),
        }

        let prev_preview = self
            .mode_stack
            .active_layout_preview()
            .map(|p| p.label.clone());
        let event = InputEvent::Key {
            modifiers: reading.modifiers,
            key: reading.key.clone(),
            pressed,
        };
        let outcome = self
            .mode_stack
            .handle_event(&event, &self.wm, &self.scene, &self.keymap);
        let (forward, action) = match outcome {
            ModeOutcome::Action(action) | ModeOutcome::PopAction(action) => (false, Some(action)),
            ModeOutcome::Consumed => (false, None),
            ModeOutcome::Pop { commit } => (false, commit.map(InputAction::Wm)),
            ModeOutcome::PopTransaction { label, commands } => (
                false,
                Some(InputAction::CommitTransaction { label, commands }),
            ),
            ModeOutcome::ForwardToClient { .. } => (true, None),
        };
        if let Some(label) = prev_preview
            && !self.mode_stack.is_layout_preview_active()
        {
            let change = if matches!(
                action,
                Some(
                    InputAction::CommitTransaction { .. }
                        | InputAction::RestoreTimelineKeyframe { .. }
                )
            ) {
                "commit_preview"
            } else {
                "cancel_preview"
            };
            self.push_ai_event(
                EventTopic::Mode,
                "mode.changed",
                json!({
                    "action": change,
                    "composition_mode": self.mode_stack.active_mode_name(),
                    "preview_active": false,
                    "preview_label": label,
                }),
            );
        }
        (forward, action)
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
                let keyboard = VirtualKeyboard {
                    state: xkb::State::new(&keymap),
                    modifiers: Modifiers::NONE,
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
                    let key = (Some(id), keycode.raw());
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
        let id = Some(keyboard.id());
        let keys = &mut state.keys;
        keys.virtual_keyboards.remove(&keyboard.id());
        keys.intercepted.retain(|(source, _)| *source != id);
        if keys.repeat.as_ref().is_some_and(|r| r.key.0 == id) {
            keys.repeat = None;
        }
        if keys
            .awaiting_release
            .as_ref()
            .is_some_and(|(k, _)| k.0 == id)
        {
            keys.awaiting_release = None;
        }
        <VirtualKeyboardManagerState as Dispatch<_, _, Self>>::destroyed(
            state, client, keyboard, data,
        );
    }
}

fn binding_trigger_from_reading(reading: &KeyReading) -> poise_wm::BindingEventInfo {
    let mut mask = Vec::new();
    if reading.modifiers.shift {
        mask.push("Shift".to_string());
    }
    if reading.modifiers.ctrl {
        mask.push("Ctrl".to_string());
    }
    if reading.modifiers.alt {
        mask.push("Mod1".to_string());
    }
    if reading.modifiers.super_key {
        mask.push("Mod4".to_string());
    }
    if reading.modifiers.mod5 {
        mask.push("Mod5".to_string());
    }
    let (input_code, symbol) = match reading.key.strip_prefix("code:") {
        Some(code) => (code.parse::<u32>().unwrap_or(0), None),
        None => (0, Some(reading.key.clone())),
    };
    poise_wm::BindingEventInfo::keyboard(mask, input_code, symbol)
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
