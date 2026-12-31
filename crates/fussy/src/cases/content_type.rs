//! An app that says what it shows, so that the screen can fit itself to it.

use crate::case::{Case, Group, Need, Outcome};
use crate::client::A;
use crate::stage::Stage;

pub static CASE: Case = Case {
    name: "content-type",
    group: Group::Windows,
    title: "A photo, a video, a game",
    to_do: "Nothing.",
    expect: "The window says what it shows and is shown each time.",
    needs: &[Need::Global("wp_content_type_manager_v1", 1)],
    changes: None,
    run,
};

fn run(s: &mut Stage) -> Outcome {
    let app = s.app("app")?;
    let window = s.window(app, "What is it?", "")?;
    let manager = s.global(app, "wp_content_type_manager_v1")?;
    let of = vec![A::O(window.surface)];
    let kind = s[app].call(manager, "get_surface_content_type", of);
    for (value, name) in [
        (1, "photo"),
        (2, "video"),
        (3, "game"),
        (0, "nothing special"),
    ] {
        s.write(app, window, &format!("Now it is: {name}."));
        s[app].call(kind, "set_content_type", vec![A::U(value)]);
        s.next_frame(app, window, &format!("It is shown as: {name}"))?;
    }
    s[app].call(kind, "destroy", vec![]);
    s.next_frame(app, window, "It is shown when it says nothing any more")
}
