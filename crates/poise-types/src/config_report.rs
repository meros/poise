//! What became of the config file when it was read: for the notice on the screen and for the
//! `poise_config` event.

use serde::Serialize;

/// A line of the config that is not applied as it is written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConfigProblem {
    /// `None` for a config that no file holds.
    pub file: Option<String>,
    /// Counted from 1; 0 when the problem is about the whole file.
    pub line: usize,
    /// The setting or command; empty when the file cannot be read at all.
    pub directive: String,
    pub message: String,
}

/// Which settings count after the file was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum InForce {
    /// All of the file's.
    All,
    /// The file's without the lines with an error, at start.
    Rest,
    /// The ones from before a reload that failed.
    Before,
    /// The built-in ones: at start the file could not be read.
    Defaults,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConfigReport {
    pub path: Option<String>,
    pub in_force: InForce,
    /// Mistakes in the file.
    pub errors: Vec<ConfigProblem>,
    /// Lines that are right for sway and have no effect here.
    pub warnings: Vec<ConfigProblem>,
}

impl ConfigReport {
    #[must_use]
    pub fn failed(&self) -> bool {
        !self.errors.is_empty()
    }
}
