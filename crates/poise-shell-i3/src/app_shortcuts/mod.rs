//! Shortcuts of apps that work while another window has the focus, such as push-to-talk. An app
//! asks through `poise-portal`, and the engine hands it on (`Event::ShortcutsAsked`).
//!
//! The config comes first: a key it binds is never an app's. Only a key of a real keyboard counts,
//! and none while the session is locked, away, or a window has the shortcuts for itself.

mod keys;
mod store;

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use poise_input::KeyReading;
use poise_shell::{
    AskedShortcut, Effect, Effects, KeyId, ShortcutId, ShortcutNews, ShortcutSession, ShortcutState,
};
use tracing::info;

use crate::ShellI3;
use crate::bindings::KeyEvent;
pub(crate) use keys::held;
use keys::{ConfigKeys, Keys};
pub use store::FILE;
use store::Store;

/// The shortcuts that apps have.
#[derive(Debug, Default)]
pub(crate) struct AppShortcuts {
    /// The oldest first: of two that want the same keys, it has them.
    sessions: BTreeMap<ShortcutSession, Vec<Shortcut>>,
    store: Store,
    /// The keys that are down for a shortcut.
    down: HashMap<KeyId, ShortcutId>,
}

#[derive(Debug)]
struct Shortcut {
    id: ShortcutId,
    keys: Option<Keys>,
    /// What the app was told.
    state: Option<ShortcutState>,
}

fn tell(fx: &mut Effects, news: ShortcutNews) {
    fx.push(Effect::TellShortcuts(news));
}

impl AppShortcuts {
    fn allow(
        &mut self,
        session: ShortcutSession,
        asked: &[AskedShortcut],
        config: &ConfigKeys,
        fx: &mut Effects,
    ) {
        let shortcuts = asked.iter().map(|s| Shortcut {
            id: s.id,
            keys: Keys::parse(&s.trigger),
            state: None,
        });
        self.sessions.insert(session, shortcuts.collect());
        self.give_keys(config, fx);
        tell(fx, ShortcutNews::Allowed(session));
    }

    /// Decide who has which keys, and tell the apps for which that changed.
    fn give_keys(&mut self, config: &ConfigKeys, fx: &mut Effects) {
        let mut given: Vec<&Keys> = Vec::new();
        for shortcut in self.sessions.values_mut().flatten() {
            let state = match &shortcut.keys {
                None => ShortcutState::NoKeys,
                Some(keys) if config.has(keys) || given.contains(&keys) => ShortcutState::Taken,
                Some(keys) => {
                    given.push(keys);
                    ShortcutState::Active
                }
            };
            if shortcut.state.replace(state) == Some(state) {
                continue;
            }
            if state != ShortcutState::Active {
                release(&mut self.down, |id| id == shortcut.id, fx);
            }
            let news = ShortcutNews::Keys {
                shortcut: shortcut.id,
                text: shortcut.keys.as_ref().map(Keys::text).unwrap_or_default(),
                state,
            };
            tell(fx, news);
        }
    }

    fn gone(&mut self, session: ShortcutSession, config: &ConfigKeys, fx: &mut Effects) {
        if let Some(shortcuts) = self.sessions.remove(&session) {
            release(
                &mut self.down,
                |id| shortcuts.iter().any(|s| s.id == id),
                fx,
            );
            self.give_keys(config, fx);
        }
    }

    fn with_keys(&self, readings: &[KeyReading]) -> Option<ShortcutId> {
        let active = || {
            let all = self.sessions.values().flatten();
            all.filter(|s| s.state == Some(ShortcutState::Active))
        };
        readings.iter().find_map(|reading| {
            let mut found =
                active().filter(|s| s.keys.as_ref().is_some_and(|k| k.matches(reading)));
            found.next().map(|s| s.id)
        })
    }

    /// Nobody sees where keys go now: all are let go.
    pub fn release_all(&mut self, fx: &mut Effects) {
        release(&mut self.down, |_| true, fx);
    }
}

/// Let go of the shortcuts that `which` names.
fn release(
    down: &mut HashMap<KeyId, ShortcutId>,
    which: impl Fn(ShortcutId) -> bool,
    fx: &mut Effects,
) {
    down.retain(|_, id| {
        let ends = which(*id);
        if ends {
            tell(fx, ShortcutNews::Released(*id));
        }
        !ends
    });
}

impl ShellI3 {
    /// Remember what the user allows in the folder `state_dir`.
    #[must_use]
    pub fn keeping_state_in(mut self, state_dir: Option<PathBuf>) -> Self {
        self.app_shortcuts.store = Store::new(state_dir.map(|dir| dir.join(FILE)));
        self
    }

    fn config_keys(&self) -> ConfigKeys {
        ConfigKeys::new(&self.keymap, &self.config)
    }

    pub(crate) fn shortcuts_asked(
        &mut self,
        session: ShortcutSession,
        app: &str,
        asked: &[AskedShortcut],
        fx: &mut Effects,
    ) {
        if self.app_shortcuts.store.allows(app, asked) {
            info!(app, count = asked.len(), "an app has its shortcuts");
            let config = self.config_keys();
            self.app_shortcuts.allow(session, asked, &config, fx);
        } else {
            info!(app, "the user has not allowed these shortcuts");
            tell(fx, ShortcutNews::Closed(session));
        }
    }

    pub(crate) fn shortcuts_gone(&mut self, session: ShortcutSession, fx: &mut Effects) {
        let config = self.config_keys();
        self.app_shortcuts.gone(session, &config, fx);
    }

    /// The keymap changed: the config may have taken keys, or given some back.
    pub(crate) fn shortcuts_after_reload(&mut self, fx: &mut Effects) {
        if !self.app_shortcuts.sessions.is_empty() {
            let config = self.config_keys();
            self.app_shortcuts.give_keys(&config, fx);
        }
    }

    /// Whether `key` comes up that an app had. Asked before anything else can take the release.
    pub(crate) fn app_shortcut_released(&mut self, key: &KeyEvent<'_>, fx: &mut Effects) -> bool {
        if key.pressed {
            return false;
        }
        let id = self.app_shortcuts.down.remove(&key.id);
        if let Some(id) = id {
            tell(fx, ShortcutNews::Released(id));
        }
        id.is_some()
    }

    /// Whether `key` goes down for an app.
    pub(crate) fn app_shortcut_pressed(&mut self, key: &KeyEvent<'_>, fx: &mut Effects) -> bool {
        // In a remote desktop every key is the other computer's.
        let kept = key.inhibitor.present && key.inhibitor.active;
        if !key.pressed
            || !key.from_device
            || key.held
            || kept
            || self.app_shortcuts.sessions.is_empty()
        {
            return false;
        }
        let readings = &key.readings.binding;
        let mode = &self.wm.active_binding_mode;
        // Also in a mode whose bindings the app was never told of.
        let bound = [true, false]
            .into_iter()
            .any(|pressed| (self.keymap.bound_reading(mode, readings, pressed, false)).is_some())
            || self.keymap.tap(mode, readings).is_some();
        if bound {
            return false;
        }
        let Some(id) = self.app_shortcuts.with_keys(readings) else {
            return false;
        };
        self.forget_last_press();
        self.app_shortcuts.down.insert(key.id, id);
        tell(fx, ShortcutNews::Pressed(id));
        true
    }
}
