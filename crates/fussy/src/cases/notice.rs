//! What the cases about notifications have in common.

use std::collections::HashMap;
use std::time::Duration;

use zbus::zvariant::Value;

use crate::bus::{Bus, Place};
use crate::case::{Outcome, Stop};

pub const SERVICE: &str = "org.freedesktop.Notifications";
pub const NOTIFICATIONS: Place<'_> = Place(SERVICE, "/org/freedesktop/Notifications", SERVICE);
/// How long a second answer to one press is looked for.
pub const SECOND: Duration = Duration::from_millis(300);
/// Why a notification went: its time was over, or the app took it back.
pub const TIME_OVER: u32 = 1;
pub const BY_THE_APP: u32 = 3;

pub struct Notice<'a> {
    /// Desktops stack those of one app, and show the last.
    pub app: &'a str,
    pub title: &'a str,
    pub text: &'a str,
    pub icon: &'a str,
    /// The key and the text of each.
    pub buttons: &'a [&'a str],
    pub hints: HashMap<&'a str, Value<'a>>,
    /// The number of the one that it replaces.
    pub replaces: u32,
    /// In milliseconds. 0: until somebody closes it, -1: as long as the desktop likes.
    pub stay: i32,
}

impl<'a> Notice<'a> {
    pub fn new(title: &'a str) -> Self {
        Self {
            app: "fussy",
            title,
            text: "Sent by fussy, a test client.",
            icon: "",
            buttons: &[],
            hints: HashMap::from([("urgency", Value::U8(1))]),
            replaces: 0,
            stay: 0,
        }
    }

    pub fn hint(mut self, name: &'a str, value: impl Into<Value<'a>>) -> Self {
        self.hints.insert(name, value.into());
        self
    }

    /// Shows it, and returns its number.
    pub fn send(self, bus: &Bus) -> Outcome<u32> {
        let body = (
            self.app,
            self.replaces,
            self.icon,
            self.title,
            self.text,
            self.buttons,
            self.hints,
            self.stay,
        );
        let answer = bus.call(NOTIFICATIONS, "Notify", &body)?;
        let number = answer.body().deserialize();
        number.map_err(|e| {
            Stop::Failed(format!(
                "Notify answered something else than a number: {e}."
            ))
        })
    }
}

/// What the desktop says that it can do.
pub fn can(bus: &Bus) -> Outcome<Vec<String>> {
    let answer = bus.call(NOTIFICATIONS, "GetCapabilities", &())?;
    Ok(answer.body().deserialize().unwrap_or_default())
}

/// Notifications that go when the case is over, also when it ends early.
pub struct Shown<'a> {
    bus: &'a Bus,
    pub all: Vec<u32>,
}

impl<'a> Shown<'a> {
    pub const fn on(bus: &'a Bus) -> Self {
        Self {
            bus,
            all: Vec::new(),
        }
    }

    /// Shows it as if it came from an app of its own, so that it is not stacked on the others.
    pub fn add_alone(&mut self, notice: Notice<'_>) -> Outcome<u32> {
        let app = format!("fussy {}", self.all.len() + 1);
        self.add(Notice {
            app: &app,
            ..notice
        })
    }

    pub fn add(&mut self, notice: Notice<'_>) -> Outcome<u32> {
        // The first one finds out whether there is a desktop. Later it has to be there still.
        let sent = notice.send(self.bus).map_err(|stop| match stop {
            Stop::NotOffered(_) if !self.all.is_empty() => {
                Stop::Failed("The desktop is gone, or has crashed.".into())
            }
            other => other,
        });
        let id = sent?;
        self.all.push(id);
        Ok(id)
    }
}

impl Drop for Shown<'_> {
    fn drop(&mut self) {
        for id in &self.all {
            // One that is gone already is an error for some, and none for others.
            let _ = self.bus.call(NOTIFICATIONS, "CloseNotification", id);
        }
    }
}
