//! The engine's settings (contract 1). The shell builds an [`EngineConfig`] from its own config
//! format and hands it to the engine at start and after a reload (`Effect::Configure`). See
//! `docs/ENGINE_AND_SHELL.md`, "Contract 1".
//!
//! The data types moved here from `poise-config`, which re-exports them.

use std::path::PathBuf;

use poise_types::{AdaptiveSync, HideCursor, OutputDirective, OutputTransform, Wallpaper};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};

use crate::input::Modifiers;

/// Everything the engine reads from a config: outputs, input devices, XWayland and the bindings
/// it matches by itself while the session is locked.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EngineConfig {
    /// Output entries in config order; `*` matches every output.
    pub outputs: Vec<OutputConfig>,
    /// The wallpaper of outputs that have none of their own.
    pub wallpaper: WallpaperConfig,
    pub input: InputConfig,
    pub xwayland: XwaylandMode,
    /// The bindings that work while the session is locked. The engine matches them itself, so no
    /// key reaches the shell behind the lock; it sends `Event::LockedBinding` with the index.
    pub locked_bindings: Vec<LockedBinding>,
    /// Environment for every program the engine starts (`SWAYSOCK`, ...): see
    /// [`EngineConfig::child_env`].
    pub child_env: Vec<(String, String)>,
    /// The format of the shell's snapshot (`Shell::snapshot`). Under `poise-host` a Poise gets
    /// the snapshot of a live switch only from a Poise with the same format.
    pub snapshot_format: u32,
    /// How long a discrete layout change (a key binding, a command) waits at most for slow
    /// clients before it shows; `None` is the engine's own default.
    pub settle_hold_ms: Option<u64>,
}

/// A key binding that works while the session is locked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockedBinding {
    pub modifiers: Modifiers,
    /// The key as a reading names it (lowercase keysym name, or `code:N` for a physical key).
    pub key: String,
    /// Fires when the key comes up, not when it goes down.
    pub on_release: bool,
}

impl EngineConfig {
    /// Effective config for an output: `output *` first, then entries matching the connector
    /// name or the Sway identifier (`"Make Model Serial"`), later entries winning.
    #[must_use]
    pub fn output_config_for(&self, name: &str, identifier: &str) -> Option<OutputConfig> {
        merged_output_config(&self.outputs, name, identifier)
    }

    /// Effective wallpaper for an output: its own, then `output *`'s, then the global one.
    #[must_use]
    pub fn wallpaper_for_output(&self, name: &str, identifier: &str) -> Option<Wallpaper> {
        self.output_config_for(name, identifier)
            .and_then(|o| o.wallpaper)
            .and_then(|w| w.wallpaper())
            .or_else(|| self.wallpaper.wallpaper())
    }

    /// The entry for `name` in `outputs`, created on first use.
    pub fn output_entry_mut(&mut self, name: &str) -> &mut OutputConfig {
        if let Some(idx) = self.outputs.iter().position(|o| o.name == name) {
            return &mut self.outputs[idx];
        }
        self.outputs.push(OutputConfig::named(name));
        self.outputs.last_mut().expect("just pushed")
    }

    /// Environment that every program the engine starts gets, besides the session's own
    /// (`WAYLAND_DISPLAY`, the desktop and session type): the shell's sockets.
    #[must_use]
    pub fn child_env(&self) -> &[(String, String)] {
        &self.child_env
    }
}

/// [`EngineConfig::output_config_for`] over a list of entries.
#[must_use]
pub fn merged_output_config(
    outputs: &[OutputConfig],
    name: &str,
    identifier: &str,
) -> Option<OutputConfig> {
    let mut merged: Option<OutputConfig> = None;
    let wildcard = outputs.iter().filter(|o| o.name == "*");
    let specific = outputs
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

/// Sway `seat * shortcuts_inhibitor <enable|disable>`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ShortcutsInhibitorPolicy {
    /// Honor inhibitor requests from focused clients (Sway default).
    #[default]
    Enable,
    /// Ignore every inhibitor request; compositor shortcuts always work.
    Disable,
}

impl ShortcutsInhibitorPolicy {
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "enable" | "enabled" | "yes" | "true" => Some(Self::Enable),
            "disable" | "disabled" | "no" | "false" => Some(Self::Disable),
            _ => None,
        }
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
    /// Sway `seat * hide_cursor <ms>` and `seat * hide_cursor when-typing enable|disable`.
    #[serde(default, skip_serializing_if = "HideCursor::is_default")]
    pub hide_cursor: HideCursor,
    /// Sway `input <selector> map_to_output <output>` for touchscreens and pens, in config order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub map_to_output: Vec<OutputMapping>,
}

/// The output that a touchscreen or a pen belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputMapping {
    /// `*`, `type:touch`, `type:tablet_tool` or sway's device identifier (`vendor:product:name`).
    pub input: String,
    /// An output's name, its `make model serial`, or `*` for all outputs together.
    pub output: String,
}

impl InputConfig {
    /// What `map_to_output` says for a device: its identifier wins over its type, that over `*`,
    /// and of two equal selectors the later one.
    #[must_use]
    pub fn output_for_input(&self, identifier: &str, input_type: &str) -> Option<&str> {
        self.map_to_output
            .iter()
            .filter_map(|m| {
                let rank = if m.input == identifier {
                    2
                } else if m.input.strip_prefix("type:") == Some(input_type) {
                    1
                } else if m.input == "*" {
                    0
                } else {
                    return None;
                };
                Some((rank, m.output.as_str()))
            })
            .max_by_key(|(rank, _)| *rank)
            .map(|(_, output)| output)
    }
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
            hide_cursor: HideCursor::default(),
            map_to_output: Vec::new(),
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
    /// How the screen is turned (`transform 90`, `transform flipped-180`, ...), with the clock.
    pub transform: Option<OutputTransform>,
    /// Variable refresh rate (`adaptive_sync on|off|fullscreen`). `None` is
    /// [`AdaptiveSync::default`] where the output supports it.
    pub adaptive_sync: Option<AdaptiveSync>,
    /// HDR10 / BT.2020 PQ scanout mode (`hdr on|off`). Unset: the backend's `HDR_BY_DEFAULT`.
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

/// For `#[serde(deserialize_with)]` in what one Poise leaves the next across a live switch: `T`,
/// or its default when another build wrote it so that it does not fit. It then costs only itself.
///
/// # Errors
/// The input is no valid data at all.
pub fn or_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned + Default,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(T::deserialize(value).unwrap_or_default())
}
