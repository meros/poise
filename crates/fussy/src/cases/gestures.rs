//! Gestures on a touchpad that go to the app: turning a map, zooming a picture.

use crate::case::{Case, Group, Need, Outcome};
use crate::client::A;
use crate::stage::Stage;

pub static CASE: Case = Case {
    name: "gestures",
    group: Group::Input,
    title: "Gestures on a touchpad",
    to_do: "Over the window: pinch with two fingers, swipe with three, and rest three fingers for a moment.",
    expect: "The app hears each gesture from its start to its end. One that the desktop uses itself does not come.",
    needs: &[Need::Global("zwp_pointer_gestures_v1", 3)],
    changes: None,
    run,
};

fn run(s: &mut Stage) -> Outcome {
    let app = s.app("map")?;
    let pointer = s.pointer(app)?;
    let window = s.window(app, "A map", "Pinch here with two fingers.")?;
    let manager = s.global(app, "zwp_pointer_gestures_v1")?;
    let mut get = |request| s[app].call(manager, request, vec![A::O(pointer)]);
    let pinch = get("get_pinch_gesture");
    let swipe = get("get_swipe_gesture");
    let hold = get("get_hold_gesture");
    s.by_person(
        "Pinch with two fingers over the window.",
        "A pinch arrives, with its start, its steps and its end",
        |s| s[app].count(pinch, "update") > 0 && s[app].count(pinch, "end") > 0,
    )?;
    let last = s[app].of(pinch, "update").last();
    let last = last.map_or(1.0, |e| e.fixed(3));
    s.check("It says how much larger or smaller", last > 0.0)?;
    s.write(app, window, "Swipe with three fingers.");
    s.by_person(
        "Swipe with three fingers. If the desktop takes that, use four.",
        "A swipe arrives, with its start, its steps and its end",
        |s| s[app].count(swipe, "update") > 0 && s[app].count(swipe, "end") > 0,
    )?;
    s.write(
        app,
        window,
        "Rest three fingers on the touchpad, then lift them.",
    );
    s.by_person(
        "Rest three fingers on the touchpad without moving, then lift them.",
        "A hold arrives, with its start and its end",
        |s| s[app].count(hold, "begin") > 0 && s[app].count(hold, "end") > 0,
    )?;
    let pairs = [pinch, swipe, hold]
        .iter()
        .all(|g| s[app].count(*g, "begin") == s[app].count(*g, "end"));
    s.check("Each gesture that began has ended", pairs)
}
