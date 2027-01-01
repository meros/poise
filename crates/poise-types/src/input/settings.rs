//! What can be set for an input device. Which words the config has for it is the shell's.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccelProfile {
    #[default]
    Adaptive,
    Flat,
}

impl AccelProfile {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Adaptive => "adaptive",
            Self::Flat => "flat",
        }
    }
}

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

            /// The error says which words there are.
            pub fn parse(word: &str) -> Result<Self, String> {
                match word {
                    $($word => Ok(Self::$variant),)+
                    _ => Err(format!(
                        "expected {}, `{word}` is ignored",
                        Self::WORDS.trim_end_matches('|')
                    )),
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
    pub fn forget_hidden(&mut self, later: &Self) {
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

    /// Only the settings for which `has` says yes, by their names.
    #[must_use]
    pub fn only(mut self, has: impl Fn(&str) -> bool) -> Self {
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
