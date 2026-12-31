//! The cases about notifications, against made-up desktops: one that does it right, and ones that do
//! not. A case has to tell them apart.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use fussy::cases;
use fussy::offers::Offers;
use fussy::private_bus::PrivateBus;
use fussy::record::Record;
use fussy::run::{Report, Verdict, run};
use fussy::stage::Options;
use zbus::blocking::{Connection, connection::Builder};
use zbus::object_server::SignalEmitter;
use zbus::zvariant::OwnedValue;

/// What the desktop gets wrong.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Fault {
    None,
    NoButtons,
    /// It tells the text of the button and not its key.
    WrongKey,
    /// It closes a notification and tells nobody.
    Silent,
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
            vec!["body", "actions"]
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
        _stay: i32,
    ) -> u32 {
        self.last += 1;
        let id = if replaces > 0 { replaces } else { self.last };
        if !buttons.is_empty() && self.fault != Fault::Nobody {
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

fn act(name: &str, fault: Fault) -> Report {
    let bus = PrivateBus::start().expect("a bus");
    let _desktop = desktop(&bus, fault);
    let options = Options {
        display: None,
        bus: Some(bus.address.clone()),
        test_session: false,
        person: if fault == Fault::Nobody {
            Duration::ZERO
        } else {
            Duration::from_secs(30)
        },
        answer: if fault == Fault::Silent {
            Duration::from_millis(300)
        } else {
            Duration::from_secs(30)
        },
    };
    let case = cases::named(name).expect("a case")[0];
    let offers = Offers::look(None, options.bus.as_deref());
    let cancel = Arc::new(AtomicBool::new(false));
    run(case, &offers, &options, Record::default(), cancel)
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
        let report = act("notify-actions", fault);
        assert_eq!(report.verdict, verdict, "{:#}", report.to_json());
    }
}

#[test]
fn without_a_desktop_it_is_not_offered() {
    let bus = PrivateBus::start().expect("a bus");
    let offers = Offers::look(None, Some(&bus.address));
    let case = cases::named("notify-actions").expect("a case")[0];
    assert!(offers.missing(case).is_some());
}
