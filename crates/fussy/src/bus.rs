//! D-Bus for the cases: calls and signals of any service, each written down as it happens.

use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Poll, Waker};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use zbus::blocking::connection::Builder;
use zbus::blocking::{Connection, MessageIterator};
use zbus::message::Type as Kind;
use zbus::zvariant::{DynamicType, Structure, Type};
use zbus::{MatchRule, Message};

use crate::case::{Outcome, Stop};
use crate::client::Way;
use crate::record::Record;

const WHO: &str = "D-Bus";

/// Where a call goes: the service, the object, and the interface on it.
#[derive(Debug, Clone, Copy)]
pub struct Place<'a>(pub &'a str, pub &'a str, pub &'a str);

pub struct Bus {
    connection: Connection,
    record: Record,
}

impl Bus {
    /// # Errors
    /// There is no session bus.
    pub fn session(address: Option<&str>, record: Record, answer: Duration) -> Outcome<Self> {
        let made = builder(address).and_then(|b| b.method_timeout(answer).build());
        let connection =
            made.map_err(|e| Stop::NotOffered(format!("There is no session bus ({e}).")))?;
        Ok(Self { connection, record })
    }

    /// The system bus of `fussy session`, where a case plays a service of the system.
    ///
    /// # Errors
    /// There is none, or it is not such a bus: the real one is never touched.
    pub fn system(address: Option<&str>, record: Record, answer: Duration) -> Outcome<Self> {
        let no = || {
            Stop::NotOffered(
                "This case only runs in a session that `fussy session` started.".into(),
            )
        };
        let address = address.ok_or_else(no)?;
        if !names(Some(address)).iter().any(|n| n == PRIVATE) {
            return Err(no());
        }
        Self::session(Some(address), record, answer)
    }

    /// Call a method whose answer can take long, since somebody has to do something first.
    pub fn call_later<B>(&self, place: Place<'_>, method: &'static str, body: B) -> Later
    where
        B: Serialize + DynamicType + Send + 'static,
    {
        let Place(service, path, interface) = place;
        let name = short(interface, method);
        self.record
            .line(Way::Sent, WHO, &name, &shown(path, method, &body));
        let answer = Later::default();
        let into = answer.clone();
        let (connection, record) = (self.connection.clone(), self.record.clone());
        let [service, path, interface] = [service, path, interface].map(str::to_owned);
        // It ends with the connection.
        std::thread::spawn(move || {
            let of = Some(service.as_str());
            let came =
                connection.call_method(of, path.as_str(), Some(interface.as_str()), method, &body);
            let came = came.map_err(|e| e.to_string());
            // Not what is in it: it can be a password.
            let how = came.as_ref().err().map_or("answered", |_| "refused");
            let why = came.as_ref().err().cloned().unwrap_or_default();
            record.line(Way::Came, WHO, &format!("{name} {how}"), &why);
            *into.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(came);
        });
        answer
    }

    /// Call a method, and wait for its answer.
    ///
    /// # Errors
    /// The service is not there, or it answers with an error.
    pub fn call<B>(&self, place: Place<'_>, method: &str, body: &B) -> Outcome<Message>
    where
        B: Serialize + DynamicType,
    {
        let Place(service, path, interface) = place;
        let name = short(interface, method);
        self.record
            .line(Way::Sent, WHO, &name, &shown(path, method, body));
        let answer =
            self.connection
                .call_method(Some(service), path, Some(interface), method, body);
        match answer {
            Ok(message) => {
                let what = format!("{name} answered");
                self.record.line(Way::Came, WHO, &what, &body_of(&message));
                Ok(message)
            }
            Err(e) => {
                let what = format!("{name} failed");
                self.record.line(Way::Came, WHO, &what, &e.to_string());
                let gone = matches!(&e, zbus::Error::MethodError(name, _, _)
                    if name.as_str().ends_with(".ServiceUnknown") || name.as_str().ends_with(".NameHasNoOwner"));
                Err(if gone {
                    Stop::NotOffered(format!("Nothing here answers as {service}."))
                } else {
                    Stop::Failed(format!("{service} answered {method} with an error: {e}."))
                })
            }
        }
    }

    /// The connection itself, for a case that offers a service.
    #[must_use]
    pub const fn connection(&self) -> &Connection {
        &self.connection
    }

    /// Put an object on the bus, for others to call.
    ///
    /// # Errors
    /// The bus refuses.
    pub fn serve<I: zbus::object_server::Interface>(&self, path: &str, object: I) -> Outcome {
        let done = self.connection.object_server().at(path, object);
        done.map(|_| ())
            .map_err(|e| Stop::Failed(format!("The object {path} cannot be offered: {e}.")))
    }

    /// Take a name, so that others find this app.
    ///
    /// # Errors
    /// The bus refuses, or somebody has it.
    pub fn own(&self, name: &str) -> Outcome {
        let done = self.connection.request_name(name);
        done.map_err(|e| Stop::Failed(format!("The name {name} cannot be taken: {e}.")))
    }

    /// Tell everybody that something on an object of this app has changed.
    ///
    /// # Errors
    /// The bus has closed the connection.
    pub fn tell<B>(&self, path: &str, interface: &str, signal: &str, body: &B) -> Outcome
    where
        B: Serialize + DynamicType,
    {
        let name = short(interface, signal);
        self.record
            .line(Way::Sent, WHO, &name, &shown(path, signal, body));
        let done = self
            .connection
            .emit_signal(None::<&str>, path, interface, signal, body);
        done.map_err(|e| Stop::Failed(format!("The signal {name} cannot be sent: {e}.")))
    }

    /// Hear the signals of an interface from now on.
    ///
    /// # Errors
    /// The bus refuses.
    pub fn listen(&self, service: &str, interface: &str) -> Outcome<Signals> {
        let broken = |e: zbus::Error| Stop::Failed(format!("The bus refuses a rule: {e}."));
        let rule = MatchRule::builder()
            .msg_type(Kind::Signal)
            .sender(service.to_owned())
            .and_then(|r| r.interface(interface.to_owned()))
            .map_err(broken)?
            .build();
        let signals = MessageIterator::for_match_rule(rule, &self.connection, Some(256));
        let signals = signals.map_err(broken)?;
        let heard = Signals::default();
        let (into, record) = (heard.clone(), self.record.clone());
        // It ends with the connection.
        std::thread::spawn(move || {
            for message in signals.flatten() {
                let header = message.header();
                let member = header.member().map(ToString::to_string).unwrap_or_default();
                let from = header.interface().map(ToString::to_string);
                let what = short(&from.unwrap_or_default(), &member);
                record.line(Way::Came, WHO, &what, &body_of(&message));
                into.0
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push((member, message));
            }
        });
        Ok(heard)
    }
}

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.connection.clone().close();
    }
}

/// Who has this name on a system bus says that the bus is made up, and belongs to `fussy session`.
pub const PRIVATE: &str = "io.github.meros.Fussy.Private";

/// An answer that is on its way: the message, or why there is none.
#[derive(Clone, Default)]
pub struct Later(Arc<Mutex<Option<Result<Message, String>>>>);

impl Later {
    #[must_use]
    pub fn get(&self) -> Option<Result<Message, String>> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// The answer to a call, which is only known later. Who serves the call awaits it.
#[derive(Clone, Default)]
pub struct Promise(Arc<Mutex<(Option<bool>, Option<Waker>)>>);

impl Promise {
    pub fn keep(&self, answer: bool) {
        let mut slot = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        slot.0 = Some(answer);
        if let Some(waker) = slot.1.take() {
            waker.wake();
        }
    }

    pub async fn kept(&self) -> bool {
        std::future::poll_fn(|cx| {
            let mut slot = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            slot.1 = Some(cx.waker().clone());
            slot.0.map_or(Poll::Pending, Poll::Ready)
        })
        .await
    }
}

/// The signals that came, oldest first.
#[derive(Clone, Default)]
pub struct Signals(Arc<Mutex<Vec<(String, Message)>>>);

impl Signals {
    /// The bodies of the signals called `member` that have the form `T`.
    #[must_use]
    pub fn all<T>(&self, member: &str) -> Vec<T>
    where
        T: for<'d> Deserialize<'d> + Type,
    {
        let heard = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let named = heard.iter().filter(|(name, _)| name == member);
        named
            .filter_map(|(_, m)| m.body().deserialize().ok())
            .collect()
    }
}

/// To the bus at `address`, or the session bus of the environment.
fn builder(address: Option<&str>) -> zbus::Result<Builder<'_>> {
    address.map_or_else(Builder::session, Builder::address)
}

/// The names on the session bus that are taken or can be started. Starts nothing.
#[must_use]
pub fn names(address: Option<&str>) -> Vec<String> {
    let ask = || -> zbus::Result<Vec<String>> {
        let bus = builder(address)?
            .method_timeout(Duration::from_secs(2))
            .build()?;
        let mut all = Vec::new();
        for method in ["ListNames", "ListActivatableNames"] {
            let place = "org.freedesktop.DBus";
            let answer = bus.call_method(
                Some(place),
                "/org/freedesktop/DBus",
                Some(place),
                method,
                &(),
            )?;
            all.extend(answer.body().deserialize::<Vec<String>>()?);
        }
        Ok(all)
    };
    ask().unwrap_or_default()
}

/// `org.freedesktop.Notifications.Notify` is `Notifications.Notify`: the rest is the same everywhere.
fn short(interface: &str, member: &str) -> String {
    let last = interface.rsplit('.').next().unwrap_or(interface);
    format!("{last}.{member}")
}

fn shown<B: Serialize + DynamicType>(path: &str, method: &str, body: &B) -> String {
    let message = Message::method_call(path, method).and_then(|m| m.build(body));
    message.map(|m| body_of(&m)).unwrap_or_default()
}

/// What a message carries, cut to a length that somebody reads.
fn body_of(message: &Message) -> String {
    let body = message.body();
    // A picture as text would be megabytes.
    if body.len() > 64 * 1024 {
        return format!("[{} bytes]", body.len());
    }
    let Ok(all) = body.deserialize::<Structure<'_>>() else {
        return String::new();
    };
    let text = all.to_string();
    if text.chars().count() <= 300 {
        return text;
    }
    let start: String = text.chars().take(300).collect();
    format!("{start}…")
}
