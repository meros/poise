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
    InputDeviceInfo, KeymapSettings, LayoutStep, SendEvents, device_identifier, names,
};
use poise_shell::{DeviceSettings, Event, InputEvent};
use smithay::backend::input::{Axis, AxisSource};
use smithay::input::keyboard::{KeyboardHandle, KeyboardTarget, Layout, XkbConfig, xkb};
use smithay::input::pointer::AxisFrame;
use smithay::utils::SERIAL_COUNTER;
use tracing::{debug, info, warn};

use crate::state::PoiseState;

/// A device that came.
#[derive(Debug, Clone)]
pub struct NewDevice {
    pub name: String,
    pub vendor: u32,
    pub product: u32,
    /// Sway's types. A keyboard with a touchpad has both, and is two devices for sway.
    pub types: Vec<&'static str>,
    /// libinput has its settings: [`PoiseState::input_device_set`] tells what it made of them.
    pub hardware: bool,
}

struct Known {
    id: u32,
    device: NewDevice,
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
    next_id: u32,
    /// The keyboard that was typed on last.
    typed_on: Option<u32>,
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
            next_id: 0,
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

    pub(crate) fn named(&self, identifier: &str) -> Option<u32> {
        let mut known = self.known.iter();
        known.find(|k| k.identifier == identifier).map(|k| k.id)
    }

    fn get(&self, id: u32) -> Option<&Known> {
        self.known.iter().find(|k| k.id == id)
    }
}

/// A scroll of a device, before its scroll factor.
pub struct Scroll {
    source: AxisSource,
    time: u32,
    axes: Vec<(Axis, Option<f64>, Option<f64>)>,
}

impl Scroll {
    #[must_use]
    pub const fn new(time: u32, source: AxisSource) -> Self {
        Self {
            source,
            time,
            axes: Vec::new(),
        }
    }

    /// How far along `axis`, in pixels and in 120ths of a click of the wheel.
    pub fn add(&mut self, axis: Axis, amount: Option<f64>, v120: Option<f64>) {
        self.axes.push((axis, amount, v120));
    }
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
    /// An input device is there. Returns the number that names it. Its settings are in
    /// [`Self::input_settings`]; with `hardware`, [`Self::input_device_set`] has to follow.
    pub fn input_device_added(&mut self, device: NewDevice) -> u32 {
        let id = self.input_devices.next_id;
        self.input_devices.next_id += 1;
        let identifier = device_identifier(device.vendor, device.product, &device.name);
        debug!(device = %identifier, types = ?device.types, "input device added");
        let config = &self.input_protocols.applied_input;
        let set = device.types.iter();
        let set = set.map(|ty| config.for_device(&identifier, ty)).collect();
        let hardware = device.hardware;
        self.input_devices.known.push(Known {
            id,
            device,
            identifier,
            set,
            in_force: None,
            announced: false,
        });
        if !hardware {
            self.announce_input_device(id);
        }
        id
    }

    pub fn input_device_removed(&mut self, id: u32) {
        self.input_news(id, InputEvent::Removed);
        self.input_devices.known.retain(|k| k.id != id);
        if self.input_devices.typed_on == Some(id) {
            self.input_devices.typed_on = None;
        }
        self.tell_input_news();
    }

    /// What libinput has to be told for a device: the settings of all its types together.
    #[must_use]
    pub fn input_settings(&self, id: u32) -> DeviceSettings {
        let mut all = DeviceSettings::default();
        for set in self.input_devices.get(id).iter().flat_map(|k| &k.set) {
            all.merge(set);
        }
        all
    }

    /// libinput has the settings of a device; `in_force` is what it made of them.
    pub fn input_device_set(&mut self, id: u32, in_force: DeviceSettings) {
        let known = self.input_devices.known.iter_mut().find(|k| k.id == id);
        let Some(known) = known else { return };
        if known.in_force.replace(in_force).is_some() {
            return;
        }
        self.announce_input_device(id);
    }

    fn announce_input_device(&mut self, id: u32) {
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

    /// A device scrolled.
    pub fn scroll_by(&mut self, id: u32, scroll: Scroll) {
        let factor = self.scroll_factor(id);
        let mut frame = AxisFrame::new(scroll.time).source(scroll.source);
        for (axis, amount, v120) in scroll.axes {
            if let Some(amount) = amount {
                frame = frame.value(axis, amount * factor);
            }
            if let Some(v120) = v120 {
                frame = frame.v120(axis, (v120 * factor).round() as i32);
            }
            if scroll.source == AxisSource::Finger && amount == Some(0.0) {
                frame = frame.stop(axis);
            }
        }
        self.forward_pointer_axis(frame);
    }

    /// The scroll factor of a device: 1 for a mouse without one.
    #[must_use]
    pub fn scroll_factor(&self, id: u32) -> f64 {
        self.input_settings(id).scroll_factor.unwrap_or(1.0)
    }

    /// The scroll factor of the backend's own touchpad or mouse.
    #[must_use]
    pub fn virtual_scroll_factor(&self, input_type: &str) -> f64 {
        let mut known = self.input_devices.known.iter();
        known
            .find(|k| !k.device.hardware && k.device.types.contains(&input_type))
            .map_or(1.0, |k| self.scroll_factor(k.id))
    }

    /// The devices of a backend without libinput.
    pub(crate) fn add_virtual_input_devices(&mut self) {
        for (vendor, product, name, ty) in [
            (1, 1, "poise-keyboard", "keyboard"),
            (2, 1, "poise-pointer", "pointer"),
            (2, 2, "poise-touchpad", "touchpad"),
        ] {
            self.input_device_added(NewDevice {
                name: name.to_owned(),
                vendor,
                product,
                types: vec![ty],
                hardware: false,
            });
        }
    }

    /// The settings changed: look up every device again.
    pub(crate) fn input_settings_changed(&mut self) {
        let config = &self.input_protocols.applied_input;
        let mut news = Vec::new();
        for known in &mut self.input_devices.known {
            let types = known.device.types.iter();
            let set: Vec<_> = types
                .map(|ty| config.for_device(&known.identifier, ty))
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
                    new.events != old.events || (*ty != "keyboard" && new != old)
                });
            known.set = set;
            if changed {
                known.in_force = None;
                if !known.device.hardware {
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
    pub fn typed_on(&mut self, id: u32) {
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
        let active = self.keymap_of_seat().active as u32;
        if active > 0 {
            keyboard.with_xkb_state(self, |mut xkb| xkb.set_layout(Layout(active)));
        }
        let mut mods = keyboard.modifier_state();
        mods.caps_lock = locks.caps_lock;
        mods.num_lock = locks.num_lock;
        self.set_keyboard_locks(keyboard, mods);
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
        let with_it: Vec<u32> = self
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
            }
            self.layout_news(&settings);
        }
    }

    /// What `get_inputs` tells.
    pub(crate) fn input_device_infos(&mut self) -> Vec<InputDeviceInfo> {
        self.note_layout();
        let ids: Vec<u32> = self.input_devices.known.iter().map(|k| k.id).collect();
        ids.into_iter().flat_map(|id| self.infos_of(id)).collect()
    }

    fn infos_of(&mut self, id: u32) -> Vec<InputDeviceInfo> {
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
            if matches!(*ty, "pointer" | "touchpad") {
                set.scroll_factor = set.scroll_factor.or(Some(1.0));
            }
            all.push(InputDeviceInfo {
                identifier: known.identifier.clone(),
                name: known.device.name.clone(),
                input_type: (*ty).to_owned(),
                vendor: known.device.vendor,
                product: known.device.product,
                set: set.of_type(ty),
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

    fn input_news(&mut self, id: u32, change: InputEvent) {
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
    }
}

fn keyboard_set(known: &Known) -> Option<&DeviceSettings> {
    let at = known.device.types.iter().position(|ty| *ty == "keyboard")?;
    known.set.get(at)
}
