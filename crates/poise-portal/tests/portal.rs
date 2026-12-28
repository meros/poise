//! `poise-portal` between a Poise under its host and a D-Bus of its own. The test does what
//! xdg-desktop-portal does for an app.

use std::collections::HashMap;
use std::io::{BufRead as _, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::Receiver;

use poise_harness::hosted::HostedDesk;
use poise_harness::wait::{recv, wait_for};
use zbus::blocking::{Connection, Proxy, connection};
use zbus::zvariant::{ObjectPath, OwnedValue, Value};

const NAME: &str = "org.freedesktop.impl.portal.desktop.poise";
const PATH: &str = "/org/freedesktop/portal/desktop";
const SHORTCUTS: &str = "org.freedesktop.impl.portal.GlobalShortcuts";
const SESSION: &str = "org.freedesktop.impl.portal.Session";
const REQUEST: &str = "org.freedesktop.impl.portal.Request";

const KEYBOARD: &str = "8:1:Keyboard";
const ESCAPE: u32 = 1;
const ENTER: u32 = 28;
const F9: u32 = 67;

const DONE: u32 = 0;
const CANCELLED: u32 = 1;

type Answer = (u32, HashMap<String, OwnedValue>);

/// Ends the program with the test.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Desk {
    bus: Connection,
    portal: Running,
    _daemon: Running,
    desk: HostedDesk,
}

impl Desk {
    fn new() -> Self {
        let desk = HostedDesk::start();
        let config = desk.dir().join("bus.conf");
        let text = format!(
            "<busconfig><type>session</type><listen>unix:dir={}</listen>\
             <policy context=\"default\"><allow send_destination=\"*\" eavesdrop=\"true\"/>\
             <allow eavesdrop=\"true\"/><allow own=\"*\"/></policy></busconfig>",
            desk.dir().display()
        );
        std::fs::write(&config, text).expect("write");
        let mut daemon = Command::new("dbus-daemon")
            .arg("--config-file")
            .arg(&config)
            .args(["--nofork", "--print-address"])
            .stdout(Stdio::piped())
            .spawn()
            .expect("dbus-daemon");
        let mut address = String::new();
        BufReader::new(daemon.stdout.take().expect("stdout"))
            .read_line(&mut address)
            .expect("the address of the bus");
        let address = address.trim();
        let portal = Command::new(env!("CARGO_BIN_EXE_poise-portal"))
            .env("DBUS_SESSION_BUS_ADDRESS", address)
            .env("WAYLAND_DISPLAY", &desk.wayland_socket)
            .spawn()
            .expect("poise-portal");
        let builder = connection::Builder::address(address).expect("address");
        let bus = builder.build().expect("connect");
        let this = Self {
            bus,
            portal: Running(portal),
            _daemon: Running(daemon),
            desk,
        };
        let dbus = this.proxy_of("org.freedesktop.DBus", "/", "org.freedesktop.DBus");
        wait_for("poise-portal on the bus", || {
            dbus.call("NameHasOwner", &(NAME,)).unwrap_or(false)
        });
        this.plug_in();
        this
    }

    fn proxy_of(&self, name: &'static str, path: &str, interface: &'static str) -> Proxy<'static> {
        Proxy::new(&self.bus, name, path.to_owned(), interface).expect("proxy")
    }

    fn proxy(&self, path: &str, interface: &'static str) -> Proxy<'static> {
        self.proxy_of(NAME, path, interface)
    }

    fn plug_in(&self) {
        let done = self
            .desk
            .command(&format!("poise_test_device add keyboard {KEYBOARD}"));
        assert!(done.contains("true"), "{done}");
    }

    fn tap(&self, key: u32) {
        for down in [1, 0] {
            let command = format!("poise_test_device_key {KEYBOARD} {key} {down}");
            let done = self.desk.command(&command);
            assert!(done.contains("true"), "{done}");
        }
    }

    fn question(&self) -> serde_json::Value {
        let json: serde_json::Value =
            serde_json::from_str(&self.desk.inspect("shortcuts")).expect("json");
        json["question"].clone()
    }

    fn answer(&self, key: u32) {
        wait_for("the question", || {
            self.question()["can_be_answered"] == true
        });
        self.tap(key);
    }

    fn create_session(&self, session: &str) {
        let none = HashMap::<&str, Value<'_>>::new();
        let args = (
            path("/request/create"),
            path(session),
            "org.example.Chat",
            none,
        );
        let shortcuts = self.proxy(PATH, SHORTCUTS);
        let (code, _): Answer = shortcuts.call("CreateSession", &args).expect("create");
        assert_eq!(code, DONE);
    }

    /// Ask for push-to-talk. The answer comes when the user has said something.
    fn bind(&self, session: &str) -> Receiver<Answer> {
        let shortcuts = self.proxy(PATH, SHORTCUTS);
        let session = session.to_owned();
        let (send, answer) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let talk = HashMap::from([
                ("description", Value::from("Push to talk")),
                ("preferred_trigger", Value::from("F9")),
            ]);
            let none = HashMap::<&str, Value<'_>>::new();
            let wishes = vec![("talk", talk)];
            let args = (path("/request/bind"), path(&session), wishes, "", none);
            let _ = send.send(shortcuts.call("BindShortcuts", &args).expect("bind"));
        });
        answer
    }

    /// The signals `name` for the test, in order.
    fn signals(&self, on: &str, interface: &'static str, name: &'static str) -> Receiver<String> {
        let proxy = self.proxy(on, interface);
        let signals = proxy.receive_signal(name).expect("subscribe");
        let (send, heard) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for signal in signals {
                // Of a shortcut: the session, its name, the time and options.
                let of = signal
                    .body()
                    .deserialize::<(ObjectPath<'_>, String, u64, HashMap<String, OwnedValue>)>()
                    .map(|(session, shortcut, ..)| format!("{session} {shortcut}"));
                if send.send(of.unwrap_or_default()).is_err() {
                    return;
                }
            }
        });
        heard
    }
}

fn path(path: &str) -> ObjectPath<'_> {
    ObjectPath::try_from(path).expect("path")
}

#[test]
fn an_app_hears_its_keys_also_after_poise_was_replaced() {
    let desk = Desk::new();
    desk.create_session("/session/one");
    let pressed = desk.signals(PATH, SHORTCUTS, "Activated");
    let released = desk.signals(PATH, SHORTCUTS, "Deactivated");
    let answer = desk.bind("/session/one");
    desk.answer(ENTER);
    let (code, results) = recv(&answer, "the answer");
    assert_eq!(code, DONE);
    let listed = format!("{:?}", results["shortcuts"]);
    for part in ["talk", "Push to talk", "F9"] {
        assert!(listed.contains(part), "{part} is not in {listed}");
    }

    let hears = |what: &str| {
        desk.tap(F9);
        assert_eq!(recv(&pressed, what), "/session/one talk");
        assert_eq!(recv(&released, what), "/session/one talk");
    };
    hears("the key");
    desk.desk.kill_and_wait();
    desk.plug_in();
    hears("the key after a crash");
    let next = desk.desk.generation() + 1;
    let (done, reply) = desk.desk.ctl(&["switch"]);
    assert!(done, "{reply}");
    desk.desk.wait_for(next);
    desk.plug_in();
    hears("the key after a live switch");

    // The user takes it back.
    let closed = desk.signals("/session/one", SESSION, "Closed");
    let done = desk.desk.command("poise_forget_shortcuts org.example.Chat");
    assert!(done.contains("true"), "{done}");
    recv(&closed, "the end of the session");
}

#[test]
fn a_no_is_an_answer_and_an_app_can_go_away_with_its_question() {
    let desk = Desk::new();
    desk.create_session("/session/no");
    let answer = desk.bind("/session/no");
    desk.answer(ESCAPE);
    assert_eq!(recv(&answer, "the no").0, CANCELLED);

    // The app takes the question back, and may ask again.
    let answer = desk.bind("/session/no");
    wait_for("the question", || !desk.question().is_null());
    let request = desk.proxy("/request/bind", REQUEST);
    let _: () = request.call("Close", &()).expect("close");
    assert_eq!(recv(&answer, "the end of the request").0, CANCELLED);
    wait_for("no question", || desk.question().is_null());

    // Or it ends, and the portal closes its session.
    let answer = desk.bind("/session/no");
    wait_for("the question", || !desk.question().is_null());
    let session = desk.proxy("/session/no", SESSION);
    let _: () = session.call("Close", &()).expect("close");
    assert_eq!(recv(&answer, "the end of the session").0, CANCELLED);
    wait_for("no question", || desk.question().is_null());
}

/// D-Bus starts it again for the next session, with the Wayland display of that one.
#[test]
fn it_ends_with_the_session() {
    let mut desk = Desk::new();
    let host = desk.desk.host_pid();
    poise_harness::hosted::signal(host, 9);
    wait_for("the end of poise-portal", || {
        desk.portal.0.try_wait().expect("wait").is_some()
    });
}
