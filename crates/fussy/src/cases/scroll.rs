//! Scrolling, as an app hears it: fine steps, what it came from, and where it ends.

use crate::case::{Case, Group, Need, Outcome};
use crate::client::Event;
use crate::stage::Stage;

pub static CASE: Case = Case {
    name: "scroll",
    group: Group::Input,
    title: "Scrolling in fine steps",
    to_do: "Scroll down over the window, with a wheel or with two fingers.",
    expect: "The app hears how far, and whether it was a wheel or fingers. Fingers that leave the touchpad end the scroll.",
    needs: &[Need::Global("wl_seat", 5)],
    changes: None,
    run,
};

const WHEEL: u32 = 0;
const FINGER: u32 = 1;

fn run(s: &mut Stage) -> Outcome {
    let app = s.app("app")?;
    let pointer = s.pointer(app)?;
    let window = s.window(app, "Something long", "Scroll down here.")?;
    s.person(
        "Scroll down over the window.",
        |s| {
            s.point_at(app, window, (60.0, 90.0))?;
            s.turn_wheel(1);
            Ok(())
        },
        "The scroll arrives",
        |s| {
            let mut all = s[app].of(pointer, "axis");
            all.any(|e| e.word(1) == 0 && e.fixed(2) > 0.0)
        },
    )?;
    let source = s[app].of(pointer, "axis_source").last().map(|e| e.word(0));
    s.check("The app hears what it came from", source.is_some())?;
    if source == Some(WHEEL) {
        // Version 8 has 120 parts of a notch in place of whole notches.
        let new = s[app].globals["wl_seat"][0].1 >= 8;
        let (name, whole) = if new {
            ("axis_value120", 120)
        } else {
            ("axis_discrete", 1)
        };
        let first = s[app].of(pointer, name).next().map(|e| e.int(1));
        s.check(
            "A wheel says how much of a notch it turned",
            first.is_some(),
        )?;
        s.note(if first.is_some_and(|v| v % whole == 0) {
            "It was a whole notch"
        } else {
            "It was a part of a notch"
        });
        let other = if new {
            "axis_discrete"
        } else {
            "axis_value120"
        };
        s.check(
            "It says so in one way, not in two",
            s[app].count(pointer, other) == 0,
        )?;
    } else if source == Some(FINGER) {
        s.by_person(
            "Take the fingers off the touchpad.",
            "The end of the scroll arrives",
            |s| s[app].count(pointer, "axis_stop") > 0,
        )?;
    }
    s.settle(app)?;
    let mine: Vec<&Event> = s[app]
        .events
        .iter()
        .filter(|e| e.object == pointer)
        .collect();
    let ends = mine.last().is_some_and(|e| e.name == "frame");
    s.check("What belongs together ends with a \"frame\"", ends)
}
