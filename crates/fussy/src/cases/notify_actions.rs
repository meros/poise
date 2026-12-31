//! A notification with buttons, as from a chat or a calendar.

use std::collections::HashMap;

use zbus::zvariant::Value;

use crate::bus::{Bus, Place};
use crate::case::{Case, Group, Need, Outcome, Stop};
use crate::stage::Stage;

const SERVICE: &str = "org.freedesktop.Notifications";
const NOTIFICATIONS: Place<'_> = Place(SERVICE, "/org/freedesktop/Notifications", SERVICE);

pub static CASE: Case = Case {
    name: "notify-actions",
    group: Group::Notifications,
    title: "A notification with buttons",
    to_do: "Press \"Later\" in the notification.",
    expect: "The app hears which button it was, and the notification goes.",
    needs: &[Need::Service(SERVICE)],
    changes: None,
    run,
};

/// The app took its notification back.
const BY_THE_APP: u32 = 3;

fn run(s: &mut Stage) -> Outcome {
    let bus = s.bus()?;
    let heard = bus.listen(SERVICE, SERVICE)?;
    let answer = bus.call(NOTIFICATIONS, "GetCapabilities", &())?;
    let can: Vec<String> = answer.body().deserialize().unwrap_or_default();
    s.note(format!("The desktop says it can do: {}", can.join(", ")));
    if !can.iter().any(|c| c == "actions") {
        return Err(Stop::NotOffered(
            "Notifications have no buttons on this desktop.".into(),
        ));
    }

    let gone = notify(&bus, "One that goes by itself", &[], 0)?;
    s.check("A notification gets a number", gone != 0)?;
    bus.call(NOTIFICATIONS, "CloseNotification", &gone)?;
    let news = heard.clone();
    s.expect(
        "The app can take it back, and hears that it is gone",
        |_| {
            let closed: Vec<(u32, u32)> = news.all("NotificationClosed");
            closed.contains(&(gone, BY_THE_APP))
        },
    )?;

    let buttons = ["default", "Open", "later", "Later", "never", "Never"];
    let id = notify(&bus, "Lunch in ten minutes", &buttons, 0)?;
    s.check("The next one gets another number", id != 0 && id != gone)?;
    let pressed = |news: &crate::bus::Signals| -> Vec<String> {
        let all: Vec<(u32, String)> = news.all("ActionInvoked");
        let own = all.into_iter().filter(|(of, _)| *of == id);
        own.map(|(_, key)| key).collect()
    };
    let came = s.by_person(
        "Press \"Later\" in the notification.",
        "The app hears of the button",
        |_| !pressed(&heard).is_empty(),
    );
    if came.is_err() {
        // Nobody pressed it: do not leave it on the screen.
        let _ = bus.call(NOTIFICATIONS, "CloseNotification", &id);
    }
    came?;
    s.check(
        "It was the button called \"Later\"",
        pressed(&heard) == ["later"],
    )?;
    s.expect("The notification goes", |_| {
        let closed: Vec<(u32, u32)> = heard.all("NotificationClosed");
        closed.iter().any(|(of, _)| *of == id)
    })
}

/// Shows a notification and returns its number. `buttons` has the key and the text of each.
fn notify(bus: &Bus, title: &str, buttons: &[&str], replaces: u32) -> Outcome<u32> {
    let hints: HashMap<&str, Value<'_>> = HashMap::from([("urgency", Value::U8(1))]);
    let text = "Sent by fussy, a test client.";
    let stay = 0_i32;
    let body = ("fussy", replaces, "", title, text, buttons, hints, stay);
    let answer = bus.call(NOTIFICATIONS, "Notify", &body)?;
    let number = answer.body().deserialize();
    number.map_err(|e| {
        Stop::Failed(format!(
            "Notify answered something else than a number: {e}."
        ))
    })
}
