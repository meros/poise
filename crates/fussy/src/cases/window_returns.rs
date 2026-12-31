//! A window that closes and comes back with the same objects, as menus and tool windows of some
//! toolkits do.

use crate::case::{Case, Group, Need, Outcome};
use crate::stage::Stage;

pub static CASE: Case = Case {
    name: "window-returns",
    group: Group::Windows,
    title: "A window that goes and comes back",
    to_do: "Nothing.",
    expect: "The window goes and comes back three times, and has the keyboard each time.",
    needs: &[Need::Global("xdg_wm_base", 1)],
    changes: None,
    run,
};

fn run(s: &mut Stage) -> Outcome {
    let app = s.app("app")?;
    let title = "Here again";
    let window = s.window(app, title, "")?;
    s.focus(app, window)?;
    for _ in 0..3 {
        s.hide(app, window)?;
        if s.has_focus(app, window) {
            s.note("The app is not told that its window lost the keyboard");
        }
        s.show(app, window, title, "")?;
        s.next_frame(app, window, "The window is shown again")?;
        s.focus(app, window)?;
        s.check("It has the keyboard again", s.has_focus(app, window))?;
    }
    Ok(())
}
