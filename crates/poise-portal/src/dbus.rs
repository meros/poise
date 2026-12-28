//! The side of xdg-desktop-portal: `org.freedesktop.impl.portal.GlobalShortcuts`, with a session
//! object for each app and a request object for each call that waits.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tracing::{info, warn};
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};
use zbus::{ObjectServer, blocking, fdo, interface};

use crate::wayland::{Bound, Poise, Shortcuts, Wish};

const NAME: &str = "org.freedesktop.impl.portal.desktop.poise";
const PATH: &str = "/org/freedesktop/portal/desktop";

type Details = HashMap<String, OwnedValue>;
/// A shortcut on the bus: its name and what is known of it.
type Listed = Vec<(String, HashMap<String, Value<'static>>)>;
type Answer = (u32, HashMap<String, Value<'static>>);

/// The response codes of a request.
const DONE: u32 = 0;
const CANCELLED: u32 = 1;
const FAILED: u32 = 2;

/// The sessions by their paths. A session has shortcuts once the app has asked for some.
#[derive(Clone, Default)]
struct Sessions(Arc<Mutex<HashMap<OwnedObjectPath, App>>>);

struct App {
    id: String,
    shortcuts: Option<Arc<Shortcuts>>,
}

impl Sessions {
    fn lock(&self) -> MutexGuard<'_, HashMap<OwnedObjectPath, App>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Forget a session and give its shortcuts back.
    fn end(&self, path: &OwnedObjectPath) {
        let app = self.lock().remove(path);
        if let Some(shortcuts) = app.and_then(|app| app.shortcuts) {
            shortcuts.end();
        }
    }
}

struct GlobalShortcuts {
    poise: Poise,
    sessions: Sessions,
}

fn listed(bound: &[Bound]) -> Listed {
    let details = |b: &Bound| {
        HashMap::from([
            ("description".to_owned(), Value::from(b.description.clone())),
            (
                "trigger_description".to_owned(),
                Value::from(b.keys.clone()),
            ),
        ])
    };
    bound.iter().map(|b| (b.name.clone(), details(b))).collect()
}

fn answer(bound: &[Bound]) -> Answer {
    let shortcuts = Value::from(listed(bound));
    (DONE, HashMap::from([("shortcuts".to_owned(), shortcuts)]))
}

fn text(details: &Details, key: &str) -> String {
    let value = details.get(key).and_then(|v| v.downcast_ref::<&str>().ok());
    value.unwrap_or_default().to_owned()
}

#[interface(name = "org.freedesktop.impl.portal.GlobalShortcuts")]
impl GlobalShortcuts {
    async fn create_session(
        &self,
        _handle: ObjectPath<'_>,
        session_handle: OwnedObjectPath,
        app_id: String,
        _options: Details,
        #[zbus(object_server)] server: &ObjectServer,
    ) -> fdo::Result<Answer> {
        let session = Session {
            path: session_handle.clone(),
            sessions: self.sessions.clone(),
        };
        if !server.at(&session_handle, session).await? {
            warn!(%session_handle, "this session exists already");
            return Ok((FAILED, HashMap::new()));
        }
        info!(app = app_id, "a session for shortcuts");
        let app = App {
            id: app_id,
            shortcuts: None,
        };
        self.sessions.lock().insert(session_handle, app);
        Ok((DONE, HashMap::new()))
    }

    async fn bind_shortcuts(
        &self,
        handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        shortcuts: Vec<(String, Details)>,
        _parent_window: String,
        _options: Details,
        #[zbus(object_server)] server: &ObjectServer,
    ) -> fdo::Result<Answer> {
        let wishes = shortcuts.into_iter().map(|(name, details)| Wish {
            description: text(&details, "description"),
            trigger: text(&details, "preferred_trigger"),
            name,
        });
        let answered = {
            let mut sessions = self.sessions.lock();
            // The portal lets an app ask once in a session.
            let app = sessions.get_mut(&session_handle);
            let Some(app) = app.filter(|app| app.shortcuts.is_none()) else {
                return Ok((FAILED, HashMap::new()));
            };
            let (shortcuts, answered) =
                (self.poise).ask(session_handle.clone(), &app.id, wishes.collect());
            app.shortcuts = Some(shortcuts);
            answered
        };
        // The app may take its question back.
        let request = Request {
            session: session_handle.clone(),
            sessions: self.sessions.clone(),
        };
        let cancellable = server.at(&handle, request).await?;
        let allowed = answered.recv().await;
        if cancellable {
            let _ = server.remove::<Request, _>(&handle).await;
        }
        if allowed != Ok(true) {
            if let Some(app) = self.sessions.lock().get_mut(&session_handle) {
                app.shortcuts = None;
            }
            return Ok((CANCELLED, HashMap::new()));
        }
        Ok(answer(&self.bound(&session_handle)))
    }

    /// Before an app has asked, none: Poise gives it back what it had as soon as it does, without
    /// a question.
    fn list_shortcuts(&self, _handle: ObjectPath<'_>, session_handle: OwnedObjectPath) -> Answer {
        answer(&self.bound(&session_handle))
    }

    #[zbus(signal)]
    async fn activated(
        emitter: &SignalEmitter<'_>,
        session_handle: &ObjectPath<'_>,
        shortcut_id: &str,
        timestamp: u64,
        options: HashMap<&str, Value<'_>>,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn deactivated(
        emitter: &SignalEmitter<'_>,
        session_handle: &ObjectPath<'_>,
        shortcut_id: &str,
        timestamp: u64,
        options: HashMap<&str, Value<'_>>,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn shortcuts_changed(
        emitter: &SignalEmitter<'_>,
        session_handle: &ObjectPath<'_>,
        shortcuts: Listed,
    ) -> zbus::Result<()>;

    /// Version 2 has `ConfigureShortcuts`, a settings window that Poise does not have.
    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        1
    }
}

impl GlobalShortcuts {
    fn bound(&self, session: &OwnedObjectPath) -> Vec<Bound> {
        let sessions = self.sessions.lock();
        let shortcuts = sessions.get(session).and_then(|app| app.shortcuts.as_ref());
        shortcuts.map(|s| s.bound()).unwrap_or_default()
    }
}

struct Session {
    path: OwnedObjectPath,
    sessions: Sessions,
}

#[interface(name = "org.freedesktop.impl.portal.Session")]
impl Session {
    async fn close(&self, #[zbus(object_server)] server: &ObjectServer) {
        self.sessions.end(&self.path);
        let _ = server.remove::<Self, _>(&self.path).await;
    }

    #[zbus(signal)]
    async fn closed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        1
    }
}

/// A question that the user has not answered yet.
struct Request {
    session: OwnedObjectPath,
    sessions: Sessions,
}

#[interface(name = "org.freedesktop.impl.portal.Request")]
impl Request {
    fn close(&self) {
        let sessions = self.sessions.lock();
        let shortcuts = sessions
            .get(&self.session)
            .and_then(|a| a.shortcuts.clone());
        drop(sessions);
        if let Some(shortcuts) = shortcuts {
            shortcuts.end();
        }
    }
}

/// The bus, for the Wayland side.
pub struct Bus {
    connection: blocking::Connection,
    sessions: Sessions,
}

/// Take the name that xdg-desktop-portal looks for.
///
/// # Errors
/// There is no session bus, or another program has the name.
pub fn serve(poise: Poise) -> zbus::Result<Bus> {
    let sessions = Sessions::default();
    let portal = GlobalShortcuts {
        poise,
        sessions: sessions.clone(),
    };
    let connection = blocking::connection::Builder::session()?
        .serve_at(PATH, portal)?
        .name(NAME)?
        .build()?;
    Ok(Bus {
        connection,
        sessions,
    })
}

impl Bus {
    fn emitter<'a>(
        &self,
        path: impl TryInto<ObjectPath<'a>, Error: Into<zbus::Error>>,
    ) -> Option<SignalEmitter<'a>> {
        SignalEmitter::new(self.connection.inner(), path).ok()
    }

    /// A shortcut went down or came up.
    pub fn activated(&self, session: &OwnedObjectPath, name: &str, time: u64, down: bool) {
        let Some(emitter) = self.emitter(PATH) else {
            return;
        };
        let none = HashMap::new();
        let sent = zbus::block_on(async {
            if down {
                GlobalShortcuts::activated(&emitter, session, name, time, none).await
            } else {
                GlobalShortcuts::deactivated(&emitter, session, name, time, none).await
            }
        });
        if let Err(err) = sent {
            warn!("cannot tell the app: {err}");
        }
    }

    /// The shortcuts have other keys now.
    pub fn changed(&self, session: &OwnedObjectPath, bound: &[Bound]) {
        if let Some(emitter) = self.emitter(PATH) {
            let sent = GlobalShortcuts::shortcuts_changed(&emitter, session, listed(bound));
            if let Err(err) = zbus::block_on(sent) {
                warn!("cannot tell the app: {err}");
            }
        }
    }

    /// The user took the shortcuts back.
    pub fn closed(&self, session: &OwnedObjectPath) {
        self.sessions.end(session);
        if let Some(emitter) = self.emitter(session.as_ref()) {
            let _ = zbus::block_on(Session::closed(&emitter));
        }
        let _ = self
            .connection
            .object_server()
            .remove::<Session, _>(session);
    }
}
