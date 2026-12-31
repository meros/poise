//! A dialog of another process, as the one of a portal that opens a file for an app.

use crate::case::{Case, Group, Need, Outcome};
use crate::client::A;
use crate::stage::Stage;

pub static CASE: Case = Case {
    name: "foreign-parent",
    group: Group::Windows,
    title: "A dialog of another app",
    to_do: "Nothing.",
    expect: "The dialog of the portal opens over the window of the app. When that closes, the portal hears of it.",
    needs: &[
        Need::Global("zxdg_exporter_v2", 1),
        Need::Global("zxdg_importer_v2", 1),
    ],
    changes: None,
    run,
};

fn run(s: &mut Stage) -> Outcome {
    let app = s.app("app")?;
    let window = s.window(app, "An app", "")?;
    let exporter = s.global(app, "zxdg_exporter_v2")?;
    let of = vec![A::O(window.surface)];
    let exported = s[app].call(exporter, "export_toplevel", of);
    s.expect("The app gets a name for its window", |s| {
        let mut names = s[app].of(exported, "handle");
        names.any(|e| !e.text(0).is_empty())
    })?;
    let name = s[app].of(exported, "handle").last().map(|e| e.text(0));

    let portal = s.app("portal")?;
    let importer = s.global(portal, "zxdg_importer_v2")?;
    let by = vec![A::S(name.as_deref().unwrap_or_default())];
    let imported = s[portal].call(importer, "import_toplevel", by);
    let dialog = s.window_before(portal, "Open a file", |c, dialog| {
        c.call(imported, "set_parent_of", vec![A::O(dialog.surface)]);
    });
    s.show(portal, dialog, "Open a file", "")?;
    s.check(
        "The dialog may have the size that it wants",
        s.first_size(portal, dialog) == (0, 0),
    )?;
    s.next_frame(portal, dialog, "The dialog is shown")?;
    s.judge(portal, dialog, "Is the dialog small, and over the window?")?;
    s.close(app, window);
    s.expect("The portal hears that the window is gone", |s| {
        s[portal].count(imported, "destroyed") > 0
    })?;
    s.next_frame(portal, dialog, "Its dialog is still there")?;

    let wrong = vec![A::S("no such window")];
    let wrong = s[portal].call(importer, "import_toplevel", wrong);
    s.expect(
        "A name that is not known is as a window that is gone",
        |s| s[portal].count(wrong, "destroyed") > 0,
    )
}
