//! Copying and pasting where it is hard: very much, very slowly, and never.

use std::time::Duration;

use crate::case::{Case, Group, Need, Outcome, Stop};
use crate::client::{A, Window};
use crate::stage::{App, Stage};
use crate::transfer::{ask, asked, drop_by_drop, hand_over, offers, read, types};

pub static LARGE: Case = Case {
    name: "clipboard-large",
    group: Group::Clipboard,
    title: "32 MB on the clipboard",
    to_do: "Nothing.",
    expect: "All of it arrives, in the right order.",
    needs: &[Need::Global("wl_data_device_manager", 3)],
    changes: Some("It replaces what you have copied."),
    run: large,
};

pub static SLOW: Case = Case {
    name: "clipboard-slow",
    group: Group::Clipboard,
    title: "An app that hands over its text drop by drop",
    to_do: "Nothing.",
    expect: "The text arrives in the end. An app that never hands it over holds up nothing else.",
    needs: &[Need::Global("wl_data_device_manager", 3)],
    changes: Some("It replaces what you have copied."),
    run: slow,
};

pub static PRIMARY: Case = Case {
    name: "clipboard-primary",
    group: Group::Clipboard,
    title: "The clipboard of the middle mouse button",
    to_do: "Nothing.",
    expect: "The text that is marked in one window comes to the other, and what was copied stays as it was.",
    needs: &[
        Need::Global("wl_data_device_manager", 3),
        Need::Global("zwp_primary_selection_device_manager_v1", 1),
    ],
    changes: Some("It replaces what you have copied and what you have marked."),
    run: primary,
};

const TEXT: &str = "text/plain;charset=utf-8";

/// One kind of clipboard: its manager, and what the requests of that are called.
struct Kind {
    manager: &'static str,
    create: &'static str,
    device: &'static str,
}

const COPIED: Kind = Kind {
    manager: "wl_data_device_manager",
    create: "create_data_source",
    device: "get_data_device",
};
const MARKED: Kind = Kind {
    manager: "zwp_primary_selection_device_manager_v1",
    create: "create_source",
    device: "get_device",
};

/// Two apps with a window each. What the first copies, the second can read.
struct Two {
    from: App,
    to: App,
    first: Window,
    second: Window,
}

fn two(s: &mut Stage) -> Outcome<Two> {
    let to = s.app("reader")?;
    let second = s.window(to, "Pasted here", "")?;
    let from = s.app("writer")?;
    let first = s.window(from, "Copied here", "")?;
    Ok(Two {
        from,
        to,
        first,
        second,
    })
}

fn device(s: &mut Stage, app: App, kind: &Kind) -> Outcome<u32> {
    let seat = s.global(app, "wl_seat")?;
    let manager = s.global(app, kind.manager)?;
    Ok(s[app].call(manager, kind.device, vec![A::O(seat)]))
}

/// Copy or mark something in the first window. Gives the source, and the offer that the second
/// app gets when its window has the keyboard.
fn copy(s: &mut Stage, two: &Two, kind: &Kind, mimes: &[&str]) -> Outcome<(u32, u32)> {
    let there = device(s, two.to, kind)?;
    let here = device(s, two.from, kind)?;
    s.focus(two.from, two.first)?;
    let keyboard = s.keyboard(two.from)?;
    let serial = s[two.from].of(keyboard, "enter").last();
    let serial = serial.map_or(0, |e| e.word(0));
    let manager = s.global(two.from, kind.manager)?;
    let source = s[two.from].call(manager, kind.create, vec![]);
    offers(s, two.from, source, mimes);
    s[two.from].call(here, "set_selection", vec![A::O(source), A::U(serial)]);
    s.settle(two.from)?;
    // It gets the keyboard, and with it hears what there is to paste.
    s.close(two.from, two.first);
    s.focus(two.to, two.second)?;
    s.expect("The other app hears what there is to paste", |s| {
        let last = s[two.to].of(there, "selection").last();
        last.is_some_and(|e| types(s, two.to, e.word(0)) == mimes)
    })?;
    let last = s[two.to].of(there, "selection").last();
    Ok((source, last.map_or(0, |e| e.word(0))))
}

fn large(s: &mut Stage) -> Outcome {
    let two = two(s)?;
    let mime = "application/x-fussy";
    let (source, offer) = copy(s, &two, &COPIED, &[mime])?;
    let data: Vec<u8> = (0..8_u32 << 20).flat_map(u32::to_le_bytes).collect();
    let (reader, writer) = ((two.to, offer), (two.from, source));
    let got = hand_over(s, reader, writer, mime, &data)?;
    s.check("All of it arrives, in the right order", got == data)?;
    let got = hand_over(s, reader, writer, mime, b"again")?;
    s.check("It can be pasted once more", got == b"again")
}

fn slow(s: &mut Stage) -> Outcome {
    let two = two(s)?;
    let (source, offer) = copy(s, &two, &COPIED, &[TEXT, "text/html"])?;
    let mut from = ask(s, two.to, offer, TEXT)?;
    let asks = |s: &mut Stage| {
        s.expect("The app that copied is asked for it", |s| {
            s[two.from].count(source, "send") > 0
        })?;
        asked(s, two.from, source)
            .ok_or_else(|| Stop::Failed("The app that copied got no pipe.".into()))
    };
    let (_, to) = asks(s)?;
    let text = "Drop by drop";
    let wait = Duration::from_millis(if s.has_hands() { 5 } else { 150 });
    drop_by_drop(s, to, text, wait)?;
    let mut got = Vec::new();
    s.pump_until(s.options.answer, |_| read(&mut from, &mut got))?;
    s.check("The text arrives whole", got == text.as_bytes())?;

    // This one takes the pipe, and never writes.
    let mut from = ask(s, two.to, offer, "text/html")?;
    let never = asks(s)?;
    s.next_frame(two.to, two.second, "The window goes on while it waits")?;
    let (source, offer) = {
        // Somebody else can copy and paste meanwhile.
        let again = Two {
            first: s.window(two.from, "Copied here", "")?,
            ..two
        };
        copy(s, &again, &COPIED, &[TEXT])?
    };
    let (reader, writer) = ((two.to, offer), (two.from, source));
    let got = hand_over(s, reader, writer, TEXT, b"meanwhile")?;
    s.check(
        "Something else can be pasted meanwhile",
        got == b"meanwhile",
    )?;
    drop(never);
    let mut got = Vec::new();
    let mut ends = false;
    s.expect("An app that gives up ends the wait", |_| {
        ends |= read(&mut from, &mut got);
        ends
    })?;
    s.check("Nothing came of it", got.is_empty())
}

fn primary(s: &mut Stage) -> Outcome {
    let two = two(s)?;
    let (copied, _) = copy(s, &two, &COPIED, &[TEXT])?;
    let again = Two {
        first: s.window(two.from, "Marked here", "")?,
        ..two
    };
    let (source, offer) = copy(s, &again, &MARKED, &[TEXT])?;
    let (reader, writer) = ((two.to, offer), (two.from, source));
    let got = hand_over(s, reader, writer, TEXT, b"marked")?;
    s.check("The marked text arrives", got == b"marked")?;
    s.check(
        "What was copied is still there",
        s[two.from].count(copied, "cancelled") == 0,
    )
}
