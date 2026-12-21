use std::collections::BTreeMap;

use poise_desktop::{FrameKind, FrameMetrics, Item, LookMetrics, Motion, StyleOverrides};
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

/// swaypplet's switcher fades out the workspace it came from while that one is still shown, then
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
