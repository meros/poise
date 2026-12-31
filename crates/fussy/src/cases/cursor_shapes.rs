//! Every pointer shape by its name.

use crate::case::{Case, Group, Need, Outcome};
use crate::client::A;
use crate::paint::Rect;
use crate::stage::{GREY, Stage, Tile};

pub static CASE: Case = Case {
    name: "cursor-shapes",
    group: Group::Input,
    title: "Every shape of the pointer",
    to_do: "Move over the names and look at the pointer.",
    expect: "It has the shape that each name says.",
    needs: &[Need::Global("wp_cursor_shape_manager_v1", 1)],
    changes: None,
    run,
};

/// `wp_cursor_shape_device_v1.shape`, from 1. The last two came with version 2.
const SHAPES: [&str; 36] = [
    "default",
    "context-menu",
    "help",
    "pointer",
    "progress",
    "wait",
    "cell",
    "crosshair",
    "text",
    "vertical-text",
    "alias",
    "copy",
    "move",
    "no-drop",
    "not-allowed",
    "grab",
    "grabbing",
    "e-resize",
    "n-resize",
    "ne-resize",
    "nw-resize",
    "s-resize",
    "se-resize",
    "sw-resize",
    "w-resize",
    "ew-resize",
    "ns-resize",
    "nesw-resize",
    "nwse-resize",
    "col-resize",
    "row-resize",
    "all-scroll",
    "zoom-in",
    "zoom-out",
    "dnd-ask",
    "all-resize",
];

fn run(s: &mut Stage) -> Outcome {
    let app = s.app("app")?;
    let pointer = s.pointer(app)?;
    let window = s.window(app, "Every shape", "Move over the names.")?;
    let manager = s.global(app, "wp_cursor_shape_manager_v1")?;
    let new = s[app].globals["wp_cursor_shape_manager_v1"][0].1 >= 2;
    let shapes = &SHAPES[..if new { 36 } else { 34 }];
    let device = s[app].call(manager, "get_pointer", vec![A::O(pointer)]);
    let tiles = move |s: &Stage| -> Vec<Tile> {
        let columns = ((s.size_of(app, window).0 as f32 - 30.0) / 124.0)
            .floor()
            .max(1.0) as usize;
        let place = |(i, name): (usize, &&str)| {
            let (x, y) = ((i % columns) as f32 * 124.0, (i / columns) as f32 * 34.0);
            Tile::new(Rect::new(20.0 + x, 84.0 + y, 118.0, 28.0), GREY, name)
        };
        shapes.iter().enumerate().map(place).collect()
    };
    let all = tiles(s);
    s.tiles(app, window, all);

    if s.has_hands() {
        // Each one once, as nobody moves over them.
        s.point_at(app, window, (30.0, 30.0))?;
        let serial = s[app].of(pointer, "enter").last().map_or(0, |e| e.word(0));
        for shape in 1..=shapes.len() as u32 {
            s[app].call(device, "set_shape", vec![A::U(serial), A::U(shape)]);
        }
        s.settle(app)?;
        s.check("Each shape is accepted", true)?;
    }
    let mut last = None;
    s.judge_with(app, window, "Does the pointer fit each name?", |s| {
        let Some((_, x, y)) = s.pointer_at(app) else {
            last = None;
            return Ok(());
        };
        let all = tiles(s);
        let over = all.iter().position(|t| t.rect.contains(x as f32, y as f32));
        let shape = over.map_or(1, |i| i as u32 + 1);
        if last != Some(shape) {
            last = Some(shape);
            let serial = s[app].of(pointer, "enter").last().map_or(0, |e| e.word(0));
            s[app].call(device, "set_shape", vec![A::U(serial), A::U(shape)]);
        }
        Ok(())
    })
}
