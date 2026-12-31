//! The cases about notifications, against made-up desktops: one that does it right, and ones that do
//! not. A case has to tell them apart.

use std::collections::HashMap;
use std::time::Duration;

use fussy::cases;
use fussy::offers::Offers;
use fussy::private_bus::PrivateBus;
use fussy::run::{Report, Verdict};
use zbus::blocking::{Connection, connection::Builder};
use zbus::object_server::SignalEmitter;
use zbus::zvariant::OwnedValue;

use common::{LONG, act, is, options};

mod common;

/// What the desktop gets wrong.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Fault {
    None,
    NoButtons,
    /// It tells the text of the button and not its key.
    WrongKey,
    /// It closes a notification and tells nobody.
    Silent,
    /// It tells an answer two times.
    Twice,
    /// It gives a notification that is replaced another number.
    NewNumber,
    /// It gives all the same number.
    OneNumber,
    /// It says that somebody closed what went by itself.
    WrongReason,
    /// It is gone after the third notification.
    Crash,
    /// Nobody is there to press anything.
    Nobody,
}

struct Desktop {
    fault: Fault,
    last: u32,
}

#[zbus::interface(name = "org.freedesktop.Notifications")]
impl Desktop {
    fn get_capabilities(&self) -> Vec<&str> {
        if self.fault == Fault::NoButtons {
            vec!["body"]
        } else {
            vec!["body", "actions", "inline-reply"]
        }
    }

    #[expect(clippy::too_many_arguments, reason = "the protocol has so many")]
    async fn notify(
        &mut self,
        #[zbus(signal_emitter)] to: SignalEmitter<'_>,
        _app: String,
        replaces: u32,
        _icon: String,
        _title: String,
        _text: String,
        buttons: Vec<String>,
        _hints: HashMap<String, OwnedValue>,
        stay: i32,
    ) -> u32 {
        if self.fault != Fault::OneNumber || self.last == 0 {
            self.last += 1;
        }
        let keeps = replaces > 0 && self.fault != Fault::NewNumber;
        let id = if keeps { replaces } else { self.last };
        if self.fault == Fault::Crash && self.last == 3 {
            let name = "org.freedesktop.Notifications";
            to.connection().release_name(name).await.unwrap();
        }
        if stay > 0 {
            let why = if self.fault == Fault::WrongReason {
                2
            } else {
                1
            };
            Self::notification_closed(&to, id, why).await.unwrap();
        }
        if buttons.iter().any(|b| b == "inline-reply") {
            for _ in 0..if self.fault == Fault::Twice { 2 } else { 1 } {
                Self::notification_replied(&to, id, "Yes").await.unwrap();
            }
        } else if !buttons.is_empty() && self.fault != Fault::Nobody {
            let key = if self.fault == Fault::WrongKey {
                "Later"
            } else {
                "later"
            };
            Self::action_invoked(&to, id, key).await.unwrap();
            Self::notification_closed(&to, id, 2).await.unwrap();
        }
        id
    }

    async fn close_notification(&self, #[zbus(signal_emitter)] to: SignalEmitter<'_>, id: u32) {
        if self.fault != Fault::Silent {
            Self::notification_closed(&to, id, 3).await.unwrap();
        }
    }

    #[zbus(signal)]
    async fn action_invoked(to: &SignalEmitter<'_>, id: u32, key: &str) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn notification_replied(to: &SignalEmitter<'_>, id: u32, text: &str) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn notification_closed(to: &SignalEmitter<'_>, id: u32, why: u32) -> zbus::Result<()>;
}

fn desktop(bus: &PrivateBus, fault: Fault) -> Connection {
    let at = "/org/freedesktop/Notifications";
    Builder::address(&*bus.address)
        .and_then(|b| b.serve_at(at, Desktop { fault, last: 0 }))
        .and_then(|b| b.name("org.freedesktop.Notifications"))
        .and_then(Builder::build)
        .expect("a desktop")
}

fn try_out(name: &str, fault: Fault) -> Report {
    let bus = PrivateBus::start().expect("a bus");
    let _desktop = desktop(&bus, fault);
    let person = if fault == Fault::Nobody {
        Duration::ZERO
    } else {
        LONG
    };
    let answer = if fault == Fault::Silent {
        Duration::from_millis(300)
    } else {
        LONG
    };
    act(name, &options(&bus, person, answer))
}

#[test]
fn buttons_are_told_apart_from_faults() {
    for (fault, verdict) in [
        (Fault::None, Verdict::Passed),
        (Fault::NoButtons, Verdict::NotOffered),
        (Fault::WrongKey, Verdict::Failed),
        (Fault::Silent, Verdict::Failed),
        (Fault::Nobody, Verdict::NeedsPerson),
    ] {
        is(&try_out("notify-actions", fault), verdict);
    }
}

#[test]
fn an_answer_comes_once_and_to_the_right_one() {
    is(&try_out("notify-reply", Fault::None), Verdict::Passed);
    is(
        &try_out("notify-reply", Fault::NoButtons),
        Verdict::NotOffered,
    );
    is(&try_out("notify-reply", Fault::Twice), Verdict::Failed);
}

#[test]
fn a_replaced_notification_keeps_its_number() {
    is(&try_out("notify-replace", Fault::None), Verdict::Passed);
    is(
        &try_out("notify-replace", Fault::NewNumber),
        Verdict::Failed,
    );
    is(&try_out("notify-replace", Fault::Silent), Verdict::Failed);
}

/// They end with a question about how it looks, which no test can answer. So the best that they can
/// get here is that a person has to look.
#[test]
fn a_desktop_that_crashes_is_a_fault() {
    for name in ["notify-image", "notify-long", "notify-flood"] {
        is(&try_out(name, Fault::None), Verdict::NeedsPerson);
        is(&try_out(name, Fault::Crash), Verdict::Failed);
    }
    is(&try_out("notify-flood", Fault::OneNumber), Verdict::Failed);
}

#[test]
fn a_time_that_is_over_has_its_own_reason() {
    is(
        &try_out("notify-urgency", Fault::None),
        Verdict::NeedsPerson,
    );
    is(
        &try_out("notify-urgency", Fault::WrongReason),
        Verdict::Failed,
    );
}

#[test]
fn a_sound_needs_ears() {
    is(&try_out("notify-sound", Fault::None), Verdict::NeedsPerson);
}

#[test]
fn without_a_desktop_it_is_not_offered() {
    let bus = PrivateBus::start().expect("a bus");
    let offers = Offers::look(None, Some(&bus.address));
    let case = cases::named("notify-actions").expect("a case")[0];
    assert!(offers.missing(case).is_some());
}
