//! Notifications as only a few apps send them.

use std::collections::HashSet;
use std::io::Write as _;

use zbus::zvariant::{Structure, StructureBuilder};

use crate::bus::Signals;
use crate::case::{Case, Group, Need, Outcome, Stop};
use crate::cases::notice::{NOTIFICATIONS, Notice, SECOND, SERVICE, Shown, TIME_OVER, can};
use crate::stage::Stage;

pub static REPLY: Case = Case {
    name: "notify-reply",
    group: Group::Notifications,
    title: "An answer in the notification",
    to_do: "Answer \"yes\" in the notification.",
    expect: "The app gets the text that was typed.",
    needs: &[Need::Service(SERVICE)],
    changes: None,
    run: reply,
};

pub static REPLACE: Case = Case {
    name: "notify-replace",
    group: Group::Notifications,
    title: "A download that goes on",
    to_do: "Nothing.",
    expect: "One notification changes five times, and none is added.",
    needs: &[Need::Service(SERVICE)],
    changes: None,
    run: replace,
};

pub static IMAGE: Case = Case {
    name: "notify-image",
    group: Group::Notifications,
    title: "Pictures in every form",
    to_do: "Look at the notifications, and say whether they are right.",
    expect: "Four have a picture that is red at the left and blue at the right. Three broken ones have none.",
    needs: &[Need::Service(SERVICE)],
    changes: None,
    run: image,
};

pub static URGENCY: Case = Case {
    name: "notify-urgency",
    group: Group::Notifications,
    title: "Quiet, normal and critical",
    to_do: "Look at the notifications, and say whether they are right.",
    expect: "The critical one stands out and stays. The quiet one does not disturb.",
    needs: &[Need::Service(SERVICE)],
    changes: None,
    run: urgency,
};

pub static LONG: Case = Case {
    name: "notify-long",
    group: Group::Notifications,
    title: "A very long text with markup",
    to_do: "Look at the notifications, and say whether they are right.",
    expect: "The long one is cut or scrolls. No tags are to be seen in the second one.",
    needs: &[Need::Service(SERVICE)],
    changes: None,
    run: long,
};

pub static FLOOD: Case = Case {
    name: "notify-flood",
    group: Group::Notifications,
    title: "Forty at once",
    to_do: "Look at the notifications, and say whether they are right.",
    expect: "The desktop stays usable, and nothing covers the screen.",
    needs: &[Need::Service(SERVICE)],
    changes: None,
    run: flood,
};

pub static SOUND: Case = Case {
    name: "notify-sound",
    group: Group::Notifications,
    title: "A sound",
    to_do: "Listen.",
    expect: "There is one sound and not two, or none where the desktop plays none.",
    needs: &[Need::Service(SERVICE)],
    changes: None,
    run: sound,
};

fn closed(heard: &Signals, id: u32) -> Option<u32> {
    let all: Vec<(u32, u32)> = heard.all("NotificationClosed");
    all.into_iter()
        .find(|(of, _)| *of == id)
        .map(|(_, why)| why)
}

/// A desktop that has crashed does not answer. It may start again, so it is asked for its name first.
fn still_there(s: &mut Stage, bus: &crate::bus::Bus, before: &str) -> Outcome {
    let same = owner(bus).is_ok_and(|now| now == before);
    s.check("The desktop goes on", same)
}

/// Which program shows the notifications.
fn owner(bus: &crate::bus::Bus) -> Outcome<String> {
    let place = crate::bus::Place(
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
    );
    // Starts it where it is not running yet.
    can(bus)?;
    let answer = bus.call(place, "GetNameOwner", &SERVICE)?;
    Ok(answer.body().deserialize().unwrap_or_default())
}

fn reply(s: &mut Stage) -> Outcome {
    let bus = s.bus()?;
    if !can(&bus)?.iter().any(|c| c == "inline-reply") {
        return Err(Stop::NotOffered(
            "Notifications have no field for an answer on this desktop.".into(),
        ));
    }
    let heard = bus.listen(SERVICE, SERVICE)?;
    let mut shown = Shown::on(&bus);
    let id = shown.add(
        Notice {
            text: "Are you coming?",
            buttons: &["default", "Open", "inline-reply", "Reply"],
            ..Notice::new("A message")
        }
        .hint("x-kde-reply-placeholder-text", "Write yes"),
    )?;
    let answers = || -> Vec<String> {
        let all: Vec<(u32, String)> = heard.all("NotificationReplied");
        let own = all.into_iter().filter(|(of, _)| *of == id);
        own.map(|(_, text)| text).collect()
    };
    s.by_person(
        "Press \"Reply\" in the notification, write yes and press Enter.",
        "The app gets an answer",
        |_| !answers().is_empty(),
    )?;
    s.check("It is \"yes\"", answers()[0].eq_ignore_ascii_case("yes"))?;
    s.never("It comes once", SECOND, |_| answers().len() > 1)
}

fn replace(s: &mut Stage) -> Outcome {
    let bus = s.bus()?;
    let heard = bus.listen(SERVICE, SERVICE)?;
    let mut shown = Shown::on(&bus);
    let id = shown.add(Notice::new("Download: 0 %").hint("value", 0_i32))?;
    for part in [20, 40, 60, 80, 100_i32] {
        let title = format!("Download: {part} %");
        let notice = Notice {
            replaces: id,
            ..Notice::new(&title)
        };
        let now = notice.hint("value", part).send(&bus)?;
        s.check("The notification keeps its number", now == id)?;
    }
    s.check("It was not closed in between", closed(&heard, id).is_none())?;
    bus.call(NOTIFICATIONS, "CloseNotification", &id)?;
    s.expect("It goes when the app says so", |_| {
        closed(&heard, id).is_some()
    })?;
    let gone = Notice {
        replaces: id,
        ..Notice::new("Another download")
    };
    let next = shown.add(gone)?;
    s.check("One that is gone can be replaced too", next != 0)
}

/// `image-data`: width, height, bytes in a row, alpha, bits, channels, and the pixels.
fn pixels(alpha: bool, padding: usize) -> (i32, i32, i32, bool, i32, i32, Vec<u8>) {
    const SIDE: usize = 64;
    let channels = if alpha { 4 } else { 3 };
    let mut data = Vec::new();
    for _ in 0..SIDE {
        for x in 0..SIDE {
            let colour = if x < SIDE / 2 {
                [208, 48, 48, 255]
            } else {
                [48, 80, 192, 255]
            };
            data.extend(&colour[..channels]);
        }
        data.extend(std::iter::repeat_n(0, padding));
    }
    let row = SIDE * channels + padding;
    let side = SIDE as i32;
    (side, side, row as i32, alpha, 8, channels as i32, data)
}

fn hint(of: (i32, i32, i32, bool, i32, i32, Vec<u8>)) -> Structure<'static> {
    let all = StructureBuilder::new()
        .add_field(of.0)
        .add_field(of.1)
        .add_field(of.2)
        .add_field(of.3)
        .add_field(of.4)
        .add_field(of.5)
        .add_field(of.6);
    all.build().expect("seven fields")
}

fn image(s: &mut Stage) -> Outcome {
    let bus = s.bus()?;
    let before = owner(&bus)?;
    let mut shown = Shown::on(&bus);
    let no = |e: std::io::Error| Stop::Failed(format!("No file for the picture: {e}"));
    let mut file = tempfile::Builder::new()
        .suffix(".svg")
        .tempfile()
        .map_err(no)?;
    write!(
        file,
        "<svg xmlns='http://www.w3.org/2000/svg' width='64' height='64'>\
         <rect width='32' height='64' fill='#d03030'/>\
         <rect x='32' width='32' height='64' fill='#3050c0'/></svg>"
    )
    .map_err(no)?;
    let path = file.path().display().to_string();
    // The good ones last: a desktop may only show the newest.
    let mut short = pixels(true, 0);
    short.6.truncate(100);
    shown.add_alone(Notice::new("Broken: too few pixels").hint("image-data", hint(short)))?;
    let mut huge = pixels(true, 0);
    (huge.0, huge.1, huge.2) = (i32::MAX, i32::MAX, i32::MAX);
    shown.add_alone(
        Notice::new("Broken: a size beyond all measure").hint("image-data", hint(huge)),
    )?;
    let mut below = pixels(false, 0);
    (below.0, below.2) = (-64, -192);
    shown.add_alone(Notice::new("Broken: a size below nothing").hint("image-data", hint(below)))?;
    shown.add_alone(Notice::new("1: pixels").hint("image-data", hint(pixels(false, 0))))?;
    shown.add_alone(Notice::new("2: with alpha").hint("image-data", hint(pixels(true, 0))))?;
    shown
        .add_alone(Notice::new("3: rows with a gap").hint("image-data", hint(pixels(false, 7))))?;
    shown.add_alone(Notice::new("4: a file").hint("image-path", path.as_str()))?;
    still_there(s, &bus, &before)?;
    s.judge_desktop(
        "Have the numbered ones a picture, red at the left and blue at the right?",
        |_| Ok(()),
    )
}

fn urgency(s: &mut Stage) -> Outcome {
    let bus = s.bus()?;
    let heard = bus.listen(SERVICE, SERVICE)?;
    let mut shown = Shown::on(&bus);
    let mut ids = Vec::new();
    for (level, title) in [(0_u8, "Quiet"), (1, "Normal"), (2, "Critical")] {
        let notice = Notice {
            stay: -1,
            ..Notice::new(title)
        };
        ids.push(shown.add(notice.hint("urgency", level))?);
    }
    let short = Notice {
        stay: 500,
        ..Notice::new("Half a second")
    };
    let short = shown.add(short)?;
    let went = s.pump_until(s.options.answer, |_| closed(&heard, short).is_some())?;
    s.note(if went {
        "The one for half a second went by itself"
    } else {
        "The one for half a second stayed: the desktop has times of its own"
    });
    if went {
        s.check(
            "The app hears that its time was over",
            closed(&heard, short) == Some(TIME_OVER),
        )?;
    }
    s.judge_desktop(
        "Does the critical one stand out, and is it still there?",
        |_| Ok(()),
    )?;
    s.check(
        "The critical one was not closed by itself",
        closed(&heard, ids[2]) != Some(TIME_OVER),
    )
}

fn long(s: &mut Stage) -> Outcome {
    let bus = s.bus()?;
    let before = owner(&bus)?;
    let mut shown = Shown::on(&bus);
    let words = "A text that does not end, as some apps send their whole log. ".repeat(200);
    let word = "x".repeat(5000);
    let markup = "<b>Bold</b>, <i>slanted</i>, <u>underlined</u>, <a href='https://example.org'>a link</a> \
                  &amp; &lt;brackets&gt;<img src='/nowhere.png' alt='no picture'/>";
    let broken = "<b>never closed, 3 < 5 && 7 > 2, <nonsense>, &nothing; </i>";
    for (title, text) in [
        ("A long text", &*words),
        ("With markup", markup),
        ("With broken markup", broken),
        ("One word", &*word),
        ("مرحبا بالعالم", "نص من اليمين إلى اليسار 👩‍👩‍👧‍👦"),
        ("", "Without a title"),
        ("Without a text", ""),
        ("A title\nin two lines", "And a text\n\n\n\nwith gaps"),
    ] {
        let notice = Notice {
            text,
            ..Notice::new(title)
        };
        shown.add_alone(notice)?;
    }
    s.check(
        "The desktop takes them all",
        shown.all.iter().all(|id| *id != 0),
    )?;
    still_there(s, &bus, &before)?;
    s.judge_desktop(
        "Can all of them be read, and does none cover the screen?",
        |_| Ok(()),
    )
}

fn flood(s: &mut Stage) -> Outcome {
    let bus = s.bus()?;
    let before = owner(&bus)?;
    let heard = bus.listen(SERVICE, SERVICE)?;
    let ids: Vec<u32> = {
        let mut shown = Shown::on(&bus);
        for i in 1..=40 {
            let title = format!("Number {i} of 40");
            shown.add(Notice::new(&title))?;
        }
        let different: HashSet<&u32> = shown.all.iter().collect();
        s.check("Each has a number of its own", different.len() == 40)?;
        s.judge_desktop("Can the desktop still be used?", |_| Ok(()))?;
        shown.all.clone()
    };
    s.expect("The app hears of each that it is gone", |_| {
        ids.iter().all(|id| closed(&heard, *id).is_some())
    })?;
    still_there(s, &bus, &before)
}

fn sound(s: &mut Stage) -> Outcome {
    let bus = s.bus()?;
    let plays = can(&bus)?.iter().any(|c| c == "sound");
    s.note(if plays {
        "The desktop says that it plays sounds"
    } else {
        "The desktop says that it plays no sounds"
    });
    let mut shown = Shown::on(&bus);
    shown.add(Notice::new("With a sound").hint("sound-name", "message-new-instant"))?;
    shown.add(
        Notice::new("Without one")
            .hint("sound-name", "message-new-instant")
            .hint("suppress-sound", true),
    )?;
    s.judge_desktop(
        if plays {
            "Was there one sound?"
        } else {
            "Was it silent?"
        },
        |_| Ok(()),
    )
}
