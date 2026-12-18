//! Configuration schema, validation, and hot-reload diffing for Poise.
//!
//! Zero Wayland, Smithay, or GPU dependencies.

use std::path::Path;

use poise_input::Keymap;
use poise_math::{Oklch, SpringConfig};
use poise_wm::LayoutMode;
use serde::{Deserialize, Serialize};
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LayoutConfig {
    pub inner_gap: f32,
    pub outer_gap: f32,
    pub default_layout: LayoutMode,
}

impl Default for LayoutConfig {
    fn default() -> Self {
        Self {
            inner_gap: 6.0,
            outer_gap: 6.0,
            default_layout: LayoutMode::SplitH,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppearanceConfig {
    pub border_width: f32,
    pub corner_radius: f32,
    pub spring_stiffness: f32,
    pub animate_layout: bool,
    pub focused_border: Oklch,
    pub unfocused_border: Oklch,
}

impl Default for AppearanceConfig {
    fn default() -> Self {
        Self {
            border_width: 2.0,
            corner_radius: 8.0,
            spring_stiffness: 420.0,
            animate_layout: true,
            focused_border: Oklch::new(0.74, 0.14, 235.0, 1.0),
            unfocused_border: Oklch::new(0.36, 0.02, 240.0, 1.0),
        }
    }
}

impl AppearanceConfig {
    #[must_use]
    pub fn spring_config(&self) -> SpringConfig {
        SpringConfig::critically_damped(self.spring_stiffness)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PoiseConfig {
    pub terminal: String,
    pub layout: LayoutConfig,
    pub appearance: AppearanceConfig,
}

impl Default for PoiseConfig {
    fn default() -> Self {
        Self {
            terminal: "foot".to_string(),
            layout: LayoutConfig::default(),
            appearance: AppearanceConfig::default(),
        }
    }
}

/// Summary of what changed during a live config reload.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ConfigDiff {
    pub layout_changed: bool,
    pub appearance_changed: bool,
    pub keymap_changed: bool,
}

impl ConfigDiff {
    #[must_use]
    pub fn any(self) -> bool {
        self.layout_changed || self.appearance_changed || self.keymap_changed
    }
}

impl PoiseConfig {
    pub fn from_toml(src: &str) -> Result<Self, ConfigError> {
        let cfg: Self = toml::from_str(src)?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn load_file(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path)?;
        Self::from_toml(&text)
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.layout.inner_gap < 0.0 || self.layout.outer_gap < 0.0 {
            return Err(ConfigError::Validation("gaps must be >= 0".to_string()));
        }
        if self.appearance.border_width < 0.0 || self.appearance.corner_radius < 0.0 {
            return Err(ConfigError::Validation(
                "border_width and corner_radius must be >= 0".to_string(),
            ));
        }
        if self.appearance.spring_stiffness < 10.0 {
            return Err(ConfigError::Validation(
                "spring_stiffness must be >= 10".to_string(),
            ));
        }
        Ok(())
    }

    #[must_use]
    pub fn diff(&self, next: &Self) -> ConfigDiff {
        ConfigDiff {
            layout_changed: self.layout != next.layout,
            appearance_changed: self.appearance != next.appearance,
            keymap_changed: self.terminal != next.terminal,
        }
    }

    #[must_use]
    pub fn build_keymap(&self) -> Keymap {
        Keymap::default_sway_like(self.terminal.clone())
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
            terminal = "alacritty"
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
    }
}
