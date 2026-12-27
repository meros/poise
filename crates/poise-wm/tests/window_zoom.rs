//! `poise_window_zoom`: a window of any kind shown larger or smaller in its place.

use std::collections::BTreeMap;

use poise_desktop::{LookMetrics, Placement};
use poise_math::Rect;
use poise_wm::desktop::DesktopCache;
use poise_wm::{WindowId, WmState, parse_sway_commands};

struct Desk {
    wm: WmState,
    a: WindowId,
    b: WindowId,
}

impl Desk {
    /// One screen of 1000 x 600 without gaps; `a` is left of `b`, which has the focus.
    fn new(before: &str) -> Self {
        let mut wm = WmState::new();
        wm.add_output("eDP-1", Rect::new(0.0, 0.0, 1000.0, 600.0), 1.0);
        let mut desk = Self {
            wm,
            a: WindowId(0),
            b: WindowId(0),
        };
        desk.run("gaps inner all set 0");
        if !before.is_empty() {
            desk.run(before);
        }
        desk.a = desk.wm.open_window("a", "foot").0;
        desk.b = desk.wm.open_window("b", "foot").0;
        desk
    }

    fn run(&mut self, commands: &str) {
        let (_, results) = self.wm.run_commands(commands);
        assert!(results.iter().all(Result::is_ok), "{commands}: {results:?}");
    }

    fn placement(&self, window: WindowId) -> Placement {
        let outputs = self.wm.outputs.keys();
        let metrics: BTreeMap<_, _> = outputs.map(|o| (*o, LookMetrics::default())).collect();
        let mut cache = DesktopCache::default();
        let desktop = cache.desktop(&self.wm, &metrics, &BTreeMap::new());
        desktop.placement(window).expect("shown").clone()
    }

    fn zoom(&self, window: WindowId) -> f32 {
        self.placement(window).zoom
    }
}

#[test]
fn a_zoomed_window_keeps_its_place_and_its_app_gets_more_or_less_room() {
    for start in [
        "",
        "poise_engine master-stack",
        "poise_engine dwindle",
        "poise_engine scrolling",
        "poise_engine floating",
    ] {
        for (percent, zoom) in [("50", 0.5), ("200%", 2.0)] {
            let mut desk = Desk::new(start);
            let (was, other) = (desk.placement(desk.b), desk.placement(desk.a));
            desk.run(&format!("poise_window_zoom {percent}"));
            let now = desk.placement(desk.b);
            assert!(now.place().approx_eq(was.place(), 0.1), "{start}: {now:?}");
            assert!((now.outer.w * zoom - was.outer.w).abs() < 0.1);
            assert_eq!(now.plan.shown_scale, zoom);
            assert_eq!(desk.wm.window_rect(desk.b), Some(was.outer));
            assert_eq!(desk.placement(desk.a).outer, other.outer, "{start}");
            desk.run("poise_window_zoom reset");
            assert_eq!(desk.placement(desk.b).outer, was.outer, "{start}");
        }
    }
}

#[test]
fn a_step_stops_at_100_and_at_the_ends() {
    let mut desk = Desk::new("");
    desk.run("poise_window_zoom 95");
    desk.run("poise_window_zoom +10");
    assert_eq!(desk.zoom(desk.b), 1.0);
    desk.run("poise_window_zoom +10");
    assert!((desk.zoom(desk.b) - 1.1).abs() < 1e-4);
    desk.run("poise_window_zoom -40");
    assert_eq!(desk.zoom(desk.b), 1.0);
    desk.run("poise_window_zoom 900");
    assert_eq!(desk.zoom(desk.b), 3.0);
    desk.run("poise_window_zoom -1000; poise_window_zoom -1000");
    assert_eq!(desk.zoom(desk.b), 0.25);
    for wrong in ["", " big", " 10 20", " nan", " %"] {
        assert!(parse_sway_commands(&format!("poise_window_zoom{wrong}")).is_err());
    }
}

/// Ten steps up and ten down end where they began, on nothing of its own.
#[test]
fn steps_add_up_to_what_they_say() {
    let mut desk = Desk::new("");
    for step in [["+10"; 10], ["-10"; 10]].concat() {
        desk.run(&format!("poise_window_zoom {step}"));
    }
    assert_eq!(desk.zoom(desk.b), 1.0);
    let node = desk.wm.window_to_node[&desk.b];
    let meta = desk.wm.containers[&node].as_leaf().expect("a window");
    assert_eq!(meta.zoom, None);
}

#[test]
fn it_goes_before_the_zoom_of_the_stack() {
    let mut desk = Desk::new("poise_engine master-stack");
    desk.run("poise_layout stack_zoom on");
    assert_eq!(desk.zoom(desk.b), 0.5);
    // A step goes on from what is shown.
    desk.run("poise_window_zoom +10");
    assert!((desk.zoom(desk.b) - 0.6).abs() < 1e-4);
    desk.run("poise_window_zoom 100");
    assert_eq!(desk.zoom(desk.b), 1.0);
    desk.run("poise_window_zoom reset");
    assert_eq!(desk.zoom(desk.b), 0.5);
    desk.run("[title=a] poise_window_zoom 200");
    assert_eq!((desk.zoom(desk.a), desk.zoom(desk.b)), (2.0, 0.5));
}

#[test]
fn it_goes_with_the_window() {
    let mut desk = Desk::new("");
    desk.run("poise_window_zoom 150");
    for command in [
        "floating enable",
        "fullscreen enable",
        "fullscreen disable",
        "move container to workspace 2; workspace 2",
        "floating disable",
        "poise_engine dwindle",
    ] {
        desk.run(command);
        assert_eq!(desk.zoom(desk.b), 1.5, "{command}");
    }
    let saved = serde_json::to_string(&desk.wm.containers).expect("saved");
    desk.wm.containers = serde_json::from_str(&saved).expect("read");
    assert_eq!(desk.zoom(desk.b), 1.5);
}

#[test]
fn undo_brings_the_zoom_back() {
    let mut desk = Desk::new("");
    let zoom = parse_sway_commands("poise_window_zoom 50").expect("valid");
    desk.wm.apply_transaction("zoom", zoom);
    assert_eq!(desk.zoom(desk.b), 0.5);
    desk.wm.undo().expect("a step");
    assert_eq!(desk.zoom(desk.b), 1.0);
}

/// Each step of a drag only writes the new place, and that says the same as all anew.
#[test]
fn a_zoomed_window_follows_the_pointer_as_large_as_it_is() {
    let mut desk = Desk::new("poise_engine floating");
    desk.run("resize set 400 300, move position 100 100, poise_window_zoom 50");
    let outputs = desk.wm.outputs.keys();
    let metrics: BTreeMap<_, _> = outputs.map(|o| (*o, LookMetrics::default())).collect();
    let styles = BTreeMap::new();
    let mut cache = DesktopCache::default();
    let start = desk.wm.begin_floating_drag(desk.b).expect("floats");
    let _ = cache.desktop(&desk.wm, &metrics, &styles);
    for by in [10.0, 25.0] {
        let place = start.translate(by, 0.0);
        let _ = desk.wm.update_floating_drag(desk.b, place);
        let desktop = cache.desktop(&desk.wm, &metrics, &styles);
        let p = desktop.placement(desk.b).expect("shown");
        assert_eq!(p.outer, place.scaled(2.0));
        assert_eq!(*p, desk.placement(desk.b).clone());
    }
}

#[test]
fn the_scratchpad_tells_the_app_no_other_size() {
    let mut desk = Desk::new("poise_engine floating");
    desk.run("resize set 400 300, poise_window_zoom 50");
    let was = desk.placement(desk.b).plan.size;
    desk.run("move scratchpad");
    assert_eq!(desk.placement(desk.b).plan.size, was);
    desk.run("scratchpad show");
    assert_eq!(desk.placement(desk.b).plan.size, was);
}
