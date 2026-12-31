//! A keyboard on the screen, or a program that types for you, with a layout of its own.

use xkbcommon::xkb;

use crate::case::{Case, Group, Need, Outcome};
use crate::client::A;
use crate::hands::keyboard;
use crate::keymap;
use crate::stage::Stage;

pub static CASE: Case = Case {
    name: "virtual-keyboard",
    group: Group::Input,
    title: "Typing for you, in another layout",
    to_do: "Click in the window, if it does not have the keyboard.",
    expect: "The window gets the letter of the other layout, and the new keymap before it.",
    needs: &[Need::Global("zwp_virtual_keyboard_manager_v1", 1)],
    changes: Some("It types one letter into its own window."),
    run,
};

/// `KEY_SEMICOLON`: the third letter here is only on Norwegian and Danish keyboards.
const KEY: u32 = 39;
const LETTER: &str = "\u{f8}";

fn run(s: &mut Stage) -> Outcome {
    let app = s.app("app")?;
    let window = s.window(app, "A letter comes here", "")?;
    let keys = s.keyboard(app)?;
    s.focus(app, window)?;
    let typist = s.app("typist")?;
    let seat = s.global(typist, "wl_seat")?;
    let made = keyboard(&mut s[typist], seat, &keymap::layout("no"));
    let made = made.unwrap_or_default();
    s.settle(typist)?;
    s.settle(app)?;
    if !s.has_focus(app, window) {
        return s.check("The window still has the keyboard", false);
    }
    s[typist].call(made, "key", vec![A::U(1), A::U(KEY), A::U(1)]);
    s[typist].call(made, "key", vec![A::U(2), A::U(KEY), A::U(0)]);
    let pressed = move |s: &Stage| {
        let mut all = s[app].events.iter();
        all.position(|e| e.object == keys && e.name == "key" && e.word(2) == KEY)
    };
    s.expect("The key arrives", |s| pressed(s).is_some())?;
    let before = &s[app].events[..pressed(s).unwrap_or_default()];
    let last = before.iter().rev().find(|e| e.name == "keymap");
    let state = last.and_then(keymap::read);
    let letter = state.map(|s| s.key_get_utf8(xkb::Keycode::new(KEY + 8)));
    let shown = letter.clone().unwrap_or_default();
    s.write(app, window, &format!("It is: {shown}"));
    s.check(
        "It means what the other layout says",
        letter.as_deref() == Some(LETTER),
    )
}
