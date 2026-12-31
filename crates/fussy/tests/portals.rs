//! The cases about portals, against a made-up one that answers at once: as it should, and not.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use fussy::private_bus::PrivateBus;
use fussy::run::{Report, Verdict};
use zbus::blocking::{Connection, connection::Builder};
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{Fd, ObjectPath, OwnedObjectPath, OwnedValue, Value};

use common::{LONG, act, is, options};

mod common;

const AT: &str = "/org/freedesktop/portal/desktop";

type Options = HashMap<String, OwnedValue>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fault {
    None,
    /// It answers a dialog that was cancelled as if a file was chosen.
    NeverCancelled,
    /// It says that a colour scheme is 7.
    OddScheme,
    /// It does not say when the keys come up.
    KeyStaysDown,
}

/// What `Request.Response` says: a code and the results.
async fn respond(to: &SignalEmitter<'_>, code: u32, results: &[(&str, Value<'_>)]) {
    let results: HashMap<&str, &Value<'_>> = results.iter().map(|(k, v)| (*k, v)).collect();
    let request = "/org/freedesktop/portal/desktop/request/test";
    let of = "org.freedesktop.portal.Request";
    let to = to.connection();
    to.emit_signal(None::<&str>, request, of, "Response", &(code, results))
        .await
        .unwrap();
}

fn request() -> OwnedObjectPath {
    ObjectPath::from_static_str_unchecked("/org/freedesktop/portal/desktop/request/test").into()
}

struct Files(Fault, Arc<Mutex<u32>>);

#[zbus::interface(name = "org.freedesktop.portal.FileChooser")]
impl Files {
    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        4
    }
    async fn open_file(
        &self,
        #[zbus(signal_emitter)] to: SignalEmitter<'_>,
        _parent: String,
        _title: String,
        _options: Options,
    ) -> OwnedObjectPath {
        let first = {
            let mut times = self.1.lock().unwrap();
            *times += 1;
            *times == 1
        };
        if first || self.0 == Fault::NeverCancelled {
            respond(&to, 0, &[("uris", vec!["file:///tmp/a%20file"].into())]).await;
        } else {
            respond(&to, 1, &[]).await;
        }
        request()
    }
}

struct Look(Fault);

#[zbus::interface(name = "org.freedesktop.portal.Settings")]
impl Look {
    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        2
    }
    fn read_all(&self, _names: Vec<String>) -> HashMap<String, Options> {
        let accent = Value::from((0.2, 0.4, 0.9));
        let look = HashMap::from([
            ("color-scheme".to_owned(), self.scheme()),
            ("accent-color".to_owned(), accent.try_to_owned().unwrap()),
        ]);
        HashMap::from([("org.freedesktop.appearance".to_owned(), look)])
    }
    fn read(&self, of: &str, _name: &str) -> zbus::fdo::Result<OwnedValue> {
        if of != "org.freedesktop.appearance" {
            return Err(zbus::fdo::Error::Failed("no such setting".into()));
        }
        // Twice in a value, as the real one does.
        let twice = Value::Value(Box::new(self.scheme().into()));
        Ok(twice.try_to_owned().unwrap())
    }
}

impl Look {
    fn scheme(&self) -> OwnedValue {
        let scheme = if self.0 == Fault::OddScheme { 7_u32 } else { 1 };
        OwnedValue::from(scheme)
    }
}

/// The dialogs that only have to be allowed.
struct Shortcuts(Fault);

#[zbus::interface(name = "org.freedesktop.portal.GlobalShortcuts")]
impl Shortcuts {
    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        1
    }
    async fn create_session(
        &self,
        #[zbus(signal_emitter)] to: SignalEmitter<'_>,
        _options: Options,
    ) -> OwnedObjectPath {
        let session = "/org/freedesktop/portal/desktop/session/test";
        respond(&to, 0, &[("session_handle", session.into())]).await;
        request()
    }
    async fn bind_shortcuts(
        &self,
        #[zbus(signal_emitter)] to: SignalEmitter<'_>,
        session: ObjectPath<'_>,
        _all: Vec<(String, Options)>,
        _parent: String,
        _options: Options,
    ) -> OwnedObjectPath {
        respond(&to, 0, &[]).await;
        let none = HashMap::new();
        Self::activated(&to, session.clone(), "talk", 1, none.clone())
            .await
            .unwrap();
        if self.0 != Fault::KeyStaysDown {
            Self::deactivated(&to, session, "talk", 2, none)
                .await
                .unwrap();
        }
        request()
    }
    #[zbus(signal)]
    async fn activated(
        to: &SignalEmitter<'_>,
        session: ObjectPath<'_>,
        id: &str,
        time: u64,
        options: HashMap<String, Value<'_>>,
    ) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn deactivated(
        to: &SignalEmitter<'_>,
        session: ObjectPath<'_>,
        id: &str,
        time: u64,
        options: HashMap<String, Value<'_>>,
    ) -> zbus::Result<()>;
}

struct Background;

#[zbus::interface(name = "org.freedesktop.portal.Background")]
impl Background {
    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        2
    }
    async fn request_background(
        &self,
        #[zbus(signal_emitter)] to: SignalEmitter<'_>,
        _parent: String,
        _options: Options,
    ) -> OwnedObjectPath {
        let results = [("background", true.into()), ("autostart", false.into())];
        respond(&to, 0, &results).await;
        request()
    }
}

struct Awake;

#[zbus::interface(name = "org.freedesktop.portal.Inhibit")]
impl Awake {
    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        3
    }
    fn inhibit(&self, _window: &str, flags: u32, _options: Options) -> OwnedObjectPath {
        assert_eq!(flags, 8);
        request()
    }
}

struct Request;

#[zbus::interface(name = "org.freedesktop.portal.Request")]
impl Request {
    fn close(&self) {}
}

struct Opens;

#[zbus::interface(name = "org.freedesktop.portal.OpenURI")]
impl Opens {
    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        4
    }
    async fn open_file(
        &self,
        #[zbus(signal_emitter)] to: SignalEmitter<'_>,
        _parent: String,
        _file: Fd<'_>,
        _options: Options,
    ) -> OwnedObjectPath {
        respond(&to, 0, &[]).await;
        request()
    }
}

fn portal(bus: &PrivateBus, fault: Fault) -> Connection {
    Builder::address(&*bus.address)
        .and_then(|b| b.serve_at(AT, Files(fault, Arc::default())))
        .and_then(|b| b.serve_at(AT, Look(fault)))
        .and_then(|b| b.serve_at(AT, Shortcuts(fault)))
        .and_then(|b| b.serve_at(AT, Background))
        .and_then(|b| b.serve_at(AT, Awake))
        .and_then(|b| b.serve_at(AT, Opens))
        .and_then(|b| b.serve_at(request().as_str().to_owned(), Request))
        .and_then(|b| b.name("org.freedesktop.portal.Desktop"))
        .and_then(Builder::build)
        .expect("a portal")
}

fn try_out(name: &str, fault: Fault) -> Report {
    let bus = PrivateBus::start().expect("a bus");
    let _portal = portal(&bus, fault);
    let person = if fault == Fault::KeyStaysDown {
        Duration::from_secs(1)
    } else {
        LONG
    };
    act(name, &options(&bus, person, LONG))
}

#[test]
fn a_file_is_chosen_and_the_next_one_is_not() {
    is(&try_out("portal-files", Fault::None), Verdict::Passed);
    let wrong = try_out("portal-files", Fault::NeverCancelled);
    is(&wrong, Verdict::Failed);
}

#[test]
fn the_look_of_the_desktop_is_told() {
    is(&try_out("portal-settings", Fault::None), Verdict::Passed);
    is(
        &try_out("portal-settings", Fault::OddScheme),
        Verdict::Failed,
    );
}

#[test]
fn a_shortcut_goes_down_and_comes_up() {
    is(&try_out("portal-shortcuts", Fault::None), Verdict::Passed);
    // Nobody can tell this from a person who does not let go.
    let stays = try_out("portal-shortcuts", Fault::KeyStaysDown);
    is(&stays, Verdict::NeedsPerson);
}

#[test]
fn the_small_wishes_are_answered() {
    is(&try_out("portal-background", Fault::None), Verdict::Passed);
    is(&try_out("portal-inhibit", Fault::None), Verdict::Passed);
    // Which app shows the file needs eyes.
    is(&try_out("portal-open", Fault::None), Verdict::NeedsPerson);
}

#[test]
fn a_part_that_the_portal_lacks_is_not_offered() {
    for name in ["portal-screenshot", "portal-screencast"] {
        is(&try_out(name, Fault::None), Verdict::NotOffered);
    }
}
