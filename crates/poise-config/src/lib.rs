//! Configuration schema, Sway/SwayFX config loader, validation, and hot-reload diffing for Poise.
//!
//! Zero Wayland, Smithay, or GPU dependencies.

pub mod bindings;
mod peek;
pub mod sway;
mod sway_input;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub use bindings::{
    AgentPeekStyle, GestureBinding, GestureOutcome, InputAction, Keybinding, Keymap, SwitchBinding,
    default_keymap,
};
use poise_input::{KeyCombo, Modifiers, ShortcutsInhibitorPolicy};
use poise_math::{Oklch, SpringConfig};
use poise_types::{FontDescription, TitleBars};
use poise_wm::{
    AdaptiveSync, BoundWorkspace, HideEdgeBorders, LayerEffects, LayoutMode, OutputDirective,
    OutputTransform, SmartBorders, SmartGaps, Wallpaper, WindowAssignRule, WindowBlur, WindowRule,
    WindowShadow, WorkspaceAssignment,
};
use serde::{Deserialize, Deserializer, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("failed to read config file: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid TOML config: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("invalid configuration value: {0}")]
    Validation(String),
}

/// Non-fatal diagnostic warning collected while parsing a Sway/SwayFX config file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigWarning {
    pub file: Option<PathBuf>,
    pub line: usize,
    pub directive: String,
    pub message: String,
}

impl std::fmt::Display for ConfigWarning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.file {
            Some(file) => write!(f, "{}:{}", file.display(), self.line)?,
            None => write!(f, "line {}", self.line)?,
        }
        write!(f, ": {}: {}", self.directive, self.message)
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

/// Sway `mouse_warping output|container|none`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MouseWarping {
    #[default]
    Output,
    Container,
    None,
}

impl MouseWarping {
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "output" => Some(Self::Output),
            "container" => Some(Self::Container),
            "none" | "off" => Some(Self::None),
            _ => None,
        }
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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccelProfile {
    #[default]
    Adaptive,
    Flat,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PointerConfig {
    pub accel_profile: AccelProfile,
    pub pointer_accel: f64,
    pub natural_scroll: bool,
}

impl Default for PointerConfig {
    fn default() -> Self {
        Self {
            accel_profile: AccelProfile::Adaptive,
            pointer_accel: 0.0,
            natural_scroll: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TouchpadConfig {
    pub accel_profile: AccelProfile,
    pub pointer_accel: f64,
    pub natural_scroll: bool,
    pub tap: bool,
    pub dwt: bool,
    pub middle_emulation: bool,
    pub click_method: String,
    pub scroll_factor: f64,
}

impl Default for TouchpadConfig {
    fn default() -> Self {
        Self {
            accel_profile: AccelProfile::Flat,
            pointer_accel: 0.2,
            natural_scroll: true,
            tap: false,
            dwt: true,
            middle_emulation: true,
            click_method: "clickfinger".to_string(),
            scroll_factor: 0.35,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct InputConfig {
    pub xkb_layout: String,
    pub xkb_variant: Option<String>,
    pub xkb_options: Option<String>,
    pub xkb_numlock: bool,
    pub repeat_delay: i32,
    pub repeat_rate: i32,
    pub pointer: PointerConfig,
    pub touchpad: TouchpadConfig,
    /// Sway `seat * shortcuts_inhibitor enable|disable`.
    pub shortcuts_inhibitor: ShortcutsInhibitorPolicy,
    /// Compositor escape combo that is never inhibited and toggles the focused client's
    /// keyboard-shortcuts inhibitor (Sway-style combo, default `Mod4+Escape`).
    pub shortcuts_inhibit_escape: String,
    /// Sway `seat * xcursor_theme <theme> [<size>]`: the pointer theme of the seat and of the
    /// programs Poise starts (`XCURSOR_THEME`, `XCURSOR_SIZE`). `None` keeps the environment's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xcursor_theme: Option<XcursorTheme>,
}

/// A pointer theme and its size in logical pixels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct XcursorTheme {
    pub name: String,
    pub size: u32,
}

impl Default for InputConfig {
    fn default() -> Self {
        Self {
            xkb_layout: "us".to_string(),
            xkb_variant: None,
            xkb_options: None,
            xkb_numlock: false,
            repeat_delay: 200,
            repeat_rate: 40,
            pointer: PointerConfig::default(),
            touchpad: TouchpadConfig::default(),
            shortcuts_inhibitor: ShortcutsInhibitorPolicy::Enable,
            shortcuts_inhibit_escape: "Mod4+Escape".to_string(),
            xcursor_theme: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WallpaperConfig {
    pub path: Option<PathBuf>,
    pub mode: String,
}

impl WallpaperConfig {
    /// `None` without a wallpaper, or when `solid_color` comes with something that is no colour.
    #[must_use]
    pub fn wallpaper(&self) -> Option<Wallpaper> {
        Wallpaper::from_background(&self.path.as_ref()?.to_string_lossy(), &self.mode)
    }
}

impl Default for WallpaperConfig {
    fn default() -> Self {
        Self {
            path: None,
            mode: "fill".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LayoutConfig {
    pub inner_gap: f32,
    pub outer_gap: f32,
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
    /// (`docs/ENGINE_AND_SHELL.md`, "Step 7c"). `0` shows every change at once, as before step 7c.
    pub settle_hold_ms: u64,
}

impl Default for LayoutConfig {
    fn default() -> Self {
        Self {
            inner_gap: 4.0,
            outer_gap: 0.0,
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

/// The look that draws the desktop (`docs/ENGINE_AND_SHELL.md`, contract 2).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LookKind {
    /// Borders, blur, shadows and springs, as SwayFX.
    #[default]
    Fx,
    /// Grey frames, blue title bars and no motion, as Windows 3.1.
    Win31,
}

impl LookKind {
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "fx" | "swayfx" => Some(Self::Fx),
            "win31" | "windows31" => Some(Self::Win31),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fx => "fx",
            Self::Win31 => "win31",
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
    /// Sway `hide_edge_borders [--i3] none|vertical|horizontal|both|smart|smart_no_gaps`.
    pub hide_edge_borders: HideEdgeBorders,
    pub corner_radius: f32,
    /// Corner shape: `2.0` is a circular arc, `3.2` the Poise squircle.
    pub corner_exponent: f32,
    /// Logical height in pixels of a single tab/stack title bar row (`0.0` disables tab bars).
    pub tab_bar_height: f32,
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
    pub unfocused_border: Oklch,
    pub blur: WindowBlur,
    pub shadow: WindowShadow,
    /// Title and tab text font (sway `font pango:<families> [style] <size>`); `None` is the
    /// system's sans-serif. In TOML: `font = "Sans Medium 10"`.
    #[serde(
        serialize_with = "serialize_font_description",
        deserialize_with = "deserialize_font_description",
        skip_serializing_if = "Option::is_none"
    )]
    pub font: Option<FontDescription>,
    /// Title bars drawn as sway draws them, with their height from the font: what a sway config
    /// gives, with sway's defaults for what it leaves out. `None` keeps Poise's own tabs, whose
    /// height is `tab_bar_height`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub titles: Option<TitleBars>,
}

impl Default for AppearanceConfig {
    fn default() -> Self {
        Self {
            look: LookKind::Fx,
            border_width: 2.0,
            floating_border_width: None,
            smart_borders: SmartBorders::Off,
            hide_edge_borders: HideEdgeBorders::None,
            corner_radius: 12.0,
            corner_exponent: 3.2,
            tab_bar_height: poise_wm::DEFAULT_TAB_BAR_HEIGHT,
            hide_lone_tab: false,
            spring_stiffness: 420.0,
            animate_layout: true,
            animation_duration_ms: 250.0,
            open_scale: 0.92,
            focused_border: Oklch::new(0.74, 0.14, 235.0, 1.0),
            unfocused_border: Oklch::new(0.36, 0.02, 240.0, 1.0),
            blur: WindowBlur::default(),
            shadow: WindowShadow::default(),
            font: None,
            titles: None,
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
    #[must_use]
    pub fn spring_config(&self) -> SpringConfig {
        SpringConfig::critically_damped(f64::from(self.spring_stiffness))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputModeConfig {
    pub width: u32,
    pub height: u32,
    /// Optional refresh rate in millihertz (e.g. `60000` for 60 Hz, `144000` for 144 Hz).
    pub refresh_mhz: Option<u32>,
}

/// Per-output bare-metal DRM/KMS configuration (mode, fractional scale, layout position, scanout).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OutputConfig {
    /// Connector name (e.g. `"eDP-1"`, `"DP-1"`, `"HDMI-A-1"`).
    pub name: String,
    /// Optional preferred resolution & refresh rate.
    pub mode: Option<OutputModeConfig>,
    /// Optional fractional scale factor (e.g. `1.0`, `1.25`, `1.5`, `2.0`).
    pub scale: Option<f32>,
    /// Optional logical `(x, y)` placement in global compositor space.
    pub position: Option<(i32, i32)>,
    /// Whether this output is enabled for scanout (`None` = enabled unless set elsewhere).
    pub enabled: Option<bool>,
    /// Optional `wl_output.transform` (`transform 90`, `transform flipped-180`, ...).
    pub transform: Option<OutputTransform>,
    /// Variable refresh rate (`adaptive_sync on|off|fullscreen`). `None` is
    /// [`AdaptiveSync::default`] where the output supports it.
    pub adaptive_sync: Option<AdaptiveSync>,
    /// HDR10 / BT.2020 PQ scanout mode (`hdr on|off`). Unset: on where the screen supports it.
    pub hdr: Option<bool>,
    /// What SDR white shows as on an HDR output, in `cd/m²` (`sdr_brightness <nits>|auto`).
    /// Unset: the backlight's setting where it is in `cd/m²`, else 203. `auto` unsets it, so at
    /// runtime it goes back to the config's value.
    pub sdr_brightness: Option<f32>,
    /// Allow zero-copy atomic KMS direct scanout on this output.
    pub direct_scanout: bool,
    /// Allow dedicated KMS hardware cursor plane on this output.
    pub hardware_cursor: bool,
    /// Per-output wallpaper override (`output <selector> bg <path> <mode>`).
    pub wallpaper: Option<WallpaperConfig>,
}

impl Default for OutputConfig {
    fn default() -> Self {
        Self {
            name: String::new(),
            mode: None,
            scale: None,
            position: None,
            enabled: None,
            transform: None,
            adaptive_sync: None,
            hdr: None,
            sdr_brightness: None,
            direct_scanout: true,
            hardware_cursor: true,
            wallpaper: None,
        }
    }
}

impl OutputConfig {
    #[must_use]
    pub fn named(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ..Self::default()
        }
    }

    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.enabled.unwrap_or(true)
    }

    /// Fold one Sway `output` directive into this config. `Toggle` flips the current
    /// (effective) enable state, which the caller passes as `currently_enabled`.
    pub fn apply_directive(&mut self, directive: &OutputDirective, currently_enabled: bool) {
        match *directive {
            OutputDirective::Enable => self.enabled = Some(true),
            OutputDirective::Disable => self.enabled = Some(false),
            OutputDirective::Toggle => self.enabled = Some(!currently_enabled),
            OutputDirective::Mode {
                width,
                height,
                refresh_mhz,
            } => {
                self.mode = Some(OutputModeConfig {
                    width,
                    height,
                    refresh_mhz,
                });
            }
            OutputDirective::Position { x, y } => self.position = Some((x, y)),
            OutputDirective::Scale(s) => self.scale = Some(s.clamp(0.25, 8.0)),
            OutputDirective::Transform(t) => self.transform = Some(t),
            OutputDirective::AdaptiveSync(when) => self.adaptive_sync = Some(when),
            OutputDirective::Hdr(on) => self.hdr = Some(on),
            OutputDirective::SdrBrightness(nits) => self.sdr_brightness = nits,
        }
    }

    /// Layer `self` over `base`: every field `self` sets wins; the name is `self`'s.
    #[must_use]
    pub fn merged_over(&self, base: &Self) -> Self {
        Self {
            name: self.name.clone(),
            mode: self.mode.or(base.mode),
            scale: self.scale.or(base.scale),
            position: self.position.or(base.position),
            enabled: self.enabled.or(base.enabled),
            transform: self.transform.or(base.transform),
            adaptive_sync: self.adaptive_sync.or(base.adaptive_sync),
            hdr: self.hdr.or(base.hdr),
            sdr_brightness: self.sdr_brightness.or(base.sdr_brightness),
            direct_scanout: self.direct_scanout && base.direct_scanout,
            hardware_cursor: self.hardware_cursor && base.hardware_cursor,
            wallpaper: self.wallpaper.clone().or_else(|| base.wallpaper.clone()),
        }
    }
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
    /// Sway `mouse_warping output|container|none`.
    pub mouse_warping: MouseWarping,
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
    pub layer_effects: BTreeMap<String, LayerEffects>,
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
    /// Plane 4 GPU renderer selection (`auto`, `gles`, `vulkan`).
    pub renderer: RendererBackendConfig,
    /// Structured non-fatal warnings collected while parsing a Sway config file.
    #[serde(skip)]
    pub parse_warnings: Vec<ConfigWarning>,
}

/// Plane 4 GPU renderer backend selection (`renderer = "auto" | "gles" | "vulkan"`).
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

/// Sway-compatible `xwayland` setting.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum XwaylandMode {
    /// Reserve an X display and start xwayland-satellite on the first X11 connection.
    #[default]
    Enable,
    /// No X display at all; `DISPLAY` is removed from the environment of spawned commands.
    Disable,
    /// Start xwayland-satellite (and Xwayland) immediately at startup.
    Force,
}

impl XwaylandMode {
    /// Parse the argument of Sway's `xwayland` directive (`enable`, `disable`, `force`, plus the
    /// boolean spellings Sway accepts).
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "enable" | "yes" | "true" | "on" => Some(Self::Enable),
            "disable" | "no" | "false" | "off" => Some(Self::Disable),
            "force" => Some(Self::Force),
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
            mouse_warping: MouseWarping::default(),
            layout: LayoutConfig::default(),
            appearance: AppearanceConfig::default(),
            input: InputConfig::default(),
            wallpaper: WallpaperConfig::default(),
            outputs: Vec::new(),
            window_rules: Vec::new(),
            window_assigns: Vec::new(),
            workspace_outputs: Vec::new(),
            layer_effects: BTreeMap::new(),
            custom_keybindings: Vec::new(),
            switch_bindings: Vec::new(),
            gesture_bindings: Vec::new(),
            overview_swipe_fingers: 4,
            strip_swipe_fingers: 3,
            startup_exec: Vec::new(),
            startup_exec_always: Vec::new(),
            xwayland: XwaylandMode::default(),
            renderer: RendererBackendConfig::default(),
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
            || self.window_rules_changed
            || self.workspace_outputs_changed
            || self.behavior_changed
    }
}

impl PoiseConfig {
    pub fn from_toml(src: &str) -> Result<Self, ConfigError> {
        let cfg: Self = toml::from_str(src)?;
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
            Self::from_toml(&text)
        } else {
            let parsed = sway::parse_sway_config_file(path)?;
            parsed.config.validate()?;
            Ok(parsed.config)
        }
    }

    /// Auto-discover config: explicit path -> `~/.config/poise/config.toml` -> `~/.config/sway/config` -> defaults.
    pub fn load_auto(explicit: Option<&Path>) -> Result<(Self, Option<PathBuf>), ConfigError> {
        match Self::find_auto(explicit) {
            Some(path) => Ok((Self::load_file(&path)?, Some(path))),
            None => Ok((Self::default(), None)),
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
        if self.layout.inner_gap < 0.0 || self.layout.outer_gap < 0.0 {
            return Err(ConfigError::Validation("gaps must be >= 0".to_string()));
        }
        if self.appearance.border_width < 0.0
            || self.appearance.corner_radius < 0.0
            || self.appearance.tab_bar_height < 0.0
        {
            return Err(ConfigError::Validation(
                "border_width, corner_radius, and tab_bar_height must be >= 0".to_string(),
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
        let mut merged: Option<OutputConfig> = None;
        let wildcard = self.outputs.iter().filter(|o| o.name == "*");
        let specific = self
            .outputs
            .iter()
            .filter(|o| o.name == name || (!identifier.is_empty() && o.name == identifier));
        for entry in wildcard.chain(specific) {
            merged = Some(match merged {
                Some(base) => entry.merged_over(&base),
                None => entry.clone(),
            });
        }
        merged.map(|mut m| {
            m.name = name.to_string();
            m
        })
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
            layout_changed: self.layout != next.layout,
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
            window_rules_changed: self.window_rules != next.window_rules
                || self.window_assigns != next.window_assigns,
            workspace_outputs_changed: self.workspace_outputs != next.workspace_outputs,
            behavior_changed: self.focus_follows_mouse != next.focus_follows_mouse
                || self.focus_wrapping != next.focus_wrapping
                || self.focus_on_window_activation != next.focus_on_window_activation
                || self.floating_modifier != next.floating_modifier
                || self.mouse_warping != next.mouse_warping,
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
    use super::*;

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

        assert!(PoiseConfig::from_toml("[layout]\ninner_gap = -5.0").is_err());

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
}
