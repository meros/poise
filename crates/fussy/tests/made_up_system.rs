//! The cases that play a service of the system, against a made-up desktop that asks for passwords,
//! pairs headphones and locks before sleep: once it does it right, and once it does not.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use fussy::bus::Promise;
use fussy::private_session::PrivateSession;
use fussy::run::{Report, Verdict};
use fussy::stage::Options;
use zbus::blocking::{Connection, connection::Builder};
use zbus::zvariant::{ObjectPath, OwnedFd, OwnedValue, Value};

use common::{LONG, act, is, options};

mod common;

/// Run a case, and `desktop` beside it with a connection to the made-up system bus.
fn beside(name: &str, answer: Duration, desktop: impl FnOnce(Connection) + Send) -> Report {
    let buses = PrivateSession::start().expect("two buses");
    let options = Options {
        system: Some(buses.system.address.clone()),
        ..options(&buses.session, LONG, answer)
    };
    let connection = Builder::address(&*buses.system.address).and_then(Builder::build);
    let connection = connection.expect("a connection");
    std::thread::scope(|scope| {
        scope.spawn(|| desktop(connection));
        act(name, &options)
    })
}

/// Call again until the service is there.
fn call<B>(on: &Connection, place: (&str, &str, &str), method: &str, body: &B) -> zbus::Message
where
    B: serde::Serialize + zbus::zvariant::DynamicType,
{
    let until = Instant::now() + LONG;
    loop {
        match on.call_method(Some(place.0), place.1, Some(place.2), method, body) {
            Ok(answer) => return answer,
            Err(e) => assert!(Instant::now() < until, "{method}: {e}"),
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn no() -> zbus::fdo::Error {
    zbus::fdo::Error::Failed("cancelled".into())
}

type Settings = HashMap<String, HashMap<String, OwnedValue>>;

/// Who asks for the password of a network. It answers two questions and leaves the third open.
#[derive(Clone)]
struct Secrets {
    password: &'static str,
    /// It takes a question back when it is told to.
    cancels: bool,
    asked: Arc<Mutex<u32>>,
    gone: Promise,
}

fn secrets(password: &'static str, cancels: bool) -> Secrets {
    Secrets {
        password,
        cancels,
        asked: Arc::default(),
        gone: Promise::default(),
    }
}

#[zbus::interface(name = "org.freedesktop.NetworkManager.SecretAgent")]
impl Secrets {
    async fn get_secrets(
        &self,
        _connection: Settings,
        _path: ObjectPath<'_>,
        section: String,
        _hints: Vec<String>,
        _flags: u32,
    ) -> zbus::fdo::Result<Settings> {
        let asked = {
            let mut asked = self.asked.lock().unwrap();
            *asked += 1;
            *asked
        };
        if asked > 2 {
            self.gone.kept().await;
            return Err(no());
        }
        let value = if section == "vpn" {
            let all = HashMap::from([("password", self.password)]);
            ("secrets".to_owned(), Value::from(all))
        } else {
            ("psk".to_owned(), Value::from(self.password))
        };
        let value = (value.0, value.1.try_to_owned().unwrap());
        Ok(HashMap::from([(section, HashMap::from([value]))]))
    }
    fn cancel_get_secrets(&self, _path: ObjectPath<'_>, _section: &str) {
        if self.cancels {
            self.gone.keep(true);
        }
    }
}

const NETWORKS: &str = "org.freedesktop.NetworkManager";

/// Offer to ask, and stay until the case is over.
fn ask_for_networks(on: &Connection, agent: Secrets) {
    let at = "/org/freedesktop/NetworkManager/SecretAgent";
    on.object_server().at(at, agent).unwrap();
    let manager = "/org/freedesktop/NetworkManager/AgentManager";
    let place = (
        NETWORKS,
        manager,
        "org.freedesktop.NetworkManager.AgentManager",
    );
    call(on, place, "Register", &"test");
    until_gone(on, NETWORKS);
}

/// Wait until the case has taken its service away, which is its end.
fn until_gone(on: &Connection, name: &str) {
    let bus = "org.freedesktop.DBus";
    let place = (bus, "/org/freedesktop/DBus", bus);
    while call(on, place, "NameHasOwner", &name)
        .body()
        .deserialize()
        .unwrap()
    {
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_network_gets_its_password_and_takes_its_question_back() {
    let good = beside("wifi-password", LONG, |on| {
        ask_for_networks(&on, secrets("12345678", true));
    });
    is(&good, Verdict::Passed);
    let too_short = beside("wifi-password", LONG, |on| {
        ask_for_networks(&on, secrets("1234", true));
    });
    is(&too_short, Verdict::Failed);
    let stays = beside("wifi-password", Duration::from_secs(1), |on| {
        ask_for_networks(&on, secrets("12345678", false));
    });
    is(&stays, Verdict::Failed);
}

#[test]
fn a_password_is_never_written_down() {
    let report = beside("wifi-password", LONG, |on| {
        ask_for_networks(&on, secrets("very-secret-word", true));
    });
    is(&report, Verdict::Passed);
    assert!(!report.to_json().to_string().contains("very-secret"));
}

#[test]
fn a_vpn_gets_its_password() {
    for (password, verdict) in [("open", Verdict::Passed), ("", Verdict::Failed)] {
        let report = beside("vpn-secrets", LONG, |on| {
            ask_for_networks(&on, secrets(password, true));
        });
        is(&report, verdict);
    }
}

/// Who asks for the password of an administrator. Somebody presses Cancel the first time.
struct Admin {
    /// It says yes to everybody.
    careless: bool,
    asked: u32,
    gone: Promise,
}

struct AdminAgent(Arc<Mutex<Admin>>);

#[zbus::interface(name = "org.freedesktop.PolicyKit1.AuthenticationAgent")]
impl AdminAgent {
    async fn begin_authentication(
        &self,
        _action: String,
        _message: String,
        _icon: String,
        _details: HashMap<String, String>,
        _cookie: String,
        _people: Vec<(String, HashMap<String, OwnedValue>)>,
    ) -> zbus::fdo::Result<()> {
        let (asked, careless, gone) = {
            let mut admin = self.0.lock().unwrap();
            admin.asked += 1;
            (admin.asked, admin.careless, admin.gone.clone())
        };
        if careless {
            return Ok(());
        }
        if asked > 1 {
            gone.kept().await;
        }
        Err(no())
    }
    fn cancel_authentication(&self, _cookie: &str) {
        self.0.lock().unwrap().gone.keep(true);
    }
}

#[test]
fn an_administrator_can_say_no() {
    for (careless, verdict) in [(false, Verdict::Passed), (true, Verdict::Failed)] {
        let report = beside("admin-password", LONG, |on| {
            let admin = Admin {
                careless,
                asked: 0,
                gone: Promise::default(),
            };
            let agent = AdminAgent(Arc::new(Mutex::new(admin)));
            on.object_server().at("/agent", agent).unwrap();
            let name = "org.freedesktop.PolicyKit1";
            let place = (
                name,
                "/org/freedesktop/PolicyKit1/Authority",
                "org.freedesktop.PolicyKit1.Authority",
            );
            let of: HashMap<&str, Value<'_>> = HashMap::from([("session-id", "1".into())]);
            let body = (("unix-session", of), "C", "/agent");
            call(&on, place, "RegisterAuthenticationAgent", &body);
            until_gone(&on, name);
        });
        is(&report, verdict);
    }
}

/// Who shows the code of headphones.
struct Pairing(bool);

#[zbus::interface(name = "org.bluez.Agent1")]
impl Pairing {
    fn request_confirmation(&self, _device: ObjectPath<'_>, code: u32) -> zbus::fdo::Result<()> {
        assert_eq!(code, 12_345);
        if self.0 { Ok(()) } else { Err(no()) }
    }
}

#[test]
fn headphones_are_paired_the_second_time() {
    // How they are shown then needs eyes.
    for (confirms, verdict) in [(true, Verdict::NeedsPerson), (false, Verdict::Failed)] {
        let report = beside("bluetooth-pair", LONG, |on| {
            on.object_server().at("/agent", Pairing(confirms)).unwrap();
            let manager = ("org.bluez", "/org/bluez", "org.bluez.AgentManager1");
            let agent = ObjectPath::try_from("/agent").unwrap();
            call(&on, manager, "RegisterAgent", &(agent, "KeyboardDisplay"));
            let at = "/org/bluez/hci0/dev_00_11_22_33_44_55";
            for works in [false, true] {
                let device = Some("org.bluez.Device1");
                let paired = on.call_method(Some("org.bluez"), at, device, "Pair", &());
                // The case is over after the second one, and may be gone before it has answered.
                assert!(works || paired.is_err());
                if !confirms {
                    break;
                }
            }
        });
        is(&report, verdict);
    }
}

const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

#[test]
fn a_power_profile_is_chosen() {
    for (name, verdict) in [
        ("power-saver", Verdict::Passed),
        ("balanced", Verdict::Failed),
    ] {
        let report = beside("power-profiles", LONG, |on| {
            let service = "org.freedesktop.UPower.PowerProfiles";
            let place = (service, "/org/freedesktop/UPower/PowerProfiles", PROPERTIES);
            let holds: OwnedValue = call(&on, place, "Get", &(service, "ActiveProfileHolds"))
                .body()
                .deserialize()
                .unwrap();
            let holds = Vec::<HashMap<String, OwnedValue>>::try_from(holds).unwrap();
            assert_eq!(holds.len(), 1);
            let body = (service, "ActiveProfile", Value::from(name));
            call(&on, place, "Set", &body);
        });
        is(&report, verdict);
    }
}

#[test]
fn the_battery_answers_as_upower_does() {
    // Only eyes see it run empty.
    let seen = Arc::new(Mutex::new(Vec::new()));
    let into = seen.clone();
    let report = beside("battery", LONG, move |on| {
        let power = "org.freedesktop.UPower";
        let place = (power, "/org/freedesktop/UPower", power);
        let first = on.call_method(Some(power), place.1, Some(power), "EnumerateDevices", &());
        // Without a compositor the case is over at once, so there may be nobody to answer.
        if let Ok(answer) = first {
            let all: Vec<zbus::zvariant::OwnedObjectPath> = answer.body().deserialize().unwrap();
            into.lock().unwrap().extend(all);
        }
    });
    is(&report, Verdict::NeedsPerson);
    let seen = seen.lock().unwrap();
    assert!(seen.is_empty() || seen.len() == 3, "{seen:?}");
}

/// A desktop that holds the sleep back until it has locked. `lets_go` is false for one that never
/// does.
fn sleeper(on: &Connection, lets_go: bool) {
    let name = "org.freedesktop.login1";
    let manager = (
        name,
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
    );
    let hold = || -> OwnedFd {
        let body = ("sleep", "test", "Lock before sleep", "delay");
        let answer = call(on, manager, "Inhibit", &body);
        answer.body().deserialize().unwrap()
    };
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .path_namespace("/org/freedesktop/login1")
        .unwrap()
        .build();
    let signals = zbus::blocking::MessageIterator::for_match_rule(rule, on, None).unwrap();
    let mut held = Some(hold());
    for message in signals.flatten() {
        let header = message.header();
        match header.member().map(|m| m.as_str()) {
            Some("PrepareForSleep") => {
                let sleeps: bool = message.body().deserialize().unwrap();
                if !sleeps {
                    held = Some(hold());
                } else if lets_go {
                    drop(held.take());
                } else {
                    until_gone(on, name);
                    return;
                }
            }
            Some("Lock") => {
                let at = "/org/freedesktop/login1/session/auto";
                let session = (name, at, "org.freedesktop.login1.Session");
                call(on, session, "SetLockedHint", &true);
            }
            Some("Unlock") => return,
            _ => {}
        }
    }
}

#[test]
fn sleep_waits_for_the_lock() {
    let good = beside("sleep-and-lock", LONG, |on| sleeper(&on, true));
    is(&good, Verdict::Passed);
    let never = beside("sleep-and-lock", Duration::from_millis(500), |on| {
        sleeper(&on, false);
    });
    is(&never, Verdict::Failed);
}

#[test]
fn a_real_system_bus_is_never_used() {
    let buses = PrivateSession::start().expect("two buses");
    let options = Options {
        // A bus without the mark, as the real one is.
        system: Some(buses.session.address.clone()),
        ..options(&buses.session, LONG, LONG)
    };
    for name in ["wifi-password", "battery", "sleep-and-lock"] {
        is(&act(name, &options), Verdict::NotOffered);
    }
}
