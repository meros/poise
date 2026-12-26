//! Configuration schema, Sway/SwayFX config loader, validation, and hot-reload diffing for Poise.
//!
//! Zero Wayland, Smithay, or GPU dependencies.

pub mod bindings;
pub mod first_run;
pub mod sway;
mod sway_input;
mod toml_check;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub use bindings::{
    GestureBinding, GestureOutcome, InputAction, Keybinding, Keymap, SwitchBinding, default_keymap,
};
use poise_input::{KeyCombo, Modifiers};
use poise_math::{Oklch, SpringConfig};
pub use poise_shell::DeviceSettings;
/// The engine's settings and their parts live in `poise-shell` since step 8; re-exported so the
/// config's users name them as before.
pub use poise_shell::config::{
    AccelProfile, EngineConfig, InputConfig, LockedBinding, OutputConfig, OutputModeConfig,
    PointerConfig, ShortcutsInhibitorPolicy, TouchpadConfig, WallpaperConfig, XcursorTheme,
    XwaylandMode,
};
use poise_types::{
    ConfigProblem, ConfigReport, CornerShape, EdgeSettings, FontDescription, InForce, MotionKind,
    MotionTime, Setting, TitleBars, WindowDim,
};
use poise_wm::{
    BoundWorkspace, HideEdgeBorders, LayerEffects, LayoutMode, OwnGaps, SideGaps, SmartBorders,
    SmartGaps, Wallpaper, WindowAssignRule, WindowBlur, WindowRule, WindowShadow,
    WorkspaceAssignment,
};
use serde::{Deserialize, Deserializer, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("failed to read config file: {0}")]
    Io(#[from] std::io::Error),
    /// `line` is 0 when the parser does not say where.
    #[error("invalid TOML config: {message}")]
    Parse { line: usize, message: String },
    #[error("invalid configuration value: {0}")]
    Validation(String),
}

impl ConfigError {
    /// What is wrong, without the words that say it is the config.
    fn message(&self) -> String {
        match self {
            Self::Io(err) => format!("the file cannot be read: {err}"),
            Self::Parse { message, .. } | Self::Validation(message) => message.clone(),
        }
    }
}

/// A line of the config that is not applied as it is written. The rest of the file counts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigWarning {
    pub file: Option<PathBuf>,
    pub line: usize,
    pub directive: String,
    pub message: String,
    /// A mistake, in sway too: it shows on the screen, and a reload with one changes nothing.
    /// Otherwise the line is right for sway and has no effect here, which only the log,
    /// `--check-config` and the `poise_config` event tell.
    pub error: bool,
}

impl ConfigWarning {
    /// A file that cannot be read at all.
    #[must_use]
    pub fn of_error(path: Option<&Path>, error: &ConfigError) -> Self {
        Self {
            file: path.map(Path::to_path_buf),
            line: match error {
                ConfigError::Parse { line, .. } => *line,
                ConfigError::Io(_) | ConfigError::Validation(_) => 0,
            },
            directive: String::new(),
            message: error.message(),
            error: true,
        }
    }

    fn problem(&self) -> ConfigProblem {
        ConfigProblem {
            file: self.file.as_ref().map(|f| f.display().to_string()),
            line: self.line,
            directive: self.directive.clone(),
            message: self.message.clone(),
        }
    }
}

/// The report of a file whose lines have `problems`.
#[must_use]
pub fn config_report(
    path: Option<&Path>,
    in_force: InForce,
    problems: &[ConfigWarning],
) -> ConfigReport {
    let of = |error| {
        let those = problems.iter().filter(move |w| w.error == error);
        those.map(ConfigWarning::problem).collect()
    };
    ConfigReport {
        path: path.map(|p| p.display().to_string()),
        in_force,
        errors: of(true),
        warnings: of(false),
    }
}

impl std::fmt::Display for ConfigWarning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (&self.file, self.line) {
            (Some(file), 0) => write!(f, "{}", file.display())?,
            (Some(file), line) => write!(f, "{}:{line}", file.display())?,
            (None, line) => write!(f, "line {line}")?,
        }
        if !self.directive.is_empty() {
            write!(f, ": {}", self.directive)?;
        }
        write!(f, ": {}", self.message)
    }
}

/// Sway `focus_follows_mouse yes|no|always`.
///
/// Accepts legacy TOML booleans (`true` = `Yes`, `false` = `No`) as well as strings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FocusFollowsMouse {
    No,
    #[default]
    Yes,
    Always,
}

impl FocusFollowsMouse {
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "no" | "false" | "off" | "0" | "disable" => Some(Self::No),
            "yes" | "true" | "on" | "1" | "enable" => Some(Self::Yes),
            "always" => Some(Self::Always),
            _ => None,
        }
    }

    #[must_use]
    pub const fn is_enabled(self) -> bool {
        !matches!(self, Self::No)
    }
}

impl<'de> Deserialize<'de> for FocusFollowsMouse {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl serde::de::Visitor<'_> for Visitor {
            type Value = FocusFollowsMouse;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a boolean or one of \"no\", \"yes\", \"always\"")
            }

            fn visit_bool<E: serde::de::Error>(self, v: bool) -> Result<Self::Value, E> {
                Ok(if v {
                    FocusFollowsMouse::Yes
                } else {
                    FocusFollowsMouse::No
                })
            }

            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                FocusFollowsMouse::parse(v).ok_or_else(|| {
                    E::invalid_value(serde::de::Unexpected::Str(v), &"no, yes, or always")
                })
            }
        }
        deserializer.deserialize_any(Visitor)
    }
}

/// Sway `focus_on_window_activation smart|urgent|focus|none`.
///
/// Accepts legacy TOML booleans (`true` = `Smart`, `false` = `None`) as well as strings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FocusOnWindowActivation {
    #[default]
    Smart,
    Urgent,
    Focus,
    None,
}

impl FocusOnWindowActivation {
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "smart" => Some(Self::Smart),
            "urgent" => Some(Self::Urgent),
            "focus" => Some(Self::Focus),
            "none" | "no" | "false" | "off" => Some(Self::None),
            _ => None,
        }
    }
}

impl<'de> Deserialize<'de> for FocusOnWindowActivation {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl serde::de::Visitor<'_> for Visitor {
            type Value = FocusOnWindowActivation;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a boolean or one of \"smart\", \"urgent\", \"focus\", \"none\"")
            }

            fn visit_bool<E: serde::de::Error>(self, v: bool) -> Result<Self::Value, E> {
                Ok(if v {
                    FocusOnWindowActivation::Smart
                } else {
                    FocusOnWindowActivation::None
                })
            }

            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                FocusOnWindowActivation::parse(v).ok_or_else(|| {
                    E::invalid_value(
                        serde::de::Unexpected::Str(v),
                        &"smart, urgent, focus, or none",
                    )
                })
            }
        }
        deserializer.deserialize_any(Visitor)
    }
}

/// Sway `floating_modifier <mod|none> [normal|inverse]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FloatingModifierConfig {
    /// Required modifier mask (`None` disables modifier-drag on floating windows).
    pub modifier: Option<Modifiers>,
    /// When `true` (`inverse`), left button resizes and right button moves.
    pub inverse: bool,
}

impl Default for FloatingModifierConfig {
    fn default() -> Self {
        Self {
            modifier: Some(Modifiers::SUPER),
            inverse: false,
        }
    }
}

impl FloatingModifierConfig {
    /// Whether `held` satisfies the configured floating modifier (`false` if disabled).
    #[must_use]
    pub fn matches(self, held: Modifiers) -> bool {
        let Some(req) = self.modifier else {
            return false;
        };
        if req == Modifiers::NONE {
            return false;
        }
        (!req.super_key || held.super_key)
            && (!req.alt || held.alt)
            && (!req.ctrl || held.ctrl)
            && (!req.shift || held.shift)
            && (!req.mod5 || held.mod5)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LayoutConfig {
    pub inner_gap: f32,
    /// Negative to take back what the inner gap leaves at the edges.
    pub outer_gap: f32,
    /// Sides with an outer gap of their own: `gaps top <n>` and the like.
    #[serde(skip_serializing_if = "SideGaps::is_empty")]
    pub side_gaps: SideGaps,
    pub default_layout: LayoutMode,
    /// Sway `smart_gaps on|off|inverse_outer`.
    pub smart_gaps: SmartGaps,
    /// Sway `workspace_auto_back_and_forth yes|no`.
    pub workspace_auto_back_and_forth: bool,
    /// Sway `floating_minimum_size <w> x <h>` (`-1` = default `75x50`, `0` = unbounded).
    pub floating_minimum_size: (i32, i32),
    /// Sway `floating_maximum_size <w> x <h>` (`-1` = output bounds, `0` = unbounded).
    pub floating_maximum_size: (i32, i32),
    /// `floating_snap on|off` (Poise): a floating window dragged to an output edge or corner
    /// snaps to half or a quarter of it on release. On by default; i3 and sway have no snapping.
    pub floating_snap: bool,
    /// `settle_hold_ms` (Poise): how long a discrete layout change (a key binding, a command, a
    /// window that opens or closes) waits at most for its windows to draw at their new size
    /// before it shows anyway, with a slow window's old frame clipped and never stretched
    /// (`docs/ENGINE_AND_SHELL.md`, "The settle rule"). `0` shows every change at once.
    pub settle_hold_ms: u64,
}

impl Default for LayoutConfig {
    fn default() -> Self {
        Self {
            inner_gap: 4.0,
            outer_gap: 0.0,
            side_gaps: SideGaps::default(),
            default_layout: LayoutMode::SplitH,
            smart_gaps: SmartGaps::Off,
            workspace_auto_back_and_forth: false,
            floating_minimum_size: (75, 50),
            floating_maximum_size: (-1, -1),
            floating_snap: true,
            settle_hold_ms: 50,
        }
    }
}

pub use poise_types::LookKind;

/// Which settings a config file sets itself. A look with defaults of its own
/// ([`AppearanceConfig::for_look`]) leaves these alone.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // One for each setting, read by name.
pub struct Explicit {
    pub border_width: bool,
    pub corner_radius: bool,
    pub corner_exponent: bool,
    pub animation_duration_ms: bool,
    pub open_scale: bool,
    /// `titlebar_padding`: the height of the titles and the room beside them.
    pub title_padding: bool,
    pub title_align: bool,
    /// `shadows` or `shadow.enabled`.
    pub shadows: bool,
    /// The size, the place or the colour of shadows.
    pub shadow_shape: bool,
}

impl Explicit {
    /// What the `[appearance]` table of a TOML config sets.
    fn of_toml(appearance: &toml::Table) -> Self {
        let table = |key: &str| appearance.get(key).and_then(toml::Value::as_table);
        let has = |key: &str| appearance.contains_key(key);
        let titles = |key: &str| table("titles").is_some_and(|t| t.contains_key(key));
        let shadow = table("shadow");
        Self {
            border_width: has("border_width"),
            corner_radius: has("corner_radius"),
            corner_exponent: has("corner_exponent"),
            animation_duration_ms: has("animation_duration_ms"),
            open_scale: has("open_scale"),
            title_padding: titles("padding_v") || titles("padding_h"),
            title_align: titles("align"),
            shadows: shadow.is_some_and(|t| t.contains_key("enabled")),
            shadow_shape: shadow.is_some_and(|t| t.keys().any(|k| k != "enabled")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppearanceConfig {
    /// Which look draws the desktop. Chosen at start; `--look` overrides it.
    pub look: LookKind,
    pub border_width: f32,
    /// Optional border width for floating containers (`default_floating_border`);
    /// `None` inherits `border_width`.
    pub floating_border_width: Option<f32>,
    /// Sway `smart_borders on|no_gaps|off`.
    pub smart_borders: SmartBorders,
    /// Sway `hide_edge_borders none|smart|smart_no_gaps`.
    pub hide_edge_borders: HideEdgeBorders,
    pub corner_radius: f32,
    /// SwayFX `smart_corner_radius`: a window that fills the screen has square corners.
    pub smart_corner_radius: bool,
    /// Corner shape: `2.0` is a circular arc, `3.2` the Poise squircle.
    pub corner_exponent: f32,
    /// Hide the tab/stack title bar when a tabbed or stacked container has only a single window
    /// (SwayFX `hide_lone_tab`).
    pub hide_lone_tab: bool,
    pub spring_stiffness: f32,
    pub animate_layout: bool,
    /// Base animation duration in milliseconds for window open/close and crossfade transitions
    /// (matches SwayFX `animation_duration_ms`, default `250.0`).
    pub animation_duration_ms: f32,
    /// Starting/ending scale factor for tiled and floating window open/close animations
    /// (tabbed/stacked windows always fade without scaling; default `0.92`).
    pub open_scale: f32,
    pub focused_border: Oklch,
    pub blur: WindowBlur,
    pub shadow: WindowShadow,
    /// `default_dim_inactive` and its colours.
    pub dim: WindowDim,
    /// `poise_edge { ... }`: what only the edge look has.
    pub edge: EdgeSettings,
    /// Title and tab text font (sway `font pango:<families> [style] <size>`); `None` is the
    /// system's sans-serif. In TOML: `font = "Sans Medium 10"`.
    #[serde(
        serialize_with = "serialize_font_description",
        deserialize_with = "deserialize_font_description",
        skip_serializing_if = "Option::is_none"
    )]
    pub font: Option<FontDescription>,
    /// The `client.*` colours, `titlebar_padding` and `title_align` of a sway config, with sway's
    /// defaults for what it leaves out. `None` keeps the look's own colours.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub titles: Option<TitleBars>,
    /// What the config file sets itself.
    #[serde(skip)]
    pub explicit: Explicit,
}

impl Default for AppearanceConfig {
    fn default() -> Self {
        Self {
            look: LookKind::Edge,
            border_width: 2.0,
            floating_border_width: None,
            smart_borders: SmartBorders::Off,
            hide_edge_borders: HideEdgeBorders::None,
            corner_radius: 12.0,
            smart_corner_radius: false,
            corner_exponent: 3.2,
            hide_lone_tab: false,
            spring_stiffness: 420.0,
            animate_layout: true,
            animation_duration_ms: 250.0,
            open_scale: 0.92,
            focused_border: Oklch::new(0.74, 0.14, 235.0, 1.0),
            blur: WindowBlur::default(),
            shadow: WindowShadow::default(),
            dim: WindowDim::default(),
            edge: EdgeSettings::default(),
            font: None,
            titles: None,
            explicit: Explicit::default(),
        }
    }
}

#[allow(clippy::ref_option)] // serde's `serialize_with` hands over `&Option<T>`.
fn serialize_font_description<S>(font: &Option<FontDescription>, s: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    match font {
        Some(f) => s.serialize_str(&f.to_pango_string()),
        None => s.serialize_none(),
    }
}

fn deserialize_font_description<'de, D>(d: D) -> Result<Option<FontDescription>, D::Error>
where
    D: Deserializer<'de>,
{
    let s: Option<String> = Option::deserialize(d)?;
    Ok(s.as_deref().and_then(FontDescription::parse))
}

impl AppearanceConfig {
    /// These settings with the defaults of `look` for what the config does not set. `look` is
    /// the one that draws: `--look` and the command `poise_look` win over the file.
    #[must_use]
    pub fn for_look(&self, look: LookKind) -> Self {
        let mut out = self.clone();
        if look != LookKind::Edge {
            return out;
        }
        // What differs from the default was set too, by code instead of a config file.
        let (set, plain) = (self.explicit, Self::default());
        let or = |set: bool, field: &mut f32, plain: f32, value: f32| {
            if !set && *field == plain {
                *field = value;
            }
        };
        or(
            set.border_width,
            &mut out.border_width,
            plain.border_width,
            2.0,
        );
        or(
            set.corner_radius,
            &mut out.corner_radius,
            plain.corner_radius,
            16.0,
        );
        or(
            set.corner_exponent,
            &mut out.corner_exponent,
            plain.corner_exponent,
            2.0,
        );
        or(
            set.animation_duration_ms,
            &mut out.animation_duration_ms,
            plain.animation_duration_ms,
            300.0,
        );
        or(set.open_scale, &mut out.open_scale, plain.open_scale, 0.96);
        if !set.shadows && out.shadow.enabled == plain.shadow.enabled {
            out.shadow.enabled = true;
        }
        if let Some(shape) = self.edge.corner_shape {
            out.corner_exponent = shape.0;
        }
        if let Some(scale) = self.edge.open_scale {
            out.open_scale = scale;
        }
        out
    }

    #[must_use]
    pub fn spring_config(&self) -> SpringConfig {
        SpringConfig::critically_damped(f64::from(self.spring_stiffness))
    }

    /// Whether anything moves at all. `animation_duration_ms 0` beats every other time.
    #[must_use]
    pub fn animates(&self) -> bool {
        self.animate_layout && self.animation_duration_ms > 0.0
    }

    /// How long each kind of motion takes: `animation` in `poise_edge`, else what
    /// `animation_duration_ms` and `spring_stiffness` give.
    #[must_use]
    pub fn motion(&self) -> Motion {
        let set = self.edge.animation;
        let or = |time: Option<MotionTime>, other: f32| time.map_or(other, |t| t.0);
        Motion {
            open_ms: or(set.open, self.animation_duration_ms),
            close_ms: or(set.close, self.animation_duration_ms * 2.0 / 3.0),
            ring_ms: or(set.ring, 150.0),
            spring: match set.moving {
                None => Some(self.spring_config()),
                Some(MotionTime(ms)) => {
                    (ms > 0.0).then(|| SpringConfig::critically_damped_in(f64::from(ms)))
                }
            },
        }
    }

    /// The title bars, with the look's own colours when the config has none.
    fn titles_mut(&mut self) -> &mut TitleBars {
        let ring = self.focused_border;
        self.titles.get_or_insert_with(|| {
            let mut titles = TitleBars::default();
            let ring = ring.to_linear_rgba().to_srgba();
            titles.focused.child_border = ring;
            titles.focused.indicator = ring;
            titles
        })
    }

    /// Take over one setting, of a config line or a command.
    pub fn set(&mut self, setting: &Setting) {
        match setting {
            Setting::BorderWidth(w) => {
                self.border_width = *w;
                self.explicit.border_width = true;
            }
            Setting::FloatingBorderWidth(w) => self.floating_border_width = Some(*w),
            Setting::CornerRadius(r) => {
                self.corner_radius = *r;
                self.explicit.corner_radius = true;
            }
            Setting::SmartCornerRadius(on) => self.smart_corner_radius = *on,
            Setting::Blur(on) => self.blur.enabled = *on,
            Setting::BlurXray(on) => self.blur.xray = *on,
            Setting::BlurPasses(n) => self.blur.passes = *n,
            Setting::BlurRadius(v) => self.blur.radius = *v,
            Setting::BlurNoise(v) => self.blur.noise = *v,
            Setting::BlurBrightness(v) => self.blur.brightness = *v,
            Setting::BlurContrast(v) => self.blur.contrast = *v,
            Setting::BlurSaturation(v) => self.blur.saturation = *v,
            Setting::Shadows(on) => {
                self.shadow.enabled = *on;
                self.explicit.shadows = true;
            }
            Setting::ShadowBlurRadius(v) => {
                self.shadow.blur_radius = *v;
                self.explicit.shadow_shape = true;
            }
            Setting::ShadowOffset(offset) => {
                self.shadow.offset = *offset;
                self.explicit.shadow_shape = true;
            }
            Setting::ShadowColor(color) => {
                self.shadow.color = *color;
                self.explicit.shadow_shape = true;
            }
            Setting::ShadowInactiveColor(color) => {
                self.shadow.inactive_color = Some(*color);
                self.explicit.shadow_shape = true;
            }
            Setting::DimInactive(amount) => self.dim.amount = *amount,
            Setting::DimColor(color) => self.dim.unfocused = *color,
            Setting::DimUrgentColor(color) => self.dim.urgent = *color,
            Setting::Font(font) => self.font = Some(font.clone()),
            Setting::TitleAlign(align) => {
                self.titles_mut().align = *align;
                self.explicit.title_align = true;
            }
            Setting::TitlePadding([h, v]) => {
                let titles = self.titles_mut();
                (titles.padding_h, titles.padding_v) = (*h, *v);
                self.explicit.title_padding = true;
            }
            Setting::AnimationDuration(ms) => {
                self.animation_duration_ms = *ms;
                self.explicit.animation_duration_ms = true;
            }
            Setting::LoneRing(on) => self.edge.lone_ring = *on,
            Setting::NextWindow(next) => self.edge.next_window = *next,
            Setting::Lines(on) => self.edge.lines = *on,
            Setting::Tone(tone) => self.edge.tone = *tone,
            Setting::CornerShape(shape) => self.edge.corner_shape = Some(*shape),
            Setting::ShadowsUnder(under) => self.edge.shadows_under = *under,
            Setting::Tabs(tabs) => self.edge.tabs = *tabs,
            Setting::OpenScale(scale) => self.edge.open_scale = Some(*scale),
            Setting::Animation(kind, time) => {
                let set = &mut self.edge.animation;
                *match kind {
                    MotionKind::Open => &mut set.open,
                    MotionKind::Close => &mut set.close,
                    MotionKind::Move => &mut set.moving,
                    MotionKind::Ring => &mut set.ring,
                } = Some(*time);
            }
        }
    }

    /// What each setting is with `look`, by its name, for the text of a warning.
    #[must_use]
    pub fn settings_now(&self, look: LookKind) -> BTreeMap<String, String> {
        let a = self.for_look(look);
        let titles = a.titles.unwrap_or_default();
        let motion = a.motion();
        let time = |kind, ms| Setting::Animation(kind, MotionTime(ms));
        let mut now: BTreeMap<String, String> = [
            Setting::BorderWidth(a.border_width),
            Setting::FloatingBorderWidth(a.floating_border_width.unwrap_or(a.border_width)),
            Setting::CornerRadius(a.corner_radius),
            Setting::SmartCornerRadius(a.smart_corner_radius),
            Setting::Blur(a.blur.enabled),
            Setting::BlurXray(a.blur.xray),
            Setting::BlurPasses(a.blur.passes),
            Setting::BlurRadius(a.blur.radius),
            Setting::BlurNoise(a.blur.noise),
            Setting::BlurBrightness(a.blur.brightness),
            Setting::BlurContrast(a.blur.contrast),
            Setting::BlurSaturation(a.blur.saturation),
            Setting::Shadows(a.shadow.enabled),
            Setting::ShadowBlurRadius(a.shadow.blur_radius),
            Setting::ShadowOffset(a.shadow.offset),
            Setting::ShadowColor(a.shadow.color),
            Setting::ShadowInactiveColor(a.shadow.color_for(false)),
            Setting::DimInactive(a.dim.amount),
            Setting::DimColor(a.dim.unfocused),
            Setting::DimUrgentColor(a.dim.urgent),
            Setting::TitleAlign(titles.align),
            Setting::TitlePadding([titles.padding_h, titles.padding_v]),
            Setting::AnimationDuration(a.animation_duration_ms),
            Setting::LoneRing(a.edge.lone_ring),
            Setting::NextWindow(a.edge.next_window),
            Setting::Lines(a.edge.lines),
            Setting::Tone(a.edge.tone),
            Setting::CornerShape(CornerShape(a.corner_exponent)),
            Setting::ShadowsUnder(a.edge.shadows_under),
            Setting::Tabs(a.edge.tabs),
            Setting::OpenScale(a.open_scale),
            time(MotionKind::Open, motion.open_ms),
            time(MotionKind::Close, motion.close_ms),
            time(MotionKind::Ring, motion.ring_ms),
        ]
        .iter()
        .map(|setting| (setting.name().to_string(), setting.value()))
        .collect();
        let font = a.font.map(|f| f.to_pango_string());
        now.insert(
            "font".to_string(),
            font.unwrap_or_else(|| "the system's font".to_string()),
        );
        let moving = a.edge.animation.moving;
        now.insert(
            "poise_edge animation move".to_string(),
            moving.map_or("the usual spring".to_string(), |t| t.to_string()),
        );
        now
    }
}

/// How long the edge look takes for each kind of motion; 0 is at once.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Motion {
    pub open_ms: f32,
    pub close_ms: f32,
    /// A ring or a line that changes.
    pub ring_ms: f32,
    /// Moves and resizes; `None` is at once.
    pub spring: Option<SpringConfig>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PoiseConfig {
    pub terminal: String,
    pub focus_follows_mouse: FocusFollowsMouse,
    /// What `focus <direction>` does at the edge (sway `focus_wrapping`).
    pub focus_wrapping: poise_wm::FocusWrapping,
    pub focus_on_window_activation: FocusOnWindowActivation,
    /// Sway `floating_modifier <mod|none> [normal|inverse]`.
    pub floating_modifier: FloatingModifierConfig,
    pub layout: LayoutConfig,
    pub appearance: AppearanceConfig,
    pub input: InputConfig,
    pub wallpaper: WallpaperConfig,
    pub outputs: Vec<OutputConfig>,
    pub window_rules: Vec<WindowRule>,
    /// Sway `assign [criteria] [→] [number] <workspace>` rules, in config order.
    pub window_assigns: Vec<WindowAssignRule>,
    /// Sway `workspace <name> output <outputs...>`, in config order.
    pub workspace_outputs: Vec<WorkspaceAssignment>,
    /// Sway `workspace <name> gaps <kind> <n>`, by name.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub workspace_gaps: BTreeMap<String, OwnGaps>,
    pub layer_effects: BTreeMap<String, LayerEffects>,
    /// `poise_private_layer <namespace> on|off`: layer surfaces that are never, or always, in a
    /// shared picture of the screen.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub private_layers: BTreeMap<String, bool>,
    pub custom_keybindings: Vec<Keybinding>,
    pub switch_bindings: Vec<SwitchBinding>,
    /// Sway `bindgesture` touchpad gesture bindings.
    pub gesture_bindings: Vec<GestureBinding>,
    /// `poise_overview_gesture <fingers>|off` (Poise): a vertical swipe with this many fingers
    /// opens the overview and follows the fingers, unless a `bindgesture` takes it first. `0`:
    /// off. Four by default, so three-finger swipes stay the clients' and the bindings'.
    pub overview_swipe_fingers: u32,
    /// `poise_strip_gesture <fingers>|off` (Poise): on a workspace whose engine scrolls a strip,
    /// a horizontal swipe with this many fingers scrolls it and follows the fingers. `0`: off.
    pub strip_swipe_fingers: u32,
    pub startup_exec: Vec<String>,
    pub startup_exec_always: Vec<String>,
    /// Sway `xwayland enable|disable|force`.
    pub xwayland: XwaylandMode,
    /// GPU renderer selection (`auto`, `gles`, `vulkan`).
    pub renderer: RendererBackendConfig,
    /// `poise_ai_socket on|off` (Poise): listen for AI agents on `POISE_AI_SOCK`. Off by default:
    /// any program of the user has full control through it.
    pub ai_socket: bool,
    /// `poise_config_error on|off` (Poise): show the errors of the config on the screen. Off is
    /// for a panel that shows them itself, from the `poise_config` event.
    pub config_error: bool,
    /// The file could not be read, so these are the built-in settings.
    #[serde(skip)]
    pub unreadable: bool,
    /// There is no config, and this is the text that the settings are read from instead
    /// ([`first_run`]).
    #[serde(skip)]
    pub first_run: Option<String>,
    /// The lines that are not applied as they are written.
    #[serde(skip)]
    pub parse_warnings: Vec<ConfigWarning>,
}

/// GPU renderer backend selection (`renderer = "auto" | "gles" | "vulkan"`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RendererBackendConfig {
    #[default]
    Auto,
    Gles,
    Vulkan,
}

impl RendererBackendConfig {
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "gles" | "gles3" | "gl" => Some(Self::Gles),
            "vulkan" | "vk" => Some(Self::Vulkan),
            _ => None,
        }
    }
}

impl Default for PoiseConfig {
    fn default() -> Self {
        Self {
            terminal: "alacritty".to_string(),
            focus_follows_mouse: FocusFollowsMouse::Yes,
            focus_wrapping: poise_wm::FocusWrapping::default(),
            focus_on_window_activation: FocusOnWindowActivation::Smart,
            floating_modifier: FloatingModifierConfig::default(),
            layout: LayoutConfig::default(),
            appearance: AppearanceConfig::default(),
            input: InputConfig::default(),
            wallpaper: WallpaperConfig::default(),
            outputs: Vec::new(),
            window_rules: Vec::new(),
            window_assigns: Vec::new(),
            workspace_outputs: Vec::new(),
            workspace_gaps: BTreeMap::new(),
            layer_effects: BTreeMap::new(),
            private_layers: BTreeMap::new(),
            custom_keybindings: Vec::new(),
            switch_bindings: Vec::new(),
            gesture_bindings: Vec::new(),
            overview_swipe_fingers: 4,
            strip_swipe_fingers: 3,
            startup_exec: Vec::new(),
            startup_exec_always: Vec::new(),
            xwayland: XwaylandMode::default(),
            renderer: RendererBackendConfig::default(),
            ai_socket: false,
            config_error: true,
            unreadable: false,
            first_run: None,
            parse_warnings: Vec::new(),
        }
    }
}

/// Summary of what changed during a live config reload.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ConfigDiff {
    pub layout_changed: bool,
    pub appearance_changed: bool,
    pub keymap_changed: bool,
    pub input_changed: bool,
    pub wallpaper_changed: bool,
    pub outputs_changed: bool,
    pub layer_effects_changed: bool,
    pub private_layers_changed: bool,
    pub window_rules_changed: bool,
    pub workspace_outputs_changed: bool,
    pub behavior_changed: bool,
}

impl ConfigDiff {
    #[must_use]
    pub fn any(self) -> bool {
        self.layout_changed
            || self.appearance_changed
            || self.keymap_changed
            || self.input_changed
            || self.wallpaper_changed
            || self.outputs_changed
            || self.layer_effects_changed
            || self.private_layers_changed
            || self.window_rules_changed
            || self.workspace_outputs_changed
            || self.behavior_changed
    }
}

impl PoiseConfig {
    pub fn from_toml(src: &str) -> Result<Self, ConfigError> {
        let parse_error = |err: &toml::de::Error| ConfigError::Parse {
            line: err.span().map_or(0, |span| {
                1 + src[..span.start.min(src.len())].matches('\n').count()
            }),
            message: err.message().to_string(),
        };
        let mut file: toml::Table = toml::from_str(src).map_err(|err| parse_error(&err))?;
        let mut warnings = toml_check::take_bad_values(src, &mut file);
        let mut unknown = Vec::new();
        let read = serde_ignored::deserialize(toml::Value::Table(file.clone()), |path| {
            unknown.push(path.to_string());
        });
        let mut cfg: Self = read.map_err(|err: toml::de::Error| {
            // Read from the text the same error names its line.
            let whole = toml::from_str::<Self>(src).err();
            parse_error(whole.as_ref().unwrap_or(&err))
        })?;
        warnings.extend(unknown.iter().map(|key| toml_check::unknown_key(src, key)));
        warnings.sort_by_key(|w| w.line);
        cfg.parse_warnings = warnings;
        cfg.input.settle();
        if let Some(appearance) = file.get("appearance").and_then(toml::Value::as_table) {
            cfg.appearance.explicit = Explicit::of_toml(appearance);
        }
        cfg.validate()?;
        Ok(cfg)
    }

    #[must_use]
    pub fn from_sway_config(src: &str) -> Self {
        sway::parse_sway_config(src)
    }

    pub fn load_file(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let path = path.as_ref();
        let is_toml = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("toml"));
        if is_toml {
            let text = std::fs::read_to_string(path)?;
            let mut config = Self::from_toml(&text)?;
            for warning in &mut config.parse_warnings {
                warning.file = Some(path.to_path_buf());
            }
            Ok(config)
        } else {
            let parsed = sway::parse_sway_config_file(path)?;
            parsed.config.validate()?;
            Ok(parsed.config)
        }
    }

    /// Auto-discover config: explicit path -> `~/.config/poise/config.toml` ->
    /// `~/.config/poise/config` (in sway's syntax) -> `~/.config/sway/config` -> the settings of
    /// [`Self::first_run`].
    pub fn load_auto(explicit: Option<&Path>) -> Result<(Self, Option<PathBuf>), ConfigError> {
        match Self::find_auto(explicit) {
            Some(path) => Ok((Self::load_file(&path)?, Some(path))),
            None => {
                let config = Self::first_run();
                config.validate()?;
                Ok((config, None))
            }
        }
    }

    /// The built-in settings, for a file at `path` that cannot be read because of `error`.
    #[must_use]
    pub fn unreadable(path: Option<&Path>, error: &ConfigError) -> Self {
        Self {
            unreadable: true,
            parse_warnings: vec![ConfigWarning::of_error(path, error)],
            ..Self::default()
        }
    }

    /// What became of the file at `path`, read at the start.
    #[must_use]
    pub fn report(&self, path: Option<&Path>) -> ConfigReport {
        let in_force = match (self.unreadable, self.parse_warnings.iter().any(|w| w.error)) {
            (true, _) => InForce::Defaults,
            (false, true) => InForce::Rest,
            (false, false) => InForce::All,
        };
        config_report(path, in_force, &self.parse_warnings)
    }

    /// The file at `path` for a reload, which takes all of it or nothing, as sway does: with an
    /// error in it, all that is to say about its lines.
    pub fn load_without_errors(path: impl AsRef<Path>) -> Result<Self, Vec<ConfigWarning>> {
        let path = path.as_ref();
        match Self::load_file(path) {
            Ok(mut config) if config.parse_warnings.iter().any(|w| w.error) => {
                // What the line would leave in force does not count: the file is not taken.
                for problem in &mut config.parse_warnings {
                    if let Some(at) = problem.message.rfind(", keeping ") {
                        problem.message.truncate(at);
                    }
                }
                Err(config.parse_warnings)
            }
            Ok(config) => Ok(config),
            Err(err) => Err(vec![ConfigWarning::of_error(Some(path), &err)]),
        }
    }

    /// The file that [`Self::load_auto`] reads.
    #[must_use]
    pub fn find_auto(explicit: Option<&Path>) -> Option<PathBuf> {
        if let Some(p) = explicit {
            return Some(p.to_path_buf());
        }
        let cfg_home = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")));

        if let Some(base) = cfg_home {
            let poise_toml = base.join("poise").join("config.toml");
            if poise_toml.exists() {
                return Some(poise_toml);
            }
            // Sway's syntax, for Poise alone: sway keeps its own file.
            let own = base.join("poise").join("config");
            if own.is_file() {
                return Some(own);
            }
            let sway_cfg = base.join("sway").join("config");
            if sway_cfg.exists() {
                return Some(sway_cfg);
            }
        }
        None
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        if KeyCombo::parse(&self.input.shortcuts_inhibit_escape).is_none() {
            return Err(ConfigError::Validation(format!(
                "input.shortcuts_inhibit_escape '{}' is not a key combo",
                self.input.shortcuts_inhibit_escape
            )));
        }
        if self.layout.inner_gap < 0.0 {
            return Err(ConfigError::Validation(
                "the inner gap must be >= 0".to_string(),
            ));
        }
        if self.appearance.border_width < 0.0 || self.appearance.corner_radius < 0.0 {
            return Err(ConfigError::Validation(
                "border_width and corner_radius must be >= 0".to_string(),
            ));
        }
        if !(2.0..=10.0).contains(&self.appearance.corner_exponent) {
            return Err(ConfigError::Validation(
                "corner_exponent must be between 2 and 10".to_string(),
            ));
        }
        if self.appearance.blur.passes > 10 || !(0.0..=10.0).contains(&self.appearance.blur.radius)
        {
            return Err(ConfigError::Validation(
                "blur passes and radius must be between 0 and 10".to_string(),
            ));
        }
        if !(0.0..=99.0).contains(&self.appearance.shadow.blur_radius) {
            return Err(ConfigError::Validation(
                "shadow blur_radius must be between 0 and 99".to_string(),
            ));
        }
        if self.appearance.spring_stiffness < 10.0 {
            return Err(ConfigError::Validation(
                "spring_stiffness must be >= 10".to_string(),
            ));
        }
        if !self.appearance.animation_duration_ms.is_finite()
            || self.appearance.animation_duration_ms < 0.0
        {
            return Err(ConfigError::Validation(
                "animation_duration_ms must be >= 0".to_string(),
            ));
        }
        if !self.appearance.open_scale.is_finite()
            || !(0.5..=1.0).contains(&self.appearance.open_scale)
        {
            return Err(ConfigError::Validation(
                "open_scale must be between 0.5 and 1.0".to_string(),
            ));
        }
        for out in &self.outputs {
            if out.name.trim().is_empty() {
                return Err(ConfigError::Validation(
                    "output name must not be empty".to_string(),
                ));
            }
            if let Some(scale) = out.scale
                && (!scale.is_finite() || !(0.25..=8.0).contains(&scale))
            {
                return Err(ConfigError::Validation(format!(
                    "output '{}' scale {scale} must be within [0.25, 8.0]",
                    out.name
                )));
            }
            if let Some(mode) = out.mode
                && (mode.width == 0 || mode.height == 0)
            {
                return Err(ConfigError::Validation(format!(
                    "output '{}' mode width/height must be > 0",
                    out.name
                )));
            }
        }
        Ok(())
    }

    /// Effective config for an output: `output *` first, then entries matching the connector
    /// name or the Sway identifier (`"Make Model Serial"`), later entries winning.
    #[must_use]
    pub fn output_config(&self, name: &str) -> Option<OutputConfig> {
        self.output_config_for(name, "")
    }

    #[must_use]
    pub fn output_config_for(&self, name: &str, identifier: &str) -> Option<OutputConfig> {
        poise_shell::config::merged_output_config(&self.outputs, name, identifier)
    }

    /// The engine's settings in this config (contract 1). The locked bindings are the
    /// shell's to fill in, from the keymap it resolved against the keyboard layout.
    #[must_use]
    pub fn engine_config(&self) -> EngineConfig {
        EngineConfig {
            outputs: self.outputs.clone(),
            wallpaper: self.wallpaper.clone(),
            input: self.input.clone(),
            xwayland: self.xwayland,
            locked_bindings: Vec::new(),
            child_env: Vec::new(),
            snapshot_format: 0,
            settle_hold_ms: Some(self.layout.settle_hold_ms),
            crossfade_ms: self.appearance.animates().then(|| {
                let moving = self.appearance.edge.animation.moving;
                moving.map_or(self.appearance.animation_duration_ms, |t| t.0)
            }),
        }
    }

    /// Entry for `name` in `outputs`, created on first use (used by the Sway parser).
    pub fn output_entry_mut(&mut self, name: &str) -> &mut OutputConfig {
        if let Some(idx) = self.outputs.iter().position(|o| o.name == name) {
            return &mut self.outputs[idx];
        }
        self.outputs.push(OutputConfig::named(name));
        self.outputs.last_mut().expect("just pushed")
    }

    /// Effective wallpaper for an output: specific `output <name> bg ...`, then `output * bg ...`,
    /// then the global `[wallpaper]` fallback.
    #[must_use]
    pub fn wallpaper_for_output(&self, name: &str, identifier: &str) -> Option<Wallpaper> {
        self.output_config_for(name, identifier)
            .and_then(|o| o.wallpaper)
            .and_then(|w| w.wallpaper())
            .or_else(|| self.wallpaper.wallpaper())
    }

    #[must_use]
    pub fn diff(&self, next: &Self) -> ConfigDiff {
        ConfigDiff {
            layout_changed: self.layout != next.layout
                || self.workspace_gaps != next.workspace_gaps,
            appearance_changed: self.appearance != next.appearance,
            keymap_changed: self.terminal != next.terminal
                || self.custom_keybindings != next.custom_keybindings
                || self.switch_bindings != next.switch_bindings
                || self.gesture_bindings != next.gesture_bindings
                || self.overview_swipe_fingers != next.overview_swipe_fingers
                || self.strip_swipe_fingers != next.strip_swipe_fingers,
            input_changed: self.input != next.input,
            wallpaper_changed: self.wallpaper != next.wallpaper,
            outputs_changed: self.outputs != next.outputs,
            layer_effects_changed: self.layer_effects != next.layer_effects,
            private_layers_changed: self.private_layers != next.private_layers,
            window_rules_changed: self.window_rules != next.window_rules
                || self.window_assigns != next.window_assigns,
            workspace_outputs_changed: self.workspace_outputs != next.workspace_outputs,
            behavior_changed: self.focus_follows_mouse != next.focus_follows_mouse
                || self.focus_wrapping != next.focus_wrapping
                || self.focus_on_window_activation != next.focus_on_window_activation
                || self.floating_modifier != next.floating_modifier,
        }
    }

    /// The never-inhibited compositor escape combo (falls back to `Mod4+Escape`).
    #[must_use]
    pub fn shortcuts_inhibit_escape(&self) -> KeyCombo {
        KeyCombo::parse(&self.input.shortcuts_inhibit_escape)
            .unwrap_or_else(KeyCombo::default_inhibit_escape)
    }

    /// Workspaces that default-mode key bindings switch to, in config order.
    #[must_use]
    pub fn bound_workspaces(&self) -> Vec<BoundWorkspace> {
        self.custom_keybindings
            .iter()
            .filter(|b| b.mode == "default")
            .filter_map(|b| BoundWorkspace::from_command(&b.raw_command))
            .collect()
    }

    #[must_use]
    pub fn build_keymap(&self) -> Keymap {
        if self.custom_keybindings.is_empty() {
            let mut km = default_keymap(self.terminal.clone());
            km.switch_bindings = self.switch_bindings.clone();
            return km;
        }
        let mut bindings = self.custom_keybindings.clone();
        // Always retain VT switching (Ctrl+Alt+F1..F12) & emergency quit fallback.
        for vt in 1..=12 {
            bindings.push(Keybinding {
                mode: "default".to_string(),
                modifiers: Modifiers::CTRL_ALT,
                key: format!("f{vt}"),
                on_release: false,
                on_tap: false,
                no_repeat: true,
                locked: true,
                inhibited: true,
                to_code: false,
                raw_command: format!("vt {vt}"),
                action: InputAction::SwitchVt(vt),
            });
        }
        Keymap {
            bindings,
            switch_bindings: self.switch_bindings.clone(),
        }
    }

    #[must_use]
    pub fn to_toml_string(&self) -> String {
        toml::to_string_pretty(self).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use poise_types::{AdaptiveSync, OutputDirective};

    use super::*;

    #[test]
    fn the_edge_look_has_defaults_that_the_config_wins_over() {
        let plain = PoiseConfig::from_toml("").expect("valid toml").appearance;
        assert_eq!(plain.for_look(LookKind::Retro), plain);
        let edge = plain.for_look(LookKind::Edge);
        assert_eq!(
            (edge.border_width, edge.corner_radius, edge.corner_exponent),
            (2.0, 16.0, 2.0)
        );
        assert_eq!((edge.animation_duration_ms, edge.open_scale), (300.0, 0.96));
        assert!(edge.shadow.enabled);

        let own = PoiseConfig::from_toml(
            r#"
            [appearance]
            look = "edge"
            border_width = 1.0
            corner_radius = 14.0
            [appearance.shadow]
            enabled = false
            "#,
        )
        .expect("valid toml")
        .appearance;
        assert_eq!(own.look, LookKind::Edge);
        let edge = own.for_look(own.look);
        assert_eq!((edge.border_width, edge.corner_radius), (1.0, 14.0));
        assert_eq!(edge.open_scale, 0.96);
        assert!(!edge.shadow.enabled);

        // Set by code, as tests do.
        let edge = AppearanceConfig {
            border_width: 0.0,
            ..AppearanceConfig::default()
        }
        .for_look(LookKind::Edge);
        assert_eq!((edge.border_width, edge.corner_radius), (0.0, 16.0));
    }

    #[test]
    fn parses_validates_and_diffs_config() {
        let base = PoiseConfig::default();
        let next = PoiseConfig::from_toml(
            r#"
            terminal = "foot"
            [layout]
            inner_gap = 12.0
            outer_gap = 8.0
            default_layout = "splitv"
            [appearance]
            border_width = 3.0
            corner_radius = 10.0
            spring_stiffness = 380.0
            "#,
        )
        .expect("valid toml");

        let diff = base.diff(&next);
        assert!(diff.layout_changed);
        assert!(diff.appearance_changed);
        assert!(diff.keymap_changed);

        let with_outputs = PoiseConfig::from_toml(
            r#"
            [[outputs]]
            name = "eDP-1"
            scale = 1.5
            direct_scanout = true
            hardware_cursor = true
            [outputs.mode]
            width = 2880
            height = 1800
            refresh_mhz = 120000
            "#,
        )
        .expect("valid output config");
        assert!(base.diff(&with_outputs).outputs_changed);
        let edp = with_outputs.output_config("eDP-1").expect("eDP-1");
        assert!((edp.scale.unwrap() - 1.5).abs() < 1e-6);
        assert_eq!(edp.mode.unwrap().refresh_mhz, Some(120_000));
        assert!(PoiseConfig::from_toml("[[outputs]]\nname = \"eDP-1\"\nscale = 0.1").is_err());
    }

    #[test]
    fn runtime_hdr_settings_win_over_the_config_and_unset_ones_do_not() {
        let mut config = OutputConfig::named("eDP-1");
        assert_eq!((config.hdr, config.sdr_brightness), (None, None));
        config.apply_directive(&OutputDirective::Hdr(false), true);
        config.apply_directive(&OutputDirective::SdrBrightness(Some(250.0)), true);
        let mut runtime = OutputConfig::named("eDP-1");
        let merged = runtime.merged_over(&config);
        assert_eq!(
            (merged.hdr, merged.sdr_brightness),
            (Some(false), Some(250.0))
        );
        runtime.apply_directive(&OutputDirective::Hdr(true), true);
        runtime.apply_directive(&OutputDirective::SdrBrightness(Some(100.0)), true);
        let merged = runtime.merged_over(&config);
        assert_eq!(
            (merged.hdr, merged.sdr_brightness),
            (Some(true), Some(100.0))
        );
        runtime.apply_directive(&OutputDirective::SdrBrightness(None), true);
        assert_eq!(runtime.merged_over(&config).sdr_brightness, Some(250.0));
    }

    #[test]
    fn adaptive_sync_reads_booleans_and_fullscreen() {
        for (toml, want) in [
            ("true", AdaptiveSync::Always),
            ("false", AdaptiveSync::Off),
            ("\"fullscreen\"", AdaptiveSync::Fullscreen),
        ] {
            let line = format!("adaptive_sync = {toml}");
            let text = format!("[[outputs]]\nname = \"eDP-1\"\n{line}");
            let cfg = PoiseConfig::from_toml(&text).expect("valid");
            assert_eq!(
                cfg.output_config("eDP-1").unwrap().adaptive_sync,
                Some(want)
            );
            assert!(toml::to_string(&cfg).unwrap().contains(&line), "{line}");
        }
        let bad = "[[outputs]]\nname = \"eDP-1\"\nadaptive_sync = \"maybe\"";
        assert!(PoiseConfig::from_toml(bad).is_err());
    }

    #[test]
    fn output_wildcard_merges_under_specific_entries() {
        let mut cfg = PoiseConfig::default();
        cfg.output_entry_mut("*").scale = Some(2.0);
        cfg.output_entry_mut("*").adaptive_sync = Some(AdaptiveSync::Always);
        let edp = cfg.output_entry_mut("eDP-1");
        edp.scale = Some(1.5);
        edp.enabled = Some(false);
        let dell = cfg.output_entry_mut("Dell Inc. U2720Q ABC123");
        dell.position = Some((1280, 0));

        let e = cfg.output_config("eDP-1").expect("merged");
        assert_eq!(e.scale, Some(1.5));
        assert_eq!(e.adaptive_sync, Some(AdaptiveSync::Always));
        assert!(!e.is_enabled());

        let d = cfg
            .output_config_for("DP-3", "Dell Inc. U2720Q ABC123")
            .expect("by identifier");
        assert_eq!(d.name, "DP-3");
        assert_eq!(d.position, Some((1280, 0)));
        assert_eq!(d.scale, Some(2.0));
        assert!(PoiseConfig::default().output_config("HDMI-A-1").is_none());
    }

    /// A config from before 0.9 still loads: the look that is gone means edge, and the keys that
    /// only it read are ignored.
    #[test]
    fn a_config_for_the_look_that_is_gone_still_loads() {
        let old = "[appearance]\nlook = \"fx\"\ntab_bar_height = 28.0\nborder_width = 3.0\n\
                   unfocused_border = { l = 0.4, c = 0.1, h = 20.0, a = 1.0 }\n";
        let cfg = PoiseConfig::from_toml(old).expect("loads");
        assert_eq!(cfg.appearance.look, LookKind::Edge);
        assert_eq!(cfg.appearance.border_width, 3.0);
    }
}
