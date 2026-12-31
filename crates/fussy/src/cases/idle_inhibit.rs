//! A video: the screen stays on while it plays, though nobody touches anything.

use std::time::Duration;

use crate::case::{Case, Group, Need, Outcome};
use crate::client::A;
use crate::stage::Stage;

pub static CASE: Case = Case {
    name: "idle-inhibit",
    group: Group::Input,
    title: "Keep the screen on",
    to_do: "Take your hands off the mouse and the keyboard for ten seconds.",
    expect: "The computer counts as idle after a second. While a video plays it does not, and afterwards it does again.",
    needs: &[
        Need::Global("zwp_idle_inhibit_manager_v1", 1),
        Need::Global("ext_idle_notifier_v1", 1),
    ],
    changes: None,
    run,
};

fn run(s: &mut Stage) -> Outcome {
    // A person needs a moment to let go.
    let idle_ms = if s.has_hands() { 300 } else { 1000 };
    let app = s.app("video")?;
    let window = s.window(app, "A video", "Do not touch anything for ten seconds.")?;
    let seat = s.global(app, "wl_seat")?;
    let notifier = s.global(app, "ext_idle_notifier_v1")?;
    let wait = || vec![A::U(idle_ms), A::O(seat)];
    let idle = s[app].call(notifier, "get_idle_notification", wait());
    let is_idle = move |s: &Stage| s[app].count(idle, "idled") > s[app].count(idle, "resumed");
    s.person(
        "Take your hands off the mouse and the keyboard.",
        |_| Ok(()),
        "After a second without input the computer counts as idle",
        is_idle,
    )?;

    let manager = s.global(app, "zwp_idle_inhibit_manager_v1")?;
    let args = vec![A::O(window.surface)];
    let inhibitor = s[app].call(manager, "create_inhibitor", args);
    s.write(app, window, "Playing. Do not touch anything.");
    s.expect("A video that starts ends the idleness", |s| !is_idle(s))?;
    // Version 2 has a second kind, for a program that wants to know whether somebody is there.
    let hands = s[app].globals["ext_idle_notifier_v1"][0].1 >= 2;
    let hands = hands.then(|| s[app].call(notifier, "get_input_idle_notification", wait()));
    let long = Duration::from_millis(u64::from(idle_ms) * 5 / 2);
    s.never("While it plays, the computer is not idle", long, is_idle)?;
    if let Some(hands) = hands {
        s.expect("Who asks for hands alone hears that nobody is there", |s| {
            s[app].count(hands, "idled") > 0
        })?;
    }
    s[app].call(inhibitor, "destroy", vec![]);
    s.write(app, window, "Over. Do not touch anything.");
    s.expect("When it is over, the computer becomes idle again", is_idle)
}
