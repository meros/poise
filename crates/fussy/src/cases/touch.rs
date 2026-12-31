//! A touchscreen: each finger by itself.

use std::collections::BTreeMap;

use crate::case::{Case, Group, Need, Outcome, Stop};
use crate::paint::Rect;
use crate::stage::{BLUE, Stage, Tile};

pub static CASE: Case = Case {
    name: "touch",
    group: Group::Input,
    title: "Fingers on a touchscreen",
    to_do: "Touch the window with two fingers at once, move them, and lift them.",
    expect: "A box follows each finger, and goes when it is lifted.",
    needs: &[Need::Global("wl_seat", 5)],
    changes: None,
    run,
};

fn run(s: &mut Stage) -> Outcome {
    let app = s.app("app")?;
    let seat = s.global(app, "wl_seat")?;
    s.settle(app)?;
    let has = s[app]
        .of(seat, "capabilities")
        .last()
        .map_or(0, |e| e.word(0));
    if has & 4 == 0 {
        return Err(Stop::NeedsPerson(
            "Connect a touchscreen: the seat has none.".into(),
        ));
    }
    let window = s.window(app, "Touch here", "Use two fingers.")?;
    let touch = s[app].call(seat, "get_touch", vec![]);
    s.by_person("Touch the window with a finger.", "A finger arrives", |s| {
        s[app].count(touch, "down") > 0
    })?;
    let (mut most, mut moved) = (0, false);
    // The boxes follow while the wait goes on: in short turns.
    let until = std::time::Instant::now() + s.options.person;
    while (most < 2 || !moved || !fingers(s, app, touch).is_empty())
        && std::time::Instant::now() < until
    {
        let now = fingers(s, app, touch);
        most = most.max(now.len());
        moved |= s[app].count(touch, "motion") > 0;
        let tile = |(id, (x, y)): (&i32, &(f64, f64))| {
            let rect = Rect::new(*x as f32 - 35.0, *y as f32 - 35.0, 70.0, 70.0);
            Tile::new(rect, BLUE, &id.to_string())
        };
        let tiles = now.iter().map(tile).collect();
        s.tiles(app, window, tiles);
        s.pump()?;
    }
    s.check(
        "Two fingers were there at once, and moved",
        most >= 2 && moved,
    )?;
    s.check(
        "Each finger that came down was lifted",
        fingers(s, app, touch).is_empty(),
    )
}

/// The fingers that are down, and where.
fn fingers(s: &Stage, app: crate::stage::App, touch: u32) -> BTreeMap<i32, (f64, f64)> {
    let mut down = BTreeMap::new();
    for e in s[app].events.iter().filter(|e| e.object == touch) {
        match &*e.name {
            "down" => drop(down.insert(e.int(3), (e.fixed(4), e.fixed(5)))),
            "motion" => drop(down.insert(e.int(1), (e.fixed(2), e.fixed(3)))),
            "up" => drop(down.remove(&e.int(2))),
            "cancel" => down.clear(),
            _ => {}
        }
    }
    down
}
