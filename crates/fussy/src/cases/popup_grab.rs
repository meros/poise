//! A menu with a menu in it, as in every menu bar. They hold the pointer and the keys: a click
//! anywhere else closes both.

use crate::case::{Case, Group, Need, Outcome};
use crate::client::{A, Window};
use crate::stage::{App, Place, Stage};

pub static CASE: Case = Case {
    name: "popup-grab",
    group: Group::Windows,
    title: "A menu in a menu",
    to_do: "Click in the window, click in the menu that opens, then click in the other window.",
    expect: "A second menu opens beside the first. The last click closes both, the inner one first.",
    needs: &[Need::Global("xdg_wm_base", 1)],
    changes: None,
    run,
};

const MENU: (i32, i32) = (220, 150);

fn run(s: &mut Stage) -> Outcome {
    let other = s.app("other app")?;
    let elsewhere = s.window(other, "Another app", "Click here when both menus are open.")?;
    let app = s.app("app")?;
    let pointer = s.pointer(app)?;
    s.pointer(other)?;
    // It may have none, and the menus are worth trying then too.
    let typed = s.keyboard(app).is_ok();
    let window = s.window(app, "An app with a menu", "Click here to open the menu.")?;

    s.person(
        "Click in the window called \"An app with a menu\".",
        |s| {
            s.point_at(app, window, (60.0, 90.0))?;
            s.click();
            Ok(())
        },
        "The click arrives",
        |s| released(s, app, pointer, 1),
    )?;
    let first = menu(s, app, window, (40, 70), pointer);
    s.show(app, first, "Menu", "Click here for another one.")?;
    s.check("The menu opens and stays", is_open(s, app, first))?;
    if typed {
        s.note(keys_go_to(s, app, window, first, "menu"));
    }

    s.person(
        "Click in the menu.",
        |s| {
            s.point_at(app, first, (30.0, 30.0))?;
            s.click();
            Ok(())
        },
        "The menu gets the click",
        |s| {
            let on_menu = s.pointer_at(app).is_some_and(|at| at.0 == first.surface);
            on_menu && released(s, app, pointer, 2)
        },
    )?;
    let second = menu(s, app, first, (MENU.0 - 10, 20), pointer);
    s.show(
        app,
        second,
        "Menu in the menu",
        "Now click in the other window.",
    )?;
    s.check(
        "The second menu opens, and the first stays",
        is_open(s, app, first) && is_open(s, app, second),
    )?;
    if typed {
        s.note(keys_go_to(s, app, window, second, "inner menu"));
    }

    s.person(
        "Click in the window called \"Another app\".",
        |s| {
            s.point_at(other, elsewhere, (30.0, 200.0))?;
            s.click();
            Ok(())
        },
        "A click elsewhere closes both menus",
        |s| !is_open(s, app, first) && !is_open(s, app, second),
    )?;
    let closed: Vec<_> = s[app]
        .events
        .iter()
        .filter(|e| e.name == "popup_done")
        .map(|e| e.object)
        .collect();
    s.check(
        "The inner menu is told first",
        closed == [second.role, first.role],
    )?;
    s.close(app, second);
    s.close(app, first);
    s.settle(app)
}

/// Which has the keyboard. Xdg-shell gives it to the innermost menu, and sway leaves it on the window.
fn keys_go_to(s: &Stage, app: App, window: Window, menu: Window, what: &str) -> String {
    let at = if s.has_focus(app, menu) {
        what
    } else if s.has_focus(app, window) {
        "window"
    } else {
        "neither"
    };
    format!("With the {what} open, the keyboard is on: {at}")
}

/// Whether a button was let go so many times.
fn released(s: &Stage, app: App, pointer: u32, times: usize) -> bool {
    let buttons = s[app].of(pointer, "button");
    buttons.filter(|e| e.word(3) == 0).count() >= times
}

fn is_open(s: &Stage, app: App, menu: Window) -> bool {
    s[app].count(menu.role, "popup_done") == 0
}

/// A popup on `parent` that takes the pointer and the keys, with the last press as its right to.
fn menu(s: &mut Stage, app: App, parent: Window, at: (i32, i32), pointer: u32) -> Window {
    let press = s[app].of(pointer, "button").filter(|e| e.word(3) == 1);
    let serial = press.last().map_or(0, |e| e.word(0));
    let place = Place {
        at,
        size: MENU,
        adjust: 3,
    };
    s.popup_before(app, parent, place, |client, popup| {
        let seat = client.global("wl_seat");
        client.call(popup.role, "grab", vec![A::O(seat), A::U(serial)]);
    })
}
