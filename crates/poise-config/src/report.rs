//! What is wrong with a config: errors, and the lines that are not applied as they are written.

use std::path::{Path, PathBuf};

use poise_types::{ConfigProblem, ConfigReport, InForce};
use serde::{Deserialize, Serialize};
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
