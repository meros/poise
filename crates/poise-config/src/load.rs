//! Finding the config file and reading it, in sway's syntax or as TOML.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use poise_input::KeyCombo;
use poise_types::{ConfigReport, InForce};

use crate::appearance::Explicit;
use crate::report::{ConfigError, ConfigWarning, config_report};
use crate::{PoiseConfig, sway, toml_check};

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

    /// The file that [`Self::load_auto`] reads.
    #[must_use]
    pub fn find_auto(explicit: Option<&Path>) -> Option<PathBuf> {
        if let Some(p) = explicit {
            return Some(p.to_path_buf());
        }
        let base = config_home(
            std::env::var_os("XDG_CONFIG_HOME"),
            std::env::var_os("HOME"),
        );
        if let Some(base) = base {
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
}

/// The folder of the user's config files. An empty variable counts as unset.
fn config_home(xdg: Option<OsString>, home: Option<OsString>) -> Option<PathBuf> {
    let given = |dir: Option<OsString>| dir.filter(|d| !d.is_empty()).map(PathBuf::from);
    given(xdg).or_else(|| Some(given(home)?.join(".config")))
}

#[cfg(test)]
mod config_home_tests {
    use super::*;

    #[test]
    fn an_empty_xdg_config_home_counts_as_unset() {
        let home = |xdg: Option<&str>, home: Option<&str>| {
            config_home(xdg.map(Into::into), home.map(Into::into))
        };
        let dot_config = Some(PathBuf::from("/home/me/.config"));
        assert_eq!(home(None, Some("/home/me")), dot_config);
        assert_eq!(home(Some(""), Some("/home/me")), dot_config);
        assert_eq!(home(Some("/cfg"), Some("/home/me")), Some("/cfg".into()));
        assert_eq!(home(Some(""), Some("")), None);
        assert_eq!(home(None, None), None);
    }
}
