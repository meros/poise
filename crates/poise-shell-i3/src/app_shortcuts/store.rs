//! What the user allowed, in `global-shortcuts.json` of Poise's state folder, so that no app asks
//! twice, and every shortcut works again after a restart of Poise.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use poise_shell::AskedShortcut;
use serde::{Deserialize, Serialize};
use tracing::warn;

use super::keys::Keys;
use super::question::Row;

/// The name of the file in the state folder.
pub const FILE: &str = "global-shortcuts.json";

/// A shortcut that the user allowed, as the app described it then.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct AllowedShortcut {
    pub name: String,
    pub description: String,
    pub trigger: String,
    /// The keys that the user chose instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keys: Option<String>,
}

impl AllowedShortcut {
    pub fn keys(&self) -> Option<Keys> {
        Keys::parse(self.keys.as_deref().unwrap_or(&self.trigger))
    }

    fn is(&self, asked: &AskedShortcut) -> bool {
        self.name == asked.name
            && self.description == asked.description
            && self.trigger == asked.trigger
    }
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
    pub fn refresh(&mut self) {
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

    /// By app id.
    pub const fn apps(&self) -> &BTreeMap<String, Vec<AllowedShortcut>> {
        &self.kept.apps
    }

    /// `asked` as the user allowed it to `app`, if they did.
    pub fn allowed(&self, app: &str, asked: &AskedShortcut) -> Option<&AllowedShortcut> {
        self.kept.apps.get(app)?.iter().find(|k| k.is(asked))
    }

    /// The user allows `rows` to `app`.
    pub fn allow(&mut self, app: &str, rows: &[Row]) {
        self.refresh();
        let known = self.kept.apps.entry(app.to_owned()).or_default();
        for Row { asked, keys } in rows {
            known.retain(|k| k.name != asked.name);
            let own = Keys::parse(&asked.trigger);
            known.push(AllowedShortcut {
                name: asked.name.clone(),
                description: asked.description.clone(),
                trigger: asked.trigger.clone(),
                keys: (keys.as_ref())
                    .filter(|keys| own.as_ref() != Some(keys))
                    .map(Keys::trigger),
            });
        }
        self.save();
    }

    /// The user takes back what they allowed to `app`, or to all.
    pub fn forget(&mut self, app: Option<&str>) {
        self.refresh();
        self.kept
            .apps
            .retain(|a, _| app.is_some_and(|app| app != a));
        self.save();
    }

    fn save(&mut self) {
        let Some(path) = &self.path else {
            return;
        };
        if let Err(err) = write(path, &self.kept) {
            warn!(
                "cannot write {}: {err}; what is allowed lasts until Poise ends",
                path.display()
            );
            self.path = None;
        }
    }
}

/// Whole or not at all: a half file would allow nothing.
fn write(path: &Path, kept: &Kept) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let new = path.with_extension(format!("{}.new", std::process::id()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&new)?;
    file.write_all(&serde_json::to_vec_pretty(kept)?)?;
    file.sync_all()?;
    std::fs::rename(&new, path)
}

fn read(path: &Path) -> std::io::Result<Option<Kept>> {
    match std::fs::read(path) {
        Ok(text) => Ok(Some(serde_json::from_slice(&text)?)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use poise_shell::ShortcutId;

    use super::*;

    fn asked(name: &str, trigger: &str) -> AskedShortcut {
        AskedShortcut {
            id: ShortcutId(1),
            name: name.to_owned(),
            description: String::new(),
            trigger: trigger.to_owned(),
        }
    }

    #[test]
    fn what_was_allowed_is_known_to_the_next_poise_until_it_is_taken_back() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("poise").join(FILE);
        let (talk, mute) = (asked("talk", "F9"), asked("mute", ""));
        let rows = [
            Row {
                asked: talk.clone(),
                keys: Keys::parse("F9"),
            },
            Row {
                asked: mute.clone(),
                keys: Keys::parse("CTRL+m"),
            },
        ];
        let mut store = Store::new(Some(path.clone()));
        store.allow("chat", &rows);
        store.allow("other", &rows[..1]);

        let mut next = Store::new(Some(path));
        next.refresh();
        let keys = |s: &Store, asked| s.allowed("chat", asked).map(AllowedShortcut::keys);
        assert_eq!(keys(&next, &talk), Some(Keys::parse("F9")));
        assert_eq!(keys(&next, &mute), Some(Keys::parse("CTRL+m")));
        assert_eq!(keys(&next, &asked("talk", "F10")), None, "other keys");

        next.forget(Some("chat"));
        store.refresh();
        assert_eq!(store.apps().keys().collect::<Vec<_>>(), ["other"]);
        store.forget(None);
        next.refresh();
        assert!(next.apps().is_empty());
    }
}
