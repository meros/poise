//! "Save changes?": a small window that belongs to another one.

use crate::case::{Case, Group, Need, Outcome};
use crate::client::A;
use crate::stage::Stage;

pub static CASE: Case = Case {
    name: "dialog",
    group: Group::Windows,
    title: "A dialog of a window",
    to_do: "Nothing.",
    expect: "The dialog opens in its own size over the window and has the keyboard. Then the window has it again.",
    needs: &[Need::Global("xdg_wm_base", 1)],
    changes: None,
    run,
};

const DIALOG: (i32, i32) = (320, 160);

fn run(s: &mut Stage) -> Outcome {
    let app = s.app("app")?;
    let window = s.window(app, "A document", "")?;
    s.focus(app, window)?;
    let modal = s[app].globals.contains_key("xdg_wm_dialog_v1");
    let dialog = s.window_before(app, "Save changes?", |c, dialog| {
        c.call(dialog.role, "set_parent", vec![A::O(window.role)]);
        if modal {
            let manager = c.global("xdg_wm_dialog_v1");
            let made = c.call(manager, "get_xdg_dialog", vec![A::O(dialog.role)]);
            c.call(made, "set_modal", vec![]);
        }
    });
    s.show(app, dialog, "Save changes?", "")?;
    s.check(
        "The dialog may have the size that it wants",
        s.first_size(app, dialog) == (0, 0),
    )?;
    s.keep_size(app, dialog, Some(DIALOG));
    s.expect("The dialog gets the keyboard", |s| s.has_focus(app, dialog))?;
    s.next_frame(app, window, "The window behind it is still shown")?;
    s.judge(app, dialog, "Is the dialog small, and over its window?")?;
    s.close(app, dialog);
    s.expect("The window has the keyboard again", |s| {
        s.has_focus(app, window)
    })
}
