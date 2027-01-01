//! The side of Poise: `poise_global_shortcuts_v1`.
//!
//! D-Bus calls send requests from their own threads. One thread reads the events and passes them on
//! ([`Queue::run`]).

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_channel::{Receiver, Sender};
use tracing::info;
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};
use zbus::zvariant::OwnedObjectPath;

use crate::dbus::Bus;

mod generated {
    #![allow(dead_code, non_camel_case_types, unused_unsafe, unused_variables)]
    #![allow(non_upper_case_globals, non_snake_case, unused_imports)]
    #![allow(missing_docs, clippy::all)]

    use wayland_client;
    use wayland_client::protocol::*;

    pub mod __interfaces {
        use wayland_client::backend as wayland_backend;
        use wayland_client::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!(
            "../poise-wayland/protocols/poise-global-shortcuts-v1.xml"
        );
    }
    use self::__interfaces::*;

    wayland_scanner::generate_client_code!(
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

/// A shortcut as an app asks for it.
#[derive(Debug, Clone)]
pub struct Wish {
    pub name: String,
    pub description: String,
    pub trigger: String,
}

/// A shortcut that works.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bound {
    pub name: String,
    pub description: String,
    /// Its keys, for people.
    pub keys: String,
}

/// The shortcuts of an app: what it asked for, and how that stands.
pub struct Shortcuts {
    /// The session on D-Bus.
    pub path: OwnedObjectPath,
    state: Mutex<State>,
}

struct State {
    session: Option<PoiseGlobalShortcutsSessionV1>,
    list: Vec<(Wish, PoiseGlobalShortcutV1)>,
    /// The keys of each, while it works.
    keys: Vec<Option<String>>,
    /// Who waits for the user's answer.
    waits: Option<Sender<bool>>,
    /// What the app was last told.
    told: Vec<Bound>,
}

impl Shortcuts {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Those that work now.
    pub fn bound(&self) -> Vec<Bound> {
        self.state().bound()
    }

    /// Give them back. Poise forgets a question that waits.
    pub fn end(&self) {
        let mut state = self.state();
        for (_, shortcut) in state.list.drain(..) {
            shortcut.destroy();
        }
        if let Some(session) = state.session.take()
            && let Some(connection) = session.backend().upgrade()
        {
            session.destroy();
            let _ = Connection::from_backend(connection).flush();
        }
        state.keys.clear();
        // Whoever waits hears that nobody answers any more.
        state.waits = None;
    }
}

impl State {
    fn bound(&self) -> Vec<Bound> {
        let all = self.list.iter().zip(&self.keys);
        all.filter_map(|((wish, _), keys)| {
            Some(Bound {
                name: wish.name.clone(),
                description: wish.description.clone(),
                keys: keys.clone()?,
            })
        })
        .collect()
    }
}

/// Poise, for the D-Bus side.
#[derive(Clone)]
pub struct Poise {
    connection: Connection,
    manager: PoiseGlobalShortcutsManagerV1,
    handle: QueueHandle<Events>,
}

impl Poise {
    /// Ask for `wishes` in the name of `app`. The receiver gets the user's answer, or nothing when
    /// the shortcuts end first.
    pub fn ask(
        &self,
        path: OwnedObjectPath,
        app: &str,
        wishes: Vec<Wish>,
    ) -> (Arc<Shortcuts>, Receiver<bool>) {
        let (answer, answered) = async_channel::bounded(1);
        let shortcuts = Arc::new(Shortcuts {
            path,
            state: Mutex::new(State {
                session: None,
                keys: vec![None; wishes.len()],
                list: Vec::new(),
                waits: Some(answer),
                told: Vec::new(),
            }),
        });
        {
            // Held until all is there: an answer waits for it.
            let mut state = shortcuts.state();
            let session =
                (self.manager).create_session(app.to_owned(), &self.handle, shortcuts.clone());
            for (index, wish) in wishes.into_iter().enumerate() {
                let object = session.add_shortcut(
                    wish.name.clone(),
                    wish.description.clone(),
                    wish.trigger.clone(),
                    &self.handle,
                    (shortcuts.clone(), index),
                );
                state.list.push((wish, object));
            }
            session.bind();
            state.session = Some(session);
        }
        let _ = self.connection.flush();
        (shortcuts, answered)
    }
}

/// The events of Poise.
pub struct Queue(EventQueue<Events>);

pub struct Events {
    bus: Option<Bus>,
}

/// Connect to the Poise of `WAYLAND_DISPLAY`.
///
/// # Errors
/// There is none, or it does not have the protocol.
pub fn connect() -> Result<(Poise, Queue), Box<dyn std::error::Error>> {
    let connection = Connection::connect_to_env()?;
    let (globals, queue) = registry_queue_init::<Events>(&connection)?;
    let handle = queue.handle();
    let manager = globals
        .bind(&handle, 1..=1, ())
        .map_err(|_| "this compositor has no poise_global_shortcuts_v1")?;
    let poise = Poise {
        connection,
        manager,
        handle,
    };
    Ok((poise, Queue(queue)))
}

impl Queue {
    /// Pass events on until the session ends.
    ///
    /// # Errors
    /// The connection broke.
    pub fn run(&mut self, bus: Bus) -> Result<(), Box<dyn std::error::Error>> {
        let mut events = Events { bus: Some(bus) };
        loop {
            self.0.blocking_dispatch(&mut events)?;
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for Events {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<PoiseGlobalShortcutsManagerV1, ()> for Events {
    fn event(
        _: &mut Self,
        _: &PoiseGlobalShortcutsManagerV1,
        _: manager::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<PoiseGlobalShortcutsSessionV1, Arc<Shortcuts>> for Events {
    fn event(
        events: &mut Self,
        _: &PoiseGlobalShortcutsSessionV1,
        event: session::Event,
        shortcuts: &Arc<Shortcuts>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            // Again after Poise was replaced: news only when a key is another.
            session::Event::Allowed => {
                let mut state = shortcuts.state();
                match state.waits.take() {
                    Some(waits) => {
                        state.told = state.bound();
                        let _ = waits.try_send(true);
                    }
                    None => events.tell_changes(shortcuts, &mut state),
                }
            }
            session::Event::Closed => {
                info!(session = %shortcuts.path, "Poise closed the shortcuts");
                let waits = shortcuts.state().waits.take();
                let asked = waits.is_some();
                if let Some(waits) = waits {
                    let _ = waits.try_send(false);
                }
                shortcuts.end();
                if !asked && let Some(bus) = &events.bus {
                    bus.closed(&shortcuts.path);
                }
            }
        }
    }
}

impl Events {
    /// Tell the app when its shortcuts have other keys than it knows.
    fn tell_changes(&self, shortcuts: &Shortcuts, state: &mut State) {
        let now = state.bound();
        if state.told != now {
            if let Some(bus) = &self.bus {
                bus.changed(&shortcuts.path, &now);
            }
            state.told = now;
        }
    }
}

impl Dispatch<PoiseGlobalShortcutV1, (Arc<Shortcuts>, usize)> for Events {
    fn event(
        events: &mut Self,
        _: &PoiseGlobalShortcutV1,
        event: shortcut::Event,
        (shortcuts, index): &(Arc<Shortcuts>, usize),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut state = shortcuts.state();
        let (time, down) = match event {
            shortcut::Event::Keys { text, state: works } => {
                let works = works == WEnum::Value(shortcut::State::Active);
                if let Some(keys) = state.keys.get_mut(*index) {
                    *keys = works.then_some(text);
                }
                if state.waits.is_none() {
                    events.tell_changes(shortcuts, &mut state);
                }
                return;
            }
            shortcut::Event::Pressed { time } => (time, true),
            shortcut::Event::Released { time } => (time, false),
        };
        if let Some((wish, _)) = state.list.get(*index)
            && let Some(bus) = &events.bus
        {
            bus.activated(&shortcuts.path, &wish.name, u64::from(time), down);
        }
    }
}
