//! Apps that ask for a state themselves: a video that fills the screen, a button in the title bar.

use crate::case::{Case, Group, Need, Outcome};
use crate::client::A;
use crate::stage::Stage;

pub static FULLSCREEN: Case = Case {
    name: "ask-fullscreen",
    group: Group::Windows,
    title: "An app fills the screen",
    to_do: "Nothing.",
    expect: "The window fills the screen and gets its old size back.",
    needs: &[Need::Global("xdg_wm_base", 1)],
    changes: None,
    run: fullscreen,
};

pub static MAXIMIZE: Case = Case {
    name: "ask-maximize",
    group: Group::Windows,
    title: "An app makes itself large",
    to_do: "Nothing.",
    expect: "The window gets an answer each time, also where windows are tiled.",
    needs: &[Need::Global("xdg_wm_base", 1)],
    changes: None,
    run: maximize,
};

pub static MINIMIZE: Case = Case {
    name: "ask-minimize",
    group: Group::Windows,
    title: "An app puts itself away",
    to_do: "Nothing.",
    expect: "The window goes to the task bar, or nothing happens where there is none. It can come back.",
    needs: &[Need::Global("xdg_wm_base", 1)],
    changes: None,
    run: minimize,
};

/// `xdg_toplevel.state`
const IS_MAXIMIZED: u32 = 1;
const IS_FULLSCREEN: u32 = 2;

fn fullscreen(s: &mut Stage) -> Outcome {
    let app = s.app("video")?;
    let other = s.app("other app")?;
    // So that the size of the video is not that of the screen.
    s.window(other, "Another window", "")?;
    let window = s.window(app, "A video", "")?;
    s.settle(app)?;
    let before = s.asked_size(app, window);
    for _ in 0..2 {
        s[app].call(window.role, "set_fullscreen", vec![A::O(0)]);
        s.expect("The window is told that it fills the screen", |s| {
            s.is_in(app, window, IS_FULLSCREEN)
        })?;
        s.expect("It gets a larger size for that", |s| {
            let (w, h) = s.asked_size(app, window);
            w * h > before.0 * before.1
        })?;
        s.next_frame(app, window, "It is shown")?;
        let full = s.asked_size(app, window);
        s[app].call(window.role, "unset_fullscreen", vec![]);
        s.expect("It is told when that ends", |s| {
            !s.is_in(app, window, IS_FULLSCREEN)
        })?;
        s.expect("It has its old size again", |s| {
            let now = s.asked_size(app, window);
            // Where the app chose its size, or had not been told one yet.
            now == before || (before == (0, 0) && now != full)
        })?;
    }
    Ok(())
}

fn maximize(s: &mut Stage) -> Outcome {
    let app = s.app("app")?;
    let window = s.window(app, "A window with buttons", "")?;
    for request in ["set_maximized", "unset_maximized"] {
        let before = s[app].count(window.xdg, "configure");
        s[app].call(window.role, request, vec![]);
        // The protocol wants an answer in any case: apps wait for it before they draw again.
        s.expect("The app gets an answer", |s| {
            s[app].count(window.xdg, "configure") > before
        })?;
        s.note(if s.is_in(app, window, IS_MAXIMIZED) {
            "It is told that it is maximized"
        } else {
            "It is told that it is not maximized"
        });
    }
    s.next_frame(app, window, "The window is shown")
}

fn minimize(s: &mut Stage) -> Outcome {
    let app = s.app("app")?;
    let window = s.window(app, "A window with buttons", "It puts itself away.")?;
    s.pointer(app)?;
    s[app].call(window.role, "set_minimized", vec![]);
    s.settle(app)?;
    s.check("The app goes on", true)?;
    if s.has_hands() {
        return Ok(());
    }
    s.by_person(
        "Look for the window called \"A window with buttons\", bring it back if it is gone, and click in it.",
        "The click arrives",
        |s| !s.presses(app).is_empty(),
    )
}
