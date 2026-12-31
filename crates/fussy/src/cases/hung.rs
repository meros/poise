//! An app that hangs: it answers no "Are you there?".

use crate::case::{Case, Group, Need, Outcome};
use crate::client::A;
use crate::stage::Stage;

pub static CASE: Case = Case {
    name: "hung",
    group: Group::Windows,
    title: "An app that does not answer",
    to_do: "Click in the window and try to close it.",
    expect: "The desktop says that the app does not answer. Everything else goes on.",
    needs: &[Need::Global("xdg_wm_base", 1)],
    changes: None,
    run,
};

fn run(s: &mut Stage) -> Outcome {
    let app = s.app("app")?;
    let window = s.window(app, "This app hangs", "Click here, then try to close it.")?;
    s[app].polite = false;
    let shell = s.global(app, "xdg_wm_base")?;
    s.by_person(
        "Click in the window called \"This app hangs\", then try to close it.",
        "The compositor asks whether the app is there",
        |s| s[app].count(shell, "ping") > 0,
    )?;
    s.judge(
        app,
        window,
        "Does the desktop say that the app does not answer?",
    )?;
    let asked: Vec<u32> = s[app].of(shell, "ping").map(|e| e.word(0)).collect();
    s[app].polite = true;
    for serial in asked {
        s[app].call(shell, "pong", vec![A::U(serial)]);
    }
    s.settle(app)?;
    s.write(app, window, "It answers again.");
    s.judge(app, window, "Is that gone again?")
}
