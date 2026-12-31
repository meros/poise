//! A drawing tablet: what arrives of a pen, and how hard it is pressed.

use std::time::Instant;

use crate::case::{Case, Group, Need, Outcome, Stop};
use crate::client::A;
use crate::paint::Rect;
use crate::stage::{App, BLUE, Stage, Tile};

pub static CASE: Case = Case {
    name: "pen",
    group: Group::Input,
    title: "A pen on a drawing tablet",
    to_do: "Draw a line in the window with a pen, first lightly and then hard.",
    expect: "The line follows the pen and is thicker where you press harder.",
    needs: &[Need::Global("zwp_tablet_manager_v2", 1)],
    changes: None,
    run,
};

/// Marks that are kept of the line.
const MOST: usize = 400;

fn run(s: &mut Stage) -> Outcome {
    let app = s.app("drawing")?;
    let seat = s.global(app, "wl_seat")?;
    let manager = s.global(app, "zwp_tablet_manager_v2")?;
    let tablets = s[app].call(manager, "get_tablet_seat", vec![A::O(seat)]);
    s.settle(app)?;
    if s[app].count(tablets, "tablet_added") == 0 {
        return Err(Stop::NeedsPerson(
            "Connect a drawing tablet: the seat has none.".into(),
        ));
    }
    let window = s.window(app, "Draw here", "First lightly, then hard.")?;
    s.by_person(
        "Bring the pen near the window.",
        "The pen arrives before it touches",
        |s| {
            s[app]
                .events
                .iter()
                .any(|e| is_pen(&e.interface) && e.name == "proximity_in")
        },
    )?;
    for e in &s[app]
        .events
        .iter()
        .filter(|e| is_pen(&e.interface))
        .cloned()
        .collect::<Vec<_>>()
    {
        if e.name == "capability" || e.name == "type" {
            s.note(format!("The pen says: {} {}", e.name, e.word(0)));
        }
    }
    s.record.ask(Some(
        "Draw a line, first lightly and then hard. Then lift the pen.",
    ));
    let until = Instant::now() + s.options.person;
    let mut done = false;
    while !done && Instant::now() < until {
        s.pump()?;
        let line = line(s, app);
        let hard = line.iter().map(|p| p.2).max().unwrap_or(0);
        let light = line.iter().map(|p| p.2).filter(|p| *p > 0).min();
        let lifted = s[app].events.iter().rev();
        let lifted = lifted
            .filter(|e| is_pen(&e.interface))
            .find(|e| e.name == "up" || e.name == "down")
            .is_some_and(|e| e.name == "up");
        done = lifted && light.is_some_and(|l| hard > 2 * l);
        let from = line.len().saturating_sub(MOST);
        let tiles = line[from..].iter().map(|(x, y, pressure)| {
            let size = 2.0 + 24.0 * (*pressure as f32 / 65535.0);
            let rect = Rect::new(*x as f32 - size / 2.0, *y as f32 - size / 2.0, size, size);
            Tile::new(rect, BLUE, "")
        });
        let tiles = tiles.collect();
        s.tiles(app, window, tiles);
    }
    s.record.ask(None);
    s.check("Light and hard arrive as different pressures", done)?;
    s.judge(app, window, "Did the line follow the pen?")
}

fn is_pen(interface: &str) -> bool {
    interface == "zwp_tablet_tool_v2"
}

/// Where the pen touched, and how hard.
fn line(s: &Stage, app: App) -> Vec<(f64, f64, u32)> {
    let (mut at, mut force, mut down, mut all) = ((0.0, 0.0), 0, false, Vec::new());
    for e in s[app].events.iter().filter(|e| is_pen(&e.interface)) {
        match &*e.name {
            "motion" => at = (e.fixed(0), e.fixed(1)),
            "pressure" => force = e.word(0),
            "down" => down = true,
            "up" => down = false,
            "frame" if down => all.push((at.0, at.1, force)),
            _ => {}
        }
    }
    all
}
