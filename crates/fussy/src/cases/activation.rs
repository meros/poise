//! One app that brings another to the front, as a link in a mail opens in the browser. After a click
//! it may; without one it may not take the keyboard from somebody who types.

use crate::case::{Case, Group, Need, Outcome};
use crate::client::{A, Window};
use crate::stage::{App, Stage};

pub static TOKEN: Case = Case {
    name: "activation-token",
    group: Group::Windows,
    title: "A click in one app opens another",
    to_do: "Click in the window called \"Mail\".",
    expect: "The window called \"Browser\" gets the keyboard.",
    needs: &[Need::Global("xdg_activation_v1", 1)],
    changes: None,
    run: with_a_click,
};

pub static NO_TOKEN: Case = Case {
    name: "activation-no-token",
    group: Group::Windows,
    title: "A window that pushes itself forward",
    to_do: "Nothing.",
    expect: "The window called \"Mail\" keeps the keyboard. The other one may be marked as urgent.",
    needs: &[Need::Global("xdg_activation_v1", 1)],
    changes: None,
    run: without_a_click,
};

struct Two {
    mail: App,
    from: Window,
    browser: App,
    to: Window,
}

/// The browser is open, and the mail is in use.
fn two(s: &mut Stage, text: &str) -> Outcome<Two> {
    let browser = s.app("browser")?;
    let to = s.window(browser, "Browser", "")?;
    s.focus(browser, to)?;
    let mail = s.app("mail")?;
    let from = s.window(mail, "Mail", text)?;
    s.focus(mail, from)?;
    s.expect("The browser does not have the keyboard", |s| {
        !s.has_focus(browser, to)
    })?;
    Ok(Two {
        mail,
        from,
        browser,
        to,
    })
}

/// A token of the mail app. `serial`: what somebody did there last.
fn token(s: &mut Stage, two: &Two, serial: Option<u32>) -> Outcome<String> {
    let mail = two.mail;
    let seat = s.global(mail, "wl_seat")?;
    let manager = s.global(mail, "xdg_activation_v1")?;
    let made = s[mail].call(manager, "get_activation_token", vec![]);
    if let Some(serial) = serial {
        s[mail].call(made, "set_serial", vec![A::U(serial), A::O(seat)]);
        s[mail].call(made, "set_surface", vec![A::O(two.from.surface)]);
    }
    s[mail].call(made, "commit", vec![]);
    s.expect("The mail app gets a token", |s| {
        s[mail].count(made, "done") > 0
    })?;
    let token = s[mail].of(made, "done").last().map(|e| e.text(0));
    Ok(token.unwrap_or_default())
}

fn activate(s: &mut Stage, two: &Two, token: &str) -> Outcome {
    let manager = s.global(two.browser, "xdg_activation_v1")?;
    let args = vec![A::S(token), A::O(two.to.surface)];
    s[two.browser].call(manager, "activate", args);
    s.settle(two.browser)
}

fn with_a_click(s: &mut Stage) -> Outcome {
    let two = two(s, "Click here, as on a link.")?;
    let (mail, from) = (two.mail, two.from);
    let pointer = s.pointer(mail)?;
    s.person(
        "Click in the window called \"Mail\".",
        |s| {
            s.point_at(mail, from, (60.0, 90.0))?;
            s.click();
            Ok(())
        },
        "The click arrives",
        |s| s[mail].count(pointer, "button") > 0,
    )?;
    let press = s[mail].of(pointer, "button").next().map(|e| e.word(0));
    let token = token(s, &two, press)?;
    activate(s, &two, &token)?;
    s.expect("The browser gets the keyboard", |s| {
        s.has_focus(two.browser, two.to)
    })?;
    s.expect("The mail app does not have it any more", |s| {
        !s.has_focus(mail, from)
    })
}

fn without_a_click(s: &mut Stage) -> Outcome {
    let two = two(s, "Nothing to do here.")?;
    let keeps = |s: &mut Stage, what: &str| {
        // Nothing says no. A frame later it would have happened.
        s.next_frame(two.browser, two.to, "The other window is shown")?;
        s.settle(two.mail)?;
        s.check(what, s.has_focus(two.mail, two.from))
    };
    activate(s, &two, "made-up")?;
    keeps(
        s,
        "With a token that is made up it does not get the keyboard",
    )?;
    let empty = token(s, &two, None)?;
    activate(s, &two, &empty)?;
    keeps(
        s,
        "With a token without a click it does not get the keyboard",
    )
}
