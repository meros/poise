//! Key and switch bindings: which binding a key press means, as sway decides it, and what a
//! binding does.
//!
//! The engine reads a key press through the keyboard's XKB state into [`KeyReadings`], in up to
//! three ways tried in this order: the physical key (`bindcode`), the keysym on the key's first
//! level with every held modifier, and the keysym the layout produces with the modifiers it used
//! up removed. So on a Swedish keyboard both `Mod4+Shift+2` and `Mod4+quotedbl` are the same
//! press, with no table of shifted keys. The shell decides what the press means
//! ([`ShellI3::route_key`]): a binding, a mode's key, a key for the client, or the escape combo
//! of a shortcuts inhibitor. The engine forwards the key or not, and runs what the shell returns.

use std::collections::HashSet;
use std::time::Duration;

use poise_config::{InputAction, Keybinding, Keymap, PoiseConfig};
use poise_input::{
    BindingAction, InhibitRoute, InhibitorState, KeyReading, Modifiers, TAP_MS,
    route_key_for_inhibitor,
};
use poise_scene::SceneGraph;
use poise_shell::{Effect, Effects, Engine, Handled, LockedBinding};
use poise_wm::{BindingEventInfo, WmCommand};
use tracing::warn;
use xkbcommon::xkb;

use crate::ShellI3;
use crate::hold::Why;
use crate::mode::{InputEvent, ModeOutcome};
use crate::pointer::ShellAction;
use crate::said::visible;

pub use poise_shell::{KeyId, KeyReadings, KeySource};

/// What the engine knows when a key goes down or up.
pub struct KeyContext<'a> {
    /// The scene as last drawn, for the modes.
    pub scene: &'a SceneGraph,
    /// The session is locked, or a lock is being confirmed.
    pub locked: bool,
    /// The shortcuts inhibitor of the surface with keyboard focus.
    pub inhibitor: InhibitorState,
    /// The session has gone away (a VT switch, suspend) and nobody sees where input goes: only
    /// a VT switch runs.
    pub input_held: bool,
    pub now_ms: u64,
}

/// What the shell made of one key press or release.
#[derive(Debug, Default, PartialEq)]
pub struct KeyDecision {
    /// Send the key to the client with keyboard focus. Of a release this says nothing about its
    /// press: the engine keeps back the release of a press that the client did not get.
    pub forward: bool,
    /// The binding or mode action to run after the key event is delivered.
    pub action: Option<InputAction>,
    /// The binding that fired, for IPC `binding` events.
    pub trigger: Option<BindingEventInfo>,
    /// The escape combo was pressed: suspend or resume the focused surface's inhibitor.
    pub toggle_inhibitor: bool,
    /// What else to run now, before the action: the system menu's effects, mode notices.
    pub actions: Vec<ShellAction>,
}

struct Repeat {
    key: KeyId,
    action: InputAction,
    /// Also runs while the session is locked.
    locked: bool,
    due_ms: u64,
}

/// A key with a `--tap` binding that is down.
struct Tap {
    key: KeyId,
    reading: KeyReading,
    action: InputAction,
    pressed_ms: u64,
}

/// What happened to the keys that are down.
#[derive(Default)]
pub(crate) struct KeyRouter {
    /// The `--release` binding of the last press. Any other press cancels it.
    awaiting_release: Option<(KeyId, KeyReading)>,
    /// The `--tap` binding of the key that went down last, until something else happens.
    tap: Option<Tap>,
    repeat: Option<Repeat>,
}

/// The configured keymap with every key under the name that key presses are read as: keysym
/// aliases resolved (`Page_Up` is `Prior`), `--to-code` bindings turned into physical keys, and
/// of two bindings for the same press only the last one, as in sway.
#[must_use]
pub fn resolve_keymap(config: &PoiseConfig) -> Keymap {
    resolve_keymap_inner(config)
}

/// The bindings of `keymap` that work while the session is locked, as the engine matches them
/// (`EngineConfig::locked_bindings`), each with its index in `keymap.bindings`. The engine knows
/// no modes: it gets the locked bindings of every mode, and the shell runs one only in its mode.
///
/// A VT switch works behind the lock without `--locked`, in every mode, and also from
/// Ctrl+Alt+F<n> and XF86Switch_VT_<n> (as `Keymap::lookup_full` finds it).
#[must_use]
pub fn locked_bindings(keymap: &Keymap) -> Vec<(LockedBinding, usize)> {
    let mut out = Vec::new();
    for (i, b) in keymap.bindings.iter().enumerate() {
        let vt = b.action.switch_vt();
        if (!b.locked && vt.is_none()) || b.on_tap {
            continue;
        }
        out.push((
            LockedBinding {
                modifiers: b.modifiers,
                key: b.key.clone(),
                on_release: b.on_release,
            },
            i,
        ));
    }
    // The fixed VT keys come after every configured binding, as they are tried first only on
    // the keys that no binding has.
    for (i, b) in keymap.bindings.iter().enumerate() {
        let Some(vt) = b.action.switch_vt().filter(|vt| (1..=12).contains(vt)) else {
            continue;
        };
        for (modifiers, key) in [
            (Modifiers::CTRL_ALT, format!("f{vt}")),
            (Modifiers::CTRL_ALT, format!("xf86switch_vt_{vt}")),
            (Modifiers::NONE, format!("xf86switch_vt_{vt}")),
        ] {
            let binding = LockedBinding {
                modifiers,
                key,
                on_release: false,
            };
            if !out.iter().any(|(b, _)| *b == binding) {
                out.push((binding, i));
            }
        }
    }
    out
}

/// The key source of the stand-in key that a locked binding repeats on.
const LOCKED_BINDING_SOURCE: KeySource = KeySource::MAX;

/// The token of the key repeat's timer (`Effect::Timer`).
pub(crate) const KEY_REPEAT_TIMER: u64 = 1;

fn resolve_keymap_inner(config: &PoiseConfig) -> Keymap {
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
        if sym == xkb::Keysym::NoSymbol {
            warn!(key = %binding.key, command = %binding.raw_command, "binding has an unknown key");
            continue;
        }
        let code = layout
            .as_ref()
            .filter(|_| binding.to_code)
            .and_then(|l| only_key_with(l, sym));
        binding.key = match code {
            Some(code) => poise_input::keycode_key(code.raw()),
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
            seen.insert((trigger, b.on_release, b.on_tap, b.locked))
        })
        .collect();
    unique.reverse();
    keymap.bindings = unique;
    keymap
}

/// What the key named `name` types, in lower case. `None` for one that types nothing.
pub(crate) fn typed_char(name: &str) -> Option<char> {
    let sym = xkb::keysym_from_name(name, xkb::KEYSYM_CASE_INSENSITIVE);
    sym.key_char().filter(|c| !c.is_control())
}

pub(crate) fn compile_layout(config: &PoiseConfig) -> Option<xkb::Keymap> {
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
fn only_key_with(keymap: &xkb::Keymap, sym: xkb::Keysym) -> Option<xkb::Keycode> {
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
/// overlays, a step of a switcher, VT switches, a config reload, or a workspace that goes to another output: that is one
/// step for one press, and a key held a little long would send it past the output next to it.
/// `once_now` adds commands that are one step now.
fn repeats(action: &InputAction, once_now: impl Fn(&WmCommand) -> bool) -> bool {
    let once = |command: &WmCommand| {
        matches!(
            command,
            WmCommand::ReloadConfig
                | WmCommand::MoveWorkspaceToOutput(_)
                | WmCommand::StepSwitcher { .. }
                | WmCommand::StepWindowSwitcher { .. }
        ) || once_now(command)
    };
    match action {
        InputAction::Wm(command) => !once(command),
        InputAction::WmSequence { commands, .. } => !commands.iter().any(once),
        InputAction::Spawn(_) => true,
        _ => false,
    }
}

/// The IPC `binding` event of a press that a binding took.
fn binding_trigger(reading: &KeyReading) -> BindingEventInfo {
    let mask = state_mask(reading.modifiers);
    let (input_code, symbol) = match reading.key.strip_prefix("code:") {
        Some(code) => (code.parse::<u32>().unwrap_or(0), None),
        None => (0, Some(reading.key.clone())),
    };
    BindingEventInfo::keyboard(mask, input_code, symbol)
}

/// The same for a mouse button with this name.
pub(crate) fn mouse_trigger(modifiers: Modifiers, name: Option<String>) -> BindingEventInfo {
    BindingEventInfo {
        input_type: "mouse".to_string(),
        ..BindingEventInfo::keyboard(state_mask(modifiers), 0, name)
    }
}

/// The names of the modifiers in `m`, as sway's IPC has them.
fn state_mask(m: Modifiers) -> Vec<String> {
    [
        (m.shift, "Shift"),
        (m.ctrl, "Ctrl"),
        (m.alt, "Mod1"),
        (m.super_key, "Mod4"),
        (m.mod5, "Mod5"),
    ]
    .into_iter()
    .filter(|(held, _)| *held)
    .map(|(_, name)| name.to_string())
    .collect()
}

impl ShellI3 {
    /// The first key bound to `action`, as one writes it: `Super+Shift+y`.
    pub(crate) fn key_of(&self, action: &InputAction) -> Option<String> {
        let binding = self.keymap.bindings.iter().find(|b| b.action == *action)?;
        let held = crate::app_shortcuts::held(binding.modifiers);
        Some(visible(&format!("{held}{}", binding.key)))
    }

    /// Decide what a key press or release means. `id` is the key, `readings` how it reads.
    pub fn route_key(
        &mut self,
        id: KeyId,
        readings: &KeyReadings,
        pressed: bool,
        cx: &KeyContext<'_>,
    ) -> KeyDecision {
        let mut decision = KeyDecision::default();
        let mode = self.wm.active_binding_mode.clone();
        if pressed || self.keys.repeat.as_ref().is_some_and(|r| r.key == id) {
            self.keys.repeat = None;
        }
        let tap = self.keys.tap.take_if(|tap| pressed || tap.key == id);

        if !pressed {
            // Real keys were all let go when a hold began. One that comes up during it went down
            // while nobody could see where it goes. Otherwise a client that saw the press always
            // sees the release, or the key sticks there.
            decision.forward = !cx.input_held || id.source != KeyId::SEAT;
            if cx.input_held {
                return decision;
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
                        .lookup_full(&mode, text.modifiers, &text.key, false, false, cx.locked)
                        .is_some();
                    if is_release_binding {
                        return decision;
                    }
                    text
                }
            };
            // It comes before what the stage does with keys: the key that opens something closes it too.
            if let Some(tap) =
                tap.filter(|tap| !cx.locked && cx.now_ms.saturating_sub(tap.pressed_ms) < TAP_MS)
            {
                decision.trigger = Some(binding_trigger(&tap.reading));
                decision.action = Some(tap.action);
                return decision;
            }
            let (_, action) = self.dispatch_key(&reading, false, cx, &mut decision);
            if action.is_some() {
                decision.trigger = Some(binding_trigger(&reading));
            }
            decision.action = action;
            return decision;
        }

        if cx.input_held {
            self.keys.awaiting_release = None;
            decision.action = [mode.as_str(), "default"]
                .into_iter()
                .find_map(|mode| {
                    self.keymap
                        .bound_reading(mode, &readings.binding, true, cx.locked)
                })
                .map(|(_, binding)| binding.action.clone())
                .filter(|action| matches!(action, InputAction::SwitchVt(_)));
            return decision;
        }

        // A client that inhibits shortcuts, such as a remote desktop, has the key for itself.
        if !cx.locked && !(cx.inhibitor.present && cx.inhibitor.active) {
            self.keys.tap = (self.keymap.tap(&mode, &readings.binding)).map(|(reading, b)| Tap {
                key: id,
                reading,
                action: b.action.clone(),
                pressed_ms: cx.now_ms,
            });
        }
        self.keys.awaiting_release = self
            .keymap
            .bound_reading(&mode, &readings.binding, false, cx.locked)
            .map(|(reading, _)| (id, reading.clone()));
        let bound = self
            .keymap
            .bound_reading(&mode, &readings.binding, true, cx.locked)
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
                        self.keymap
                            .bound_reading("default", &readings.binding, true, cx.locked)
                            .map(|(reading, _)| reading)
                            .filter(|_| !self.stage.on_desktop())
                    })
                    .unwrap_or(&readings.text)
                    .clone()
            }
        };
        let (forward, action) = self.dispatch_key(&reading, true, cx, &mut decision);
        if action.is_some() {
            decision.trigger = Some(binding_trigger(&reading));
        }
        if let Some((_, binding)) = bound
            && !binding.no_repeat
            && action.as_ref() == Some(&binding.action)
            && repeats(&binding.action, |c| self.stage.aims(c))
        {
            let delay = u64::try_from(self.engine.input.repeat_delay.max(50)).unwrap_or(200);
            self.keys.repeat = Some(Repeat {
                key: id,
                action: binding.action,
                locked: binding.locked,
                due_ms: cx.now_ms + delay,
            });
        }
        decision.forward = forward;
        decision.action = action;
        decision
    }

    /// One reading of a key, through the lock, the inhibitor, the system menu and the modes.
    fn dispatch_key(
        &mut self,
        reading: &KeyReading,
        pressed: bool,
        cx: &KeyContext<'_>,
        decision: &mut KeyDecision,
    ) -> (bool, Option<InputAction>) {
        if cx.locked {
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

        if cx.inhibitor.present {
            let route = route_key_for_inhibitor(
                &self.keymap,
                &self.wm.active_binding_mode,
                &self.config.shortcuts_inhibit_escape(),
                cx.inhibitor,
                reading.modifiers,
                &reading.key,
                pressed,
            );
            match route {
                InhibitRoute::Normal => {}
                InhibitRoute::ForwardToClient => return (true, None),
                InhibitRoute::ToggleInhibitor => {
                    decision.toggle_inhibitor = true;
                    return (false, None);
                }
                InhibitRoute::Swallow => return (false, None),
            }
        }

        let event = InputEvent::Key {
            modifiers: reading.modifiers,
            key: reading.key.clone(),
            pressed,
        };
        let routed = self.route_input(&event, cx.scene);
        decision.actions.extend(routed.actions);
        let (forward, action) = match routed.outcome {
            ModeOutcome::Action(action) => (false, Some(action)),
            ModeOutcome::Consumed => (false, None),
            ModeOutcome::ForwardToClient { .. } => (true, None),
        };
        (forward, action)
    }

    /// How long until the held key repeats its binding, if one repeats.
    #[must_use]
    pub fn next_key_repeat_deadline(&self, locked: bool, now_ms: u64) -> Option<Duration> {
        let repeat = self.keys.repeat.as_ref()?;
        if locked && !repeat.locked {
            return None;
        }
        Some(Duration::from_millis(repeat.due_ms.saturating_sub(now_ms)))
    }

    /// The binding of the held key, when it is due to repeat.
    pub fn tick_key_repeat(&mut self, locked: bool, now_ms: u64) -> Option<InputAction> {
        let interval = 1000 / u64::try_from(self.engine.input.repeat_rate.max(1)).unwrap_or(25);
        let repeat = self.keys.repeat.as_mut()?;
        if locked && !repeat.locked {
            self.keys.repeat = None;
            return None;
        }
        if now_ms < repeat.due_ms {
            return None;
        }
        repeat.due_ms = now_ms + interval.max(1);
        Some(repeat.action.clone())
    }

    /// The pointer or the touchpad did something: a key that is down is no tap any more.
    pub(crate) fn no_tap(&mut self) {
        self.keys.tap = None;
    }

    /// Nothing follows from the last press: no repeat, no release binding, no tap.
    pub(crate) fn forget_last_press(&mut self) {
        self.keys.awaiting_release = None;
        self.keys.tap = None;
        self.keys.repeat = None;
    }

    /// Whether a button press with `modifiers` held starts a `floating_modifier` drag of the
    /// floating window under the pointer: `Some(true)` resizes it, `Some(false)` moves it.
    /// Left moves and right resizes, or the other way with `inverse`.
    #[must_use]
    pub fn floating_modifier_drag(&self, button: u32, modifiers: Modifiers) -> Option<bool> {
        const BTN_LEFT: u32 = 0x110;
        const BTN_RIGHT: u32 = 0x111;
        let modifier = &self.config.floating_modifier;
        if !modifier.matches(modifiers) || !matches!(button, BTN_LEFT | BTN_RIGHT) {
            return None;
        }
        Some((button == BTN_RIGHT) ^ modifier.inverse)
    }

    /// The `bindswitch` commands for `trigger` (`lid:on`, `tablet:off`, ...), each binding's
    /// commands as one list.
    #[must_use]
    pub fn switch_actions(&self, trigger: &str, locked: bool) -> Vec<ShellAction> {
        self.keymap
            .lookup_switch(trigger, locked)
            .into_iter()
            .map(|b| ShellAction::WmList {
                commands: b.commands.clone(),
                stop_at_list_end: false,
            })
            .collect()
    }

    /// What a binding's action does, when it is the shell's to say: WM commands, launching,
    /// a VT switch, a config reload and quitting. `None` for the actions the engine still runs
    /// itself (approvals and the modes).
    #[must_use]
    pub fn binding_actions(action: &InputAction) -> Option<Vec<ShellAction>> {
        let action = match action {
            InputAction::Wm(command) => ShellAction::WmList {
                commands: vec![command.clone()],
                stop_at_list_end: false,
            },
            InputAction::WmSequence { commands, .. } => ShellAction::WmList {
                commands: commands.clone(),
                stop_at_list_end: true,
            },
            InputAction::Spawn(command) => ShellAction::Spawn(command.clone()),
            InputAction::SwitchVt(vt) => ShellAction::SwitchVt(*vt),
            InputAction::ReloadConfig => ShellAction::ReloadConfig,
            InputAction::Quit => ShellAction::Quit,
            _ => return None,
        };
        Some(vec![action])
    }
}

impl ShellI3 {
    /// A key while the session is not locked (contract 1). `Handled::Yes` keeps it, and its
    /// release, from the client.
    pub fn key_event(
        &mut self,
        eng: &mut dyn Engine,
        key: &KeyEvent<'_>,
        fx: &mut Effects,
    ) -> Handled {
        self.ai.record_human_input(eng.now_ms());
        if self.app_shortcut_released(key, fx) {
            return Handled::Yes;
        }
        let escapes = |r: &KeyReading| r.key.eq_ignore_ascii_case("escape");
        if key.pressed
            && (escapes(&key.readings.text) || key.readings.binding.iter().any(escapes))
            && self.end_hold(eng, Why::Escape, fx)
        {
            return Handled::Yes;
        }
        if self.shortcut_question_key(key, eng.now_ms(), fx)
            || self.switcher_key(eng, key, fx)
            || self.app_shortcut_pressed(key, fx)
        {
            return Handled::Yes;
        }
        // Who types looks elsewhere: the mark on an edge goes until the mouse moves again.
        if key.pressed && !self.holds_seam() {
            self.leave_seam(fx);
        }
        let decision = {
            let cx = KeyContext {
                scene: eng.scene(),
                locked: false,
                inhibitor: InhibitorState {
                    present: key.inhibitor.present,
                    active: key.inhibitor.active,
                },
                input_held: key.held,
                now_ms: eng.now_ms(),
            };
            self.route_key(key.id, key.readings, key.pressed, &cx)
        };
        // An app in a window gets it. A modifier alone says nothing yet.
        if key.pressed
            && decision.forward
            && !eng.world().seat().layer_keys
            && !crate::app_shortcuts::is_modifier(&key.readings.text.key)
        {
            self.wm.focus_is_used(eng.now_ms());
        }
        if decision.toggle_inhibitor {
            fx.push(Effect::ToggleShortcutsInhibitor);
        }
        self.run_actions(eng, decision.actions, fx);
        if decision.trigger.is_some() {
            self.wm.active_binding_trigger = decision.trigger;
        }
        match decision.action {
            Some(InputAction::ApproveRequest) if key.from_device => {
                self.answer_approval_prompt(eng, true, fx);
            }
            Some(InputAction::RejectRequest) if key.from_device => {
                self.answer_approval_prompt(eng, false, fx);
            }
            Some(action) => self.run_binding(eng, key.id.source, action, fx),
            None => fx.push(Effect::Redraw),
        }
        self.wm.active_binding_trigger = None;
        self.arm_key_repeat(eng, fx);
        Handled::from_bool(!decision.forward)
    }

    /// Run `action`, which is bound to a key of the keyboard `source`.
    pub(crate) fn run_binding(
        &mut self,
        eng: &mut dyn Engine,
        source: KeySource,
        action: InputAction,
        fx: &mut Effects,
    ) {
        self.binding_from = Some(source);
        self.execute_input_action(eng, action, fx);
        self.binding_from = None;
    }

    /// A binding of `EngineConfig::locked_bindings` behind the lock (contract 1): the engine
    /// matched it, so no key reaches the shell while locked.
    pub fn locked_binding(
        &mut self,
        eng: &mut dyn Engine,
        index: usize,
        pressed: bool,
        held: bool,
        fx: &mut Effects,
    ) {
        let Some(binding) = self
            .locked_binding_index
            .get(index)
            .and_then(|&i| self.keymap.bindings.get(i))
            .cloned()
        else {
            return;
        };
        let vt = binding.action.switch_vt().is_some();
        if !vt && (held || binding.mode != self.wm.active_binding_mode) {
            return;
        }
        let stand_in = KeyId {
            source: LOCKED_BINDING_SOURCE,
            code: u32::try_from(index).unwrap_or(u32::MAX),
        };
        if !pressed && self.keys.repeat.as_ref().is_some_and(|r| r.key == stand_in) {
            self.keys.repeat = None;
        }
        if pressed == binding.on_release {
            return;
        }
        if pressed && !binding.no_repeat && repeats(&binding.action, |_| false) {
            let delay = u64::try_from(self.engine.input.repeat_delay.max(50)).unwrap_or(200);
            self.keys.repeat = Some(Repeat {
                key: stand_in,
                action: binding.action.clone(),
                locked: true,
                due_ms: eng.now_ms() + delay,
            });
        }
        let reading = KeyReading {
            modifiers: binding.modifiers,
            key: binding.key.clone(),
        };
        self.wm.active_binding_trigger = Some(binding_trigger(&reading));
        self.execute_input_action(eng, binding.action, fx);
        self.wm.active_binding_trigger = None;
        self.arm_key_repeat(eng, fx);
    }

    /// The key repeat's timer is due: the held binding runs again.
    pub(crate) fn key_repeat_due(&mut self, eng: &mut dyn Engine, fx: &mut Effects) {
        let locked = eng.world().locked();
        if let Some(action) = self.tick_key_repeat(locked, eng.now_ms()) {
            self.execute_input_action(eng, action, fx);
        }
        self.arm_key_repeat(eng, fx);
    }

    fn arm_key_repeat(&self, eng: &dyn Engine, fx: &mut Effects) {
        let locked = eng.world().locked();
        if let Some(due) = self.next_key_repeat_deadline(locked, eng.now_ms()) {
            fx.push(Effect::Timer {
                token: KEY_REPEAT_TIMER,
                after_ms: u64::try_from(due.as_millis()).unwrap_or(u64::MAX),
            });
        }
    }
}

/// One key event as [`Event::Key`] has it.
pub struct KeyEvent<'a> {
    pub id: KeyId,
    pub readings: &'a KeyReadings,
    pub pressed: bool,
    pub inhibitor: poise_shell::Inhibitor,
    pub from_device: bool,
    pub held: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shell(sway: &str) -> ShellI3 {
        ShellI3::new(PoiseConfig::from_sway_config(sway), None, false)
    }

    fn readings(modifiers: Modifiers, key: &str) -> KeyReadings {
        let reading = KeyReading {
            modifiers,
            key: key.to_string(),
        };
        KeyReadings {
            binding: vec![reading.clone()],
            text: reading,
        }
    }

    struct Engine {
        scene: SceneGraph,
    }

    impl Engine {
        fn new() -> Self {
            Self {
                scene: SceneGraph::new(),
            }
        }

        fn cx(&self, inhibitor: InhibitorState, now_ms: u64) -> KeyContext<'_> {
            KeyContext {
                scene: &self.scene,
                locked: false,
                inhibitor,
                input_held: false,
                now_ms,
            }
        }
    }

    const KEY: KeyId = KeyId::seat(30);

    #[test]
    fn a_bound_press_never_reaches_the_client() {
        let mut shell = shell("bindsym Mod4+q kill\n");
        let engine = Engine::new();
        let cx = engine.cx(InhibitorState::default(), 0);
        let down = shell.route_key(KEY, &readings(Modifiers::SUPER, "q"), true, &cx);
        assert!(!down.forward);
        assert_eq!(down.action, Some(InputAction::Wm(WmCommand::KillFocused)));
        assert!(down.trigger.is_some());
        let up = shell.route_key(KEY, &readings(Modifiers::SUPER, "q"), false, &cx);
        assert_eq!(up.action, None);

        let other = shell.route_key(KEY, &readings(Modifiers::NONE, "q"), true, &cx);
        assert!(other.forward);
        assert_eq!(other.action, None);
    }

    /// A `--tap` binding fires at a short press alone, and one that fires is still no press of a
    /// `--release` binding.
    #[test]
    fn a_tap_is_a_short_press_with_nothing_in_between() {
        let mut shell = shell("bindsym --tap Super_L poise_overview\n");
        let engine = Engine::new();
        let down = readings(Modifiers::NONE, "super_l");
        let up = readings(Modifiers::SUPER, "super_l");
        let mut tap = |held_ms: u64, between: fn(&mut ShellI3, &KeyContext<'_>)| {
            let cx = engine.cx(InhibitorState::default(), 1000);
            let press = shell.route_key(KEY, &down, true, &cx);
            assert_eq!((press.forward, press.action), (true, None));
            between(&mut shell, &cx);
            let cx = engine.cx(InhibitorState::default(), 1000 + held_ms);
            let release = shell.route_key(KEY, &up, false, &cx);
            assert!(release.forward, "the client saw the press");
            release.action
        };
        let nothing = |_: &mut ShellI3, _: &KeyContext<'_>| {};
        assert_eq!(tap(100, nothing), Some(InputAction::ToggleOverview));
        assert_eq!(tap(399, nothing), Some(InputAction::ToggleOverview));
        assert_eq!(tap(400, nothing), None);
        assert_eq!(tap(1000, nothing), None);
        let letter = |shell: &mut ShellI3, cx: &KeyContext<'_>| {
            let a = readings(Modifiers::SUPER, "a");
            shell.route_key(KeyId::seat(31), &a, true, cx);
            shell.route_key(KeyId::seat(31), &a, false, cx);
        };
        assert_eq!(tap(100, letter), None);
        assert_eq!(tap(100, |shell, _| shell.no_tap()), None);
        assert_eq!(tap(100, nothing), Some(InputAction::ToggleOverview));
    }

    #[test]
    fn the_escape_combo_toggles_an_inhibitor_and_bindings_go_to_the_inhibiting_client() {
        let mut shell = shell("bindsym Mod4+q kill\n");
        let engine = Engine::new();
        let active = InhibitorState {
            present: true,
            active: true,
        };
        let cx = engine.cx(active, 0);
        let q = shell.route_key(KEY, &readings(Modifiers::SUPER, "q"), true, &cx);
        assert!(q.forward);
        assert_eq!(q.action, None);
        let esc = shell.route_key(
            KeyId::seat(9),
            &readings(Modifiers::SUPER, "escape"),
            true,
            &cx,
        );
        assert!(esc.toggle_inhibitor);
        assert!(!esc.forward);
    }

    #[test]
    fn a_held_binding_repeats_after_the_delay_at_the_rate() {
        let mut shell = shell(
            "bindsym Mod4+h focus left\ninput type:keyboard repeat_delay 300\ninput type:keyboard repeat_rate 10\n",
        );
        let engine = Engine::new();
        let cx = engine.cx(InhibitorState::default(), 1_000);
        let down = shell.route_key(KEY, &readings(Modifiers::SUPER, "h"), true, &cx);
        assert!(down.action.is_some());
        assert_eq!(
            shell.next_key_repeat_deadline(false, 1_100),
            Some(Duration::from_millis(200))
        );
        assert_eq!(shell.tick_key_repeat(false, 1_200), None);
        assert_eq!(shell.tick_key_repeat(false, 1_300), down.action);
        assert_eq!(shell.tick_key_repeat(false, 1_350), None);
        assert_eq!(shell.tick_key_repeat(false, 1_400), down.action);
        // Locking stops a binding that does not run while locked.
        assert_eq!(shell.tick_key_repeat(true, 1_500), None);
        assert_eq!(shell.next_key_repeat_deadline(false, 1_500), None);
    }

    #[test]
    fn a_held_key_sends_a_workspace_to_another_output_once() {
        for command in [
            "move workspace to output right",
            "move workspace to output right; focus child",
        ] {
            let mut shell = shell(&format!("bindsym Mod4+h {command}\n"));
            let engine = Engine::new();
            let cx = engine.cx(InhibitorState::default(), 1_000);
            let down = shell.route_key(KEY, &readings(Modifiers::SUPER, "h"), true, &cx);
            assert!(down.action.is_some(), "{command}");
            assert_eq!(shell.next_key_repeat_deadline(false, 1_100), None);
        }
    }

    #[test]
    fn floating_modifier_moves_with_left_and_resizes_with_right() {
        let normal = shell("floating_modifier Mod4 normal\n");
        assert_eq!(
            normal.floating_modifier_drag(0x110, Modifiers::SUPER),
            Some(false)
        );
        assert_eq!(
            normal.floating_modifier_drag(0x111, Modifiers::SUPER),
            Some(true)
        );
        assert_eq!(normal.floating_modifier_drag(0x110, Modifiers::NONE), None);
        assert_eq!(normal.floating_modifier_drag(0x112, Modifiers::SUPER), None);
        let inverse = shell("floating_modifier Mod4 inverse\n");
        assert_eq!(
            inverse.floating_modifier_drag(0x110, Modifiers::SUPER),
            Some(true)
        );
    }

    #[test]
    fn a_binding_sequence_stops_where_sway_stops_a_command_list() {
        let shell = shell("bindswitch lid:on output eDP-1 disable\n");
        let actions = ShellI3::binding_actions(&InputAction::WmSequence {
            commands: vec![WmCommand::KillFocused],
            raw_command: "kill".into(),
        });
        assert!(matches!(
            actions.as_deref(),
            Some([ShellAction::WmList {
                stop_at_list_end: true,
                ..
            }])
        ));
        assert_eq!(ShellI3::binding_actions(&InputAction::ToggleOverview), None);
        assert_eq!(shell.switch_actions("lid:on", false).len(), 1);
        assert!(shell.switch_actions("lid:off", false).is_empty());
    }
}
