//! A map or a strategy game: the pointer cannot leave a part of the window.

use crate::case::{Case, Group, Need, Outcome};
use crate::client::A;
use crate::paint::Rect;
use crate::stage::{BLUE, Stage, Tile};

pub static CASE: Case = Case {
    name: "pointer-confine",
    group: Group::Input,
    title: "Keep the pointer in a box",
    to_do: "Click in the blue box, then try to leave it in every direction.",
    expect: "The pointer stops at the edges of the box and slides along them. Then it is free again.",
    needs: &[Need::Global("zwp_pointer_constraints_v1", 1)],
    changes: None,
    run,
};

const BOX: Rect = Rect::new(100.0, 110.0, 200.0, 120.0);

fn run(s: &mut Stage) -> Outcome {
    let app = s.app("game")?;
    let pointer = s.pointer(app)?;
    let window = s.window(app, "A strategy game", "Click in the blue box.")?;
    s.tiles(app, window, vec![Tile::new(BOX, BLUE, "Click here")]);
    let from = s.presses(app).len();
    s.person(
        "Click in the blue box.",
        |s| {
            s.point_at(app, window, (200.0, 170.0))?;
            s.click();
            Ok(())
        },
        "The click arrives in the box",
        |s| s.clicked(app, window, from) == Some(0),
    )?;

    let compositor = s.global(app, "wl_compositor")?;
    let region = s[app].call(compositor, "create_region", vec![]);
    let part = [BOX.x, BOX.y, BOX.w, BOX.h].map(|v| A::I(v as i32));
    s[app].call(region, "add", part.into());
    let constraints = s.global(app, "zwp_pointer_constraints_v1")?;
    // Until it is given back.
    let held = vec![A::O(window.surface), A::O(pointer), A::O(region), A::U(2)];
    let confined = s[app].call(constraints, "confine_pointer", held);
    s.expect("The pointer is kept in the box", |s| {
        s[app].count(confined, "confined") > 0
    })?;
    s.write(app, window, "Try to leave the box in every direction.");
    let since = s[app].count(pointer, "motion");
    // The four sides that were reached.
    let sides = move |s: &Stage| -> usize {
        let mut reached = [false; 4];
        for e in s[app].of(pointer, "motion").skip(since) {
            let (x, y) = (e.fixed(1) as f32 - BOX.x, e.fixed(2) as f32 - BOX.y);
            reached[0] |= x < 3.0;
            reached[1] |= y < 3.0;
            reached[2] |= x > BOX.w - 3.0;
            reached[3] |= y > BOX.h - 3.0;
        }
        reached.iter().filter(|r| **r).count()
    };
    s.person(
        "Try to leave the box in every direction.",
        |s| {
            for (dx, dy) in [(-60.0, 0.0), (0.0, -60.0), (60.0, 0.0), (0.0, 60.0)] {
                for _ in 0..8 {
                    s.push_pointer(dx, dy);
                }
            }
            Ok(())
        },
        "The pointer reaches each side of the box",
        |s| sides(s) == 4,
    )?;
    let inside = s[app].of(pointer, "motion").skip(since).all(|e| {
        let (x, y) = (e.fixed(1) as f32 - BOX.x, e.fixed(2) as f32 - BOX.y);
        (-0.5..=BOX.w + 0.5).contains(&x) && (-0.5..=BOX.h + 0.5).contains(&y)
    });
    s.check("It never was outside", inside)?;
    s[app].call(confined, "destroy", vec![]);
    s.settle(app)?;
    s.write(app, window, "The pointer is free. Leave the box.");
    s.person(
        "Leave the box.",
        |s| {
            s.push_pointer(-60.0, -60.0);
            s.push_pointer(-150.0, -60.0);
            Ok(())
        },
        "The pointer leaves the box again",
        |s| {
            s.pointer_at(app)
                .is_none_or(|(_, x, y)| !BOX.contains(x as f32, y as f32))
        },
    )
}
