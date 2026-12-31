//! The two protocols that only Poise has.

use crate::case::{Case, Group, Need, Outcome};
use crate::client::{A, Window};
use crate::stage::{App, Stage};

pub static VIEW: Case = Case {
    name: "window-view",
    group: Group::Poise,
    title: "A window inside of another one",
    to_do: "Look at the window, and say whether it is right.",
    expect: "The lower half shows the other window live, and does not follow the mouse.",
    needs: &[
        Need::Global("poise_window_view_manager_v1", 1),
        Need::Global("ext_foreign_toplevel_list_v1", 1),
    ],
    changes: None,
    run: view,
};

pub static SHORTCUTS: Case = Case {
    name: "global-shortcuts",
    group: Group::Poise,
    title: "Push to talk",
    to_do: "Allow the shortcut. Then hold F9 while another window has the keyboard, and let it go.",
    expect: "The app hears when F9 goes down and comes up.",
    needs: &[Need::Global("poise_global_shortcuts_manager_v1", 1)],
    changes: None,
    run: shortcuts,
};

const BLUE: u32 = 0xff30_50c0;
const RED: u32 = 0xffd0_3030;
const GREEN: u32 = 0xff30_a050;

fn paint(s: &mut Stage, app: App, window: Window, colour: u32) {
    let (w, h) = s.size_of(app, window);
    s.draw_own(app, window, (w, h), &vec![colour; (w * h) as usize]);
}

fn view(s: &mut Stage) -> Outcome {
    let app = s.app("app")?;
    let shown = s.window(app, "Shown twice", "")?;
    let panel = s.app("panel")?;
    let window = s.window(panel, "The other one is in here", "")?;
    s.settle(panel)?;
    s.settle(app)?;
    paint(s, app, shown, RED);
    paint(s, panel, window, BLUE);
    let list = s.global(panel, "ext_foreign_toplevel_list_v1")?;
    let name = |s: &Stage| {
        let mut all = s[panel].of(list, "toplevel").map(|e| e.word(0));
        let of = all.find(|h| s[panel].of(*h, "title").any(|e| e.text(0) == "Shown twice"));
        s[panel].of(of?, "identifier").last().map(|e| e.text(0))
    };
    s.expect("The window is in the list", |s| name(s).is_some())?;
    let name = name(s).unwrap_or_default();
    let manager = s.global(panel, "poise_window_view_manager_v1")?;
    let of = vec![A::O(window.surface), A::S(&name)];
    let view = s[panel].call(manager, "get_view", of);
    let place = [60.0, 120.0, 200.0, 120.0].map(A::F);
    s[panel].call(view, "set_destination", place.into());
    s[panel].call(window.surface, "commit", vec![]);
    let (inside, outside) = ((160.0, 180.0), (30.0, 60.0));
    s.looks(
        panel,
        window,
        "Is there a red box in the blue window?",
        &[(outside, BLUE), (inside, RED)],
    )?;
    paint(s, app, shown, GREEN);
    s.looks(
        panel,
        window,
        "Is it green now, as the other window?",
        &[(outside, BLUE), (inside, GREEN)],
    )?;
    s.close(app, shown);
    s.looks(
        panel,
        window,
        "Is the box gone with the other window?",
        &[(outside, BLUE), (inside, BLUE)],
    )
}

fn shortcuts(s: &mut Stage) -> Outcome {
    let app = s.app("chat")?;
    let manager = s.global(app, "poise_global_shortcuts_manager_v1")?;
    let of = vec![A::S("fussy")];
    let session = s[app].call(manager, "create_session", of);
    let what = ["talk", "Push to talk", "F9"].map(A::S);
    let talk = s[app].call(session, "add_shortcut", what.into());
    s[app].call(session, "bind", vec![]);
    let over = |s: &Stage| s[app].count(session, "closed") > 0;
    s.by_person(
        "Allow the shortcut that Poise asks for.",
        "The app gets an answer",
        |s| over(s) || s[app].count(session, "allowed") > 0,
    )?;
    s.check("It may have the shortcut", !over(s))?;
    let keys = s[app].of(talk, "keys").last();
    let keys = keys.map(|e| (e.text(0), e.word(1)));
    let works = keys.as_ref().is_some_and(|k| k.1 == 0);
    s.note(format!("The keys are {}", keys.unwrap_or_default().0));
    s.check("Nothing else has these keys", works)?;
    let game = s.app("game")?;
    s.window(game, "A game", "Hold F9 for a moment.")?;
    s.by_person(
        "Hold F9 for a moment, and let it go.",
        "The app hears that F9 went down",
        |s| s[app].count(talk, "pressed") > 0,
    )?;
    s.by_person("Let F9 go.", "It hears that F9 came up", |s| {
        s[app].count(talk, "released") > 0
    })
}
