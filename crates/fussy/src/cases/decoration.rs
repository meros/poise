//! Who draws the title bar? Each app asks in its own order, and waits for an answer each time.

use crate::case::{Case, Group, Need, Outcome};
use crate::client::A;
use crate::stage::Stage;

pub static XDG: Case = Case {
    name: "decoration",
    group: Group::Windows,
    title: "Who draws the title bar",
    to_do: "Nothing.",
    expect: "The app gets an answer each time it asks, before it is shown and after.",
    needs: &[Need::Global("zxdg_decoration_manager_v1", 1)],
    changes: None,
    run: xdg,
};

pub static KDE: Case = Case {
    name: "decoration-kde",
    group: Group::Windows,
    title: "Who draws the title bar, for GTK apps",
    to_do: "Nothing.",
    expect: "The app hears what the desktop likes, and gets an answer each time it asks.",
    needs: &[Need::Global("org_kde_kwin_server_decoration_manager", 1)],
    changes: None,
    run: kde,
};

/// `zxdg_toplevel_decoration_v1.mode`: the app, the desktop.
const MODES: [u32; 2] = [1, 2];

fn xdg(s: &mut Stage) -> Outcome {
    let app = s.app("app")?;
    let manager = s.global(app, "zxdg_decoration_manager_v1")?;
    for first in MODES {
        let mut bar = 0;
        let window = s.window_before(app, "Who draws the title bar?", |c, w| {
            bar = c.call(manager, "get_toplevel_decoration", vec![A::O(w.role)]);
            c.call(bar, "set_mode", vec![A::U(first)]);
        });
        s.show(app, window, "Who draws the title bar?", "")?;
        let answered = s[app].count(bar, "configure") > 0;
        s.check("The app has an answer before it draws", answered)?;
        for mode in MODES {
            s[app].call(bar, "set_mode", vec![A::U(mode)]);
            s.settle(app)?;
        }
        s[app].call(bar, "unset_mode", vec![]);
        s.settle(app)?;
        let known = s[app]
            .of(bar, "configure")
            .all(|e| MODES.contains(&e.word(0)));
        s.check("Each answer is one of the two", known)?;
        let last = s[app].of(bar, "configure").last().map(|e| e.word(0));
        s.note(if last == Some(2) {
            "To an app that leaves it open: the desktop draws it"
        } else {
            "To an app that leaves it open: the app draws it"
        });
        s[app].call(bar, "destroy", vec![]);
        s.next_frame(app, window, "The window stays when the app asks no more")?;
        s.close(app, window);
    }
    Ok(())
}

fn kde(s: &mut Stage) -> Outcome {
    let app = s.app("app")?;
    let manager = s.global(app, "org_kde_kwin_server_decoration_manager")?;
    s.expect("The app hears what the desktop likes", |s| {
        s[app].count(manager, "default_mode") > 0
    })?;
    let window = s.window(app, "Who draws the title bar?", "")?;
    let bar = s[app].call(manager, "create", vec![A::O(window.surface)]);
    s.expect("The app hears it for its window", |s| {
        s[app].count(bar, "mode") > 0
    })?;
    // None, the app, the desktop.
    for mode in [0, 1, 2] {
        let before = s[app].count(bar, "mode");
        s[app].call(bar, "request_mode", vec![A::U(mode)]);
        s.expect("The app gets an answer", |s| {
            s[app].count(bar, "mode") > before
        })?;
    }
    s[app].call(bar, "release", vec![]);
    s.settle(app)
}
