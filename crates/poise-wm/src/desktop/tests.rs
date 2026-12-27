use std::collections::BTreeMap;

use poise_desktop::{
    FrameKind, FrameMetrics, Item, LookMetrics, Motion, Shown, Side, StyleOverrides,
};
use poise_math::Rect;
use poise_types::{OutputId, WindowId};

use super::DesktopCache;
use crate::state::WmState;

fn wm() -> WmState {
    let mut wm = WmState::new();
    wm.add_output("O0", Rect::new(0.0, 0.0, 1000.0, 600.0), 1.0);
    wm
}

fn metrics(wm: &WmState) -> BTreeMap<OutputId, LookMetrics> {
    let mut metrics = LookMetrics::default();
    let frame = FrameMetrics {
        border: 2.0,
        ..FrameMetrics::default()
    };
    metrics.frames.insert(FrameKind::Normal, frame);
    wm.outputs.keys().map(|&o| (o, metrics.clone())).collect()
}

fn motion_of(cache: &mut DesktopCache, wm: &WmState, window: WindowId) -> Motion {
    let desktop = cache.desktop(wm, &metrics(wm), &BTreeMap::new());
    desktop.placement(window).expect("placed").motion
}

#[test]
fn an_idle_desktop_is_not_made_again() {
    let mut wm = wm();
    wm.open_window("a", "foot");
    let (b, _) = wm.open_window("b", "foot");
    let mut cache = DesktopCache::default();
    let metrics = metrics(&wm);
    let styles = BTreeMap::new();
    cache.desktop(&wm, &metrics, &styles);
    cache.desktop(&wm, &metrics, &styles);
    assert_eq!(cache.builds(), 1);

    // Focus between tiles leaves `layout_rev` alone, and still changes the desktop.
    let rev = wm.layout_rev;
    wm.run_commands("focus left");
    assert_eq!(wm.layout_rev, rev);
    let desktop = cache.desktop(&wm, &metrics, &styles);
    assert!(!desktop.placement(b).expect("b").in_focus);
    assert_eq!(cache.builds(), 2);

    // So does a title, and a style from the shell.
    wm.update_window_metadata(b, Some("new".into()), None);
    assert_eq!(
        cache
            .desktop(&wm, &metrics, &styles)
            .placement(b)
            .expect("b")
            .frame
            .label,
        "new"
    );
    let mut styles = BTreeMap::new();
    styles.insert(
        b,
        StyleOverrides {
            min_border: Some(3.0),
            ..StyleOverrides::default()
        },
    );
    let desktop = cache.desktop(&wm, &metrics, &styles);
    let p = desktop.placement(b).expect("b");
    assert_eq!(p.content, p.outer.inset(3.0));
    assert_eq!(cache.builds(), 4);
}

#[test]
fn a_change_settles_and_a_resize_key_settles_fast() {
    let mut wm = wm();
    let (a, _) = wm.open_window("a", "foot");
    let mut cache = DesktopCache::default();
    assert_eq!(motion_of(&mut cache, &wm, a), Motion::Jump);
    let (b, _) = wm.open_window("b", "foot");
    assert_eq!(motion_of(&mut cache, &wm, a), Motion::Settle);
    assert_eq!(motion_of(&mut cache, &wm, b), Motion::Jump);

    wm.run_commands("resize grow width 50 px");
    assert_eq!(motion_of(&mut cache, &wm, a), Motion::SettleFast);
    assert_eq!(motion_of(&mut cache, &wm, b), Motion::SettleFast);
    // A change that is not about a place keeps the motion of the last one.
    wm.run_commands("mark x");
    assert_eq!(motion_of(&mut cache, &wm, a), Motion::SettleFast);
    wm.run_commands("splitv");
    wm.open_window("c", "foot");
    assert_eq!(motion_of(&mut cache, &wm, b), Motion::Settle);
}

#[test]
fn a_held_window_follows_and_stays_where_it_is_let_go() {
    let mut wm = wm();
    wm.open_window("tiled", "foot");
    let (f, _) = wm.open_window("float", "foot");
    wm.run_commands("floating enable");
    let mut cache = DesktopCache::default();
    motion_of(&mut cache, &wm, f);
    let start = wm.begin_floating_drag(f).expect("floats");
    wm.update_floating_drag(f, Rect::new(start.x + 40.0, start.y, start.w, start.h));
    assert_eq!(motion_of(&mut cache, &wm, f), Motion::Follow);
    wm.update_floating_drag(f, Rect::new(start.x + 90.0, start.y, start.w, start.h));
    assert_eq!(motion_of(&mut cache, &wm, f), Motion::Follow);
    wm.end_floating_drag(f);
    assert_eq!(motion_of(&mut cache, &wm, f), Motion::Jump);
    wm.run_commands("move position center");
    assert_eq!(motion_of(&mut cache, &wm, f), Motion::Settle);
}

#[test]
fn workspaces_switch_without_motion_and_transform_with_it() {
    let mut wm = wm();
    wm.open_window("a", "foot");
    wm.run_commands("workspace 2");
    wm.open_window("b", "foot");
    let mut cache = DesktopCache::default();
    let view = |cache: &mut DesktopCache, wm: &WmState, name: &str| {
        let id = wm.find_workspace_by_name(name).expect("workspace");
        let desktop = cache.desktop(wm, &metrics(wm), &BTreeMap::new());
        desktop.space(id.into()).expect("space").view
    };
    assert!(!view(&mut cache, &wm, "1").is_visible());
    wm.run_commands("workspace 1");
    let one = view(&mut cache, &wm, "1");
    assert!(one.is_visible());
    assert_eq!(one.motion, Motion::Jump);

    wm.run_commands("workspace_transform current 0.5 1 100 0");
    let one = view(&mut cache, &wm, "1");
    assert_eq!(
        (one.scale, one.offset.x, one.motion),
        (0.5, 100.0, Motion::Settle)
    );
    wm.run_commands("workspace_transform 2 0.5 1 -500 0");
    let desktop = cache.desktop(&wm, &metrics(&wm), &BTreeMap::new());
    let two = desktop
        .space(wm.find_workspace_by_name("2").expect("2").into())
        .expect("space");
    assert!(two.view.is_visible());
    let enter = two.enter_from.expect("comes in from somewhere");
    assert_eq!((enter.offset.x, enter.opacity), (-500.0, 0.0));
    let b_visible = desktop
        .items
        .iter()
        .filter(|item| matches!(item, Item::Window(_)))
        .filter(|item| desktop.is_visible(item))
        .count();
    assert_eq!(b_visible, 2, "both workspaces are on screen");
}

#[test]
fn the_plan_has_every_window_and_the_focus() {
    let mut wm = wm();
    wm.open_window("a", "foot");
    let (b, _) = wm.open_window("b", "foot");
    wm.run_commands("move scratchpad");
    let mut cache = DesktopCache::default();
    let plan = cache.desktop(&wm, &metrics(&wm), &BTreeMap::new()).plan();
    assert_eq!(plan.windows.len(), 2);
    assert!(!plan.windows[&b].live);
    assert_eq!(plan.focus, poise_shell::Focus::Window(WindowId(1)));
}

/// posture's switcher fades out the workspace it came from while that one is still shown, then
/// switches. A plain switch back later shows every window of it at full opacity, and the grow of
/// the picked workspace after the switch still has its transform to settle from.
#[test]
fn a_switch_shows_a_workspace_that_a_transform_faded_out() {
    let mut wm = wm();
    let (a, _) = wm.open_window("a", "foot");
    let (b, _) = wm.open_window("b", "foot");
    wm.run_commands("workspace 2");
    let (c, _) = wm.open_window("c", "spotify");
    wm.run_commands("workspace 1");
    let mut cache = DesktopCache::default();
    let all_live = |cache: &mut DesktopCache, wm: &WmState, windows: &[WindowId]| {
        let desktop = cache.desktop(wm, &metrics(wm), &BTreeMap::new()).clone();
        windows.iter().all(|&w| {
            let p = desktop.placement(w).expect("placed");
            let space = desktop.space(p.space.expect("on a space")).expect("space");
            p.plan.live && space.view.opacity == 1.0
        })
    };
    assert!(all_live(&mut cache, &wm, &[a, b]));

    for cmd in [
        r#"workspace_transform "2" 0.8 0 1061 0"#,
        r#"workspace_transform "1" 0.8 0.85 -1061 0; workspace_transform "2" 0.8 1 0 0"#,
        r#"workspace_transform "1" 0.8 0 -1061 0"#,
        "workspace 2",
    ] {
        let (_, res) = wm.run_commands(cmd);
        assert!(res.iter().all(Result::is_ok), "{cmd}");
    }
    // The picked one is still at 0.8 until the switcher grows it.
    let ws2 = wm.containers[&wm.window_to_node[&c]].workspace;
    assert!(wm.workspace_transforms[&ws2].active);
    wm.run_commands(r#"workspace_transform "2" 1 1 0 0"#);
    assert!(all_live(&mut cache, &wm, &[c]));
    assert!(!all_live(&mut cache, &wm, &[a]));

    wm.run_commands("workspace 1");
    assert!(all_live(&mut cache, &wm, &[a, b]), "workspace 1 is drawn");
    assert!(!all_live(&mut cache, &wm, &[c]));
}

/// A workspace faded out while it stays shown, as when the focus went to another output after
/// the fade, is shown again by `workspace N` for it.
#[test]
fn switching_to_a_shown_workspace_that_a_transform_faded_out_shows_it() {
    let mut wm = wm();
    let (a, _) = wm.open_window("a", "foot");
    let mut cache = DesktopCache::default();
    let opacity = |cache: &mut DesktopCache, wm: &WmState| {
        let desktop = cache.desktop(wm, &metrics(wm), &BTreeMap::new());
        let p = desktop.placement(a).expect("placed");
        desktop
            .space(p.space.expect("on a space"))
            .expect("space")
            .view
            .opacity
    };
    wm.run_commands("workspace_transform current 0.8 0 -500 0");
    assert_eq!(opacity(&mut cache, &wm), 0.0);
    wm.run_commands("workspace 1");
    assert_eq!(opacity(&mut cache, &wm), 1.0);
}

mod scrolling {
    use super::*;
    use poise_desktop::Desktop;
    use poise_math::Point;

    fn space_of<'a>(desktop: &'a Desktop, wm: &WmState) -> &'a poise_desktop::Space {
        let ws = wm.active_workspace_id().expect("a workspace");
        desktop.space(ws.into()).expect("its space")
    }

    #[test]
    fn the_viewport_scrolls_the_space_and_is_clipped_to_its_output() {
        let mut wm = wm();
        wm.add_output("O1", Rect::new(1000.0, 0.0, 1000.0, 600.0), 1.0);
        let windows: Vec<WindowId> = (0..3)
            .map(|i| wm.open_window(format!("w{i}"), "foot").0)
            .collect();
        wm.run_commands("poise_engine scrolling");
        let mut cache = DesktopCache::default();
        let desktop = cache.desktop(&wm, &metrics(&wm), &BTreeMap::new());
        let space = space_of(desktop, &wm);
        // The last column is focused: the strip is scrolled by 500.
        assert_eq!(space.view.offset, Point::new(-500.0, 0.0));
        assert_eq!(space.clip, Rect::new(0.0, 0.0, 1000.0, 600.0));
        // A column off to the side keeps its real rect and stays live.
        let first = desktop.placement(windows[0]).expect("placed");
        assert_eq!(first.outer.x, 0.0);
        assert!(first.plan.live);
        let last = desktop.placement(windows[2]).expect("placed");
        assert_eq!(last.outer.x, 1000.0);
    }

    #[test]
    fn a_held_viewport_follows_and_settles_when_let_go() {
        let mut wm = wm();
        for i in 0..4 {
            wm.open_window(format!("w{i}"), "foot");
        }
        wm.run_commands("poise_engine scrolling; [title=w0] focus");
        let mut cache = DesktopCache::default();
        let m = metrics(&wm);
        let styles = BTreeMap::new();
        cache.desktop(&wm, &m, &styles);
        wm.run_commands("poise_layout scroll 300");
        let space = space_of(cache.desktop(&wm, &m, &styles), &wm);
        assert_eq!(space.view.motion, Motion::Follow);
        assert_eq!(space.view.offset.x, -300.0);
        wm.run_commands("poise_layout scroll end");
        let space = space_of(cache.desktop(&wm, &m, &styles), &wm);
        assert_eq!(space.view.motion, Motion::Settle);
        assert_eq!(space.view.offset.x, -500.0);
        // Focus that scrolls the strip settles too.
        wm.run_commands("focus right; focus right");
        let space = space_of(cache.desktop(&wm, &m, &styles), &wm);
        assert_eq!(space.view.motion, Motion::Settle);
    }

    #[test]
    fn switching_to_a_scrolled_workspace_has_no_motion() {
        let mut wm = wm();
        for i in 0..3 {
            wm.open_window(format!("w{i}"), "foot");
        }
        wm.run_commands("poise_engine scrolling");
        let mut cache = DesktopCache::default();
        let m = metrics(&wm);
        let styles = BTreeMap::new();
        cache.desktop(&wm, &m, &styles);
        wm.run_commands("workspace 2");
        wm.open_window("other", "foot");
        cache.desktop(&wm, &m, &styles);
        wm.run_commands("workspace 1");
        let desktop = cache.desktop(&wm, &m, &styles);
        let space = space_of(desktop, &wm);
        assert_eq!(space.view.offset.x, -500.0);
        assert_eq!(space.view.motion, Motion::Jump);
    }

    #[test]
    fn floating_and_fullscreen_windows_do_not_scroll() {
        let mut wm = wm();
        let windows: Vec<WindowId> = (0..4)
            .map(|i| wm.open_window(format!("w{i}"), "foot").0)
            .collect();
        wm.run_commands("poise_engine scrolling; [title=w0] floating enable; [title=w1] focus");
        let mut cache = DesktopCache::default();
        let m = metrics(&wm);
        let styles = BTreeMap::new();
        cache.desktop(&wm, &m, &styles);
        wm.run_commands("[title=w2] focus; poise_layout scroll 200");
        let desktop = cache.desktop(&wm, &m, &styles);
        let ws = wm.active_workspace_id().expect("a workspace");
        let strip = desktop.space(ws.into()).expect("the strip");
        assert!(strip.view.offset.x < 0.0);
        let still = desktop
            .space(super::super::still_space(ws))
            .expect("a still space above the strip");
        assert_eq!(still.view.offset, Point::ZERO);
        assert_eq!(still.output, strip.output);
        let floating = desktop.placement(windows[0]).expect("placed");
        assert_eq!(floating.space, Some(still.id));
        assert_eq!(floating.view, None);
        assert!(floating.plan.live);
        assert_eq!(
            desktop.placement(windows[1]).expect("placed").space,
            Some(strip.id)
        );
        // The strip's items come first: spaces are stacked by their first item.
        let first = |space| {
            desktop
                .items
                .iter()
                .position(|i| matches!(i, Item::Window(p) if p.space == Some(space)))
        };
        assert!(first(strip.id) < first(still.id));
        wm.run_commands("poise_layout scroll end; [title=w2] fullscreen enable");
        let desktop = cache.desktop(&wm, &m, &styles);
        let full = desktop.placement(windows[2]).expect("placed");
        assert_eq!(full.space, Some(super::super::still_space(ws)));
    }
}

mod window_scale {
    use super::*;

    #[test]
    fn a_scaled_window_is_shown_smaller_without_a_configure() {
        let mut wm = wm();
        let (a, _) = wm.open_window("a", "foot");
        let (b, _) = wm.open_window("b", "foot");
        let mut cache = DesktopCache::default();
        let m = metrics(&wm);
        let styles = BTreeMap::new();
        let before = cache
            .desktop(&wm, &m, &styles)
            .placement(b)
            .expect("b")
            .clone();
        let (events, results) = wm.run_commands("poise_window_scale 0.5");
        assert!(results.iter().all(Result::is_ok), "{results:?}");
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, crate::state::WmEvent::ConfigureRequested { .. }))
        );
        let desktop = cache.desktop(&wm, &m, &styles);
        let p = desktop.placement(b).expect("b");
        let view = p.view.expect("scaled");
        assert_eq!(view.scale, 0.5);
        assert_eq!(view.motion, Motion::Settle);
        // Layout, plan and IPC keep the layout rect; the window stays live. Only the scale it is
        // shown at is new.
        assert_eq!(p.outer, before.outer);
        assert_eq!(p.plan.shown_scale, 0.5);
        let mut plan = p.plan;
        plan.shown_scale = before.plan.shown_scale;
        assert_eq!(plan, before.plan);
        assert_eq!(wm.window_rect(b), Some(p.outer));
        assert_eq!(desktop.placement(a).expect("a").view, None);

        wm.run_commands("poise_window_scale +0.25");
        let view = cache
            .desktop(&wm, &m, &styles)
            .placement(b)
            .expect("b")
            .view;
        assert_eq!(view.map(|v| v.scale), Some(0.75));
        wm.run_commands("poise_window_scale reset");
        let view = cache
            .desktop(&wm, &m, &styles)
            .placement(b)
            .expect("b")
            .view;
        assert_eq!(
            view.map(|v| (v.scale, v.motion)),
            Some((1.0, Motion::Settle))
        );
        wm.run_commands("[title=a] poise_window_scale 9");
        let view = cache
            .desktop(&wm, &m, &styles)
            .placement(a)
            .expect("a")
            .view;
        assert_eq!(view.map(|v| v.scale), Some(crate::tree::VIEW_SCALE_RANGE.1));
    }

    #[test]
    fn the_scale_is_undone_with_the_rest() {
        let mut wm = wm();
        let (a, _) = wm.open_window("a", "foot");
        let cmds = crate::command::parse_sway_commands("poise_window_scale 0.5").expect("parses");
        wm.apply_transaction("small", cmds);
        let scale = |wm: &WmState| {
            wm.containers[&wm.window_to_node[&a]]
                .as_leaf()
                .expect("a window")
                .view_scale
        };
        assert_eq!(scale(&wm), 0.5);
        wm.undo().expect("a checkpoint");
        assert_eq!(scale(&wm), 1.0);
    }
}

#[test]
fn urgency_and_the_last_focused_window_reach_the_desktop_as_in_sway() {
    let mut wm = wm();
    let (a, _) = wm.open_window("a", "foot");
    let (b, _) = wm.open_window("b", "foot");
    // H[a, V[b, c]] with the focus on a: in V, b was used last.
    wm.run_commands("splitv");
    let (c, _) = wm.open_window("c", "foot");
    wm.run_commands("focus up; focus left");
    let mut cache = DesktopCache::default();
    let styles = BTreeMap::new();
    let desktop = cache.desktop(&wm, &metrics(&wm), &styles);
    let state = |w| {
        let p = desktop.placement(w).expect("placed");
        (p.in_focus, p.focused_inactive, p.urgent)
    };
    assert_eq!(state(a), (true, false, false));
    assert_eq!(state(b), (false, true, false));
    assert_eq!(state(c), (false, false, false));

    // The focused window never becomes urgent; another one does until it is focused.
    assert!(wm.set_urgent(a, true).is_empty());
    let _ = wm.set_urgent(c, true);
    let desktop = cache.desktop(&wm, &metrics(&wm), &styles);
    assert!(!desktop.placement(a).expect("a").urgent);
    assert!(desktop.placement(c).expect("c").urgent);
    wm.run_commands("focus right; focus down");
    assert_eq!(wm.focused_window(), Some(c));
    let desktop = cache.desktop(&wm, &metrics(&wm), &styles);
    assert!(!desktop.placement(c).expect("c").urgent);
}

#[test]
fn a_tab_with_an_urgent_window_inside_is_urgent() {
    let mut wm = wm();
    let (a, _) = wm.open_window("a", "foot");
    wm.run_commands("layout tabbed");
    let (b, _) = wm.open_window("b", "foot");
    let (_, results) = wm.run_commands("[title=\"^a$\"] urgent enable");
    assert!(results.iter().all(Result::is_ok), "{results:?}");
    let mut cache = DesktopCache::default();
    let desktop = cache.desktop(&wm, &metrics(&wm), &BTreeMap::new());
    let urgent: Vec<_> = desktop
        .groups()
        .flat_map(|g| g.slots.iter().map(|s| (s.window, s.urgent)))
        .collect();
    assert_eq!(urgent, vec![(Some(a), true), (Some(b), false)]);
}

#[test]
fn what_the_user_moved_is_lifted_above_the_other_tiles() {
    let mut wm = wm();
    let (a, _) = wm.open_window("a", "foot");
    let (b, _) = wm.open_window("b", "foot");
    let mut cache = DesktopCache::default();
    let order = |cache: &mut DesktopCache, wm: &WmState| -> Vec<(WindowId, bool)> {
        cache
            .desktop(wm, &metrics(wm), &BTreeMap::new())
            .items
            .iter()
            .filter_map(|i| match i {
                Item::Window(p) => Some((p.window, p.lifted)),
                Item::Group(_) => None,
            })
            .collect()
    };
    assert_eq!(order(&mut cache, &wm), [(a, false), (b, false)]);

    wm.run_commands("[title=\"a\"] focus");
    wm.run_commands("move right");
    assert_eq!(order(&mut cache, &wm), [(b, false), (a, true)]);

    // A whole container goes on top, its windows in their own order.
    wm.run_commands("[title=\"b\"] focus");
    wm.run_commands("splitv");
    let (c, _) = wm.open_window("c", "foot");
    wm.run_commands("[title=\"b\"] focus");
    wm.run_commands("focus parent");
    wm.run_commands("move right");
    assert_eq!(order(&mut cache, &wm), [(a, false), (b, true), (c, true)]);
}

/// The usual step of a drag writes one place. In a debug build the cache also checks itself
/// against a full build at each of these steps.
#[test]
fn a_drag_step_moves_one_window_and_nothing_else() {
    let mut wm = wm();
    wm.open_window("tiled", "foot");
    wm.open_window("other", "foot");
    wm.run_commands("floating enable");
    let (f, _) = wm.open_window("float", "foot");
    wm.run_commands("floating enable");
    let metrics = metrics(&wm);
    let styles = BTreeMap::new();
    let mut cache = DesktopCache::default();
    cache.desktop(&wm, &metrics, &styles);
    let start = wm.begin_floating_drag(f).expect("floats");
    let at = |x: f32| Rect::new(start.x + x, start.y + 7.0, start.w, start.h);
    // The hold is new, so this one is a full build.
    wm.update_floating_drag(f, at(1.0));
    cache.desktop(&wm, &metrics, &styles);
    assert_eq!(cache.moved(), None);

    let drawn = cache.builds();
    for x in [2.0, 3.5, 250.25] {
        wm.update_floating_drag(f, at(x));
        let p = cache
            .desktop(&wm, &metrics, &styles)
            .placement(f)
            .expect("f");
        assert_eq!(p.outer, at(x));
        assert_eq!(p.content, at(x).inset(2.0));
        let moved = cache.moved().expect("one window moved");
        assert_eq!((moved.window, moved.since), (f, drawn));
    }
    assert_eq!(cache.builds(), drawn + 3);
    // Asked again with nothing new, it says the same.
    cache.desktop(&wm, &metrics, &styles);
    assert_eq!(cache.builds(), drawn + 3);

    // A title that changes in the same step is not lost.
    wm.update_floating_drag(f, at(5.0));
    wm.update_window_metadata(f, Some("new".into()), None);
    let desktop = cache.desktop(&wm, &metrics, &styles);
    assert_eq!(desktop.placement(f).expect("f").frame.label, "new");
    assert_eq!(desktop.placement(f).expect("f").outer, at(5.0));
    assert_eq!(cache.moved(), None);

    // Nor is a new size.
    wm.update_floating_drag(f, Rect::new(start.x, start.y, start.w + 9.0, start.h));
    cache.desktop(&wm, &metrics, &styles);
    assert_eq!(cache.moved(), None);

    // Letting go is more than a move.
    wm.update_floating_drag(f, at(6.0));
    cache.desktop(&wm, &metrics, &styles);
    wm.end_floating_drag(f);
    cache.desktop(&wm, &metrics, &styles);
    assert_eq!(cache.moved(), None);
}

/// A floating group of several windows still goes through the full build, titles and all.
#[test]
fn a_held_group_is_built_in_full() {
    let mut wm = wm();
    let (a, _) = wm.open_window("a", "foot");
    wm.open_window("b", "foot");
    wm.run_commands("layout tabbed; focus parent; floating enable");
    let metrics = metrics(&wm);
    let styles = BTreeMap::new();
    let mut cache = DesktopCache::default();
    let start = wm.begin_floating_drag(a).expect("floats");
    for x in [1.0, 2.0, 3.0] {
        wm.update_floating_drag(a, Rect::new(start.x + x, start.y, start.w, start.h));
        cache.desktop(&wm, &metrics, &styles);
        assert_eq!(cache.moved(), None);
    }
}

#[test]
fn a_window_below_a_fullscreen_one_is_covered_and_one_behind_a_tab_is_hidden() {
    let mut wm = wm();
    let (a, _) = wm.open_window("a", "foot");
    let (b, _) = wm.open_window("b", "foot");
    let (c, _) = wm.open_window("c", "foot");
    wm.run_commands("[title=c] focus; splith; layout tabbed");
    let (d, _) = wm.open_window("d", "foot");
    let mut cache = DesktopCache::default();
    let m = metrics(&wm);
    let mut shown = |wm: &WmState| {
        let desktop = cache.desktop(wm, &m, &BTreeMap::new());
        [a, b, c, d].map(|w| {
            let p = desktop.placement(w).expect("placed");
            (p.shown, p.in_fullscreen)
        })
    };
    let normal = (Shown::Normal, false);
    let hidden = (Shown::Hidden, false);
    let covered = (Shown::Covered, false);
    assert_eq!(shown(&wm), [normal, normal, hidden, normal]);
    wm.run_commands("[title=a] fullscreen enable");
    assert_eq!(
        shown(&wm),
        [(Shown::Normal, true), covered, hidden, covered]
    );
    wm.run_commands("[title=a] fullscreen disable");
    assert_eq!(shown(&wm), [normal, normal, hidden, normal]);
}

#[test]
fn only_the_user_says_again_where_the_next_window_opens() {
    let mut wm = wm();
    let mut cache = DesktopCache::default();
    let mut opens = |wm: &WmState, window: WindowId| {
        let desktop = cache.desktop(wm, &metrics(wm), &BTreeMap::new());
        desktop.placement(window).expect("placed").opens_at
    };
    let (a, _) = wm.open_window("a", "a");
    let first = opens(&wm, a).expect("a lone window has a side");
    assert_eq!(first.side, Side::Right);
    for (line, side) in [
        ("layout toggle split", Side::Bottom),
        ("splitv", Side::Bottom),
        ("splith", Side::Right),
    ] {
        let before = opens(&wm, a).expect("alone").serial;
        wm.run_commands(line);
        let now = opens(&wm, a).expect("alone");
        assert!(now.side == side && now.serial != before, "{line}: {now:?}");
    }
    // A window that opens or closes, and a layout of two windows, are no choice of a side.
    let chosen = opens(&wm, a).expect("alone").serial;
    let (b, _) = wm.open_window("b", "b");
    assert_eq!((opens(&wm, a), opens(&wm, b)), (None, None));
    wm.run_commands("layout toggle split");
    wm.close_window(b);
    assert_eq!(opens(&wm, a).expect("alone again").serial, chosen);
    wm.run_commands("layout tabbed");
    assert_eq!(opens(&wm, a), None);
    // In dwindle there is always a place; it shows when the user picks another one.
    wm.run_commands("poise_engine dwindle");
    assert_eq!(opens(&wm, a), None);
    wm.run_commands("poise_layout preselect up");
    let picked = opens(&wm, a).expect("the user picked it");
    assert_eq!(picked.side, poise_desktop::Side::Top);
    wm.run_commands("poise_layout preselect up");
    assert!(opens(&wm, a).expect("again").serial > picked.serial);
    wm.run_commands("poise_layout preselect off");
    assert_eq!(opens(&wm, a), None);
}

/// A stack that is zoomed out fills its place on screen, border included, while its clients are
/// told a larger size.
#[test]
fn a_zoomed_out_tile_fills_its_place() {
    let mut wm = wm();
    let (a, _) = wm.open_window("a", "foot");
    let (b, _) = wm.open_window("b", "foot");
    wm.run_commands("poise_engine master-stack");
    let mut cache = DesktopCache::default();
    let (m, styles) = (metrics(&wm), BTreeMap::new());
    let before = cache.desktop(&wm, &m, &styles).clone();
    wm.run_commands("poise_layout stack_zoom 50");
    let now = cache.desktop(&wm, &m, &styles).clone();
    let of = |d: &poise_desktop::Desktop, w| d.placement(w).expect("placed").clone();
    assert_eq!(of(&now, a).view, None);
    let (old, new) = (of(&before, b), of(&now, b));
    assert_eq!(new.place(), old.outer);
    // Its picture glides to its size, and its frame stands still meanwhile.
    assert_eq!(new.motion, Motion::Settle);
    assert_eq!(new.view.map(|v| v.motion), Some(Motion::Settle));
    assert_eq!(wm.window_rect(b), Some(old.outer));
    assert_eq!(new.view.map(|v| v.scale), Some(0.5));
    assert_eq!(new.plan.shown_scale, 0.5);
    assert_eq!(new.frame.style.border_width, Some(4.0));
    let shown = Rect::new(
        new.outer.center().x + (new.content.x - new.outer.center().x) * 0.5,
        new.outer.center().y + (new.content.y - new.outer.center().y) * 0.5,
        new.content.w * 0.5,
        new.content.h * 0.5,
    );
    assert!(shown.approx_eq(old.content, 0.01), "{shown:?} {old:?}");
    // A scale of its own comes on top.
    wm.run_commands("[title=b] poise_window_scale 0.5");
    let own = of(cache.desktop(&wm, &m, &styles), b);
    assert_eq!(own.view.map(|v| v.scale), Some(0.25));
    assert_eq!(own.outer, new.outer);
    wm.run_commands("[title=b] poise_window_scale reset");
    cache.desktop(&wm, &m, &styles);
    // Carried by the pointer it keeps its size, and each step is what a full build gives (the
    // cache checks that itself).
    assert!(wm.begin_tiled_drag(b, old.outer.center()));
    let held = of(cache.desktop(&wm, &m, &styles), b);
    assert_eq!(held.plan.size, new.plan.size);
    let mut at = old.outer.center();
    for _ in 0..3 {
        at.x -= 40.0;
        wm.carry_tile(at);
        let step = of(cache.desktop(&wm, &m, &styles), b);
        assert_eq!(step.view.map(|v| v.scale), held.view.map(|v| v.scale));
    }
    wm.cancel_tiled_drag();
    wm.run_commands("poise_layout stack_zoom off");
    let back = of(cache.desktop(&wm, &m, &styles), b);
    assert_eq!((back.outer, back.plan.size), (old.outer, old.plan.size));
}
