//! What an app in a sandbox asks the desktop for.

use std::collections::HashMap;
use std::os::fd::AsFd as _;

use zbus::zvariant::{Fd, OwnedObjectPath, OwnedValue, Value};

use crate::bus::{Bus, Place, Signals};
use crate::case::{Case, Group, Need, Outcome, Stop};
use crate::client::A;
use crate::stage::Stage;

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const AT: &str = "/org/freedesktop/portal/desktop";
const REQUEST: &str = "org.freedesktop.portal.Request";
const SAVER: &str = "org.freedesktop.ScreenSaver";

pub static FILES: Case = Case {
    name: "portal-files",
    group: Group::Portals,
    title: "An app opens a file",
    to_do: "Choose any file. In the second dialog press Cancel.",
    expect: "The app gets the file that was chosen, and hears that the second was cancelled.",
    needs: &[Need::Service(PORTAL)],
    changes: None,
    run: files,
};

pub static SCREENSHOT: Case = Case {
    name: "portal-screenshot",
    group: Group::Portals,
    title: "An app takes a picture of the screen",
    to_do: "Allow it.",
    expect: "The app gets a picture. It is deleted right away.",
    needs: &[Need::Service(PORTAL)],
    changes: Some("It takes a picture of the screen and deletes it."),
    run: screenshot,
};

pub static SCREENCAST: Case = Case {
    name: "portal-screencast",
    group: Group::Portals,
    title: "An app records the screen",
    to_do: "Choose a screen or a window.",
    expect: "The app gets the stream, and the desktop shows that something is recorded until it ends.",
    needs: &[Need::Service(PORTAL)],
    changes: None,
    run: screencast,
};

pub static SHORTCUTS: Case = Case {
    name: "portal-shortcuts",
    group: Group::Portals,
    title: "An app wants a shortcut that always works",
    to_do: "Allow the shortcut. Then hold its keys for a moment.",
    expect: "The app hears when the keys go down and come up.",
    needs: &[Need::Service(PORTAL)],
    changes: None,
    run: shortcuts,
};

pub static SETTINGS: Case = Case {
    name: "portal-settings",
    group: Group::Portals,
    title: "Dark or light?",
    to_do: "Nothing.",
    expect: "The app hears whether the desktop is dark, and its accent colour.",
    needs: &[Need::Service(PORTAL)],
    changes: None,
    run: settings,
};

pub static INHIBIT: Case = Case {
    name: "portal-inhibit",
    group: Group::Portals,
    title: "An app keeps the computer awake",
    to_do: "Nothing.",
    expect: "The desktop takes the wish, and takes it back.",
    needs: &[Need::Service(PORTAL)],
    changes: None,
    run: inhibit,
};

pub static BACKGROUND: Case = Case {
    name: "portal-background",
    group: Group::Portals,
    title: "An app wants to run in the background",
    to_do: "Allow it or not.",
    expect: "The app hears what was decided.",
    needs: &[Need::Service(PORTAL)],
    changes: None,
    run: background,
};

pub static OPEN: Case = Case {
    name: "portal-open",
    group: Group::Portals,
    title: "An app opens a file in another app",
    to_do: "Choose an app for the text file, and close it again.",
    expect: "The desktop asks which app, and that one shows the file.",
    needs: &[Need::Service(PORTAL)],
    changes: None,
    run: open,
};

pub static IDLE: Case = Case {
    name: "inhibit-idle",
    group: Group::Portals,
    title: "A browser keeps the screen on",
    to_do: "Do not touch the mouse and the keyboard for ten seconds.",
    expect: "The computer does not become idle until the browser lets go.",
    needs: &[
        Need::Service(SAVER),
        Need::Global("ext_idle_notifier_v1", 1),
    ],
    changes: None,
    run: idle,
};

type Options<'a> = HashMap<&'a str, Value<'a>>;

/// `org.freedesktop.portal.Request.Response`: it was done, or somebody said no.
const DONE: u32 = 0;
const CANCELLED: u32 = 1;

const fn interface(name: &str) -> Place<'_> {
    Place(PORTAL, AT, name)
}

/// The bus, and the answers of the portal.
struct Portal {
    bus: Bus,
    answers: Signals,
}

fn portal(s: &Stage) -> Outcome<Portal> {
    let bus = s.bus()?;
    let answers = bus.listen(PORTAL, REQUEST)?;
    Ok(Portal { bus, answers })
}

impl Portal {
    fn all(&self) -> Vec<(u32, HashMap<String, OwnedValue>)> {
        self.answers.all("Response")
    }

    /// Whether this portal has a part at all: a desktop may leave some out.
    fn has(&self, name: &str) -> Outcome {
        let place = Place(PORTAL, AT, "org.freedesktop.DBus.Properties");
        let answer = self.bus.call(place, "Get", &(name, "version"));
        answer.map(|_| ()).map_err(|_| {
            let last = name.rsplit('.').next().unwrap_or(name);
            Stop::NotOffered(format!("The portal of this desktop has no {last}."))
        })
    }

    /// Ask for something, and wait for the answer. `ask` is for a person; without it the desktop
    /// answers by itself.
    fn ask<B>(
        &self,
        s: &mut Stage,
        (name, method): (&str, &str),
        body: &B,
        ask: Option<&str>,
    ) -> Outcome<(u32, HashMap<String, OwnedValue>)>
    where
        B: serde::Serialize + zbus::zvariant::DynamicType,
    {
        if ask.is_some() && s.options.person.is_zero() {
            return Err(Stop::NeedsPerson(ask.unwrap_or_default().to_owned()));
        }
        let before = self.all().len();
        self.bus.call(interface(name), method, body)?;
        let what = "The app gets an answer";
        let came = |_: &Stage| self.all().len() > before;
        match ask {
            Some(ask) => s.by_person(ask, what, came)?,
            None => s.expect(what, came)?,
        }
        let mut all = self.all();
        Ok(all.swap_remove(before))
    }

    /// `CreateSession`, for the parts that go on for a while.
    fn session(&self, s: &mut Stage, name: &str) -> Outcome<OwnedObjectPath> {
        let options = Options::from([
            ("handle_token", Value::from("fussy_new")),
            ("session_handle_token", Value::from("fussy")),
        ]);
        let (code, mut of) = self.ask(s, (name, "CreateSession"), &(options,), None)?;
        s.check("The app gets a session", code == DONE)?;
        let handle = of.remove("session_handle");
        let handle = handle.and_then(|h| String::try_from(h).ok());
        let path = handle.and_then(|h| OwnedObjectPath::try_from(h).ok());
        path.ok_or_else(|| Stop::Failed("The session has no name.".into()))
    }

    fn end(&self, session: &OwnedObjectPath) {
        let place = Place(PORTAL, session.as_str(), "org.freedesktop.portal.Session");
        let _ = self.bus.call(place, "Close", &());
    }
}

fn token(name: &str) -> Options<'_> {
    Options::from([("handle_token", Value::from(name))])
}

fn files(s: &mut Stage) -> Outcome {
    const FILES: &str = "org.freedesktop.portal.FileChooser";
    let p = portal(s)?;
    p.has(FILES)?;
    let open = (FILES, "OpenFile");
    let body = ("", "Choose any file", token("fussy_file"));
    let (code, of) = p.ask(s, open, &body, Some("Choose any file."))?;
    s.check("A file was chosen", code == DONE)?;
    let uris = of.get("uris").and_then(|u| u.try_clone().ok());
    let uris = uris.and_then(|u| Vec::<String>::try_from(u).ok());
    let uris = uris.unwrap_or_default();
    s.check(
        "The app gets that one file",
        uris.len() == 1 && uris[0].starts_with("file://"),
    )?;
    let body = ("", "Press Cancel here", token("fussy_none"));
    let (code, _) = p.ask(s, open, &body, Some("Press Cancel in the dialog."))?;
    s.check("The app hears that it was cancelled", code == CANCELLED)
}

fn screenshot(s: &mut Stage) -> Outcome {
    const SCREENSHOT: &str = "org.freedesktop.portal.Screenshot";
    let p = portal(s)?;
    p.has(SCREENSHOT)?;
    let body = ("", token("fussy_picture"));
    let ask = Some("Allow the picture, if the desktop asks.");
    let (code, of) = p.ask(s, (SCREENSHOT, "Screenshot"), &body, ask)?;
    s.check("The picture was allowed", code == DONE)?;
    let uri = of.get("uri").and_then(|u| u.try_clone().ok());
    let uri = uri.and_then(|u| String::try_from(u).ok());
    let uri = uri.unwrap_or_default();
    let path = std::path::PathBuf::from(plain(uri.strip_prefix("file://").unwrap_or_default()));
    let start = std::fs::read(&path).unwrap_or_default();
    // Only a picture of just now: this file was made for the case.
    let new = std::fs::metadata(&path).and_then(|m| m.modified());
    let new = new.is_ok_and(|t| {
        t.elapsed()
            .is_ok_and(|e| e < s.options.person + s.options.answer)
    });
    if new {
        let _ = std::fs::remove_file(&path);
    }
    s.check("The app gets a file with it", new && !start.is_empty())?;
    s.check("It is a PNG", start.starts_with(b"\x89PNG"))
}

/// A path without the `%20` of an address.
fn plain(uri: &str) -> String {
    let mut bytes = Vec::new();
    let mut rest = uri.as_bytes();
    while let [first, after @ ..] = rest {
        let hex = after.get(..2).and_then(|h| std::str::from_utf8(h).ok());
        let byte = hex.and_then(|h| u8::from_str_radix(h, 16).ok());
        if let (b'%', Some(byte)) = (first, byte) {
            bytes.push(byte);
            rest = &after[2..];
        } else {
            bytes.push(*first);
            rest = after;
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn screencast(s: &mut Stage) -> Outcome {
    const CAST: &str = "org.freedesktop.portal.ScreenCast";
    let p = portal(s)?;
    p.has(CAST)?;
    let session = p.session(s, CAST)?;
    let mut options = token("fussy_sources");
    // Screens and windows, and the pointer in the picture.
    options.insert("types", Value::from(3_u32));
    options.insert("cursor_mode", Value::from(2_u32));
    let (code, _) = p.ask(s, (CAST, "SelectSources"), &(&session, options), None)?;
    s.check("The desktop takes the wish", code == DONE)?;
    let body = (&session, "", token("fussy_start"));
    let ask = Some("Choose a screen or a window.");
    let started = p.ask(s, (CAST, "Start"), &body, ask);
    let result = started.and_then(|(code, of)| {
        s.check("Something was chosen", code == DONE)?;
        let streams = of.get("streams").and_then(|v| v.try_clone().ok());
        let streams = streams
            .and_then(|v| Vec::<(u32, HashMap<String, OwnedValue>)>::try_from(v).ok())
            .unwrap_or_default();
        s.check("The app gets one stream", streams.len() == 1)?;
        let none = Options::new();
        let answer = p
            .bus
            .call(interface(CAST), "OpenPipeWireRemote", &(&session, none))?;
        let body = answer.body();
        s.check(
            "It gets a way to the pictures",
            body.deserialize::<Fd<'_>>().is_ok(),
        )?;
        s.judge_desktop("Does the desktop show that something is recorded?", |_| {
            Ok(())
        })
    });
    p.end(&session);
    result?;
    s.judge_desktop("Is that sign gone now?", |_| Ok(()))
}

fn shortcuts(s: &mut Stage) -> Outcome {
    const KEYS: &str = "org.freedesktop.portal.GlobalShortcuts";
    let p = portal(s)?;
    p.has(KEYS)?;
    let heard = p.bus.listen(PORTAL, KEYS)?;
    let session = p.session(s, KEYS)?;
    let talk = Options::from([
        ("description", Value::from("Push to talk")),
        ("preferred_trigger", Value::from("F9")),
    ]);
    let body = (&session, vec![("talk", talk)], "", token("fussy_bind"));
    let ask = Some("Allow the shortcut.");
    let bound = p.ask(s, (KEYS, "BindShortcuts"), &body, ask);
    type Pressed = (OwnedObjectPath, String, u64, HashMap<String, OwnedValue>);
    let times = |name: &str| heard.all::<Pressed>(name).len();
    let result = bound.and_then(|(code, _)| {
        s.check("It was allowed", code == DONE)?;
        s.by_person(
            "Hold F9, or the keys that you chose, for a moment.",
            "The app hears that the keys went down",
            |_| times("Activated") > 0,
        )?;
        s.by_person("Let the keys go.", "It hears that they came up", |_| {
            times("Deactivated") > 0
        })
    });
    p.end(&session);
    result
}

fn settings(s: &mut Stage) -> Outcome {
    const SETTINGS: &str = "org.freedesktop.portal.Settings";
    const LOOK: &str = "org.freedesktop.appearance";
    let p = portal(s)?;
    p.has(SETTINGS)?;
    let answer = p.bus.call(interface(SETTINGS), "ReadAll", &(vec![LOOK],))?;
    let all: HashMap<String, HashMap<String, OwnedValue>> =
        answer.body().deserialize().unwrap_or_default();
    let look = all.get(LOOK);
    s.check("The app hears how the desktop looks", look.is_some())?;
    let of = |name: &str| {
        look.and_then(|l| l.get(name))
            .and_then(|v| v.try_clone().ok())
    };
    let scheme = of("color-scheme").and_then(|v| u32::try_from(v).ok());
    s.check(
        "It hears whether it is dark",
        scheme.is_some_and(|v| v <= 2),
    )?;
    s.note(match scheme {
        Some(1) => "The desktop is dark",
        Some(2) => "The desktop is light",
        _ => "The desktop leaves it to the app",
    });
    let one = p
        .bus
        .call(interface(SETTINGS), "Read", &(LOOK, "color-scheme"))?;
    let one: Option<OwnedValue> = one.body().deserialize().ok();
    // The old request wraps the value twice.
    let one = one.and_then(|v| match &*v {
        Value::Value(inner) => u32::try_from(&**inner).ok(),
        other => u32::try_from(other).ok(),
    });
    s.check("The old way of asking says the same", one == scheme)?;
    match of("accent-color").map(<(f64, f64, f64)>::try_from) {
        Some(Ok((r, g, b))) => {
            let colour = [r, g, b].map(|v| (v * 255.0).round());
            s.note(format!("The accent colour is {colour:?}"));
        }
        Some(Err(_)) => return s.check("The accent colour is three numbers", false),
        None => s.note("There is no accent colour"),
    }
    let missing = p
        .bus
        .call(interface(SETTINGS), "Read", &("org.meros.fussy", "nothing"));
    s.check("A setting that nobody has is an error", missing.is_err())
}

fn inhibit(s: &mut Stage) -> Outcome {
    const INHIBIT: &str = "org.freedesktop.portal.Inhibit";
    /// Not idle.
    const IDLE: u32 = 8;
    let p = portal(s)?;
    p.has(INHIBIT)?;
    let mut options = token("fussy_awake");
    options.insert("reason", Value::from("fussy tries it"));
    let answer = p
        .bus
        .call(interface(INHIBIT), "Inhibit", &("", IDLE, options))?;
    let handle = answer.body().deserialize::<OwnedObjectPath>();
    let handle = handle.map_err(|e| Stop::Failed(format!("The wish has no name: {e}.")))?;
    s.check("The desktop takes the wish", true)?;
    let place = Place(PORTAL, handle.as_str(), REQUEST);
    p.bus.call(place, "Close", &())?;
    s.check("The app can take it back", true)
}

fn background(s: &mut Stage) -> Outcome {
    const BACKGROUND: &str = "org.freedesktop.portal.Background";
    let p = portal(s)?;
    p.has(BACKGROUND)?;
    let mut options = token("fussy_background");
    options.insert("reason", Value::from("fussy tries it"));
    options.insert("autostart", Value::from(false));
    let ask = Some("Allow it or not, if the desktop asks.");
    let body = ("", options);
    let (code, of) = p.ask(s, (BACKGROUND, "RequestBackground"), &body, ask)?;
    let may = of.get("background").and_then(|v| bool::try_from(v).ok());
    s.check(
        "The app hears what was decided",
        code != DONE || may.is_some(),
    )?;
    s.note(if may == Some(true) {
        "It may run in the background"
    } else {
        "It may not run in the background"
    });
    let starts = of.get("autostart").and_then(|v| bool::try_from(v).ok());
    s.check("It does not start at login", starts != Some(true))
}

fn open(s: &mut Stage) -> Outcome {
    const OPEN: &str = "org.freedesktop.portal.OpenURI";
    let p = portal(s)?;
    p.has(OPEN)?;
    let no = |e: std::io::Error| Stop::Failed(format!("No file to open: {e}"));
    let mut file = tempfile::Builder::new()
        .prefix("fussy-")
        .suffix(".txt")
        .tempfile()
        .map_err(no)?;
    std::io::Write::write_all(&mut file, b"fussy opened this file.\n").map_err(no)?;
    // Only to be read.
    let again = std::fs::File::open(file.path()).map_err(no)?;
    let mut options = token("fussy_open");
    options.insert("ask", Value::from(true));
    let body = ("", Fd::from(again.as_fd()), options);
    let ask = Some("Choose an app for the text file.");
    let (code, _) = p.ask(s, (OPEN, "OpenFile"), &body, ask)?;
    s.check("An app was chosen", code == DONE)?;
    s.judge_desktop("Does an app show \"fussy opened this file\"?", |_| Ok(()))
}

fn idle(s: &mut Stage) -> Outcome {
    let idle_ms = if s.has_hands() { 300 } else { 1000 };
    let bus = s.bus()?;
    let saver = Place(SAVER, "/org/freedesktop/ScreenSaver", SAVER);
    let app = s.app("browser")?;
    s.window(app, "A video", "Do not touch anything for ten seconds.")?;
    let seat = s.global(app, "wl_seat")?;
    let notifier = s.global(app, "ext_idle_notifier_v1")?;
    let wait = vec![A::U(idle_ms), A::O(seat)];
    let idle = s[app].call(notifier, "get_idle_notification", wait);
    let is_idle = move |s: &Stage| s[app].count(idle, "idled") > s[app].count(idle, "resumed");
    s.person(
        "Take your hands off the mouse and the keyboard.",
        |_| Ok(()),
        "Without input the computer counts as idle",
        is_idle,
    )?;
    let answer = bus.call(saver, "Inhibit", &("fussy", "A video plays"))?;
    let cookie: u32 = answer.body().deserialize().unwrap_or_default();
    s.check("The browser gets a number for its wish", cookie != 0)?;
    let held = s.expect("The computer is not idle any more", |s| !is_idle(s));
    let long = std::time::Duration::from_millis(u64::from(idle_ms) * 5 / 2);
    let held = held.and_then(|()| s.never("It does not become idle", long, is_idle));
    bus.call(saver, "UnInhibit", &cookie)?;
    held?;
    s.expect("Afterwards it does", is_idle)
}
