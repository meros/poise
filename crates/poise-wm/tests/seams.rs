//! Tier 1: the edges between tiles under the pointer, in every layout: where they are, that they
//! follow the pointer as far as there is room, and that one step or Escape brings all back.

use poise_desktop::{Desktop, LookMetrics, Motion};
use poise_math::{Point, Rect};
use poise_wm::desktop::DesktopCache;
use poise_wm::{SeamAxes, WindowId, WmState};

const UPRIGHT: Option<SeamAxes> = Some(SeamAxes {
    upright: true,
    level: false,
});
const LEVEL: Option<SeamAxes> = Some(SeamAxes {
    upright: false,
    level: true,
});
const BOTH: Option<SeamAxes> = Some(SeamAxes {
    upright: true,
    level: true,
});

struct Desk {
    wm: WmState,
    cache: DesktopCache,
}

impl Desk {
    /// One output of 1000x500 with gaps of 4.
    fn build(script: &str) -> Self {
        let mut wm = WmState::new();
        wm.add_output("O", Rect::new(0.0, 0.0, 1000.0, 500.0), 1.0);
        wm.set_gaps(4.0, 0.0);
        wm.tab_bar_height = 20.0;
        let mut desk = Self {
            wm,
            cache: DesktopCache::default(),
        };
        desk.run(script);
        desk
    }

    fn run(&mut self, script: &str) {
        for command in script.split(';').map(str::trim).filter(|c| !c.is_empty()) {
            if let Some(name) = command.strip_prefix("open ") {
                self.wm.open_window(name, name);
            } else {
                let (_, results) = self.wm.run_commands(command);
                assert!(results.iter().all(Result::is_ok), "{command}: {results:?}");
            }
        }
    }

    fn window(&self, name: &str) -> WindowId {
        let mut all = self.wm.containers.values().filter_map(|c| c.as_leaf());
        all.find(|m| m.title == name).expect("window").window
    }

    fn rect(&self, name: &str) -> Rect {
        self.wm.window_rect(self.window(name)).expect("rect")
    }

    /// Every window's rect.
    fn all(&self) -> Vec<Rect> {
        let windows = self.wm.window_to_node.keys();
        windows.filter_map(|w| self.wm.window_rect(*w)).collect()
    }

    fn hover(&mut self, x: f32, y: f32) -> Option<SeamAxes> {
        self.wm.hover_seams(Point::new(x, y))
    }

    fn take(&mut self, x: f32, y: f32) {
        assert!(self.hover(x, y).is_some(), "an edge at {x} {y}");
        assert!(self.wm.hold_seams());
    }

    fn to(&mut self, x: f32, y: f32) {
        self.wm.move_seams(Point::new(x, y));
        self.wm.check_invariants().expect("in order");
    }

    fn desktop(&mut self) -> &Desktop {
        let out = *self.wm.outputs.keys().next().expect("output");
        let metrics = [(out, LookMetrics::default())].into();
        self.cache.desktop(&self.wm, &metrics, &Default::default())
    }
}

fn near(a: f32, b: f32) {
    assert!((a - b).abs() < 0.6, "{a}, not {b}");
}

/// a | b over c: the upright edge is at 500, the level one at 250 right of it.
const T: &str = "open a; open b; splitv; open c";

#[test]
fn an_edge_is_ten_pixels_wide_and_where_two_meet_the_pointer_has_both() {
    let mut d = Desk::build(T);
    assert_eq!(d.hover(500.0, 100.0), UPRIGHT);
    assert_eq!(d.hover(495.5, 100.0), UPRIGHT);
    assert_eq!(d.hover(504.5, 100.0), UPRIGHT);
    assert_eq!(d.hover(494.0, 100.0), None);
    assert_eq!(d.hover(506.0, 100.0), None);
    assert_eq!(d.hover(700.0, 250.0), LEVEL);
    assert_eq!(d.hover(500.0, 250.0), BOTH);
    assert_eq!(d.hover(500.0, 262.0), BOTH);
    assert_eq!(d.hover(500.0, 280.0), UPRIGHT);
    // The left tile goes all the way: no level edge there, and none at the edge of the screen.
    assert_eq!(d.hover(300.0, 250.0), None);
    assert_eq!(d.hover(1.0, 100.0), None);
    d.run("floating enable");
    assert_eq!(d.hover(700.0, 250.0), None, "c floats: b has the column");
}

#[test]
fn a_held_edge_follows_the_pointer_and_stops_where_a_tile_is_least() {
    let mut d = Desk::build(T);
    d.take(501.0, 100.0);
    for x in [520.0, 650.3, 333.0, 600.0] {
        d.to(x, 130.0);
        near(d.rect("a").right() + 2.0, x - 1.0);
        near(d.rect("b").x - 2.0, x - 1.0);
        near(d.rect("c").x, d.rect("b").x);
    }
    d.to(5000.0, 100.0);
    near(d.rect("b").w, 100.0);
    d.to(-5000.0, 100.0);
    near(d.rect("a").w, 100.0);
    // Nothing added up beyond the ends.
    d.to(400.0, 100.0);
    near(d.rect("a").right() + 2.0, 399.0);
}

#[test]
fn only_the_two_sides_of_an_edge_change() {
    let mut d = Desk::build("open a; open b; open c; open e");
    let before = d.all();
    let x = d.rect("b").right() + 2.0;
    d.take(x, 100.0);
    d.to(x + 60.0, 100.0);
    let after = d.all();
    near(after[1].w, before[1].w + 60.0);
    near(after[2].w, before[2].w - 60.0);
    near(after[0].w, before[0].w);
    near(after[3].x, before[3].x);
}

#[test]
fn a_corner_moves_both_edges() {
    let mut d = Desk::build(T);
    d.take(500.0, 250.0);
    d.to(600.0, 150.0);
    near(d.rect("a").right() + 2.0, 600.0);
    near(d.rect("b").bottom() + 2.0, 150.0);
}

#[test]
fn escape_brings_everything_back_and_a_drop_is_one_step_to_undo() {
    for layout in ["", "dwindle", "master-stack", "scrolling"] {
        let mut d = Desk::build("open a; open b; open c");
        if !layout.is_empty() {
            d.run(&format!("poise_engine {layout}"));
        }
        let before = d.all();
        let ws = *d.wm.workspaces.keys().next().expect("workspace");
        let scroll = d.wm.strip_scroll(ws).unwrap_or(0.0);
        let seam = d.wm.seams(ws)[0].rect.center();
        let at = Point::new(seam.x - scroll, 100.0);
        let depth = d.wm.history.undo_depth();
        // On the strip the first edge may be scrolled away.
        if at.x < 0.0 {
            continue;
        }
        d.take(at.x, at.y);
        d.to(at.x + 70.0, at.y);
        assert_ne!(d.all(), before, "{layout}");
        d.wm.cancel_seams();
        assert_eq!(d.all(), before, "{layout}");
        assert_eq!(d.wm.history.undo_depth(), depth);

        d.take(at.x, at.y);
        d.to(at.x + 30.0, at.y);
        d.to(at.x + 70.0, at.y);
        d.wm.drop_seams();
        assert_ne!(d.all(), before, "{layout}");
        assert_eq!(d.wm.history.undo_depth(), depth + 1, "{layout}");
        d.wm.undo();
        assert_eq!(d.all(), before, "{layout}");

        // A click alone is no step.
        d.take(at.x, at.y);
        d.wm.drop_seams();
        assert_eq!(d.wm.history.undo_depth(), depth, "{layout}");
    }
}

#[test]
fn every_edge_of_a_dwindle_moves_the_split_it_lies_in() {
    let mut d = Desk::build("poise_engine dwindle; open a; open b; open c; open e; open f");
    let ws = *d.wm.workspaces.keys().next().expect("workspace");
    let count = d.wm.seams(ws).len();
    assert_eq!(count, 4);
    for i in 0..count {
        let seam = d.wm.seams(ws)[i];
        let c = seam.rect.center();
        // Away from where edges meet.
        let at = if seam.upright {
            Point::new(c.x, seam.rect.y + seam.rect.h * 0.3)
        } else {
            Point::new(seam.rect.x + seam.rect.w * 0.3, c.y)
        };
        d.take(at.x, at.y);
        d.to(at.x + 12.0, at.y + 12.0);
        let now = d.wm.seams(ws)[i].rect.center();
        if seam.upright {
            near(now.x, c.x + 12.0);
        } else {
            near(now.y, c.y + 12.0);
        }
        d.wm.cancel_seams();
    }
}

#[test]
fn the_edge_of_a_strip_stays_under_the_pointer_and_changes_one_column() {
    let mut d = Desk::build("poise_engine scrolling; open a; open b; open c");
    let ws = *d.wm.workspaces.keys().next().expect("workspace");
    let scroll = |d: &Desk| d.wm.strip_scroll(ws).expect("a strip");
    // b and c are in sight, c has the focus, and the strip is at its end.
    let x = d.rect("b").right() + 2.0 - scroll(&d);
    let width = d.rect("c").w;
    d.take(x, 100.0);
    for to in [x - 40.0, x - 90.0, x - 20.0, x + 30.0] {
        d.to(to, 100.0);
        d.to(to, 100.0);
        near(d.rect("b").right() + 2.0 - scroll(&d), to);
        near(d.rect("c").w, width);
    }
    d.wm.drop_seams();
    let end = d.rect("c").right() - scroll(&d);
    assert!(end <= 1000.5, "the focused column is in view again: {end}");
}

#[test]
fn super_takes_the_nearest_edges_of_a_tile_also_in_tabs() {
    let mut d = Desk::build(T);
    let c = d.window("c");
    // Its upper left quarter; then its lower right one, where only the screen ends.
    for at in [Point::new(600.0, 300.0), Point::new(950.0, 480.0)] {
        let (a, b) = (d.rect("a"), d.rect("b"));
        assert!(d.wm.hold_seams_of(c, at));
        assert_eq!(d.wm.seam_axes(), BOTH);
        d.to(at.x + 50.0, at.y - 40.0);
        near(d.rect("a").w, a.w + 50.0);
        near(d.rect("b").h, b.h - 40.0);
        d.wm.cancel_seams();
    }
    d.run("splith; layout tabbed; open e");
    let e = d.window("e");
    let b = d.rect("b");
    assert!(d.wm.hold_seams_of(e, Point::new(600.0, 320.0)));
    d.to(600.0, 340.0);
    near(d.rect("b").h, b.h + 20.0);
    d.wm.drop_seams();
    let mut lone = Desk::build("open a");
    let a = lone.window("a");
    assert!(!lone.wm.hold_seams_of(a, Point::new(10.0, 10.0)));
}

#[test]
fn both_sides_get_the_same_size_in_every_layout() {
    for layout in ["manual", "dwindle", "master-stack", "scrolling"] {
        let mut d = Desk::build("open a");
        d.run(&format!("poise_engine {layout}; open b"));
        let ws = *d.wm.workspaces.keys().next().expect("workspace");
        let seam = d.wm.seams(ws)[0].rect.center();
        d.take(seam.x, 100.0);
        d.to(seam.x - 130.0, 100.0);
        d.wm.drop_seams();
        assert!((d.rect("a").w - d.rect("b").w).abs() > 50.0, "{layout}");
        let seam = d.wm.seams(ws)[0].rect.center();
        let x = seam.x - d.wm.strip_scroll(ws).unwrap_or(0.0);
        assert!(d.hover(x, 100.0).is_some());
        d.wm.even_seams();
        near(d.rect("a").w, d.rect("b").w);
        d.wm.undo();
        assert!((d.rect("a").w - d.rect("b").w).abs() > 50.0, "{layout}");
    }
}

#[test]
fn an_edge_that_goes_is_let_go() {
    let mut d = Desk::build(T);
    d.take(700.0, 250.0);
    assert!(d.wm.has_seams());
    let b = d.window("b");
    d.wm.close_window(b);
    assert!(!d.wm.has_seams());
    d.to(700.0, 300.0);
    d.wm.drop_seams();

    let mut d = Desk::build(T);
    assert!(d.hover(500.0, 100.0).is_some());
    d.run("fullscreen enable");
    assert!(!d.wm.has_seams());
    assert_eq!(d.hover(500.0, 100.0), None);
}

#[test]
fn held_tiles_follow_without_a_spring_and_rest_when_let_go() {
    let mut d = Desk::build(T);
    d.desktop();
    let motions = |d: &mut Desk| -> Vec<Motion> {
        let desktop = d.desktop();
        desktop.placements().map(|p| p.motion).collect()
    };
    d.take(500.0, 100.0);
    let mark = d.desktop().seams.expect("a mark");
    assert!(mark.held && mark.level.is_none());
    d.to(560.0, 100.0);
    assert_eq!(motions(&mut d), [Motion::Follow; 3]);
    let shares = d.desktop().seams.and_then(|s| s.upright).expect("one");
    near(shares.shares[0] * 100.0, 56.0);
    d.wm.drop_seams();
    assert_eq!(motions(&mut d), [Motion::Jump; 3]);
    assert!(d.desktop().seams.is_none());

    // Along an edge only the mark is new.
    d.hover(560.0, 100.0);
    let items = d.desktop().items.clone();
    d.hover(560.0, 140.0);
    let desktop = d.desktop();
    assert_eq!(desktop.items, items);
    near(desktop.seams.expect("a mark").at.y, 140.0);
}
