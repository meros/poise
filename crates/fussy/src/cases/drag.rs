//! Dragging from one app to another: with several types and actions, one that ends nowhere, and a
//! tab that becomes a window.

use crate::case::{Case, Group, Need, Outcome};
use crate::client::{A, Window};
use crate::paint::Rect;
use crate::stage::{App, BLUE, Stage, Tile};
use crate::transfer::{hand_over, offers, types};

pub static TYPES: Case = Case {
    name: "drag-types",
    group: Group::Clipboard,
    title: "Something is dragged from one app to another",
    to_do: "Drag the blue box into the window called \"Drop here\".",
    expect: "The other app chooses the type and whether it is moved or copied, and gets it.",
    needs: &[Need::Global("wl_data_device_manager", 3)],
    changes: None,
    run: all_types,
};

pub static CANCEL: Case = Case {
    name: "drag-cancel",
    group: Group::Clipboard,
    title: "A drag that ends nowhere",
    to_do: "Drag the blue box into the window called \"Not here\", twice.",
    expect: "Nothing is dropped, the first app hears of it, and the mouse works as before.",
    needs: &[Need::Global("wl_data_device_manager", 3)],
    changes: None,
    run: cancelled,
};

pub static WINDOW: Case = Case {
    name: "drag-window",
    group: Group::Clipboard,
    title: "A tab that is dragged out of its window",
    to_do: "Drag the blue tab out of its window.",
    expect: "The tab becomes a window that hangs on the pointer, and stays where you let it go.",
    needs: &[
        Need::Global("wl_data_device_manager", 3),
        Need::Global("xdg_toplevel_drag_manager_v1", 1),
    ],
    changes: None,
    run: window,
};

const BOX: Rect = Rect::new(20.0, 90.0, 140.0, 60.0);
/// `wl_data_device_manager.dnd_action`
const COPY: u32 = 1;
const MOVE: u32 = 2;

struct Two {
    from: App,
    first: Window,
    to: App,
    second: Window,
    /// The `wl_data_device` of the app where it is dropped.
    drop: u32,
}

fn two(s: &mut Stage, title: &str) -> Outcome<Two> {
    let to = s.app("target")?;
    let second = s.window(to, title, "")?;
    let from = s.app("source")?;
    let first = s.window(from, "Drag from here", "")?;
    s.tiles(from, first, vec![Tile::new(BOX, BLUE, "Drag me")]);
    let drop = device(s, to)?;
    if s.has_hands() {
        // While something is dragged nobody can look for it.
        s.point_at(to, second, (100.0, 100.0))?;
    }
    Ok(Two {
        from,
        first,
        to,
        second,
        drop,
    })
}

fn device(s: &mut Stage, app: App) -> Outcome<u32> {
    let seat = s.global(app, "wl_seat")?;
    let manager = s.global(app, "wl_data_device_manager")?;
    Ok(s[app].call(manager, "get_data_device", vec![A::O(seat)]))
}

/// A press in the blue box, and a source for what is dragged.
fn press(s: &mut Stage, two: &Two, ask: &str, mimes: &[&str]) -> Outcome<(u32, u32)> {
    let (app, window) = (two.from, two.first);
    let pointer = s.pointer(app)?;
    let from = s.presses(app).len();
    s.person(
        ask,
        |s| {
            s.point_at(app, window, (60.0, 120.0))?;
            s.button(true);
            Ok(())
        },
        "The press arrives in the blue box",
        |s| s.clicked(app, window, from) == Some(0),
    )?;
    let press = s[app].of(pointer, "button").filter(|e| e.word(3) == 1);
    let serial = press.last().map_or(0, |e| e.word(0));
    let manager = s.global(app, "wl_data_device_manager")?;
    let source = s[app].call(manager, "create_data_source", vec![]);
    offers(s, app, source, mimes);
    s[app].call(source, "set_actions", vec![A::U(COPY | MOVE)]);
    Ok((source, serial))
}

fn start(s: &mut Stage, two: &Two, source: u32, serial: u32) -> Outcome {
    let device = device(s, two.from)?;
    let of = vec![A::O(source), A::O(two.first.surface), A::O(0), A::U(serial)];
    s[two.from].call(device, "start_drag", of);
    s.settle(two.from)
}

/// Bring it over the other window. Gives the offer there, and the number of its `enter`.
fn over(s: &mut Stage, two: &Two, ask: &str) -> Outcome<(u32, u32)> {
    let (to, second, drop) = (two.to, two.second, two.drop);
    let before = s[to].count(drop, "enter");
    s.person(
        ask,
        |s| s.carry_to(to, second, (100.0, 100.0)),
        "The other app hears that something is over it",
        |s| s[to].count(drop, "enter") > before,
    )?;
    let enter = s[to].of(drop, "enter").last();
    Ok(enter.map_or((0, 0), |e| (e.word(4), e.word(0))))
}

fn let_go(s: &mut Stage, what: &str, done: impl FnMut(&Stage) -> bool) -> Outcome {
    let own = |s: &mut Stage| {
        s.button(false);
        Ok(())
    };
    s.person("Let go of the button.", own, what, done)
}

fn all_types(s: &mut Stage) -> Outcome {
    let two = two(s, "Drop here")?;
    let (from, to) = (two.from, two.to);
    let mimes = ["text/uri-list", "text/plain", "application/x-fussy"];
    let ask = "Drag the blue box into the window called \"Drop here\".";
    let (source, serial) = press(s, &two, ask, &mimes)?;
    start(s, &two, source, serial)?;
    let (offer, entered) = over(s, &two, ask)?;
    s.check(
        "It hears all types, in their order",
        types(s, to, offer) == mimes,
    )?;
    s.expect("It hears that the thing can be moved or copied", |s| {
        let last = s[to].of(offer, "source_actions").last();
        last.is_some_and(|e| e.word(0) == COPY | MOVE)
    })?;

    let accept = vec![A::U(entered), A::S(mimes[2])];
    s[to].call(offer, "accept", accept);
    s.expect("The first app hears which type is wanted", |s| {
        let last = s[from].of(source, "target").last();
        last.is_some_and(|e| e.text(0) == mimes[2])
    })?;
    for (action, name) in [(MOVE, "moved"), (COPY, "copied")] {
        let wanted = vec![A::U(COPY | MOVE), A::U(action)];
        s[to].call(offer, "set_actions", wanted);
        s.expect(&format!("Both hear that it would be {name}"), |s| {
            let is = |app: App, object| {
                let last = s[app].of(object, "action").last();
                last.is_some_and(|e| e.word(0) == action)
            };
            is(to, offer) && is(from, source)
        })?;
    }

    let_go(s, "It is dropped", |s| s[to].count(two.drop, "drop") > 0)?;
    let data = b"dragged";
    let got = hand_over(s, (to, offer), (from, source), mimes[2], data)?;
    s.check("What was dragged arrives", got == data)?;
    s[to].call(offer, "finish", vec![]);
    s[to].call(offer, "destroy", vec![]);
    s.expect("The first app hears that all is done", |s| {
        s[from].count(source, "dnd_drop_performed") > 0 && s[from].count(source, "dnd_finished") > 0
    })?;
    // Sway says both. Apps do not mind, as they listen no more by then.
    if s[from].count(source, "cancelled") > 0 {
        s.note("After that it hears that nothing came of it");
    }
    Ok(())
}

fn cancelled(s: &mut Stage) -> Outcome {
    let two = two(s, "Not here")?;
    let (from, to) = (two.from, two.to);
    let ask = "Drag the blue box into the window called \"Not here\".";
    let (source, serial) = press(s, &two, ask, &["text/plain"])?;
    start(s, &two, source, serial)?;
    let (offer, entered) = over(s, &two, ask)?;
    // Nothing that the other app can use.
    s[to].call(offer, "accept", vec![A::U(entered), A::S("")]);
    s.settle(to)?;
    let_go(s, "The first app hears that nothing came of it", |s| {
        s[from].count(source, "cancelled") > 0
    })?;
    s.expect("The other app hears that it is gone", |s| {
        s[to].count(two.drop, "leave") > 0
    })?;
    s.check("Nothing was dropped", s[to].count(two.drop, "drop") == 0)?;

    s.write(from, two.first, "Once more. It goes away by itself.");
    let (source, serial) = press(s, &two, ask, &["text/plain"])?;
    start(s, &two, source, serial)?;
    over(s, &two, ask)?;
    let before = s[to].count(two.drop, "leave");
    s[from].call(source, "destroy", vec![]);
    s.expect("What is dragged goes away with its app's word", |s| {
        s[to].count(two.drop, "leave") > before
    })?;
    if s.has_hands() {
        s.button(false);
    }
    let pointer = s.pointer(to)?;
    s.person(
        "Let go, and click in the window called \"Not here\".",
        |s| {
            s.point_at(to, two.second, (100.0, 140.0))?;
            s.click();
            Ok(())
        },
        "The mouse works as before",
        |s| s[to].count(pointer, "button") > 0,
    )
}

fn window(s: &mut Stage) -> Outcome {
    let two = two(s, "Another window")?;
    let app = two.from;
    let ask = "Drag the blue tab out of its window.";
    let (source, serial) = press(s, &two, ask, &["application/x-fussy-tab"])?;
    let manager = s.global(app, "xdg_toplevel_drag_manager_v1")?;
    let hangs = s[app].call(manager, "get_xdg_toplevel_drag", vec![A::O(source)]);
    start(s, &two, source, serial)?;
    let tab = s.window_before(app, "The tab", |c, w| {
        c.call(hangs, "attach", vec![A::O(w.role), A::I(40), A::I(20)]);
    });
    s.show(app, tab, "The tab", "Let go anywhere.")?;
    s.next_frame(app, tab, "The tab is a window")?;
    over(
        s,
        &two,
        "Drag it over the window called \"Another window\".",
    )?;
    s.next_frame(app, tab, "It is still shown under the pointer")?;
    let_go(s, "The app hears that it was let go", |s| {
        s[app].count(source, "dnd_drop_performed") + s[app].count(source, "cancelled") > 0
    })?;
    s[app].call(hangs, "destroy", vec![]);
    s[app].call(source, "destroy", vec![]);
    s.next_frame(app, tab, "The window stays after that")?;
    s.judge(app, tab, "Is the window where you let it go?")
}
