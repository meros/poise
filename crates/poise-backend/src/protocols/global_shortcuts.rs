//! Server implementation of `poise_global_shortcuts_v1` (version 1), with which a portal registers
//! the shortcuts of apps. The shell has the keys and decides (`Event::ShortcutsAsked`); this only
//! translates between it and the client.

use std::collections::HashMap;

use poise_shell::{AskedShortcut, Event, ShortcutId, ShortcutNews, ShortcutSession, ShortcutState};
use wayland_server::backend::{ClientId, GlobalId};
use wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource};

use crate::desktop_compat::is_unsandboxed;
use crate::state::PoiseState;

pub mod generated {
    #![allow(dead_code, non_camel_case_types, unused_unsafe, unused_variables)]
    #![allow(non_upper_case_globals, non_snake_case, unused_imports)]
    #![allow(missing_docs, clippy::all)]

    use wayland_server;
    use wayland_server::protocol::*;

    pub mod __interfaces {
        use wayland_server::backend as wayland_backend;
        use wayland_server::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!(
            "../poise-wayland/protocols/poise-global-shortcuts-v1.xml"
        );
    }
    use self::__interfaces::*;

    wayland_scanner::generate_server_code!(
        "../poise-wayland/protocols/poise-global-shortcuts-v1.xml"
    );
}

use generated::poise_global_shortcut_v1::{self as shortcut, PoiseGlobalShortcutV1};
use generated::poise_global_shortcuts_manager_v1::{
    self as manager, PoiseGlobalShortcutsManagerV1,
};
use generated::poise_global_shortcuts_session_v1::{
    self as session, PoiseGlobalShortcutsSessionV1,
};

/// As many as a session can have.
const MAX_SHORTCUTS: usize = 64;

/// The sessions and shortcuts that clients have.
#[derive(Debug)]
pub struct GlobalShortcuts {
    _global: GlobalId,
    last_id: u64,
    sessions: HashMap<ShortcutSession, Session>,
    shortcuts: HashMap<ShortcutId, PoiseGlobalShortcutV1>,
}

#[derive(Debug)]
struct Session {
    resource: PoiseGlobalShortcutsSessionV1,
    app: String,
    stage: Stage,
}

#[derive(Debug)]
enum Stage {
    /// The client still adds shortcuts.
    Listing(Vec<AskedShortcut>),
    /// The shell has it.
    Bound,
    Closed,
}

impl GlobalShortcuts {
    #[must_use]
    pub fn new(display: &DisplayHandle) -> Self {
        Self {
            _global: display.create_global::<PoiseState, PoiseGlobalShortcutsManagerV1, _>(1, ()),
            last_id: 0,
            sessions: HashMap::new(),
            shortcuts: HashMap::new(),
        }
    }

    const fn next_id(&mut self) -> u64 {
        self.last_id += 1;
        self.last_id
    }
}

impl PoiseState {
    /// Tell a client what the shell says of its shortcuts.
    pub(crate) fn tell_shortcuts(&mut self, news: ShortcutNews) {
        let time = self.now_ms() as u32;
        let known = &mut self.global_shortcuts;
        match news {
            ShortcutNews::Keys {
                shortcut,
                text,
                state,
            } => {
                let state = match state {
                    ShortcutState::Active => shortcut::State::Active,
                    ShortcutState::NoKeys => shortcut::State::NoKeys,
                    ShortcutState::Taken => shortcut::State::Taken,
                };
                if let Some(resource) = known.shortcuts.get(&shortcut) {
                    resource.keys(text, state);
                }
            }
            ShortcutNews::Allowed(session) => {
                if let Some(session) = known.sessions.get(&session) {
                    session.resource.allowed();
                }
            }
            ShortcutNews::Closed(session) => {
                if let Some(session) = known.sessions.get_mut(&session) {
                    session.stage = Stage::Closed;
                    session.resource.closed();
                }
            }
            ShortcutNews::Pressed(shortcut) => {
                if let Some(resource) = known.shortcuts.get(&shortcut) {
                    resource.pressed(time);
                }
            }
            ShortcutNews::Released(shortcut) => {
                if let Some(resource) = known.shortcuts.get(&shortcut) {
                    resource.released(time);
                }
            }
        }
    }

    fn bind_shortcuts(&mut self, session: ShortcutSession, shortcuts: Vec<AskedShortcut>) {
        let Some(app) = self.global_shortcuts.sessions.get(&session) else {
            return;
        };
        let event = Event::ShortcutsAsked {
            session,
            app: app.app.clone(),
            shortcuts,
        };
        let handled = self.call_shell(|shell, me, fx| shell.event(me, &event, fx));
        if !handled.is_handled() {
            // A shell without shortcuts for apps.
            self.tell_shortcuts(ShortcutNews::Closed(session));
        }
    }
}

impl GlobalDispatch<PoiseGlobalShortcutsManagerV1, ()> for PoiseState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<PoiseGlobalShortcutsManagerV1>,
        _data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    // A sandboxed app could give itself any name here. The portal knows the real one.
    fn can_view(client: Client, _data: &()) -> bool {
        is_unsandboxed(&client)
    }
}

impl Dispatch<PoiseGlobalShortcutsManagerV1, ()> for PoiseState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &PoiseGlobalShortcutsManagerV1,
        request: manager::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let manager::Request::CreateSession { id, app_id } = request {
            let known = &mut state.global_shortcuts;
            let session = ShortcutSession(known.next_id());
            let resource = data_init.init(id, session);
            known.sessions.insert(
                session,
                Session {
                    resource,
                    app: app_id,
                    stage: Stage::Listing(Vec::new()),
                },
            );
        }
    }
}

impl Dispatch<PoiseGlobalShortcutsSessionV1, ShortcutSession> for PoiseState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &PoiseGlobalShortcutsSessionV1,
        request: session::Request,
        id: &ShortcutSession,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let known = &mut state.global_shortcuts;
        let late = "the shortcuts of this session are bound";
        match request {
            session::Request::AddShortcut {
                id: new,
                name,
                description,
                trigger,
            } => {
                let shortcut = ShortcutId(known.next_id());
                let object = data_init.init(new, shortcut);
                known.shortcuts.insert(shortcut, object);
                let Some(session) = known.sessions.get_mut(id) else {
                    return;
                };
                let Stage::Listing(list) = &mut session.stage else {
                    resource.post_error(session::Error::AlreadyBound, late);
                    return;
                };
                if list.len() >= MAX_SHORTCUTS {
                    resource.post_error(session::Error::TooMany, "too many shortcuts");
                } else if list.iter().any(|s| s.name == name) {
                    resource.post_error(session::Error::DuplicateName, "a name twice");
                } else {
                    list.push(AskedShortcut {
                        id: shortcut,
                        name,
                        description,
                        trigger,
                    });
                }
            }
            session::Request::Bind => {
                let Some(session) = known.sessions.get_mut(id) else {
                    return;
                };
                let Stage::Listing(list) = &mut session.stage else {
                    resource.post_error(session::Error::AlreadyBound, late);
                    return;
                };
                let list = std::mem::take(list);
                session.stage = Stage::Bound;
                state.bind_shortcuts(*id, list);
            }
            session::Request::Destroy => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &PoiseGlobalShortcutsSessionV1,
        id: &ShortcutSession,
    ) {
        let session = state.global_shortcuts.sessions.remove(id);
        if session.is_some_and(|s| matches!(s.stage, Stage::Bound)) {
            state.deliver(&Event::ShortcutsGone { session: *id });
        }
    }
}

impl Dispatch<PoiseGlobalShortcutV1, ShortcutId> for PoiseState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &PoiseGlobalShortcutV1,
        _request: shortcut::Request,
        _data: &ShortcutId,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &PoiseGlobalShortcutV1,
        id: &ShortcutId,
    ) {
        state.global_shortcuts.shortcuts.remove(id);
    }
}
