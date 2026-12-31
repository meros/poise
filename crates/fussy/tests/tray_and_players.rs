//! The cases about tray icons and players, against a made-up tray and a made-up panel. Nobody presses
//! anything: the test calls what a desktop calls when somebody does.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use fussy::private_bus::PrivateBus;
use fussy::run::Verdict;
use zbus::blocking::{Connection, connection::Builder};
use zbus::message::Header;
use zbus::zvariant::{OwnedValue, Value};

use common::{LONG, act, is, options};

mod common;

const WATCHER: &str = "org.kde.StatusNotifierWatcher";

/// The icons that have come. `forgets` is a tray that takes an icon and does not list it.
struct Watcher {
    icons: Arc<Mutex<Vec<String>>>,
    forgets: bool,
}

#[zbus::interface(name = "org.kde.StatusNotifierWatcher")]
impl Watcher {
    fn register_status_notifier_item(&self, #[zbus(header)] of: Header<'_>, _name: &str) {
        let who = of.sender().unwrap().to_string();
        self.icons.lock().unwrap().push(who);
    }
    #[zbus(property)]
    fn is_status_notifier_host_registered(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn registered_status_notifier_items(&self) -> Vec<String> {
        if self.forgets {
            return Vec::new();
        }
        self.icons.lock().unwrap().clone()
    }
}

struct Tray {
    connection: Connection,
    icons: Arc<Mutex<Vec<String>>>,
}

fn tray(bus: &PrivateBus, forgets: bool) -> Tray {
    let icons = Arc::<Mutex<Vec<String>>>::default();
    let watcher = Watcher {
        icons: icons.clone(),
        forgets,
    };
    let connection = Builder::address(&*bus.address)
        .and_then(|b| b.serve_at("/StatusNotifierWatcher", watcher))
        .and_then(|b| b.name(WATCHER))
        .and_then(Builder::build)
        .expect("a tray");
    Tray { connection, icons }
}

/// Ask until there is an answer.
fn soon<T>(mut ask: impl FnMut() -> Option<T>) -> T {
    let until = Instant::now() + LONG;
    loop {
        if let Some(found) = ask() {
            return found;
        }
        assert!(Instant::now() < until, "it does not come");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// An entry of a menu: its number, its properties and what is below.
type Node = (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>);

/// The number of the entry with this text, as deep as it may be.
fn entry((id, properties, below): Node, text: &str) -> Option<i32> {
    let label = properties
        .get("label")
        .and_then(|l| <&str>::try_from(l).ok());
    if label == Some(text) {
        return Some(id);
    }
    let below = below.into_iter().filter_map(|v| Node::try_from(v).ok());
    below.into_iter().find_map(|node| entry(node, text))
}

/// Open the menu of the first icon and press an entry of it.
fn press(tray: &Tray, text: &str) {
    let who = soon(|| tray.icons.lock().unwrap().first().cloned());
    let menu = Some("com.canonical.dbusmenu");
    let none: Vec<String> = Vec::new();
    let call = tray.connection.call_method(
        Some(&*who),
        "/MenuBar",
        menu,
        "GetLayout",
        &(0_i32, -1_i32, none),
    );
    let answer = call.expect("a menu");
    let (_, layout): (u32, Node) = answer.body().deserialize().unwrap();
    let id = entry(layout, text).expect("an entry");
    let event = (id, "clicked", Value::from(0_i32), 0_u32);
    let sent = tray
        .connection
        .call_method(Some(&*who), "/MenuBar", menu, "Event", &event);
    sent.expect("a click");
}

#[test]
fn the_right_entry_of_a_menu_is_told_apart() {
    for (text, verdict) in [
        ("The deepest", Verdict::Passed),
        ("Beside it", Verdict::Failed),
    ] {
        let bus = PrivateBus::start().expect("a bus");
        let tray = tray(&bus, false);
        let report = std::thread::scope(|scope| {
            scope.spawn(|| press(&tray, text));
            act("tray-menu", &options(&bus, LONG, LONG))
        });
        is(&report, verdict);
    }
}

#[test]
fn a_tray_that_forgets_an_icon_is_a_fault() {
    let bus = PrivateBus::start().expect("a bus");
    let _tray = tray(&bus, true);
    let short = Duration::from_millis(300);
    is(
        &act("tray-menu", &options(&bus, LONG, short)),
        Verdict::Failed,
    );
    is(
        &act("tray-changes", &options(&bus, LONG, short)),
        Verdict::Failed,
    );
}

#[test]
fn how_an_icon_looks_needs_eyes() {
    let bus = PrivateBus::start().expect("a bus");
    let _tray = tray(&bus, false);
    is(
        &act("tray-changes", &options(&bus, LONG, LONG)),
        Verdict::NeedsPerson,
    );
}

#[test]
fn without_a_tray_it_is_not_offered() {
    let bus = PrivateBus::start().expect("a bus");
    is(
        &act("tray-menu", &options(&bus, LONG, LONG)),
        Verdict::NotOffered,
    );
}

/// Press pause for the player that shows this name.
fn pause(panel: &Connection, wanted: &str) {
    let at = "/org/mpris/MediaPlayer2";
    let who = soon(|| {
        let bus = "org.freedesktop.DBus";
        let names = panel.call_method(
            Some(bus),
            "/org/freedesktop/DBus",
            Some(bus),
            "ListNames",
            &(),
        );
        let names: Vec<String> = names.unwrap().body().deserialize().unwrap();
        let prefix = "org.mpris.MediaPlayer2.";
        names
            .into_iter()
            .filter(|n| n.starts_with(prefix))
            .find(|n| {
                let place = Some("org.freedesktop.DBus.Properties");
                let which = ("org.mpris.MediaPlayer2", "Identity");
                let name = panel.call_method(Some(&**n), at, place, "Get", &which);
                let name = name
                    .ok()
                    .and_then(|m| m.body().deserialize::<OwnedValue>().ok());
                name.and_then(|n| String::try_from(n).ok()).as_deref() == Some(wanted)
            })
    });
    let player = Some("org.mpris.MediaPlayer2.Player");
    let sent = panel.call_method(Some(&*who), at, player, "Pause", &());
    sent.expect("a pause");
}

fn with_panel(case: &str, press: &str, verdict: Verdict) {
    let bus = PrivateBus::start().expect("a bus");
    let panel = Builder::address(&*bus.address).and_then(Builder::build);
    let panel = panel.expect("a panel");
    let report = std::thread::scope(|scope| {
        scope.spawn(|| pause(&panel, press));
        act(case, &options(&bus, LONG, LONG))
    });
    is(&report, verdict);
}

#[test]
fn a_player_hears_pause() {
    // How it is shown then needs eyes.
    with_panel("player-odd", "fussy", Verdict::NeedsPerson);
}

#[test]
fn pause_goes_to_the_player_that_plays() {
    with_panel("player-several", "fussy_two", Verdict::Passed);
    with_panel("player-several", "fussy_one", Verdict::Failed);
}
