//! A title bar that the app draws itself: it asks the desktop to move or resize the window while the
//! button is held.

use crate::case::{Case, Group, Need, Outcome};
use crate::client::{A, Window};
use crate::paint::Rect;
use crate::stage::{App, BLUE, Stage, Tile};

pub static MOVE: Case = Case {
    name: "move-by-app",
    group: Group::Windows,
    title: "A title bar of the app's own",
    to_do: "Drag the blue bar.",
    expect: "The window goes with the mouse. A tiled one changes its place or stays.",
    needs: &[Need::Global("xdg_wm_base", 1)],
    changes: None,
    run: moved,
};

pub static RESIZE: Case = Case {
    name: "resize-by-app",
    group: Group::Windows,
    title: "A corner of the app's own",
    to_do: "Drag the blue box in the lower right corner.",
    expect: "The window changes its size with the mouse, and the other corner stays.",
    needs: &[Need::Global("xdg_wm_base", 1)],
    changes: None,
    run: resized,
};

/// Wait until somebody holds the blue box. Gives the number of that press.
fn held(s: &mut Stage, app: App, window: Window, ask: &str) -> Outcome<u32> {
    let pointer = s.pointer(app)?;
    s.by_person(ask, "The press arrives", |s| {
        s.clicked(app, window, 0) == Some(0)
    })?;
    let press = s[app].of(pointer, "button").filter(|e| e.word(3) == 1);
    Ok(press.last().map_or(0, |e| e.word(0)))
}

fn moved(s: &mut Stage) -> Outcome {
    let app = s.app("app")?;
    let window = s.window(app, "", "")?;
    let bar = Rect::new(0.0, 0.0, 4000.0, 40.0);
    s.tiles(app, window, vec![Tile::new(bar, BLUE, "")]);
    let press = held(s, app, window, "Drag the blue bar.")?;
    let seat = s.global(app, "wl_seat")?;
    s[app].call(window.role, "move", vec![A::O(seat), A::U(press)]);
    s.judge(app, window, "Did the window go with the mouse?")
}

fn resized(s: &mut Stage) -> Outcome {
    let app = s.app("app")?;
    let window = s.window(app, "Drag the corner", "")?;
    let (w, h) = s.size_of(app, window);
    let corner = Rect::new(w as f32 - 40.0, h as f32 - 40.0, 40.0, 40.0);
    s.tiles(app, window, vec![Tile::new(corner, BLUE, "")]);
    let ask = "Drag the blue box in the lower right corner.";
    let press = held(s, app, window, ask)?;
    let seat = s.global(app, "wl_seat")?;
    // `resize_edge.bottom_right`
    let args = vec![A::O(seat), A::U(press), A::U(10)];
    s[app].call(window.role, "resize", args);
    s.by_person(ask, "The window is asked for other sizes", |s| {
        s.asked_size(app, window) != (w, h)
    })?;
    s.judge(app, window, "Did only that corner go with the mouse?")
}
