//! `poise_global_shortcuts_v1`: a portal registers the shortcuts of apps, which work without focus.

use std::collections::BTreeMap;

use poise_types::{AskedShortcut, ShortcutId, ShortcutNews, ShortcutSession, ShortcutState};
use wayland_server::{DataInit, Resource};

use crate::dispatch::{Audience, Call, Global, Host, Interface, Plain};
use crate::{ClientEvent, Clients, ShellEvent};

/// The names that the protocol gives its objects.
pub(crate) mod wire {
    pub use crate::own::global_shortcuts::{
        poise_global_shortcut_v1::{self, PoiseGlobalShortcutV1},
        poise_global_shortcuts_manager_v1::{self, PoiseGlobalShortcutsManagerV1},
        poise_global_shortcuts_session_v1::{self, PoiseGlobalShortcutsSessionV1},
    };
}

/// As many as a session can have.
const MAX_SHORTCUTS: usize = 64;

/// The sessions and their shortcuts.
#[derive(Debug, Default)]
pub(crate) struct Shortcuts {
    /// The number that a session or a shortcut got last.
    last: u64,
    sessions: BTreeMap<ShortcutSession, Session>,
    shortcuts: BTreeMap<ShortcutId, wire::PoiseGlobalShortcutV1>,
}

#[derive(Debug)]
struct Session {
    object: wire::PoiseGlobalShortcutsSessionV1,
    app: String,
    stage: Stage,
}

#[derive(Debug)]
enum Stage {
    /// The app still adds shortcuts.
    Listing(Vec<AskedShortcut>),
    /// The host was asked.
    Bound,
    /// The host said that it is over.
    Closed,
}

impl Shortcuts {
    const fn next(&mut self) -> u64 {
        self.last += 1;
        self.last
    }
}

impl<H> Clients<H> {
    /// An app hears `news` of its shortcuts. Nothing happens when it gave them back.
    pub fn tell_shortcuts(&mut self, news: ShortcutNews, now_ms: u64) {
        // The protocol's clock: it starts again after 49 days.
        let time = now_ms as u32;
        let Shortcuts {
            sessions,
            shortcuts,
            ..
        } = &mut self.shortcuts;
        match news {
            ShortcutNews::Keys {
                shortcut,
                text,
                state,
            } => {
                use wire::poise_global_shortcut_v1::State;
                let state = match state {
                    ShortcutState::Active => State::Active,
                    ShortcutState::NoKeys => State::NoKeys,
                    ShortcutState::Taken => State::Taken,
                };
                if let Some(object) = shortcuts.get(&shortcut) {
                    object.keys(text, state);
                }
            }
            ShortcutNews::Allowed(session) => {
                if let Some(session) = sessions.get(&session) {
                    session.object.allowed();
                }
            }
            ShortcutNews::Closed(session) => {
                if let Some(session) = sessions.get_mut(&session) {
                    session.stage = Stage::Closed;
                    session.object.closed();
                }
            }
            ShortcutNews::Pressed(shortcut) => {
                if let Some(object) = shortcuts.get(&shortcut) {
                    object.pressed(time);
                }
            }
            ShortcutNews::Released(shortcut) => {
                if let Some(object) = shortcuts.get(&shortcut) {
                    object.released(time);
                }
            }
        }
    }
}

impl Global for wire::PoiseGlobalShortcutsManagerV1 {
    const VERSION: u32 = 1;
    /// An app in a sandbox could give itself any name here. The portal knows the real one.
    const AUDIENCE: Audience = Audience::Trusted;
}

impl Interface for wire::PoiseGlobalShortcutsManagerV1 {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::poise_global_shortcuts_manager_v1::Request;
        if let Request::CreateSession { id, app_id } = request {
            let all = &mut call.clients.shortcuts;
            let session = ShortcutSession(all.next());
            let made = Session {
                object: H::init(new, id, session),
                app: app_id,
                stage: Stage::Listing(Vec::new()),
            };
            all.sessions.insert(session, made);
        }
        None
    }
}

impl Interface for wire::PoiseGlobalShortcutsSessionV1 {
    type Data = ShortcutSession;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::poise_global_shortcuts_session_v1::{Error, Request};
        if let Request::Destroy = request {
            return None;
        }
        let session = *call.data;
        let all = &mut call.clients.shortcuts;
        let number = all.next();
        let Session { app, stage, .. } = all.sessions.get_mut(&session)?;
        let Stage::Listing(list) = stage else {
            let wrong = "the shortcuts of this session are bound";
            call.object.post_error(Error::AlreadyBound, wrong);
            return None;
        };
        match request {
            Request::AddShortcut {
                id,
                name,
                description,
                trigger,
            } => {
                if list.len() >= MAX_SHORTCUTS {
                    call.object.post_error(Error::TooMany, "too many shortcuts");
                    return None;
                }
                if list.iter().any(|s| s.name == name) {
                    call.object.post_error(Error::DuplicateName, "a name twice");
                    return None;
                }
                let shortcut = ShortcutId(number);
                list.push(AskedShortcut {
                    id: shortcut,
                    name,
                    description,
                    trigger,
                });
                all.shortcuts.insert(shortcut, H::init(new, id, shortcut));
                None
            }
            Request::Bind => {
                let shortcuts = std::mem::take(list);
                let app = app.clone();
                *stage = Stage::Bound;
                let asked = ShellEvent::ShortcutsAsked {
                    session,
                    app,
                    shortcuts,
                };
                Some(asked.into())
            }
            Request::Destroy => None,
        }
    }

    fn gone<H: Host>(
        clients: &mut Clients<H>,
        _: &Self,
        &session: &ShortcutSession,
    ) -> Option<ClientEvent> {
        let gone = clients.shortcuts.sessions.remove(&session)?;
        let bound = matches!(gone.stage, Stage::Bound);
        bound.then(|| ShellEvent::ShortcutsGone { session }.into())
    }
}

/// The app can destroy the object of a shortcut and keep the shortcut.
impl Interface for wire::PoiseGlobalShortcutV1 {
    type Data = ShortcutId;

    fn request<H: Host>(
        _: Call<'_, Self, H>,
        _: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        None
    }

    fn gone<H: Host>(
        clients: &mut Clients<H>,
        _: &Self,
        shortcut: &ShortcutId,
    ) -> Option<ClientEvent> {
        clients.shortcuts.shortcuts.remove(shortcut);
        None
    }
}
