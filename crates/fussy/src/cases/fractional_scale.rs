//! Lines of one pixel, which blur when a picture is drawn at another scale than the screen has.

use crate::case::{Case, Group, Need, Outcome};
use crate::client::A;
use crate::stage::Stage;

pub static CASE: Case = Case {
    name: "fractional-scale",
    group: Group::Picture,
    title: "Sharp at any scale",
    to_do: "Look at the window, and say whether it is right.",
    expect: "The lines are black and white, without grey bands.",
    needs: &[
        Need::Global("wp_fractional_scale_manager_v1", 1),
        Need::Global("wp_viewporter", 1),
    ],
    changes: None,
    run,
};

fn run(s: &mut Stage) -> Outcome {
    let app = s.app("app")?;
    let window = s.window(app, "Lines", "")?;
    let manager = s.global(app, "wp_fractional_scale_manager_v1")?;
    let of = vec![A::O(window.surface)];
    let scale = s[app].call(manager, "get_fractional_scale", of);
    s.expect("The window hears the scale of its screen", |s| {
        s[app].count(scale, "preferred_scale") > 0
    })?;
    let viewporter = s.global(app, "wp_viewporter")?;
    let of = vec![A::O(window.surface)];
    let port = s[app].call(viewporter, "get_viewport", of);
    let mut last = 0;
    s.judge_beside("Are the lines sharp everywhere?", |s| {
        let parts = s[app].of(scale, "preferred_scale").last();
        let parts = parts.map_or(120, |e| e.word(0));
        if parts == last {
            return Ok(());
        }
        last = parts;
        s.note(format!("The scale is {}", f64::from(parts) / 120.0));
        let (w, h) = s.size_of(app, window);
        // Rounded away from zero from the half on, as the protocol says.
        let pixels = |v: i32| (v * parts as i32 + 60) / 120;
        let (pw, ph) = (pixels(w), pixels(h));
        let at = |i: i32| {
            let (x, y) = (i % pw, i / pw);
            let on = if y < ph / 2 { x % 2 } else { y % 2 };
            if on == 0 { 0xff00_0000 } else { 0xffff_ffff }
        };
        let lines: Vec<u32> = (0..pw * ph).map(at).collect();
        s[app].call(port, "set_destination", vec![A::I(w), A::I(h)]);
        s.draw_own(app, window, (pw, ph), &lines);
        Ok(())
    })?;
    s.next_frame(app, window, "The lines are shown")
}
