//! A remote desktop or a virtual machine: the shortcuts of the desktop go to the window instead.

use crate::case::{Case, Group, Need, Outcome};
use crate::client::A;
use crate::stage::Stage;

pub static CASE: Case = Case {
    name: "shortcuts-inhibit",
    group: Group::Input,
    title: "Take the shortcuts of the desktop",
    to_do: "Press Super+2 while the window has the keyboard.",
    expect: "The window gets the keys, and the workspace does not change.",
    needs: &[Need::Global("zwp_keyboard_shortcuts_inhibit_manager_v1", 1)],
    changes: None,
    run,
};

/// `KEY_2`
const TWO: u32 = 3;

fn run(s: &mut Stage) -> Outcome {
    let app = s.app("remote desktop")?;
    let text = "This window takes the shortcuts. Press Super+2.";
    let window = s.window(app, "A remote desktop", text)?;
    let keyboard = s.keyboard(app)?;
    s.focus(app, window)?;
    let seat = s.global(app, "wl_seat")?;
    let manager = s.global(app, "zwp_keyboard_shortcuts_inhibit_manager_v1")?;
    let args = vec![A::O(window.surface), A::O(seat)];
    let inhibitor = s[app].call(manager, "inhibit_shortcuts", args);
    // It may ask the person first.
    s.person(
        "Allow it, if the desktop asks.",
        |_| Ok(()),
        "The window has the shortcuts",
        |s| s[app].count(inhibitor, "active") > 0,
    )?;
    let twos = move |s: &Stage| {
        let keys = s[app].of(keyboard, "key");
        keys.filter(|e| e.word(2) == TWO && e.word(3) == 1).count()
    };
    s.person(
        "Press Super+2.",
        |s| {
            s.type_key(TWO, false, true);
            Ok(())
        },
        "The keys of a shortcut come to the window",
        |s| twos(s) > 0,
    )?;
    s.check(
        "The window still has the keyboard",
        s.has_focus(app, window),
    )?;
    if s.has_hands() {
        s[app].call(inhibitor, "destroy", vec![]);
        s.settle(app)?;
        let before = twos(s);
        s.type_key(TWO, false, true);
        s.settle(app)?;
        s.check(
            "When the window gives them back, the desktop has its shortcut again",
            twos(s) == before,
        )?;
        // Back from the other workspace.
        s.type_key(TWO - 1, false, true);
    }
    Ok(())
}
