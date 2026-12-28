//! Configuration schema, Sway/SwayFX config loader, validation, and hot-reload diffing for Poise.
//!
//! Zero Wayland, Smithay, or GPU dependencies.

mod appearance;
pub mod bindings;
pub mod first_run;
mod load;
mod report;
pub mod sway;
mod sway_input;
mod swipes;
mod toml_check;

use std::collections::BTreeMap;

pub use appearance::{AppearanceConfig, Explicit, Motion};
pub use bindings::{
    GestureBinding, GestureOutcome, InputAction, Keybinding, Keymap, SwitchBinding, default_keymap,
};
use poise_input::{KeyCombo, Modifiers};
pub use poise_shell::DeviceSettings;
/// The engine's settings and their parts live in `poise-shell` since step 8; re-exported so the
/// config's users name them as before.
pub use poise_shell::config::{
    AccelProfile, EngineConfig, InputConfig, LockedBinding, OutputConfig, OutputModeConfig,
    PointerConfig, ShortcutsInhibitorPolicy, TouchpadConfig, WallpaperConfig, XcursorTheme,
    XwaylandMode,
};
use poise_wm::{
    BoundWorkspace, LayerEffects, LayoutMode, OwnGaps, SideGaps, SmartGaps, Wallpaper,
    WindowAssignRule, WindowRule, WorkspaceAssignment,
};
pub use report::{ConfigError, ConfigWarning, config_report};
use serde::{Deserialize, Deserializer, Serialize};
pub use swipes::{Axis, Follow, SwipeFollow};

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

/// `poise_zoom_modifier <keys>|none` (Poise): held, the wheel zooms the window below the pointer
/// in its place, and the middle button takes that back.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ZoomModifier {
    /// Those of `floating_modifier`, and Ctrl.
    #[default]
    FloatingAndCtrl,
    Keys(Modifiers),
    Off,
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
        held.has(req)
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
    pub zoom_modifier: ZoomModifier,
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
    /// `bindgesture ... poise_follow` (Poise): what follows the fingers, by the lines of the
    /// config. What counts is [`Self::swipe_follow`].
    pub swipe_follows: Vec<SwipeFollow>,
    /// A vertical swipe with one of these numbers of fingers opens the overview and follows the
    /// fingers, unless the config binds that swipe. `poise_overview_gesture <fingers>|off` (Poise)
    /// sets this and [`Self::workspace_swipe_fingers`]. TOML takes one number too.
    #[serde(deserialize_with = "swipes::one_or_more")]
    pub overview_swipe_fingers: Vec<u32>,
    /// A horizontal swipe with this many fingers moves the workspaces. `0`: off.
    pub workspace_swipe_fingers: u32,
    /// `poise_strip_gesture <fingers>|off` (Poise): on a workspace whose engine scrolls a strip,
    /// a horizontal swipe with this many fingers scrolls it and follows the fingers. `0`: off.
    pub strip_swipe_fingers: u32,
    pub startup_exec: Vec<String>,
    pub startup_exec_always: Vec<String>,
    /// `poise_keep_ready <command>` (Poise): start it ahead of time, and open that window when
    /// `exec` runs the same command.
    pub keep_ready: Vec<String>,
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
            zoom_modifier: ZoomModifier::default(),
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
            swipe_follows: Vec::new(),
            overview_swipe_fingers: vec![3, 4],
            workspace_swipe_fingers: 4,
            strip_swipe_fingers: 3,
            startup_exec: Vec::new(),
            startup_exec_always: Vec::new(),
            keep_ready: Vec::new(),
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
            keep_ready: self.keep_ready.clone(),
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
                || self.swipe_follows != next.swipe_follows
                || self.overview_swipe_fingers != next.overview_swipe_fingers
                || self.workspace_swipe_fingers != next.workspace_swipe_fingers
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
                || self.floating_modifier != next.floating_modifier
                || self.zoom_modifier != next.zoom_modifier,
        }
    }

    /// The keys to hold for a zoom with the wheel. `None`: it is off.
    #[must_use]
    pub fn zoom_keys(&self) -> Option<Modifiers> {
        let keys = match self.zoom_modifier {
            ZoomModifier::FloatingAndCtrl => Modifiers {
                ctrl: true,
                ..self.floating_modifier.modifier?
            },
            ZoomModifier::Keys(keys) => keys,
            ZoomModifier::Off => return None,
        };
        (keys != Modifiers::NONE).then_some(keys)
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
mod tests;
