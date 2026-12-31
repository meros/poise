//! A menu that is open and moves, as a list of suggestions that follows the text.

use crate::case::{Case, Group, Need, Outcome};
use crate::client::A;
use crate::stage::{Place, Stage, positioner};

pub static CASE: Case = Case {
    name: "popup-moves",
    group: Group::Windows,
    title: "An open menu that moves",
    to_do: "Nothing.",
    expect: "The menu moves down three times, and stays open.",
    needs: &[Need::Global("xdg_wm_base", 3)],
    changes: None,
    run,
};

const MENU: (i32, i32) = (220, 100);

fn run(s: &mut Stage) -> Outcome {
    let app = s.app("app")?;
    let window = s.window(app, "Suggestions", "The menu moves by itself.")?;
    let place = |y| Place {
        at: (30, y),
        size: MENU,
        adjust: 0,
    };
    let menu = s.popup_before(app, window, place(60), |_, _| {});
    s.show(app, menu, "Suggestions", "")?;
    for step in 1..=3 {
        let y = 60 + 15 * step;
        let to = positioner(&mut s[app], place(y));
        let token = step as u32 * 7;
        s[app].call(menu.role, "reposition", vec![A::O(to), A::U(token)]);
        s[app].call(to, "destroy", vec![]);
        s.expect(
            "The compositor answers with the number of the request",
            |s| {
                let last = s[app].of(menu.role, "repositioned").last();
                last.is_some_and(|e| e.word(0) == token)
            },
        )?;
        s.settle(app)?;
        let at = s[app].of(menu.role, "configure").last();
        let at = at.map(|e| (e.int(0), e.int(1)));
        s.check("The menu is in the new place", at == Some((30, y)))?;
        s.next_frame(app, menu, "The menu is shown there")?;
    }
    s.check(
        "The menu is still open",
        s[app].count(menu.role, "popup_done") == 0,
    )
}
