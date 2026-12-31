//! Shortcuts of apps that work while another window has the focus, such as push-to-talk. An app
//! asks through `poise-portal`, and the engine hands it on (`Event::ShortcutsAsked`).
//!
//! The config comes first: a key it binds is never an app's. Only a key of a real keyboard counts,
//! and none while the session is locked, away, or a window has the shortcuts for itself.
//!
//! The user says yes or no to what an app asks for, once ([`question`]), and can take it back with
//! `poise_forget_shortcuts` ([`store`]).

mod keys;
mod question;
mod store;

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use poise_input::KeyReading;
use poise_math::Point;
use poise_scene::SceneOverride;
use poise_shell::{
    AskedShortcut, Effect, Effects, KeyId, ShortcutId, ShortcutNews, ShortcutSession, ShortcutState,
};
use poise_types::StyledPart;
use tracing::info;

use crate::ShellI3;
use crate::bindings::KeyEvent;
use keys::{ConfigKeys, Keys};
pub(crate) use keys::{held, is_modifier};
use question::{Answer, Holder, Question, Questions, Row};
pub use store::FILE;
use store::Store;

/// The shortcuts that apps have.
#[derive(Debug, Default)]
pub(crate) struct AppShortcuts {
    /// The oldest first: of two that want the same keys, it has them.
    sessions: BTreeMap<ShortcutSession, Session>,
    store: Store,
    questions: Questions,
    /// The keys that are down for a shortcut.
    down: HashMap<KeyId, ShortcutId>,
}

#[derive(Debug)]
struct Session {
    app: String,
    shortcuts: Vec<Shortcut>,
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
        app: &str,
        rows: Vec<Row>,
        config: &ConfigKeys,
        fx: &mut Effects,
    ) {
        info!(app, count = rows.len(), "an app has its shortcuts");
        let shortcuts = rows.into_iter().map(|row| Shortcut {
            id: row.asked.id,
            keys: row.keys,
            state: None,
        });
        let given = Session {
            app: app.to_owned(),
            shortcuts: shortcuts.collect(),
        };
        self.sessions.insert(session, given);
        self.give_keys(config, fx);
        tell(fx, ShortcutNews::Allowed(session));
    }

    /// Decide who has which keys, and tell the apps for which that changed.
    fn give_keys(&mut self, config: &ConfigKeys, fx: &mut Effects) {
        let mut given: Vec<&Keys> = Vec::new();
        for shortcut in self.sessions.values_mut().flat_map(|s| &mut s.shortcuts) {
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
        // Who has the keys that a question names may be news.
        self.questions.refresh();
    }

    fn gone(&mut self, session: ShortcutSession, config: &ConfigKeys, fx: &mut Effects) {
        if let Some(gone) = self.sessions.remove(&session) {
            let its = |id| gone.shortcuts.iter().any(|s| s.id == id);
            release(&mut self.down, its, fx);
            self.give_keys(config, fx);
        } else if self.questions.forget(session) {
            fx.push(Effect::Redraw);
        }
    }

    fn with_keys(&self, readings: &[KeyReading]) -> Option<ShortcutId> {
        let active = || {
            let all = self.sessions.values().flat_map(|s| &s.shortcuts);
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

/// Who has `keys`, if they are not free.
fn holder(
    sessions: &BTreeMap<ShortcutSession, Session>,
    config: &ConfigKeys,
    keys: &Keys,
) -> Option<Holder> {
    if config.has(keys) {
        return Some(Holder::Config);
    }
    let has =
        |s: &Shortcut| s.state == Some(ShortcutState::Active) && s.keys.as_ref() == Some(keys);
    let mut having = sessions.values().filter(|s| s.shortcuts.iter().any(has));
    having.next().map(|s| Holder::App(s.app.clone()))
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
        if app.is_empty() {
            info!(
                "an app without a name asks for shortcuts: nobody could say later whose they are"
            );
            tell(fx, ShortcutNews::Closed(session));
            return;
        }
        let all = &mut self.app_shortcuts;
        all.store.refresh();
        let known: Vec<_> = asked.iter().map(|s| all.store.allowed(app, s)).collect();
        let allowed = known.iter().all(Option::is_some);
        let rows = asked.iter().zip(known).map(|(asked, known)| Row {
            asked: asked.clone(),
            keys: known.map_or_else(|| Keys::parse(&asked.trigger), |known| known.keys()),
        });
        let rows = rows.collect();
        if allowed {
            let config = self.config_keys();
            self.app_shortcuts.allow(session, app, rows, &config, fx);
        } else {
            info!(app, "an app asks for shortcuts");
            all.questions.ask(Question::new(session, app, rows));
            fx.push(Effect::Redraw);
        }
    }

    /// The user takes back what they allowed to `app`, or to every app.
    pub(crate) fn forget_shortcuts(&mut self, app: Option<&str>, fx: &mut Effects) {
        self.app_shortcuts.store.forget(app);
        let config = self.config_keys();
        let all = self.app_shortcuts.sessions.iter();
        let its = all.filter(|(_, s)| app.is_none_or(|app| app == s.app));
        for session in its.map(|(id, _)| *id).collect::<Vec<_>>() {
            self.app_shortcuts.gone(session, &config, fx);
            tell(fx, ShortcutNews::Closed(session));
        }
    }

    /// The reply to `PoiseInspect` of `shortcuts`: what each app may hear, and who asks now.
    pub(crate) fn inspect_shortcuts(&mut self, now_ms: u64) -> serde_json::Value {
        let AppShortcuts {
            store, questions, ..
        } = &mut self.app_shortcuts;
        store.refresh();
        let allowed: serde_json::Map<_, _> = store
            .apps()
            .iter()
            .map(|(app, shortcuts)| {
                let shortcuts = shortcuts.iter().map(|s| {
                    serde_json::json!({
                        "name": s.name,
                        "description": s.description,
                        "keys": s.keys().map(|k| k.text()),
                    })
                });
                (app.clone(), shortcuts.collect())
            })
            .collect();
        let question = questions.front().map(|q| {
            let (allow, refuse) = questions.buttons();
            serde_json::json!({
                "app": q.app,
                "can_be_answered": questions.was_read(now_ms),
                "buttons": { "allow": allow, "refuse": refuse },
            })
        });
        serde_json::json!({ "allowed": allowed, "question": question })
    }

    /// Bring the question up to date with the screen, before a frame.
    pub(crate) fn update_shortcut_question(&mut self, locked: bool) {
        if self.app_shortcuts.questions.front().is_none() {
            return;
        }
        let output = self
            .wm
            .focused_output
            .and_then(|id| self.wm.outputs.get(&id));
        let Some(output) = output.filter(|o| o.power && !locked) else {
            self.app_shortcuts.questions.start_over();
            return;
        };
        let (id, area) = (output.id, output.usable_area);
        let style = self.look.style(StyledPart::Request);
        if !self.app_shortcuts.questions.is_stale(id, area, &style) {
            return;
        }
        let config = self.config_keys();
        let AppShortcuts {
            sessions,
            questions,
            ..
        } = &mut self.app_shortcuts;
        questions.lay_out(id, area, &style, |keys| holder(sessions, &config, keys));
    }

    pub(crate) fn shortcut_question_nodes(&self) -> Vec<SceneOverride> {
        let effects = &self.wm.layer_effects;
        self.app_shortcuts
            .questions
            .nodes(|style, rect| style.glass(effects, rect.w.min(rect.h)))
    }

    /// A frame is on the screen, with the question if there is one.
    pub(crate) fn shortcut_question_presented(&mut self, now_ms: u64) {
        self.app_shortcuts.questions.presented(now_ms);
    }

    /// The session was locked or unlocked: what was read before does not count any more.
    pub(crate) fn hide_shortcut_question(&mut self) {
        self.app_shortcuts.questions.start_over();
    }

    pub(crate) fn on_shortcut_question(&self, at: Point) -> bool {
        self.app_shortcuts.questions.covers(at)
    }

    /// Whether `key` goes down for the question. The config's bindings still work, so that nobody
    /// is caught in front of it.
    pub(crate) fn shortcut_question_key(
        &mut self,
        key: &KeyEvent<'_>,
        now_ms: u64,
        fx: &mut Effects,
    ) -> bool {
        let shown = self.app_shortcuts.questions.is_shown();
        if !shown || !key.pressed || !key.from_device || key.held {
            return false;
        }
        let name = &key.readings.text.key;
        let keys = Keys::pressed(&key.readings.binding);
        let bound = keys.is_some() && self.config_binds(&key.readings.binding);
        if is_modifier(name) || bound {
            return false;
        }
        let config = self.config_keys();
        let AppShortcuts {
            sessions,
            questions,
            ..
        } = &mut self.app_shortcuts;
        let answer = questions.key(name, keys, now_ms, |keys| holder(sessions, &config, keys));
        self.answer_shortcuts(answer, fx);
        self.forget_last_press();
        true
    }

    /// Whether a press at `at` is on the question. `real`: of a mouse, which alone can answer.
    pub(crate) fn press_shortcut_question(
        &mut self,
        at: Point,
        real: bool,
        now_ms: u64,
        fx: &mut Effects,
    ) -> bool {
        let questions = &mut self.app_shortcuts.questions;
        if !questions.covers(at) {
            return false;
        }
        let answer = real.then(|| questions.button_at(at, now_ms)).flatten();
        self.answer_shortcuts(answer, fx);
        true
    }

    fn answer_shortcuts(&mut self, answer: Option<Answer>, fx: &mut Effects) {
        fx.push(Effect::Redraw);
        let Some(answer) = answer else {
            return;
        };
        let Some(Question {
            session, app, rows, ..
        }) = self.app_shortcuts.questions.take()
        else {
            return;
        };
        match answer {
            Answer::Allow => {
                self.app_shortcuts.store.allow(&app, &rows);
                let config = self.config_keys();
                self.app_shortcuts.allow(session, &app, rows, &config, fx);
            }
            Answer::Refuse => {
                info!(app, "the user refuses the shortcuts of an app");
                tell(fx, ShortcutNews::Closed(session));
            }
        }
    }

    /// Whether the config does something with this key now, also in a mode whose bindings no app
    /// was told of.
    fn config_binds(&self, readings: &[KeyReading]) -> bool {
        let mode = &self.wm.active_binding_mode;
        [true, false]
            .into_iter()
            .any(|pressed| (self.keymap.bound_reading(mode, readings, pressed, false)).is_some())
            || self.keymap.tap(mode, readings).is_some()
    }

    pub(crate) fn shortcuts_gone(&mut self, session: ShortcutSession, fx: &mut Effects) {
        let config = self.config_keys();
        self.app_shortcuts.gone(session, &config, fx);
    }

    /// The keymap changed: the config may have taken keys, or given some back.
    pub(crate) fn shortcuts_after_reload(&mut self, fx: &mut Effects) {
        let all = &self.app_shortcuts;
        if !all.sessions.is_empty() || all.questions.front().is_some() {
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
        if self.config_binds(readings) {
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
