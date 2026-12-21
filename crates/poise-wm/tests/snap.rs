//! Snap-to-edge of dragged floating windows.

use std::collections::BTreeMap;

use poise_desktop::{Motion, PreviewKind};
use poise_math::{Point, Rect};
use poise_wm::desktop::DesktopCache;
use poise_wm::{SnapZone, WindowId, WmEvent, WmState};

/// One output of 1000x600 without gaps, and one floating window of 400x300 at (300, 150).
fn desk() -> (WmState, WindowId) {
    let mut wm = WmState::new();
    wm.add_output("O0", Rect::new(0.0, 0.0, 1000.0, 600.0), 1.0);
    wm.inner_gap = 0.0;
    wm.outer_gap = 0.0;
    let (w, _) = wm.open_window("f", "app");
    let (_, results) =
        wm.run_commands("floating enable; resize set 400 300; move position 300 150");
    assert!(results.iter().all(Result::is_ok), "{results:?}");
    (wm, w)
}

/// Drag `w` by moving the pointer from the window's center to `to`.
fn drag(wm: &mut WmState, w: WindowId, to: Point) -> Vec<WmEvent> {
    let start = wm.begin_floating_drag(w).expect("floats");
    let from = start.center();
    wm.pointer = Some(to);
    let moved = Rect::new(
        start.x + to.x - from.x,
        start.y + to.y - from.y,
        start.w,
        start.h,
    );
    let mut events = wm.update_floating_drag(w, moved);
    events.extend(wm.end_floating_drag(w));
    events
}

fn floating_rect(wm: &WmState, w: WindowId) -> Rect {
    wm.window_rect(w).expect("placed")
}

fn configured_sizes(events: &[WmEvent]) -> Vec<(f32, f32)> {
    events
        .iter()
        .filter_map(|e| match e {
            WmEvent::ConfigureRequested { rect, .. } => Some((rect.w, rect.h)),
            _ => None,
        })
        .collect()
}

#[test]
fn snapping_is_off_by_default() {
    let (mut wm, w) = desk();
    drag(&mut wm, w, Point::new(2.0, 300.0));
    assert_eq!(
        floating_rect(&wm, w).size(),
        poise_math::Size::new(400.0, 300.0)
    );
}

#[test]
fn an_edge_gives_half_and_a_corner_a_quarter() {
    let (mut wm, w) = desk();
    wm.run_commands("floating_snap on");
    let start = wm.begin_floating_drag(w).expect("floats");
    wm.pointer = Some(Point::new(998.0, 300.0));
    wm.update_floating_drag(w, Rect::new(800.0, 150.0, start.w, start.h));
    let preview = wm.snap.preview.expect("a preview");
    assert_eq!(preview.zone, SnapZone::Right);
    assert_eq!(preview.rect, Rect::new(500.0, 0.0, 500.0, 600.0));
    // The look draws the preview from the desktop.
    let mut cache = DesktopCache::default();
    let desktop = cache.desktop(&wm, &BTreeMap::new(), &BTreeMap::new());
    assert_eq!(desktop.previews.len(), 1);
    assert_eq!(desktop.previews[0].kind, PreviewKind::Snap);
    assert_eq!(desktop.previews[0].rect, preview.rect);
    let events = wm.end_floating_drag(w);
    assert_eq!(floating_rect(&wm, w), Rect::new(500.0, 0.0, 500.0, 600.0));
    assert_eq!(configured_sizes(&events), [(500.0, 600.0)]);
    assert!(wm.snap.preview.is_none());
    let desktop = cache.desktop(&wm, &BTreeMap::new(), &BTreeMap::new());
    assert!(desktop.previews.is_empty());

    drag(&mut wm, w, Point::new(1.0, 1.0));
    assert_eq!(floating_rect(&wm, w), Rect::new(0.0, 0.0, 500.0, 300.0));
    drag(&mut wm, w, Point::new(500.0, 0.0));
    assert_eq!(floating_rect(&wm, w), Rect::new(0.0, 0.0, 1000.0, 600.0));
}

#[test]
fn dragged_away_it_gets_its_size_back() {
    let (mut wm, w) = desk();
    wm.run_commands("floating_snap on");
    drag(&mut wm, w, Point::new(1.0, 300.0));
    assert_eq!(floating_rect(&wm, w).w, 500.0);
    // Held at its center, then dragged to the middle: 400x300 again, still under the pointer.
    let events = drag(&mut wm, w, Point::new(600.0, 300.0));
    let r = floating_rect(&wm, w);
    assert_eq!((r.w, r.h), (400.0, 300.0));
    assert!(r.contains(Point::new(600.0, 300.0)));
    assert!(configured_sizes(&events).contains(&(400.0, 300.0)));
}

#[test]
fn a_resize_drag_never_snaps() {
    let (mut wm, w) = desk();
    wm.run_commands("floating_snap on");
    let start = wm.begin_floating_drag(w).expect("floats");
    wm.pointer = Some(Point::new(999.0, 300.0));
    wm.update_floating_drag(w, Rect::new(start.x, start.y, 699.0, start.h));
    assert!(wm.snap.preview.is_none());
    wm.end_floating_drag(w);
    assert_eq!(floating_rect(&wm, w).w, 699.0);
}

#[test]
fn a_snapped_window_settles_into_place() {
    let (mut wm, w) = desk();
    wm.run_commands("floating_snap toggle");
    assert!(wm.snap.enabled);
    let mut cache = DesktopCache::default();
    let start = wm.begin_floating_drag(w).expect("floats");
    wm.pointer = Some(Point::new(2.0, 300.0));
    wm.update_floating_drag(w, Rect::new(-100.0, start.y, start.w, start.h));
    let desktop = cache.desktop(&wm, &BTreeMap::new(), &BTreeMap::new());
    assert_eq!(desktop.placement(w).expect("placed").motion, Motion::Follow);
    wm.end_floating_drag(w);
    let desktop = cache.desktop(&wm, &BTreeMap::new(), &BTreeMap::new());
    assert_eq!(desktop.placement(w).expect("placed").motion, Motion::Settle);
    // Let go without snapping, it stays where it is.
    wm.run_commands("floating_snap off");
    let start = wm.begin_floating_drag(w).expect("floats");
    wm.pointer = Some(Point::new(500.0, 300.0));
    wm.update_floating_drag(w, Rect::new(300.0, 200.0, start.w, start.h));
    cache.desktop(&wm, &BTreeMap::new(), &BTreeMap::new());
    wm.end_floating_drag(w);
    let desktop = cache.desktop(&wm, &BTreeMap::new(), &BTreeMap::new());
    assert_eq!(desktop.placement(w).expect("placed").motion, Motion::Jump);
}

#[test]
fn a_snapped_window_resized_since_keeps_its_size() {
    let (mut wm, w) = desk();
    wm.run_commands("floating_snap on");
    drag(&mut wm, w, Point::new(1.0, 300.0));
    wm.run_commands("resize set 300 200");
    drag(&mut wm, w, Point::new(600.0, 300.0));
    let r = floating_rect(&wm, w);
    assert_eq!((r.w, r.h), (300.0, 200.0));
}
