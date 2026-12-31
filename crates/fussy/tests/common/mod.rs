//! Run a case without a compositor, against services that the test has made up.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use fussy::cases;
use fussy::offers::Offers;
use fussy::private_bus::PrivateBus;
use fussy::record::Record;
use fussy::run::{Report, Verdict, run};
use fussy::stage::Options;

/// Only the guard against a hang.
pub const LONG: Duration = Duration::from_secs(30);

/// Without a compositor, and with this bus as that of the session.
pub fn options(bus: &PrivateBus, person: Duration, answer: Duration) -> Options {
    Options {
        display: None,
        bus: Some(bus.address.clone()),
        system: None,
        test_session: false,
        person,
        answer,
    }
}

pub fn act(name: &str, options: &Options) -> Report {
    let case = cases::named(name).expect("a case")[0];
    let offers = Offers::look(None, options.bus.as_deref());
    let offers = offers.and_system(options.system.as_deref());
    let cancel = Arc::new(AtomicBool::new(false));
    run(case, &offers, options, Record::default(), cancel)
}

#[track_caller]
pub fn is(report: &Report, verdict: Verdict) {
    assert_eq!(report.verdict, verdict, "{:#}", report.to_json());
}
