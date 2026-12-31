//! An app that puts the pointer somewhere, as a 3D editor does when a drag reaches the edge.

use crate::case::{Case, Group, Need, Outcome};
use crate::client::A;
use crate::stage::Stage;

pub static CASE: Case = Case {
    name: "pointer-warp",
    group: Group::Input,
    title: "An app puts the pointer somewhere",
    to_do: "Move the pointer into the window.",
    expect: "It jumps to a place near the upper left corner.",
    needs: &[Need::Global("wp_pointer_warp_v1", 1)],
    changes: None,
    run,
};

fn run(s: &mut Stage) -> Outcome {
    let app = s.app("app")?;
    let pointer = s.pointer(app)?;
    let window = s.window(app, "A 3D editor", "Move the pointer in here.")?;
    s.person(
        "Move the pointer into the window.",
        |s| s.point_at(app, window, (200.0, 150.0)),
        "The pointer comes",
        |s| s[app].count(pointer, "enter") > 0,
    )?;
    let serial = s[app].of(pointer, "enter").last().map_or(0, |e| e.word(0));
    let warp = s.global(app, "wp_pointer_warp_v1")?;
    let args = vec![
        A::O(window.surface),
        A::O(pointer),
        A::F(50.0),
        A::F(40.0),
        A::U(serial),
    ];
    s[app].call(warp, "warp_pointer", args);
    s.expect("The pointer jumps to where the app wants it", |s| {
        let near = |(_, x, y): (u32, f64, f64)| (x - 50.0).abs() < 3.0 && (y - 40.0).abs() < 3.0;
        s.pointer_at(app).is_some_and(near)
    })
}
