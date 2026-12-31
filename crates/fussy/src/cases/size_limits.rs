//! Windows that cannot have every size: a calculator with one, and an app with a smallest one.

use crate::case::{Case, Group, Need, Outcome};
use crate::client::A;
use crate::stage::Stage;

pub static CASE: Case = Case {
    name: "size-limits",
    group: Group::Windows,
    title: "A window with one size",
    to_do: "Nothing.",
    expect: "The calculator has its own size and is not stretched.",
    needs: &[Need::Global("xdg_wm_base", 1)],
    changes: None,
    run,
};

const ONLY: (i32, i32) = (300, 200);
const LEAST: (i32, i32) = (500, 350);

fn run(s: &mut Stage) -> Outcome {
    let app = s.app("calculator")?;
    let window = s.window_before(app, "A calculator", |c, w| {
        for request in ["set_min_size", "set_max_size"] {
            c.call(w.role, request, vec![A::I(ONLY.0), A::I(ONLY.1)]);
        }
    });
    s.show(app, window, "A calculator", "It has one size.")?;
    let asked = s.first_size(app, window);
    s.check(
        "It is asked for its only size, or for none",
        asked == ONLY || asked == (0, 0),
    )?;
    s.keep_size(app, window, Some(ONLY));
    s.next_frame(app, window, "It is shown")?;
    s.judge(app, window, "Is it small and not stretched?")?;

    let app = s.app("editor")?;
    let window = s.window_before(app, "An editor", |c, w| {
        c.call(w.role, "set_min_size", vec![A::I(LEAST.0), A::I(LEAST.1)]);
    });
    s.show(app, window, "An editor", "It has a smallest size.")?;
    let (w, h) = s.asked_size(app, window);
    let kept = (w == 0 || w >= LEAST.0) && (h == 0 || h >= LEAST.1);
    s.note(if kept {
        "A smallest size is kept"
    } else {
        "A window can get less than its smallest size"
    });
    // The two may also be the wrong way around for a moment, while an app changes them.
    s[app].call(window.role, "set_max_size", vec![A::I(800), A::I(600)]);
    s[app].call(window.role, "set_min_size", vec![A::I(700), A::I(500)]);
    s[app].call(window.surface, "commit", vec![]);
    s.next_frame(app, window, "It is shown with new limits")
}
