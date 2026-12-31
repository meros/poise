//! A panel of glass: what is behind it is blurred, in a shape that the app gives.

use crate::case::{Case, Group, Need, Outcome};
use crate::client::A;
use crate::stage::Stage;

pub static CASE: Case = Case {
    name: "blur",
    group: Group::Picture,
    title: "Glass",
    to_do: "Look at the window, and say whether it is right.",
    expect: "What is behind the window is blurred in its middle, and sharp at its edge.",
    needs: &[Need::Global("ext_background_effect_manager_v1", 1)],
    changes: None,
    run,
};

fn run(s: &mut Stage) -> Outcome {
    let app = s.app("panel")?;
    let window = s.window(app, "Glass", "")?;
    let manager = s.global(app, "ext_background_effect_manager_v1")?;
    s.expect("The compositor says what it can do", |s| {
        s[app].count(manager, "capabilities") > 0
    })?;
    let can = s[app].of(manager, "capabilities").last();
    if can.is_none_or(|e| e.word(0) & 1 == 0) {
        s.note("It does not blur now");
    }
    let of = vec![A::O(window.surface)];
    let effect = s[app].call(manager, "get_background_effect", of);
    let (w, h) = s.size_of(app, window);
    let compositor = s.global(app, "wl_compositor")?;
    let region = s[app].call(compositor, "create_region", vec![]);
    let part = [40, 40, w - 80, h - 80].map(A::I);
    s[app].call(region, "add", part.into());
    s[app].call(effect, "set_blur_region", vec![A::O(region)]);
    s[app].call(region, "destroy", vec![]);
    // White, mostly seen through.
    let glass = vec![0x3030_3030; (w * h) as usize];
    s.draw_own(app, window, (w, h), &glass);
    s.next_frame(app, window, "It is shown")?;
    s.judge_beside(
        "Is what is behind it blurred in the middle, and sharp at the edge?",
        |_| Ok(()),
    )?;
    s[app].call(effect, "destroy", vec![]);
    s.next_frame(app, window, "It is shown without that")
}
