//! A menu that opens at the edge of the screen and has no room there.

use crate::case::{Case, Group, Need, Outcome};
use crate::client::Window;
use crate::stage::{App, Place, Stage};

pub static CASE: Case = Case {
    name: "popup-edge",
    group: Group::Windows,
    title: "A menu at the edge of the screen",
    to_do: "Nothing.",
    expect: "The window fills the screen. Three menus open in its lower right corner: one moves in, one turns over, and one may do neither and is cut off.",
    needs: &[Need::Global("xdg_wm_base", 1)],
    changes: None,
    run,
};

const MENU: (i32, i32) = (220, 150);
/// `xdg_toplevel.state`
const FULLSCREEN: u32 = 2;

fn run(s: &mut Stage) -> Outcome {
    let app = s.app("app")?;
    let window = s.window_before(app, "A menu at the edge", |c, w| {
        c.call(w.role, "set_fullscreen", vec![crate::client::A::O(0)]);
    });
    s.show(app, window, "A menu at the edge", "")?;
    s.expect("The window fills the screen", |s| {
        s.is_in(app, window, FULLSCREEN)
    })?;
    // The size may come a moment after the state.
    s.next_frame(app, window, "It is shown")?;
    let (w, h) = s.size_of(app, window);
    let at = (w - 10, h - 10);

    let slides = place(s, app, window, at, 3)?;
    s.check(
        "A menu that may slide moves just into the screen",
        slides == (w - MENU.0, h - MENU.1),
    )?;
    let flips = place(s, app, window, at, 12)?;
    let near = |v: i32, wanted: i32| (v - wanted).abs() <= 1;
    s.check(
        "A menu that may turn over opens to the other side",
        near(flips.0, at.0 - MENU.0) && near(flips.1, at.1 - MENU.1),
    )?;
    let stays = place(s, app, window, at, 0)?;
    s.check(
        "A menu that may do neither stays where it was put",
        stays == at,
    )
}

/// Where a menu comes that opens at `at`.
fn place(s: &mut Stage, app: App, on: Window, at: (i32, i32), adjust: u32) -> Outcome<(i32, i32)> {
    let size = MENU;
    let menu = s.popup_before(app, on, Place { at, size, adjust }, |_, _| {});
    s.show(app, menu, "Menu", "")?;
    let last = s[app].of(menu.role, "configure").last();
    let place = last.map_or((0, 0), |e| (e.int(0), e.int(1)));
    s.close(app, menu);
    s.settle(app)?;
    Ok(place)
}
