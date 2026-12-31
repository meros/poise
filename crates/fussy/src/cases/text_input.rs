//! Writing Japanese: an input method shows unfinished text in the text field of an app, and then puts
//! the finished word there.

use crate::case::{Case, Group, Need, Outcome};
use crate::client::A;
use crate::stage::Stage;

pub static CASE: Case = Case {
    name: "text-input",
    group: Group::Input,
    title: "Unfinished text from an input method",
    to_do: "Click in the window, if it does not have the keyboard.",
    expect: "The input method and the text field hear of each other. The text comes unfinished first, and then as a word.",
    needs: &[
        Need::Global("zwp_text_input_manager_v3", 1),
        Need::Global("zwp_input_method_manager_v2", 1),
    ],
    changes: None,
    run,
};

/// `zwp_text_input_v3.content_purpose`: an address of a website.
const URL: u32 = 5;

fn run(s: &mut Stage) -> Outcome {
    let method = s.app("input method")?;
    let (seat, manager) = (
        s.global(method, "wl_seat")?,
        s.global(method, "zwp_input_method_manager_v2")?,
    );
    let ime = s[method].call(manager, "get_input_method", vec![A::O(seat)]);
    s.settle(method)?;
    if s[method].count(ime, "unavailable") > 0 {
        return typed_by_another(s);
    }

    let app = s.app("app")?;
    // Before the window, as toolkits do: sway tells a later one nothing until the focus moves.
    let (seat, manager) = (
        s.global(app, "wl_seat")?,
        s.global(app, "zwp_text_input_manager_v3")?,
    );
    let field = s[app].call(manager, "get_text_input", vec![A::O(seat)]);
    let window = s.window(app, "A text field", "")?;
    s.focus(app, window)?;
    s.expect("The text field hears that it has the focus", |s| {
        s[app].count(field, "enter") > 0
    })?;
    let client = &mut s[app];
    client.call(field, "enable", vec![]);
    let around = vec![A::S("before after"), A::I(7), A::I(7)];
    client.call(field, "set_surrounding_text", around);
    client.call(field, "set_content_type", vec![A::U(0), A::U(URL)]);
    let caret = vec![A::I(40), A::I(60), A::I(2), A::I(20)];
    client.call(field, "set_cursor_rectangle", caret);
    client.call(field, "commit", vec![]);
    s.expect("The input method is switched on", |s| {
        s[method].count(ime, "activate") > 0 && s[method].count(ime, "done") > 0
    })?;
    let said = s[method].of(ime, "surrounding_text").last();
    let said = said.map(|e| (e.text(0), e.word(1)));
    s.check(
        "It knows the text around the caret",
        said == Some(("before after".into(), 7)),
    )?;
    let kind = s[method].of(ime, "content_type").last().map(|e| e.word(1));
    s.check("It knows what kind of text it is", kind == Some(URL))?;

    let half = "\u{306b}\u{307b}";
    let whole = "\u{65e5}\u{672c}";
    let bytes = half.len() as i32;
    let unfinished = vec![A::S(half), A::I(bytes), A::I(bytes)];
    s[method].call(ime, "set_preedit_string", unfinished);
    let serial = s[method].count(ime, "done") as u32;
    s[method].call(ime, "commit", vec![A::U(serial)]);
    s.expect("Unfinished text comes to the text field", |s| {
        let last = s[app].of(field, "preedit_string").last();
        last.is_some_and(|e| e.text(0) == half && e.int(1) == bytes)
    })?;
    s.write(app, window, &format!("before {half} after"));
    s[method].call(ime, "commit_string", vec![A::S(whole)]);
    let serial = s[method].count(ime, "done") as u32;
    s[method].call(ime, "commit", vec![A::U(serial)]);
    s.expect("The finished word comes", |s| {
        let last = s[app].of(field, "commit_string").last();
        last.is_some_and(|e| e.text(0) == whole)
    })?;
    let order: Vec<_> = s[app].events.iter().filter(|e| e.object == field).collect();
    let after = order.last().is_some_and(|e| e.name == "done");
    s.check("Each part ends with a \"done\"", after)?;
    s.write(app, window, &format!("before {whole} after"));

    s[app].call(field, "disable", vec![]);
    s[app].call(field, "commit", vec![]);
    s.expect(
        "The input method is switched off with the text field",
        |s| s[method].count(ime, "deactivate") > 0,
    )
}

/// Somebody has an input method of their own, and there can be only one: they write with that.
fn typed_by_another(s: &mut Stage) -> Outcome {
    s.note("Another input method runs here, so this one cannot. Yours is tried instead.");
    let app = s.app("app")?;
    let text = "Write a word with your input method.";
    let window = s.window(app, "A text field", text)?;
    let (seat, manager) = (
        s.global(app, "wl_seat")?,
        s.global(app, "zwp_text_input_manager_v3")?,
    );
    let field = s[app].call(manager, "get_text_input", vec![A::O(seat)]);
    s.focus(app, window)?;
    s[app].call(field, "enable", vec![]);
    s[app].call(field, "commit", vec![]);
    s.by_person(
        "Write a word with your input method, and finish it.",
        "The finished word comes to the text field",
        |s| s[app].count(field, "commit_string") > 0,
    )?;
    let half = s[app].count(field, "preedit_string") > 0;
    s.note(if half {
        "Unfinished text came before it"
    } else {
        "No unfinished text came before it"
    });
    Ok(())
}
