//! The input devices, and what the settings say for each: `input` for one device, a type or all.
//!
//! libinput takes most settings, on the DRM backend, which reads back what the device then has.
//! The rest is here: scroll factors, and the keymap and repeat of keyboards. Poise has one keyboard
//! for its clients, as a seat has in Wayland, so it takes over the settings of the keyboard that is
//! typed on. The locks stay as they are then: all keyboards share them.
//!
//! The headless and nested backends have a keyboard, a mouse and a touchpad that stand for the
//! ones of the host.

use poise_shell::input_settings::{
    InputDeviceInfo, KeymapSettings, LayoutStep, SendEvents, device_identifier, names, of_type,
};
use poise_shell::{DeviceSettings, Event, InputEvent};
use poise_types::input::{Device, DeviceId, DeviceType, Scroll, ScrollSource};
use poise_wayland::KeyModifiers;
use smithay::backend::input::{Axis, AxisSource};
use smithay::input::keyboard::{KeyboardHandle, KeyboardTarget, Layout, XkbConfig, xkb};
use smithay::input::pointer::AxisFrame;
use smithay::utils::SERIAL_COUNTER;
use tracing::{debug, info, warn};

use crate::state::PoiseState;

struct Known {
    id: DeviceId,
    device: Device,
    identifier: String,
    /// What the settings say, for each type.
    set: Vec<DeviceSettings>,
    /// What libinput has. `None` until it has the settings.
    in_force: Option<DeviceSettings>,
    announced: bool,
}

/// A keymap that was in use, or was asked about.
struct Keymap {
    settings: KeymapSettings,
    layouts: Vec<String>,
    active: usize,
}

pub struct InputDevices {
    known: Vec<Known>,
    /// The keyboard that was typed on last.
    typed_on: Option<DeviceId>,
    /// What the seat's keyboard has.
    keymap: KeymapSettings,
    repeat: (i32, i32),
    keymaps: Vec<Keymap>,
    /// For the shell, once it is back.
    news: Vec<(InputEvent, InputDeviceInfo)>,
}

impl InputDevices {
    /// `keyboard` is what the seat's keyboard was made with.
    pub(crate) fn new(keyboard: &DeviceSettings) -> Self {
        Self {
            known: Vec::new(),
            typed_on: None,
            keymap: keyboard.keymap(),
            repeat: repeat_of(keyboard),
            keymaps: Vec::new(),
            news: Vec::new(),
        }
    }

    /// The keymap of the seat's keyboard.
    pub(crate) const fn keymap(&self) -> &KeymapSettings {
        &self.keymap
    }

    pub(crate) fn named(&self, identifier: &str) -> Option<DeviceId> {
        let mut known = self.known.iter();
        known.find(|k| k.identifier == identifier).map(|k| k.id)
    }

    /// The first device of `ty`: where no device is real, the one that stands for the host's.
    pub(crate) fn stand_in(&self, ty: DeviceType) -> Option<DeviceId> {
        let mut known = self.known.iter();
        known.find(|k| k.device.types.contains(&ty)).map(|k| k.id)
    }

    fn get(&self, id: DeviceId) -> Option<&Known> {
        self.known.iter().find(|k| k.id == id)
    }
}

pub(crate) const fn axis_source(source: ScrollSource) -> AxisSource {
    match source {
        ScrollSource::Wheel => AxisSource::Wheel,
        ScrollSource::Finger => AxisSource::Finger,
        ScrollSource::Continuous => AxisSource::Continuous,
        ScrollSource::WheelTilt => AxisSource::WheelTilt,
    }
}

/// `scroll` as Smithay's pointer takes it.
pub(crate) fn axis_frame(scroll: Scroll, time: u32) -> AxisFrame {
    let mut frame = AxisFrame::new(time).source(axis_source(scroll.source));
    for (axis, by) in [
        (Axis::Horizontal, scroll.horizontal),
        (Axis::Vertical, scroll.vertical),
    ] {
        let Some(by) = by else { continue };
        frame = frame.value(axis, by.distance);
        if let Some(v120) = by.v120 {
            frame = frame.v120(axis, v120.round() as i32);
        }
        if scroll.source == ScrollSource::Finger && by.distance == 0.0 {
            frame = frame.stop(axis);
        }
    }
    frame
}

pub(crate) fn repeat_of(keyboard: &DeviceSettings) -> (i32, i32) {
    (
        keyboard.repeat_rate.unwrap_or(40).max(1),
        keyboard.repeat_delay.unwrap_or(200).max(50),
    )
}

pub(crate) fn xkb_config(keymap: &KeymapSettings) -> XkbConfig<'_> {
    XkbConfig {
        rules: &keymap.rules,
        model: &keymap.model,
        layout: &keymap.layout,
        variant: &keymap.variant,
        options: keymap.options.clone(),
    }
}

fn read_keymap_file(path: &str) -> Option<String> {
    std::fs::read_to_string(crate::xcursor::expand_tilde(path))
        .inspect_err(|err| warn!("cannot read the xkb_file {path}: {err}"))
        .ok()
}

/// The names of the layouts that `keymap` has.
fn layouts_of(keymap: &KeymapSettings) -> Vec<String> {
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let flags = xkb::KEYMAP_COMPILE_NO_FLAGS;
    let compiled = match &keymap.file {
        Some(file) => read_keymap_file(file).and_then(|text| {
            xkb::Keymap::new_from_string(&context, text, xkb::KEYMAP_FORMAT_TEXT_V1, flags)
        }),
        None => xkb::Keymap::new_from_names(
            &context,
            &keymap.rules,
            &keymap.model,
            &keymap.layout,
            &keymap.variant,
            keymap.options.clone(),
            flags,
        ),
    };
    compiled.map_or_else(Vec::new, |k| k.layouts().map(str::to_owned).collect())
}

impl PoiseState {
    /// An input device is there. Its settings are in [`Self::input_settings`]. If it is
    /// configurable, [`Self::input_device_set`] has to follow.
    pub(crate) fn input_device_added(&mut self, id: DeviceId, device: &Device) {
        let identifier = device_identifier(device.vendor, device.product, &device.name);
        debug!(device = %identifier, types = ?device.types, "input device added");
        let config = &self.input_protocols.applied_input;
        let set = device.types.iter();
        let set = set
            .map(|ty| config.for_device(&identifier, ty.name()))
            .collect();
        self.input_devices.known.push(Known {
            id,
            device: device.clone(),
            identifier,
            set,
            in_force: None,
            announced: false,
        });
        if !device.configurable {
            self.announce_input_device(id);
        }
    }

    /// Returns what it was.
    pub(crate) fn input_device_removed(&mut self, id: DeviceId) -> Option<Device> {
        self.input_news(id, InputEvent::Removed);
        let known = &mut self.input_devices.known;
        let at = known.iter().position(|k| k.id == id);
        let old = at.map(|at| known.remove(at).device);
        if self.input_devices.typed_on == Some(id) {
            self.input_devices.typed_on = None;
        }
        self.tell_input_news();
        old
    }

    /// What libinput has to be told for a device: the settings of all its types together.
    #[must_use]
    pub fn input_settings(&self, id: DeviceId) -> DeviceSettings {
        let mut all = DeviceSettings::default();
        for set in self.input_devices.get(id).iter().flat_map(|k| &k.set) {
            all.merge(set);
        }
        all
    }

    /// libinput has the settings of a device; `in_force` is what it made of them.
    pub fn input_device_set(&mut self, id: DeviceId, in_force: DeviceSettings) {
        let known = self.input_devices.known.iter_mut().find(|k| k.id == id);
        let Some(known) = known else { return };
        if known.in_force.replace(in_force).is_some() {
            return;
        }
        self.announce_input_device(id);
    }

    fn announce_input_device(&mut self, id: DeviceId) {
        let known = self.input_devices.known.iter_mut().find(|k| k.id == id);
        let Some(known) = known else { return };
        let before = std::mem::replace(&mut known.announced, true);
        let change = if before {
            InputEvent::Settings
        } else {
            InputEvent::Added
        };
        self.input_news(id, change);
        self.tell_input_news();
    }

    /// A device scrolled: the client gets it times the device's factor, which is 1 for a mouse
    /// without one.
    pub(crate) fn scroll_by(&mut self, id: DeviceId, scroll: Scroll, time: u32) {
        let factor = self.input_settings(id).scroll_factor.unwrap_or(1.0);
        self.forward_pointer_axis(axis_frame(scroll.scaled(factor), time));
    }

    /// The devices of a backend without libinput.
    pub(crate) fn add_virtual_input_devices(&mut self) {
        for (vendor, product, name, ty) in [
            (1, 1, "poise-keyboard", DeviceType::Keyboard),
            (2, 1, "poise-pointer", DeviceType::Pointer),
            (2, 2, "poise-touchpad", DeviceType::Touchpad),
        ] {
            let device = Device {
                name: name.to_owned(),
                vendor,
                product,
                types: vec![ty],
                builtin: false,
                size_mm: None,
                configurable: false,
            };
            self.input_device_added(DeviceId::unique(), &device);
        }
    }

    /// The settings changed: look up every device again.
    pub(crate) fn input_settings_changed(&mut self) {
        let config = &self.input_protocols.applied_input;
        let mut news = Vec::new();
        for known in &mut self.input_devices.known {
            let types = known.device.types.iter();
            let set: Vec<_> = types
                .map(|ty| config.for_device(&known.identifier, ty.name()))
                .collect();
            if set == known.set {
                continue;
            }
            let keymaps = |set: &[DeviceSettings]| -> Vec<_> {
                set.iter().map(DeviceSettings::keymap).collect()
            };
            if keymaps(&set) != keymaps(&known.set) {
                news.push((known.id, InputEvent::Keymap));
            }
            // What is for libinput. A keyboard has only `events` there.
            let types = &known.device.types;
            let changed = types
                .iter()
                .zip(&set)
                .zip(&known.set)
                .any(|((ty, new), old)| {
                    new.events != old.events || (*ty != DeviceType::Keyboard && new != old)
                });
            known.set = set;
            if changed {
                known.in_force = None;
                if !known.device.configurable {
                    news.push((known.id, InputEvent::Settings));
                }
            }
        }
        self.use_keyboard_settings();
        for (id, change) in news {
            self.input_news(id, change);
        }
    }

    /// A key of `id` goes down: the seat's keyboard takes over its keymap and repeat. While other
    /// keys are held it waits, or they would change their meaning.
    pub fn typed_on(&mut self, id: DeviceId) {
        if self.input_devices.typed_on == Some(id) {
            return;
        }
        let held = self.seat.get_keyboard();
        if held.is_none_or(|k| !k.pressed_keys().is_empty()) {
            return;
        }
        self.input_devices.typed_on = Some(id);
        self.use_keyboard_settings();
    }

    /// Give the seat's keyboard the settings of the one that is typed on, or without one, of any.
    fn use_keyboard_settings(&mut self) {
        let config = &self.input_protocols.applied_input;
        let typed_on = self.input_devices.typed_on;
        let set = match typed_on.and_then(|id| self.input_devices.get(id)) {
            Some(known) => config.for_device(&known.identifier, "keyboard"),
            None => config.for_device("", "keyboard"),
        };
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        let repeat = repeat_of(&set);
        if repeat != self.input_devices.repeat {
            self.input_devices.repeat = repeat;
            keyboard.change_repeat_info(repeat.0, repeat.1);
            self.clients.set_repeat(repeat.0, repeat.1);
        }
        let keymap = set.keymap();
        if keymap != self.input_devices.keymap {
            self.set_seat_keymap(&keyboard, keymap);
        }
    }

    /// The seat's keyboard was made from the names; a keymap file takes their place here.
    pub(crate) fn load_first_keymap_file(&mut self) {
        let keymap = self.input_devices.keymap.clone();
        if keymap.file.is_some()
            && let Some(keyboard) = self.seat.get_keyboard()
        {
            // Until then the seat has the names, also when the file is no keymap.
            self.input_devices.keymap.file = None;
            self.set_seat_keymap(&keyboard, keymap);
        }
        let (rate, delay) = self.input_devices.repeat;
        self.clients.set_repeat(rate, delay);
        self.tell_keymap();
    }

    fn set_seat_keymap(&mut self, keyboard: &KeyboardHandle<Self>, keymap: KeymapSettings) {
        let locks = keyboard.modifier_state();
        self.note_layout();
        let changed = match &keymap.file {
            Some(file) => read_keymap_file(file).is_some_and(|text| {
                keyboard
                    .set_keymap_from_string(self, text)
                    .inspect_err(|err| warn!("the xkb_file {file} is no keymap: {err}"))
                    .is_ok()
            }),
            None => keyboard
                .set_xkb_config(self, xkb_config(&keymap))
                .inspect_err(|err| warn!("XKB does not take {keymap:?}: {err}"))
                .is_ok(),
        };
        if !changed {
            return;
        }
        info!(layout = %keymap.layout, file = ?keymap.file, "keymap changed");
        self.input_devices.keymap = keymap;
        self.tell_keymap();
        let active = self.keymap_of_seat().active as u32;
        if active > 0 {
            keyboard.with_xkb_state(self, |mut xkb| xkb.set_layout(Layout(active)));
        }
        let mut mods = keyboard.modifier_state();
        mods.caps_lock = locks.caps_lock;
        mods.num_lock = locks.num_lock;
        self.set_keyboard_locks(keyboard, mods);
    }

    /// Until the keyboard is in `poise-wayland` (#289), what it has to know of this one.
    pub(crate) fn tell_keymap(&mut self) {
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        let keymap = keyboard.with_xkb_state(self, |xkb| {
            let xkb = xkb.xkb().lock().expect("xkb lock");
            // SAFETY: it is only read, while its lock is held.
            unsafe { xkb.keymap() }.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1)
        });
        self.clients.set_keymap(&keymap);
        self.tell_modifiers();
    }

    /// The same for the modifiers that are on.
    pub(crate) fn tell_modifiers(&mut self) {
        if let Some(keyboard) = self.seat.get_keyboard() {
            let now = keyboard.modifier_state().serialized;
            self.clients.modifiers(KeyModifiers {
                held: now.depressed,
                latched: now.latched,
                locked: now.locked,
                layout: now.layout_effective,
            });
        }
    }

    /// Where the seat's keymap is remembered, with its layouts.
    fn keymap_of_seat(&mut self) -> &mut Keymap {
        let settings = self.input_devices.keymap.clone();
        let at = self.keymaps_index(&settings);
        &mut self.input_devices.keymaps[at]
    }

    fn keymaps_index(&mut self, settings: &KeymapSettings) -> usize {
        let keymaps = &self.input_devices.keymaps;
        if let Some(at) = keymaps.iter().position(|k| k.settings == *settings) {
            return at;
        }
        let layouts = if self.input_devices.keymap == *settings {
            self.xkb_layout_names().0
        } else {
            layouts_of(settings)
        };
        self.input_devices.keymaps.push(Keymap {
            settings: settings.clone(),
            layouts,
            active: 0,
        });
        self.input_devices.keymaps.len() - 1
    }

    /// Remember the layout of the seat's keyboard. Returns whether it changed.
    fn note_layout(&mut self) -> bool {
        let Some(keyboard) = self.seat.get_keyboard() else {
            return false;
        };
        let active = keyboard.with_xkb_state(self, |xkb| {
            xkb.xkb().lock().expect("xkb lock").active_layout().0 as usize
        });
        let keymap = self.keymap_of_seat();
        std::mem::replace(&mut keymap.active, active) != active
    }

    /// After a key: tell when it switched the layout.
    pub(crate) fn tell_layout_switch(&mut self) {
        if self.note_layout() {
            let keymap = self.input_devices.keymap.clone();
            self.layout_news(&keymap);
            self.tell_input_news();
        }
    }

    fn layout_news(&mut self, keymap: &KeymapSettings) {
        let with_it: Vec<DeviceId> = self
            .input_devices
            .known
            .iter()
            .filter(|k| keyboard_set(k).is_some_and(|set| set.keymap() == *keymap))
            .map(|k| k.id)
            .collect();
        for id in with_it {
            self.input_news(id, InputEvent::Layout);
        }
    }

    /// `input <selector> xkb_switch_layout`. Keyboards with the same keymap share its layout.
    pub(crate) fn switch_layout(&mut self, selector: &str, step: LayoutStep) {
        let mut keymaps: Vec<KeymapSettings> = Vec::new();
        for known in &self.input_devices.known {
            if let Some(set) = keyboard_set(known)
                && names(selector, &known.identifier, "keyboard")
                && !keymaps.contains(&set.keymap())
            {
                keymaps.push(set.keymap());
            }
        }
        self.note_layout();
        for settings in keymaps {
            let at = self.keymaps_index(&settings);
            let keymap = &mut self.input_devices.keymaps[at];
            let count = keymap.layouts.len().max(1);
            let next = match step {
                LayoutStep::To(index) => index as usize,
                LayoutStep::Next => (keymap.active + 1) % count,
                LayoutStep::Previous => (keymap.active + count - 1) % count,
            };
            if next >= count || next == keymap.active {
                continue;
            }
            keymap.active = next;
            if settings == self.input_devices.keymap
                && let Some(keyboard) = self.seat.get_keyboard()
            {
                let layout = Layout(next as u32);
                keyboard.with_xkb_state(self, |mut xkb| xkb.set_layout(layout));
                self.tell_modifiers();
            }
            self.layout_news(&settings);
        }
    }

    /// What `get_inputs` tells.
    pub(crate) fn input_device_infos(&mut self) -> Vec<InputDeviceInfo> {
        self.note_layout();
        let ids: Vec<DeviceId> = self.input_devices.known.iter().map(|k| k.id).collect();
        ids.into_iter().flat_map(|id| self.infos_of(id)).collect()
    }

    fn infos_of(&mut self, id: DeviceId) -> Vec<InputDeviceInfo> {
        let Some(known) = self.input_devices.get(id) else {
            return Vec::new();
        };
        let mut all = Vec::new();
        for (ty, wanted) in known.device.types.iter().zip(&known.set) {
            let mut set = wanted.clone();
            if let Some(real) = &known.in_force {
                set = DeviceSettings {
                    repeat_delay: set.repeat_delay,
                    repeat_rate: set.repeat_rate,
                    scroll_factor: set.scroll_factor,
                    ..real.clone()
                };
            }
            set.events = set.events.or(Some(SendEvents::Enabled));
            if matches!(ty, DeviceType::Pointer | DeviceType::Touchpad) {
                set.scroll_factor = set.scroll_factor.or(Some(1.0));
            }
            all.push(InputDeviceInfo {
                identifier: known.identifier.clone(),
                name: known.device.name.clone(),
                input_type: ty.name().to_owned(),
                vendor: known.device.vendor,
                product: known.device.product,
                set: of_type(set, ty.name()),
                layouts: Vec::new(),
                active_layout: 0,
            });
        }
        let keymap = keyboard_set(known).map(DeviceSettings::keymap);
        if let Some(keymap) = keymap {
            let at = self.keymaps_index(&keymap);
            let keymap = &self.input_devices.keymaps[at];
            for info in all.iter_mut().filter(|i| i.input_type == "keyboard") {
                info.layouts.clone_from(&keymap.layouts);
                info.active_layout = keymap.active;
            }
        }
        all
    }

    fn input_news(&mut self, id: DeviceId, change: InputEvent) {
        for info in self.infos_of(id) {
            let keyboard = info.input_type == "keyboard";
            if keyboard || !matches!(change, InputEvent::Keymap | InputEvent::Layout) {
                self.input_devices.news.push((change, info));
            }
        }
    }

    /// Tell the shell what changed. Not inside a call to it.
    pub(crate) fn tell_input_news(&mut self) {
        for (change, device) in std::mem::take(&mut self.input_devices.news) {
            let device = Box::new(device);
            self.deliver(&Event::InputChanged { change, device });
        }
    }

    /// Set the locks and tell the client with the keyboard, which smithay does not.
    pub(crate) fn set_keyboard_locks(
        &mut self,
        keyboard: &KeyboardHandle<Self>,
        mods: smithay::input::keyboard::ModifiersState,
    ) {
        if keyboard.set_modifier_state(mods) == 0 {
            return;
        }
        if let Some(focus) = keyboard.current_focus() {
            let seat = self.seat.clone();
            let mods = keyboard.modifier_state();
            focus.modifiers(&seat, self, mods, SERIAL_COUNTER.next_serial());
        }
        self.note_keyboard_leds(keyboard.led_state());
        self.tell_modifiers();
    }
}

fn keyboard_set(known: &Known) -> Option<&DeviceSettings> {
    let at = known
        .device
        .types
        .iter()
        .position(|ty| *ty == DeviceType::Keyboard)?;
    known.set.get(at)
}
