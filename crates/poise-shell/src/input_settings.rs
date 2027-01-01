//! Settings of input devices, as sway-input(5) has them: for one device by its identifier, for all
//! of a type (`type:touchpad`), and for all (`*`).
//!
//! In the config an identifier wins over a type and that over `*`, wherever the lines stand. What
//! an `input` command sets later holds for every device that it names, in the order of the
//! commands.

use std::collections::BTreeMap;

use poise_types::input::DeviceType;
use serde::{Deserialize, Serialize};

use crate::config::{AccelProfile, InputConfig};

/// A setting with a fixed set of words.
macro_rules! words {
    ($(#[$doc:meta])* $name:ident { $($(#[$vdoc:meta])* $variant:ident = $word:literal),+ $(,)? }) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        pub enum $name {
            $($(#[$vdoc])* #[serde(rename = $word)] $variant),+
        }

        impl $name {
            const WORDS: &'static str = concat!($($word, "|"),+);

            /// The word that the config and sway's IPC have for it.
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $word),+ }
            }

            fn parse(word: &str) -> Result<Self, InputProblem> {
                match word {
                    $($word => Ok(Self::$variant),)+
                    _ => Err(InputProblem::wrong(format!(
                        "expected {}, `{word}` is ignored",
                        Self::WORDS.trim_end_matches('|')
                    ))),
                }
            }
        }
    };
}

words!(
    /// How a touchpad without buttons of its own makes the right and the middle button.
    ClickMethod {
        None = "none",
        ButtonAreas = "button_areas",
        Clickfinger = "clickfinger",
    }
);
words!(ScrollMethod {
    None = "none",
    TwoFinger = "two_finger",
    Edge = "edge",
    OnButtonDown = "on_button_down",
});
words!(
    /// Which buttons a tap with one, two and three fingers is.
    ButtonMap {
        LeftRightMiddle = "lrm",
        LeftMiddleRight = "lmr",
    }
);
words!(DragLock {
    Disabled = "disabled",
    Enabled = "enabled",
    EnabledSticky = "enabled_sticky",
});
words!(
    /// Whether a device does anything.
    SendEvents {
        Enabled = "enabled",
        Disabled = "disabled",
        DisabledOnExternalMouse = "disabled_on_external_mouse",
    }
);

/// A part of a tablet or touchscreen: two corners.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DeviceArea {
    pub from: (f64, f64),
    pub to: (f64, f64),
    /// In millimetres, else from 0 to 1.
    #[serde(default)]
    pub mm: bool,
}

/// What is set for one selector, or what holds for one device. `None` is not set.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeviceSettings {
    pub xkb_layout: Option<String>,
    pub xkb_variant: Option<String>,
    pub xkb_options: Option<String>,
    pub xkb_model: Option<String>,
    pub xkb_rules: Option<String>,
    pub xkb_file: Option<String>,
    pub xkb_numlock: Option<bool>,
    pub xkb_capslock: Option<bool>,
    pub repeat_delay: Option<i32>,
    pub repeat_rate: Option<i32>,
    pub events: Option<SendEvents>,
    pub accel_profile: Option<AccelProfile>,
    pub pointer_accel: Option<f64>,
    pub natural_scroll: Option<bool>,
    pub left_handed: Option<bool>,
    pub middle_emulation: Option<bool>,
    pub scroll_method: Option<ScrollMethod>,
    /// The evdev code; 0 for none.
    pub scroll_button: Option<u32>,
    pub scroll_button_lock: Option<bool>,
    pub scroll_factor: Option<f64>,
    pub rotation_angle: Option<u32>,
    pub tap: Option<bool>,
    pub tap_button_map: Option<ButtonMap>,
    pub drag: Option<bool>,
    pub drag_lock: Option<DragLock>,
    pub dwt: Option<bool>,
    pub dwtp: Option<bool>,
    pub click_method: Option<ClickMethod>,
    pub calibration_matrix: Option<[f32; 6]>,
    /// An output's name, its `make model serial`, or `*` for all outputs together. Of this and
    /// [`Self::map_to_region`] the later one holds.
    pub map_to_output: Option<String>,
    /// `x`, `y`, width and height in the layout of the outputs.
    pub map_to_region: Option<[i32; 4]>,
    pub map_from_region: Option<DeviceArea>,
}

/// Every field but the two that shut each other out.
macro_rules! each_field {
    ($do:ident) => {
        $do!(
            xkb_layout,
            xkb_variant,
            xkb_options,
            xkb_model,
            xkb_rules,
            xkb_file,
            xkb_numlock,
            xkb_capslock,
            repeat_delay,
            repeat_rate,
            events,
            accel_profile,
            pointer_accel,
            natural_scroll,
            left_handed,
            middle_emulation,
            scroll_method,
            scroll_button,
            scroll_button_lock,
            scroll_factor,
            rotation_angle,
            tap,
            tap_button_map,
            drag,
            drag_lock,
            dwt,
            dwtp,
            click_method,
            calibration_matrix,
            map_from_region
        )
    };
}

impl DeviceSettings {
    /// Put `over` on top.
    pub fn merge(&mut self, over: &Self) {
        macro_rules! take {
            ($($field:ident),+) => {
                $(if over.$field.is_some() {
                    self.$field.clone_from(&over.$field);
                })+
            };
        }
        each_field!(take);
        if over.map_to_output.is_some() || over.map_to_region.is_some() {
            self.map_to_output.clone_from(&over.map_to_output);
            self.map_to_region = over.map_to_region;
        }
    }

    /// Take out what `later` sets, which would hide it.
    fn forget_hidden(&mut self, later: &Self) {
        macro_rules! drop_hidden {
            ($($field:ident),+) => {
                $(if later.$field.is_some() {
                    self.$field = None;
                })+
            };
        }
        each_field!(drop_hidden);
        if later.map_to_output.is_some() || later.map_to_region.is_some() {
            self.map_to_output = None;
            self.map_to_region = None;
        }
    }

    /// Only the settings that a device of this type has.
    #[must_use]
    pub fn of_type(mut self, input_type: &str) -> Self {
        let has = |key: &str| types_for(key).is_some_and(|(types, _)| types.contains(&input_type));
        macro_rules! keep {
            ($($field:ident),+) => {
                $(if !has(stringify!($field)) {
                    self.$field = None;
                })+
            };
        }
        each_field!(keep);
        keep!(map_to_output, map_to_region);
        self
    }

    /// The keymap that the settings ask for.
    #[must_use]
    pub fn keymap(&self) -> KeymapSettings {
        KeymapSettings {
            layout: self.xkb_layout.clone().unwrap_or_default(),
            variant: self.xkb_variant.clone().unwrap_or_default(),
            options: self.xkb_options.clone(),
            model: self.xkb_model.clone().unwrap_or_default(),
            rules: self.xkb_rules.clone().unwrap_or_default(),
            file: self.xkb_file.clone(),
        }
    }
}

/// What a keymap is made of. Empty is XKB's default.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeymapSettings {
    pub layout: String,
    pub variant: String,
    pub options: Option<String>,
    pub model: String,
    pub rules: String,
    /// A keymap file, in place of all the others.
    pub file: Option<String>,
}

/// The types that sway knows, as in `type:touchpad`.
pub const INPUT_TYPES: [&str; DeviceType::ALL.len()] = {
    let mut names = [""; DeviceType::ALL.len()];
    let mut i = 0;
    while i < names.len() {
        names[i] = DeviceType::ALL[i].name();
        i += 1;
    }
    names
};

/// An input device, and what is in force for it: `None` where the device has no such setting.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct InputDeviceInfo {
    /// Sway's identifier, `vendor:product:name`.
    pub identifier: String,
    pub name: String,
    /// One of [`INPUT_TYPES`].
    pub input_type: String,
    pub vendor: u32,
    pub product: u32,
    pub set: DeviceSettings,
    /// The layouts of a keyboard, by their full names, and which one is on.
    pub layouts: Vec<String>,
    pub active_layout: usize,
}

impl InputDeviceInfo {
    #[must_use]
    pub fn is_named_by(&self, selector: &str) -> bool {
        names(selector, &self.identifier, &self.input_type)
    }
}

/// Whether `selector` names a device with this identifier and type.
#[must_use]
pub fn names(selector: &str, identifier: &str, input_type: &str) -> bool {
    selector == "*" || selector == identifier || selector.strip_prefix("type:") == Some(input_type)
}

/// Sway's identifier of a device. Sway replaces byte by byte: `®` is two underscores.
#[must_use]
pub fn device_identifier(vendor: u32, product: u32, name: &str) -> String {
    let byte = |b: u8| {
        if b.is_ascii_graphic() {
            char::from(b)
        } else {
            '_'
        }
    };
    let name: String = name.trim().bytes().map(byte).collect();
    format!("{vendor}:{product}:{name}")
}

impl InputConfig {
    /// Add to what the config sets for `selector`.
    pub fn set_for(&mut self, selector: &str, set: &DeviceSettings) {
        self.devices
            .entry(selector.to_owned())
            .or_default()
            .merge(set);
        self.settle();
    }

    /// What was set for a device, the weakest first.
    fn set_on<'a>(
        &'a self,
        identifier: &'a str,
        input_type: &'a str,
    ) -> impl Iterator<Item = &'a DeviceSettings> {
        let config = ["*", &format!("type:{input_type}"), identifier]
            .map(|selector| self.devices.get(selector));
        let commands = self.commands.iter();
        let commands = commands.filter(move |(s, _)| names(s, identifier, input_type));
        config
            .into_iter()
            .flatten()
            .chain(commands.map(|(_, set)| set))
    }

    /// What the settings say for a device, with Poise's own defaults.
    #[must_use]
    pub fn for_device(&self, identifier: &str, input_type: &str) -> DeviceSettings {
        let mut all = match input_type {
            "keyboard" => DeviceSettings {
                xkb_layout: Some(self.xkb_layout.clone()),
                xkb_variant: self.xkb_variant.clone(),
                xkb_options: self.xkb_options.clone(),
                xkb_numlock: Some(self.xkb_numlock),
                repeat_delay: Some(self.repeat_delay),
                repeat_rate: Some(self.repeat_rate),
                ..DeviceSettings::default()
            },
            "pointer" => DeviceSettings {
                accel_profile: Some(self.pointer.accel_profile),
                pointer_accel: Some(self.pointer.pointer_accel),
                natural_scroll: Some(self.pointer.natural_scroll),
                ..DeviceSettings::default()
            },
            "touchpad" => DeviceSettings {
                accel_profile: Some(self.touchpad.accel_profile),
                pointer_accel: Some(self.touchpad.pointer_accel),
                natural_scroll: Some(self.touchpad.natural_scroll),
                tap: Some(self.touchpad.tap),
                dwt: Some(self.touchpad.dwt),
                middle_emulation: Some(self.touchpad.middle_emulation),
                click_method: Some(self.touchpad.click_method),
                scroll_method: Some(ScrollMethod::TwoFinger),
                scroll_factor: Some(self.touchpad.scroll_factor),
                ..DeviceSettings::default()
            },
            _ => DeviceSettings::default(),
        };
        for set in self.set_on(identifier, input_type) {
            all.merge(set);
        }
        all
    }

    /// Only the places of a touchscreen or a pen, without the text of the other settings.
    #[must_use]
    pub fn places_of(&self, identifier: &str, input_type: &str) -> DeviceSettings {
        let mut all = DeviceSettings::default();
        for set in self.set_on(identifier, input_type) {
            all.merge(&DeviceSettings {
                map_to_output: set.map_to_output.clone(),
                map_to_region: set.map_to_region,
                map_from_region: set.map_from_region,
                ..DeviceSettings::default()
            });
        }
        all
    }

    /// Bring the fields for all keyboards, mice and touchpads in line with what is set for `*` and
    /// for their types.
    pub fn settle(&mut self) {
        let keys = self.for_device("", "keyboard");
        self.xkb_layout = keys.xkb_layout.unwrap_or_default();
        self.xkb_variant = keys.xkb_variant;
        self.xkb_options = keys.xkb_options;
        self.xkb_numlock = keys.xkb_numlock.unwrap_or_default();
        self.repeat_delay = keys.repeat_delay.unwrap_or(self.repeat_delay);
        self.repeat_rate = keys.repeat_rate.unwrap_or(self.repeat_rate);
        macro_rules! take {
            ($from:ident, $to:expr, $($field:ident),+) => {
                $($to.$field = $from.$field.unwrap_or($to.$field);)+
            };
        }
        let mouse = self.for_device("", "pointer");
        take!(
            mouse,
            self.pointer,
            accel_profile,
            pointer_accel,
            natural_scroll
        );
        let pad = self.for_device("", "touchpad");
        take!(
            pad,
            self.touchpad,
            accel_profile,
            pointer_accel,
            natural_scroll,
            tap,
            dwt,
            middle_emulation,
            click_method,
            scroll_factor
        );
    }
}

/// Add a command to those since the config was read. What it hides goes, so that a key that
/// switches something back and forth all day does not make a longer and longer list.
pub fn add_command(
    commands: &mut Vec<(String, DeviceSettings)>,
    selector: String,
    set: DeviceSettings,
) {
    for (_, before) in commands.iter_mut().filter(|(s, _)| *s == selector) {
        before.forget_hidden(&set);
    }
    commands.retain(|(_, set)| *set != DeviceSettings::default());
    commands.push((selector, set));
}

/// What is set by selector, in the config.
pub type SettingsBySelector = BTreeMap<String, DeviceSettings>;

/// Why a setting is not applied as it is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputProblem {
    /// It is a mistake, in sway too.
    Wrong(String),
    /// Sway has it and Poise does not.
    Without(String),
}

impl InputProblem {
    fn wrong(text: impl Into<String>) -> Self {
        Self::Wrong(text.into())
    }

    #[must_use]
    pub fn text(&self) -> &str {
        match self {
            Self::Wrong(text) | Self::Without(text) => text,
        }
    }
}

/// Which layout `xkb_switch_layout` goes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LayoutStep {
    To(u32),
    Next,
    Previous,
}

/// What an `input` command changes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum InputChange {
    Set(Box<DeviceSettings>),
    /// `events toggle`: each device goes to the next of these.
    ToggleEvents(Vec<SendEvents>),
    SwitchLayout(LayoutStep),
}

impl InputChange {
    /// Whether a device of this type has any of what changes.
    #[must_use]
    pub fn is_for(&self, input_type: &str) -> bool {
        match self {
            Self::Set(set) => set.as_ref().clone().of_type(input_type) != DeviceSettings::default(),
            Self::ToggleEvents(_) => true,
            Self::SwitchLayout(_) => input_type == "keyboard",
        }
    }

    /// Read an `input` command, without `input` and the selector. As sway, a number out of range is
    /// an error here.
    pub fn parse(selector: &str, words: &[&str]) -> Result<Self, InputProblem> {
        let Some((key, args)) = words.split_first() else {
            return Err(InputProblem::wrong(
                "expected `input <device> <setting> <value>`",
            ));
        };
        match (*key, args) {
            ("xkb_switch_layout", [step]) => {
                fits(selector, key)?;
                Ok(Self::SwitchLayout(match *step {
                    "next" => LayoutStep::Next,
                    "prev" => LayoutStep::Previous,
                    n => LayoutStep::To(n.parse().map_err(|_| {
                        InputProblem::wrong(format!("expected <index>|next|prev, not `{n}`"))
                    })?),
                }))
            }
            ("events", ["toggle", modes @ ..]) => {
                fits(selector, key)?;
                let modes = modes.iter().map(|m| SendEvents::parse(m));
                let mut modes = modes.collect::<Result<Vec<_>, _>>()?;
                if modes.is_empty() {
                    modes = vec![SendEvents::Enabled, SendEvents::Disabled];
                }
                Ok(Self::ToggleEvents(modes))
            }
            _ => match parse_setting(selector, key, args) {
                (Some(set), None) => Ok(Self::Set(Box::new(set))),
                (_, Some(problem)) => Err(problem),
                (None, None) => Err(InputProblem::wrong("no effect")),
            },
        }
    }
}

/// The types that a setting is for, and what they are called.
fn types_for(key: &str) -> Option<(&'static [&'static str], &'static str)> {
    Some(match key {
        "xkb_layout" | "xkb_variant" | "xkb_options" | "xkb_model" | "xkb_rules" | "xkb_file"
        | "xkb_numlock" | "xkb_capslock" | "xkb_switch_layout" | "repeat_delay" | "repeat_rate" => {
            (&["keyboard"], "keyboards")
        }
        "tap"
        | "tap_button_map"
        | "drag"
        | "drag_lock"
        | "dwt"
        | "dwtp"
        | "click_method"
        | "clickfinger_button_map" => (&["touchpad"], "touchpads"),
        "accel_profile" | "pointer_accel" | "natural_scroll" | "middle_emulation"
        | "scroll_method" | "scroll_button" | "scroll_button_lock" | "scroll_factor"
        | "rotation_angle" => (&["pointer", "touchpad"], "mice and touchpads"),
        "left_handed" => (
            &["pointer", "touchpad", "tablet_tool"],
            "mice, touchpads and pens",
        ),
        "map_to_output" | "map_to_region" | "map_from_region" | "calibration_matrix" => (
            &["touch", "tablet_tool"],
            "touchscreens (type:touch) and pens (type:tablet_tool)",
        ),
        "tool_mode" => (&["tablet_tool"], "pens"),
        "events" => (&INPUT_TYPES, "all"),
        _ => return None,
    })
}

/// Whether the setting exists and the type it is set for has it.
fn fits(selector: &str, key: &str) -> Result<(), InputProblem> {
    let Some((types, called)) = types_for(key) else {
        return Err(InputProblem::wrong("unknown input setting, ignored"));
    };
    let Some(ty) = selector.strip_prefix("type:") else {
        return Ok(());
    };
    if !INPUT_TYPES.contains(&ty) {
        return Err(InputProblem::wrong(format!(
            "unknown input type `{ty}`, ignored; the types are {}",
            INPUT_TYPES.join(", ")
        )));
    }
    if types.contains(&ty) {
        Ok(())
    } else {
        Err(InputProblem::Without(format!(
            "only {called} have it, ignored"
        )))
    }
}

/// Sway's words for on and off.
#[must_use]
pub fn parse_switch(word: &str) -> Option<bool> {
    match word.trim().to_ascii_lowercase().as_str() {
        "1" | "active" | "yes" | "on" | "true" | "enable" | "enabled" => Some(true),
        "0" | "no" | "off" | "false" | "disable" | "disabled" => Some(false),
        _ => None,
    }
}

fn switch(word: &str) -> Result<bool, InputProblem> {
    parse_switch(word).ok_or_else(|| {
        InputProblem::wrong(format!("expected enabled|disabled, `{word}` is ignored"))
    })
}

/// A number, and what is wrong with it when it had to be moved into `min..=max`.
fn number<T>(text: &str, min: T, max: T) -> Result<(T, Option<InputProblem>), InputProblem>
where
    T: Copy + PartialOrd + std::str::FromStr + std::fmt::Display,
{
    // NaN is not comparable with anything, so it counts as unreadable.
    let Some(n) = text
        .parse::<T>()
        .ok()
        .filter(|n| n.partial_cmp(&min).is_some())
    else {
        return Err(InputProblem::wrong(format!(
            "expected a number, `{text}` is ignored"
        )));
    };
    let used = if n < min {
        min
    } else if n > max {
        max
    } else {
        n
    };
    let moved = (used != n)
        .then(|| InputProblem::Without(format!("`{text}` is out of range, Poise uses {used}")));
    Ok((used, moved))
}

fn scroll_button(word: &str) -> Result<u32, InputProblem> {
    // As sway: 4 to 7 are the wheel.
    let code = match word {
        "disable" => Some(0),
        "button1" | "BTN_LEFT" => Some(0x110),
        "button2" | "BTN_MIDDLE" => Some(0x112),
        "button3" | "BTN_RIGHT" => Some(0x111),
        "button8" | "BTN_SIDE" => Some(0x113),
        "button9" | "BTN_EXTRA" => Some(0x114),
        "BTN_FORWARD" => Some(0x115),
        "BTN_BACK" => Some(0x116),
        "BTN_TASK" => Some(0x117),
        n => n.parse().ok().filter(|n| (0x110..0x120).contains(n)),
    };
    code.ok_or_else(|| {
        InputProblem::wrong(format!(
            "expected disable|button1|button2|button3|button8|button9|<event code>, `{word}` is \
             ignored"
        ))
    })
}

fn numbers<T: std::str::FromStr, const N: usize>(
    words: &[&str],
    what: &str,
) -> Result<[T; N], InputProblem> {
    let read: Option<Vec<T>> = words.iter().map(|w| w.parse().ok()).collect();
    read.and_then(|all| <[T; N]>::try_from(all).ok())
        .ok_or_else(|| InputProblem::wrong(format!("expected {what}, ignored")))
}

/// `<x>x<y> <x>x<y>`, with `mm` after each or not.
fn area(words: &[&str]) -> Option<DeviceArea> {
    let [from, to] = words else { return None };
    let corner = |word: &str| {
        let (word, mm) = word.strip_suffix("mm").map_or((word, false), |w| (w, true));
        let (x, y) = word.split_once('x')?;
        let (x, y) = (x.parse::<f64>().ok()?, y.parse::<f64>().ok()?);
        (x.is_finite() && y.is_finite()).then_some(((x, y), mm))
    };
    let ((from, mm), (to, to_mm)) = (corner(from)?, corner(to)?);
    (mm == to_mm && from.0 < to.0 && from.1 < to.1).then_some(DeviceArea { from, to, mm })
}

/// Read one setting. A setting can come with a problem: a number that was moved into its range.
#[must_use]
pub fn parse_setting(
    selector: &str,
    key: &str,
    args: &[&str],
) -> (Option<DeviceSettings>, Option<InputProblem>) {
    match read_setting(selector, key, args) {
        Ok((set, note)) => (Some(set), note),
        Err(problem) => (None, Some(problem)),
    }
}

fn read_setting(
    selector: &str,
    key: &str,
    args: &[&str],
) -> Result<(DeviceSettings, Option<InputProblem>), InputProblem> {
    fits(selector, key)?;
    let word = args.first().copied().unwrap_or_default();
    let text = || args.first().map(|a| (*a).to_string());
    let mut set = DeviceSettings::default();
    let mut note = None;
    macro_rules! number {
        ($min:expr, $max:expr) => {{
            let (n, moved) = number(word, $min, $max)?;
            note = moved;
            Some(n)
        }};
    }
    match key {
        "xkb_layout" => {
            if word.is_empty() {
                return Err(InputProblem::wrong("no layout given, ignored"));
            }
            set.xkb_layout = text();
        }
        "xkb_variant" => set.xkb_variant = Some(word.to_string()),
        "xkb_options" => set.xkb_options = Some(word.to_string()),
        "xkb_model" => set.xkb_model = Some(word.to_string()),
        "xkb_rules" => set.xkb_rules = Some(word.to_string()),
        "xkb_file" => {
            if word.is_empty() {
                return Err(InputProblem::wrong("no file given, ignored"));
            }
            set.xkb_file = text();
        }
        "xkb_numlock" | "xkb_capslock" => {
            let on = switch(word)?;
            if selector != "*" && !selector.starts_with("type:") {
                return Err(InputProblem::Without(
                    "all keyboards share their locks, ignored; set it for `type:keyboard`".into(),
                ));
            }
            if key == "xkb_numlock" {
                set.xkb_numlock = Some(on);
            } else {
                set.xkb_capslock = Some(on);
            }
        }
        "xkb_switch_layout" => {
            return Err(InputProblem::Without(
                "it works as a command, ignored here: the first layout is on at start".into(),
            ));
        }
        "repeat_delay" => set.repeat_delay = number!(50, i32::MAX),
        "repeat_rate" => set.repeat_rate = number!(1, i32::MAX),
        "events" => set.events = Some(SendEvents::parse(word)?),
        "accel_profile" => {
            set.accel_profile = Some(match word {
                "flat" => AccelProfile::Flat,
                "adaptive" => AccelProfile::Adaptive,
                _ => {
                    return Err(InputProblem::wrong(format!(
                        "expected flat|adaptive, `{word}` is ignored"
                    )));
                }
            });
        }
        "pointer_accel" => set.pointer_accel = number!(-1.0, 1.0),
        "natural_scroll" => set.natural_scroll = Some(switch(word)?),
        "left_handed" => set.left_handed = Some(switch(word)?),
        "middle_emulation" => set.middle_emulation = Some(switch(word)?),
        "scroll_method" => set.scroll_method = Some(ScrollMethod::parse(word)?),
        "scroll_button" => set.scroll_button = Some(scroll_button(word)?),
        "scroll_button_lock" => set.scroll_button_lock = Some(switch(word)?),
        "scroll_factor" => set.scroll_factor = number!(0.05, f64::MAX),
        "rotation_angle" => {
            let angle = number!(0.0, 360.0);
            // libinput takes whole degrees below 360.
            set.rotation_angle = angle.map(|a: f64| a.round() as u32 % 360);
        }
        "tap" => set.tap = Some(switch(word)?),
        "tap_button_map" => set.tap_button_map = Some(ButtonMap::parse(word)?),
        "drag" => set.drag = Some(switch(word)?),
        "drag_lock" => {
            set.drag_lock = Some(match parse_switch(word) {
                Some(true) => DragLock::Enabled,
                Some(false) => DragLock::Disabled,
                None => DragLock::parse(word)?,
            });
        }
        "dwt" => set.dwt = Some(switch(word)?),
        "dwtp" => set.dwtp = Some(switch(word)?),
        "click_method" => set.click_method = Some(ClickMethod::parse(word)?),
        "calibration_matrix" => {
            // Six words, or one in quotes.
            let words: Vec<&str> = args.iter().flat_map(|a| a.split_whitespace()).collect();
            set.calibration_matrix = Some(numbers(&words, "six numbers")?);
        }
        "map_to_output" => {
            if word.is_empty() {
                return Err(InputProblem::wrong("no output given, ignored"));
            }
            set.map_to_output = text();
        }
        "map_to_region" => {
            let region: [i32; 4] = numbers(args, "<x> <y> <width> <height>")?;
            if region[2] < 1 || region[3] < 1 {
                return Err(InputProblem::wrong("the region is empty, ignored"));
            }
            set.map_to_region = Some(region);
        }
        "map_from_region" => {
            set.map_from_region = Some(area(args).ok_or_else(|| {
                InputProblem::wrong(
                    "expected two corners as 0.2x0.2 0.8x0.8 or 10x10mm 50x40mm, ignored",
                )
            })?);
        }
        "clickfinger_button_map" => {
            return Err(without(
                "two fingers are the right button, three the middle one",
            ));
        }
        "tool_mode" => {
            return Err(without(
                "a pen points at a place on the screen, a tablet's mouse moves the pointer from \
                 where it is",
            ));
        }
        _ => return Err(InputProblem::wrong("unknown input setting, ignored")),
    }
    Ok((set, note))
}

fn without(instead: &str) -> InputProblem {
    InputProblem::Without(format!("not supported by Poise, ignored: {instead}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(lines: &[&str]) -> InputConfig {
        let mut config = InputConfig::default();
        for line in lines {
            let words: Vec<&str> = line.split_whitespace().collect();
            let (set, problem) = parse_setting(words[0], words[1], &words[2..]);
            assert_eq!(problem, None, "{line}");
            config.set_for(words[0], &set.expect(line));
        }
        config
    }

    fn command(config: &mut InputConfig, line: &str) {
        let words: Vec<&str> = line.split_whitespace().collect();
        let Ok(InputChange::Set(set)) = InputChange::parse(words[0], &words[1..]) else {
            panic!("{line}");
        };
        config.commands.push((words[0].to_string(), *set));
        config.settle();
    }

    #[test]
    fn an_identifier_wins_over_a_type_and_that_over_all_in_any_order() {
        let lines = [
            "1:2:Mouse pointer_accel 0.3",
            "type:pointer pointer_accel 0.2",
            "* pointer_accel 0.1",
        ];
        let mut backwards = lines;
        backwards.reverse();
        for lines in [lines, backwards] {
            let config = config(&lines);
            let accel = |id, ty| config.for_device(id, ty).pointer_accel;
            assert_eq!(accel("1:2:Mouse", "pointer"), Some(0.3));
            assert_eq!(accel("1:3:Other", "pointer"), Some(0.2));
            assert_eq!(accel("1:4:Pad", "touchpad"), Some(0.1));
        }
    }

    #[test]
    fn each_setting_is_looked_up_for_itself() {
        let config = config(&[
            "* natural_scroll enabled",
            "type:touchpad tap enabled",
            "2:7:Pad dwt disabled",
        ]);
        let pad = config.for_device("2:7:Pad", "touchpad");
        assert_eq!(
            (pad.natural_scroll, pad.tap, pad.dwt, pad.click_method),
            (
                Some(true),
                Some(true),
                Some(false),
                Some(ClickMethod::Clickfinger)
            )
        );
        assert_eq!(config.for_device("2:8:Pad", "touchpad").dwt, Some(true));
    }

    #[test]
    fn a_command_holds_for_every_device_it_names_and_the_last_wins() {
        let mut config = config(&["1:2:Mouse left_handed enabled"]);
        let left = |config: &InputConfig, id| config.for_device(id, "pointer").left_handed;
        command(&mut config, "type:pointer left_handed disabled");
        assert_eq!(left(&config, "1:2:Mouse"), Some(false));
        command(&mut config, "1:2:Mouse left_handed enabled");
        assert_eq!(left(&config, "1:2:Mouse"), Some(true));
        assert_eq!(left(&config, "1:3:Other"), Some(false));
    }

    #[test]
    fn what_holds_for_a_whole_type_is_in_the_plain_fields() {
        let config = config(&[
            "* xkb_layout se",
            "1:1:Kbd xkb_layout us",
            "* natural_scroll on",
        ]);
        assert_eq!(config.xkb_layout, "se");
        assert!(config.pointer.natural_scroll && config.touchpad.natural_scroll);
    }

    #[test]
    fn an_output_and_a_region_shut_each_other_out() {
        let config = config(&[
            "type:touch map_to_output DP-1",
            "1:2:Glass map_to_region 0 0 9 9",
        ]);
        let glass = config.places_of("1:2:Glass", "touch");
        assert_eq!(
            (glass.map_to_output, glass.map_to_region),
            (None, Some([0, 0, 9, 9]))
        );
        let other = config.places_of("1:3:Glass", "touch");
        assert_eq!(other.map_to_output.as_deref(), Some("DP-1"));
    }

    #[test]
    fn every_setting_of_sway_is_read_or_named_as_missing() {
        for line in [
            "* accel_profile flat",
            "* calibration_matrix 1 0 0 0 1 0",
            "* click_method button_areas",
            "* drag enabled",
            "* drag_lock enabled_sticky",
            "* dwt enabled",
            "* dwtp enabled",
            "* events disabled_on_external_mouse",
            "* left_handed enabled",
            "* map_from_region 10x10mm 50x40mm",
            "* map_to_output DP-1",
            "* map_to_region 0 0 10 10",
            "* middle_emulation enabled",
            "* natural_scroll enabled",
            "* pointer_accel 0.5",
            "* repeat_delay 300",
            "* repeat_rate 30",
            "* rotation_angle 90.0",
            "* scroll_button button2",
            "* scroll_button_lock enabled",
            "* scroll_factor 0.5",
            "* scroll_method on_button_down",
            "* tap enabled",
            "* tap_button_map lmr",
            "* xkb_capslock enabled",
            "* xkb_file /a.xkb",
            "* xkb_layout se,us",
            "* xkb_model pc105",
            "* xkb_numlock enabled",
            "* xkb_options grp:win_space_toggle",
            "* xkb_rules evdev",
            "* xkb_variant ,intl",
        ] {
            let _ = config(&[line]);
        }
        for (key, args) in [
            ("tool_mode", vec!["pen", "relative"]),
            ("clickfinger_button_map", vec!["lmr"]),
        ] {
            let (set, problem) = parse_setting("*", key, &args);
            assert_eq!(set, None);
            assert!(matches!(problem, Some(InputProblem::Without(_))), "{key}");
        }
    }

    #[test]
    fn what_makes_no_sense_is_refused() {
        for line in [
            "* map_to_region 0 0 0 10",
            "* map_to_region 0 0 10",
            "* map_from_region 0.5x0.5 0.2x0.8",
            "* map_from_region 1x1mm 3x3",
            "* calibration_matrix 1 0",
            "* scroll_button button4",
            "* events sometimes",
            "* tap maybe",
            "type:mouse tap on",
            "type:keyboard tap on",
            "1:1:Kbd xkb_numlock on",
            "* pointer_accel 2",
            "* xkb_switch_layout up",
        ] {
            let words: Vec<&str> = line.split_whitespace().collect();
            assert!(InputChange::parse(words[0], &words[1..]).is_err(), "{line}");
        }
    }
}
