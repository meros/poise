//! Apps that do not take a new size as they should: too late, never, or another one.

use std::time::Duration;

use crate::case::{Case, Group, Need, Outcome};
use crate::client::Window;
use crate::stage::{App, Stage};

pub static LATE: Case = Case {
    name: "resize-late",
    group: Group::Windows,
    title: "An app that takes a new size late",
    to_do: "Change the size of the window called \"Slow\", if nothing does.",
    expect: "The other window goes on. The slow one fills its place after two seconds.",
    needs: &[Need::Global("xdg_wm_base", 1)],
    changes: None,
    run: late,
};

pub static NEVER: Case = Case {
    name: "resize-never",
    group: Group::Windows,
    title: "An app that never takes a new size",
    to_do: "Change the size of the window called \"Stubborn\", if nothing does.",
    expect: "The other window goes on, and the stubborn one is not drawn over it.",
    needs: &[Need::Global("xdg_wm_base", 1)],
    changes: None,
    run: never,
};

pub static OTHER: Case = Case {
    name: "resize-other-size",
    group: Group::Windows,
    title: "An app that takes another size",
    to_do: "Change the size of the window called \"Grid\", if nothing does.",
    expect: "The window is a bit smaller than its place, as a terminal is, and nothing jumps.",
    needs: &[Need::Global("xdg_wm_base", 1)],
    changes: None,
    run: other_size,
};

/// `polite`: it says that it has heard of the new size. Then a second window opens, and in a tiling
/// desktop the first gets another size by that.
fn resized(s: &mut Stage, title: &str, polite: bool) -> Outcome<[(App, Window); 2]> {
    let app = s.app("app")?;
    let window = s.window(app, title, "")?;
    let other = s.app("other app")?;
    let size = s.size_of(app, window);
    s.keep_size(app, window, Some(size));
    s[app].polite = polite;
    let neighbour = s.window(other, "Another window", "")?;
    s.person(
        &format!("Change the size of the window called \"{title}\"."),
        |_| Ok(()),
        "The window is asked for another size",
        |s| s.asked_size(app, window) != size,
    )?;
    s.next_frame(other, neighbour, "The other window goes on")?;
    Ok([(app, window), (other, neighbour)])
}

/// Say yes to the last size, as an app does that comes back.
fn catch_up(s: &mut Stage, app: App, window: Window) {
    s[app].polite = true;
    let last = s[app].of(window.xdg, "configure").last();
    let serial = last.map_or(0, |e| e.word(0));
    s[app].call(
        window.xdg,
        "ack_configure",
        vec![crate::client::A::U(serial)],
    );
}

fn late(s: &mut Stage) -> Outcome {
    let [(app, window), (other, neighbour)] = resized(s, "Slow", false)?;
    let late = Duration::from_millis(if s.has_hands() { 300 } else { 2000 });
    s.pump_until(late, |_| false)?;
    s.next_frame(other, neighbour, "The other window still goes on")?;
    catch_up(s, app, window);
    s.keep_size(app, window, None);
    s.next_frame(app, window, "The slow window is shown in its new size")?;
    s.judge(app, window, "Does it fill its place now?")
}

fn never(s: &mut Stage) -> Outcome {
    let [(app, window), (other, neighbour)] = resized(s, "Stubborn", false)?;
    s.next_frame(app, window, "The stubborn window is still asked to draw")?;
    s.judge(
        other,
        neighbour,
        "Is the stubborn window kept out of this one?",
    )?;
    s.next_frame(other, neighbour, "The other window still goes on")
}

fn other_size(s: &mut Stage) -> Outcome {
    let [(app, window), _] = resized(s, "Grid", true)?;
    let asked = s.asked_size(app, window);
    let or = |v: i32| if v > 40 { v - 17 } else { 200 };
    s.keep_size(app, window, Some((or(asked.0), or(asked.1))));
    s.next_frame(app, window, "The window is shown in a size of its own")?;
    let before = s[app].count(window.role, "configure");
    for _ in 0..5 {
        s.next_frame(app, window, "The next frame is shown")?;
    }
    s.check(
        "It is not asked again and again",
        s[app].count(window.role, "configure") <= before + 1,
    )?;
    s.judge(app, window, "Does it stand still in its place?")
}
