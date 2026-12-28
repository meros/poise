//! What the user allowed, in `global-shortcuts.json` of Poise's state folder, so that no app asks
//! twice, and every shortcut works again after a restart of Poise.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use poise_shell::AskedShortcut;
use serde::{Deserialize, Serialize};
use tracing::warn;

/// The name of the file in the state folder.
pub const FILE: &str = "global-shortcuts.json";

/// A shortcut that the user allowed, as the app described it then.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct AllowedShortcut {
    pub name: String,
    pub description: String,
    pub trigger: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Kept {
    /// By app id.
    apps: BTreeMap<String, Vec<AllowedShortcut>>,
}

#[derive(Debug, Default)]
pub(crate) struct Store {
    /// `None`: only as long as this Poise runs.
    path: Option<PathBuf>,
    kept: Kept,
}

impl Store {
    pub const fn new(path: Option<PathBuf>) -> Self {
        Self {
            path,
            kept: Kept {
                apps: BTreeMap::new(),
            },
        }
    }

    /// Read the file again: another Poise (a nested one) may have written it.
    fn refresh(&mut self) {
        let Some(path) = &self.path else {
            return;
        };
        match read(path) {
            Ok(Some(kept)) => self.kept = kept,
            // Without a file nothing is allowed.
            Ok(None) => self.kept = Kept::default(),
            Err(err) => warn!("cannot read {}: {err}", path.display()),
        }
    }

    /// Whether the user allowed all of these to `app`, described like this.
    pub fn allows(&mut self, app: &str, asked: &[AskedShortcut]) -> bool {
        self.refresh();
        let known = self.kept.apps.get(app);
        !app.is_empty()
            && asked.iter().all(|s| {
                known.is_some_and(|known| {
                    known.iter().any(|k| {
                        k.name == s.name && k.description == s.description && k.trigger == s.trigger
                    })
                })
            })
    }
}

fn read(path: &Path) -> std::io::Result<Option<Kept>> {
    match std::fs::read(path) {
        Ok(text) => Ok(Some(serde_json::from_slice(&text)?)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}
