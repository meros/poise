//! A drawing program or a game with a pointer picture of its own: small, changing, huge, or none.

use std::time::Instant;

use crate::case::{Case, Group, Need, Outcome};
use crate::client::A;
use crate::paint::Rect;
use crate::stage::{GREY, Stage, Tile};

pub static CASE: Case = Case {
    name: "cursor-own",
    group: Group::Input,
    title: "An app draws the pointer itself",
    to_do: "Move over the boxes and look at the pointer.",
    expect: "A small cross, a square that changes its colour, a ring of 200 points, and nothing at all.",
    needs: &[Need::Global("wl_seat", 1)],
    changes: None,
    run,
};

const BOXES: [&str; 4] = ["Cross", "Changing", "Huge", "None"];

fn run(s: &mut Stage) -> Outcome {
    let app = s.app("app")?;
    let pointer = s.pointer(app)?;
    let window = s.window(app, "Pointers of its own", "Move over the boxes.")?;
    let tiles: Vec<Tile> = BOXES
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let (x, y) = ((i % 2) as f32 * 170.0, (i / 2) as f32 * 70.0);
            Tile::new(Rect::new(20.0 + x, 90.0 + y, 160.0, 60.0), GREY, name)
        })
        .collect();
    s.tiles(app, window, tiles.clone());
    let mut surfaces = Vec::new();
    for size in [33, 24, 200] {
        let surface = s[app].surface();
        s[app].draw_pixels(surface, size, size, &pixels(size, 0));
        surfaces.push((surface, size));
    }
    let start = Instant::now();
    let show = |s: &mut Stage, which: usize| {
        let serial = s[app].of(pointer, "enter").last().map_or(0, |e| e.word(0));
        let (surface, middle) = surfaces
            .get(which)
            .map_or((0, 0), |(o, size)| (*o, size / 2));
        let args = vec![A::U(serial), A::O(surface), A::I(middle), A::I(middle)];
        s[app].call(pointer, "set_cursor", args);
    };
    if s.has_hands() {
        for (which, tile) in tiles.iter().enumerate() {
            let place = (f64::from(tile.rect.x) + 80.0, f64::from(tile.rect.y) + 30.0);
            s.point_at(app, window, place)?;
            show(s, which);
            // A pointer picture that changes while it is shown, and while it is not.
            for step in 0..4 {
                let (surface, size) = surfaces[1];
                s[app].draw_pixels(surface, size, size, &pixels(size, step));
                s.settle(app)?;
            }
        }
        s.check("Each picture is accepted", true)?;
    }
    let (mut last, mut drawn) = (None, 0);
    s.judge_with(
        app,
        window,
        "Does the pointer look as each box says?",
        |s| {
            let step = (start.elapsed().as_millis() / 200) as u32;
            if step != drawn {
                drawn = step;
                let (surface, size) = surfaces[1];
                s[app].draw_pixels(surface, size, size, &pixels(size, step));
            }
            let Some((_, x, y)) = s.pointer_at(app) else {
                last = None;
                return Ok(());
            };
            let over = |t: &Tile| t.rect.contains(x as f32, y as f32);
            let which = tiles.iter().position(over).unwrap_or(0);
            if last != Some(which) {
                last = Some(which);
                show(s, which);
            }
            Ok(())
        },
    )
}

/// A cross, a square in the colour of `step`, or a ring, by the size.
fn pixels(size: i32, step: u32) -> Vec<u32> {
    let colours = [0xffff_4040, 0xff40_ff40, 0xff40_80ff, 0xffff_ff40];
    let middle = f64::from(size - 1) / 2.0;
    let at = |i: i32| {
        let (x, y) = (f64::from(i % size) - middle, f64::from(i / size) - middle);
        let seen = match size {
            33 => x.abs() < 1.5 || y.abs() < 1.5,
            24 => true,
            _ => (middle - 8.0..middle).contains(&x.hypot(y)) || x.hypot(y) < 3.0,
        };
        match (seen, size) {
            (false, _) => 0,
            (true, 24) => colours[step as usize % 4],
            (true, _) => 0xffff_ffff,
        }
    };
    (0..size * size).map(at).collect()
}
