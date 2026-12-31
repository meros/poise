//! A program that moves the pointer and clicks for you: a remote control, or a test.

use crate::case::{Case, Group, Need, Outcome};
use crate::paint::Rect;
use crate::stage::{BLUE, Stage, Tile};

pub static CASE: Case = Case {
    name: "virtual-pointer",
    group: Group::Input,
    title: "Moving and clicking for you",
    to_do: "Take your hand off the mouse.",
    expect: "The pointer finds the window by itself and clicks in the blue box.",
    needs: &[Need::Global("zwlr_virtual_pointer_manager_v1", 1)],
    changes: Some("It moves your pointer over the screen, and clicks once in its own window."),
    run,
};

const BOX: Rect = Rect::new(120.0, 120.0, 40.0, 30.0);

fn run(s: &mut Stage) -> Outcome {
    let app = s.app("app")?;
    let window = s.window(app, "Do not touch the mouse", "It clicks by itself.")?;
    s.tiles(app, window, vec![Tile::new(BOX, BLUE, "")]);
    s.take_pointer()?;
    s.point_at(app, window, (140.0, 135.0))?;
    let at = s.pointer_at(app);
    let near = at.is_some_and(|(_, x, y)| (x - 140.0).abs() < 2.0 && (y - 135.0).abs() < 2.0);
    s.check("The pointer is where it was sent", near)?;
    let from = s.presses(app).len();
    s.click();
    s.expect("The click arrives in the box", |s| {
        s.clicked(app, window, from) == Some(0)
    })?;
    s.push_pointer(25.0, 0.0);
    s.settle(app)?;
    let moved = s.pointer_at(app).map(|(_, x, _)| x);
    s.check(
        "It moves by as much as it is told to",
        moved.is_some_and(|x| (x - 165.0).abs() < 2.0),
    )
}
