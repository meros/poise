//! What the look draws of a desktop, frame by frame.

use std::collections::BTreeSet;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;

use poise_desktop::{Panels, PreviewKind};
use poise_math::{Mat4, Point, Srgba};
use poise_presence::Presence;
use poise_scene::{BufferHandle, TextFont};
use poise_types::OutputTransform;
use poise_types::{FontDescription, TextMeasure, TitleBars, WindowBlur};
use poise_wm::desktop::DesktopCache;
use poise_wm::{AgentAnnotation, SplitOrientation, WmCommand, WmState};

use super::*;
use crate::EdgeStyle;

/// What the backend keeps beside the look (a copy of `poise_testkit::LookRig`, which unit tests
/// cannot use: it links its own copy of this crate).
struct LookRig {
    look: SceneReconciler,
    cache: DesktopCache,
    presence: Presence,
    /// The windows the engine's transactions hold.
    held: BTreeSet<WindowId>,
    moved: poise_testkit::Moved,
}

impl LookRig {
    fn new(config: ReconcilerConfig) -> Self {
        Self {
            look: SceneReconciler::new(config),
            cache: DesktopCache::default(),
            presence: Presence::default(),
            held: BTreeSet::new(),
            moved: poise_testkit::Moved::default(),
        }
    }

    fn reconcile(&mut self, wm: &WmState, scene: &mut SceneGraph, now_ms: u64) {
        let styles = self.presence.styles(wm);
        let metrics = self.look.output_metrics(wm.outputs.keys().copied());
        let desktop = &self.moved.shown(self.cache.desktop(wm, metrics, &styles));
        let world = poise_testkit::world_of(wm);
        let around = Surroundings {
            held: &self.held,
            layer_effects: &wm.layer_effects,
            put_away: &wm.put_away_marks,
        };
        self.look.reconcile(desktop, &world, &around, scene, now_ms);
    }

    /// One frame as the backend draws it (`sync_scene`): the look only when something it
    /// reads changed or moves, then the springs, then one damage diff, which it returns.
    fn draw(
        &mut self,
        wm: &WmState,
        scene: &mut SceneGraph,
        now_ms: u64,
        dt_secs: f32,
    ) -> Vec<Rect> {
        let styles = self.presence.styles(wm);
        let metrics = self.look.output_metrics(wm.outputs.keys().copied());
        let (desktop, builds) = self.cache.desktop_with_builds(wm, metrics, &styles);
        let world = poise_testkit::world_of(wm);
        let around = Surroundings {
            held: &self.held,
            layer_effects: &wm.layer_effects,
            put_away: &wm.put_away_marks,
        };
        self.look
            .reconcile_if_changed(builds, desktop, &world, &around, scene, now_ms);
        scene.tick(dt_secs);
        scene.commit_damage_diff()
    }

    /// Draw the held window's new place alone, as the shell does before
    /// `reconcile_if_changed`. `from` is the build drawn last.
    fn move_held(&mut self, wm: &WmState, scene: &mut SceneGraph, from: u64, now_ms: u64) -> bool {
        let styles = self.presence.styles(wm);
        let metrics = self.look.output_metrics(wm.outputs.keys().copied());
        self.cache.desktop(wm, metrics, &styles);
        let now = self.cache.builds();
        let new_step = |m: &poise_wm::desktop::Moved| (m.since..now).contains(&from);
        let Some(moved) = self.cache.moved().filter(new_step) else {
            return false;
        };
        let (desktop, builds) = self.cache.desktop_with_builds(wm, metrics, &styles);
        let around = Surroundings {
            held: &self.held,
            layer_effects: &wm.layer_effects,
            put_away: &wm.put_away_marks,
        };
        self.look.move_held_window(
            moved.window,
            (from, builds),
            desktop,
            &around,
            scene,
            now_ms,
        )
    }

    /// One frame as main drew it before step 7b: the whole look, a diff, the springs, a diff.
    fn draw_full(&mut self, wm: &WmState, scene: &mut SceneGraph, now_ms: u64, dt_secs: f32) {
        self.reconcile(wm, scene, now_ms);
        scene.tick(dt_secs);
        let _ = scene.commit_damage_diff();
    }

    /// Where the client of `window` draws, as the backend configures it.
    fn content_of(&mut self, wm: &WmState, window: WindowId) -> Rect {
        let styles = self.presence.styles(wm);
        let metrics = self.look.output_metrics(wm.outputs.keys().copied());
        let desktop = self.cache.desktop(wm, metrics, &styles);
        let p = desktop.placement(window).expect("placed");
        self.look
            .metrics_of(p.plan.output)
            .content_rect(p.frame.kind, &p.frame.style, p.outer, 1.0)
    }
}

impl Deref for LookRig {
    type Target = SceneReconciler;
    fn deref(&self) -> &SceneReconciler {
        &self.look
    }
}

impl DerefMut for LookRig {
    fn deref_mut(&mut self) -> &mut SceneReconciler {
        &mut self.look
    }
}

fn slot_key(tab: &poise_wm::TabSlotLayout) -> (GroupId, ItemKey) {
    let child = if tab.is_leaf {
        tab.target_window.map_or(0, WindowId::raw)
    } else {
        tab.child_id.raw()
    };
    SceneReconciler::slot_of(tab.container_id.raw(), child, tab.is_leaf)
}
#[test]
fn reconciler_drives_springs_smoothly_across_split() {
    let mut wm = WmState::new();
    wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
    let (w1, _) = wm.open_window("one", "app");

    let mut scene = SceneGraph::new();
    let mut reconciler = LookRig::new(ReconcilerConfig {
        border_width: 0.0,
        ..ReconcilerConfig::default()
    });
    reconciler.reconcile(&wm, &mut scene, 0);

    let n1 = reconciler.node_for_window(w1).unwrap();
    assert!(
        scene
            .get(n1)
            .unwrap()
            .local_rect
            .approx_eq(Rect::new(0.0, 0.0, 1280.0, 720.0), 0.5)
    );

    // Opening a second window splits w1 to 640px width; spring animates smoothly.
    let (_w2, _) = wm.open_window("two", "app");
    reconciler.reconcile(&wm, &mut scene, 16);
    assert!(scene.tick(1.0 / 60.0));
    let mid_w = scene.get(n1).unwrap().local_rect.w;
    assert!(
        mid_w < 1280.0 && mid_w > 640.0,
        "expected animated width, got {mid_w}"
    );

    // Mid-flight interruption: split vertically and open a 3rd window; velocity persists and
    // settles cleanly.
    wm.apply(WmCommand::Split(SplitOrientation::Vertical));
    let (_w3, _) = wm.open_window("three", "app");
    reconciler.reconcile(&wm, &mut scene, 32);
    for _ in 0..240 {
        scene.tick(1.0 / 60.0);
    }
    assert!(
        scene
            .get(n1)
            .unwrap()
            .local_rect
            .approx_eq(Rect::new(0.0, 0.0, 640.0, 720.0), 0.5)
    );
}

/// An agent has a tag of glass on its window, and a ring where it waits for the user. Both
/// hold still.
#[test]
fn an_agent_has_a_tag_and_a_ring_when_it_asks() {
    let mut wm = WmState::new();
    wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
    let (w1, _) = wm.open_window("worker", "foot");
    let (w2, _) = wm.open_window("approval", "helix");
    let (_w3, _) = wm.open_window("mine", "foot");

    let mut scene = SceneGraph::new();
    let mut reconciler = LookRig::new(ReconcilerConfig {
        border_width: 3.0,
        corner_radius: 10.0,
        animate_layout: false,
        ..ReconcilerConfig::default()
    });
    let ring = |reconciler: &LookRig, scene: &SceneGraph, w: WindowId| {
        let node = scene
            .get(reconciler.border_node_for_window(w).unwrap())
            .unwrap();
        match node.kind {
            SceneNodeKind::HaloOutline { color, .. } if node.visible => Some(color),
            _ => None,
        }
    };

    reconciler.reconcile(&wm, &mut scene, 0);
    assert!(reconciler.tag_node_for_window(w1).is_none());
    assert!(!reconciler.has_running_effects());

    for (window, badge, status) in [(w1, "AI", "working"), (w2, "REVIEW", "needs_approval")] {
        wm.annotate_window(
            window,
            AgentAnnotation {
                badge: Some(badge.into()),
                status: Some(status.into()),
                owner: Some("claude".into()),
                ..AgentAnnotation::default()
            },
        );
    }
    reconciler.reconcile(&wm, &mut scene, 0);
    assert!(reconciler.tag_node_for_window(w1).is_some());
    assert!(reconciler.tag_node_for_window(w2).is_some());
    assert_eq!(ring(&reconciler, &scene, w1), None);
    assert!(ring(&reconciler, &scene, w2).is_some());
    let paint = scene.collect_paint_order();
    let glass = paint.iter().filter(|n| n.glass.is_some()).count();
    assert_eq!(glass, 2, "a tag on each");

    scene.damage.clear();
    reconciler.reconcile(&wm, &mut scene, 600);
    assert!(!scene.damage.is_dirty(), "a tag does not breathe");
    assert!(!reconciler.has_running_effects());

    wm.annotate_window(w1, AgentAnnotation::default());
    reconciler.reconcile(&wm, &mut scene, 650);
    assert!(reconciler.tag_node_for_window(w1).is_none());
}

#[test]
fn titles_keep_their_nodes_and_follow_the_pointer() {
    let mut wm = WmState::new();
    wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
    let (_w1, _) = wm.open_window("nvim — main.rs", "nvim");
    let (_w2, _) = wm.open_window("Alacritty", "alacritty");
    wm.apply(WmCommand::SetLayout(poise_wm::LayoutMode::Tabbed));

    let mut scene = SceneGraph::new();
    let mut reconciler = LookRig::new(ReconcilerConfig {
        animate_layout: false,
        ..ReconcilerConfig::default()
    });
    reconciler.reconcile(&wm, &mut scene, 0);
    let nodes = |r: &LookRig| r.edge.nodes().collect::<Vec<_>>();
    let first = nodes(&reconciler);
    let slots = |scene: &mut SceneGraph| -> Vec<f32> {
        let paint = scene.collect_paint_order();
        let fills = paint.iter().filter_map(|n| match n.kind {
            SceneNodeKind::TabSlot { color, .. } => Some(color.a),
            _ => None,
        });
        fills.collect()
    };
    assert_eq!(slots(&mut scene).len(), 2);
    let labels = scene.collect_paint_order();
    let labels = labels
        .iter()
        .filter(|n| matches!(n.kind, SceneNodeKind::TextLabel { .. }));
    assert_eq!(labels.count(), 2);

    // Idle: neither new nodes nor damage.
    scene.damage.clear();
    reconciler.reconcile(&wm, &mut scene, 16);
    assert_eq!(nodes(&reconciler), first);
    assert!(!scene.damage.is_dirty());

    // The pill below the pointer fills a little, in the node it has.
    let empty = slots(&mut scene)[0];
    let bars = wm.visible_tab_bars();
    assert!(reconciler.set_hovered_tab(Some(slot_key(&bars[0].tabs[0]))));
    reconciler.reconcile(&wm, &mut scene, 32);
    assert_eq!(nodes(&reconciler), first);
    assert!(slots(&mut scene)[0] > empty);
    assert!(scene.damage.is_dirty());
}

/// Every text is 8 px per character and the font 17 px high, as Sans 10 is in Pango.
#[derive(Debug)]
struct FixedMeasure;

impl TextMeasure for FixedMeasure {
    fn text_width(&self, text: &str, _font: &TextFont, _size_px: f32) -> f32 {
        text.chars().count() as f32 * 8.0
    }
    fn line_height(&self, _font: &TextFont, _size_px: f32) -> f32 {
        17.0
    }
}

#[test]
fn titles_follow_the_font_and_titlebar_padding() {
    let config = ReconcilerConfig {
        animate_layout: false,
        titles: Some(TitleBars {
            padding_h: 16.0,
            padding_v: 10.0,
            ..TitleBars::default()
        }),
        edge: EdgeStyle {
            title_padding: true,
            title_align: Some(poise_types::TitleAlign::Left),
            ..EdgeStyle::default()
        },
        font: FontDescription::parse("Sans Medium 10"),
        text_measure: Some(Arc::new(FixedMeasure)),
        ..ReconcilerConfig::default()
    };
    let mut wm = WmState::new();
    wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
    let mut fx = LookRig::new(config);
    wm.take_look_metrics(&fx.config.metrics());
    let (a, _) = wm.open_window("abcd", "foot");
    wm.apply(WmCommand::SetLayout(poise_wm::LayoutMode::Tabbed));
    let (b, _) = wm.open_window("b", "foot");
    let mut scene = SceneGraph::new();
    fx.reconcile(&wm, &mut scene, 0);

    let paint = scene.collect_paint_order();
    let strip = paint
        .iter()
        .find(|n| matches!(n.kind, SceneNodeKind::LiquidGlassRect { .. }))
        .expect("a strip")
        .local_rect;
    assert_eq!(strip.h, 37.0, "17 + 2 × 10");
    let content = fx.content_of(&wm, b);
    assert_eq!(content.y - strip.y, 37.0 + 2.0 + fx.config.border_width);
    let slots: Vec<_> = paint
        .iter()
        .filter_map(|n| match n.kind {
            SceneNodeKind::TabSlot { window, .. } => Some((window, n.local_rect)),
            _ => None,
        })
        .collect();
    assert_eq!([slots[0].0, slots[1].0], [Some(a), Some(b)]);

    // Aligned left, the padding from the strip's edge.
    let label = paint
        .iter()
        .find(|n| matches!(&n.kind, SceneNodeKind::TextLabel { text, .. } if text == "abcd"))
        .expect("a title")
        .local_rect;
    assert_eq!(label.x - strip.x, 16.0);
    assert_eq!(label.right(), slots[0].1.right() - 12.0);
}

#[test]
fn titles_go_left_to_the_middle_or_right_as_title_align_says() {
    use poise_types::TitleAlign;
    let place = |align| {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let mut look = LookRig::new(ReconcilerConfig {
            animate_layout: false,
            edge: EdgeStyle {
                title_align: align,
                ..EdgeStyle::default()
            },
            text_measure: Some(Arc::new(FixedMeasure)),
            ..ReconcilerConfig::default()
        });
        wm.take_look_metrics(&look.config.metrics());
        wm.open_window("abcd", "foot");
        wm.apply(WmCommand::SetLayout(poise_wm::LayoutMode::Tabbed));
        wm.open_window("b", "foot");
        let mut scene = SceneGraph::new();
        look.reconcile(&wm, &mut scene, 0);
        let paint = scene.collect_paint_order();
        paint
            .iter()
            .find(|n| matches!(&n.kind, SceneNodeKind::TextLabel { text, .. } if text == "abcd"))
            .expect("a title")
            .local_rect
            .x
    };
    let [left, center, right] =
        [TitleAlign::Left, TitleAlign::Center, TitleAlign::Right].map(|a| place(Some(a)));
    assert!(right - left > 100.0, "room to the right: {left} {right}");
    assert!(
        (center - (left + right) * 0.5).abs() <= 1.0,
        "{left} {center} {right}"
    );
    assert_eq!(place(None), center, "in the middle when it is not set");
}

#[test]
fn only_the_desktop_is_behind_a_window() {
    let mut wm = WmState::new();
    wm.add_output("eDP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
    let (unfocused, _) = wm.open_window("a", "A");
    wm.open_window("b", "B");
    let mut scene = SceneGraph::new();
    let mut reconciler = LookRig::new(ReconcilerConfig {
        animate_layout: false,
        ..ReconcilerConfig::default()
    });
    reconciler.reconcile(&wm, &mut scene, 0);

    // A filled border would show through a translucent window and hide the wallpaper.
    let rect = wm.window_rect(unfocused).unwrap();
    let filled = scene
        .collect_paint_order()
        .iter()
        .filter(|n| matches!(n.kind, SceneNodeKind::SolidRect { .. }))
        .filter(|n| n.world_bounds.approx_eq(rect, 4.0))
        .count();
    assert_eq!(filled, 0);
    let border = scene
        .get(reconciler.border_node_for_window(unfocused).unwrap())
        .unwrap();
    assert!(matches!(
        border.kind,
        SceneNodeKind::HaloOutline { thickness: 2.0, .. }
    ));
}

#[test]
fn a_workspace_beside_another_comes_in_from_where_it_is_told() {
    let mut wm = WmState::new();
    let out_rect = Rect::new(0.0, 0.0, 1280.0, 720.0);
    wm.add_output("eDP-1", out_rect, 1.0);
    let (w1, _) = wm.open_window("term-1", "Alacritty");
    let _ = wm.run_commands("workspace 2");
    let (w2, _) = wm.open_window("term-2", "Alacritty");
    let _ = wm.run_commands("workspace 1");

    let mut scene = SceneGraph::new();
    let mut reconciler = LookRig::new(ReconcilerConfig {
        animate_layout: true,
        ..ReconcilerConfig::default()
    });
    reconciler.reconcile(&wm, &mut scene, 0);
    assert!(
        scene
            .get(reconciler.node_for_window(w1).unwrap())
            .unwrap()
            .visible
    );
    assert!(
        !scene
            .get(reconciler.node_for_window(w2).unwrap())
            .unwrap()
            .visible
    );

    // The row opens: ws 1 goes to the left, ws 2 comes in from off the right edge.
    reconciler.moved.show(&wm, "1", 0.8, 0.85, -1061.0, 0.0);
    reconciler.moved.show(&wm, "2", 0.8, 1.0, 0.0, 1061.0);

    // Mid-flight: ws 2 enters from dx=+1061 (positive x) and fades in smoothly via its
    // WindowGroup Mat4. Space motion runs on the scene's springs, which start a frame after the
    // group is made.
    for now in [32, 48, 64] {
        scene.tick(1.0 / 60.0);
        reconciler.reconcile(&wm, &mut scene, now);
    }
    let paint_mid = scene.collect_paint_order();
    let mid_w2_id = reconciler.node_for_window(w2).unwrap();
    let mid_w2 = paint_mid
        .iter()
        .find(|n| n.id == mid_w2_id)
        .expect("ws 2 must be visible mid-flight");
    assert!(
        mid_w2.world_bounds.x > 200.0,
        "ws 2 should enter from dx=+1061, got x={}",
        mid_w2.world_bounds.x
    );
    assert!(
        mid_w2.opacity > 0.05 && mid_w2.opacity < 0.99,
        "ws 2 should fade in smoothly, got alpha={}",
        mid_w2.opacity
    );
    assert_eq!(mid_w2.only_output, Some(out_rect));

    // Tick until springs settle (~1s).
    for step in 5..80 {
        scene.tick(1.0 / 60.0);
        reconciler.reconcile(&wm, &mut scene, step * 16);
    }
    let paint_settled = scene.collect_paint_order();
    let w1_surf = reconciler.node_for_window(w1).unwrap();
    let w2_surf = reconciler.node_for_window(w2).unwrap();
    let settled_w1 = paint_settled
        .iter()
        .find(|n| n.id == w1_surf)
        .expect("w1 visible");
    let settled_w2 = paint_settled
        .iter()
        .find(|n| n.id == w2_surf)
        .expect("w2 visible");
    assert!((settled_w1.opacity - 0.85).abs() < 0.01);
    assert!((settled_w2.opacity - 1.0).abs() < 0.01);
    // w2 is centered at 80% of 1280x720 (inset by 2px border scaled by 0.8 via Mat4).
    let expected_w2_w = (1280.0 - 4.0) * 0.8;
    assert!(
        (settled_w2.world_bounds.w - expected_w2_w).abs() < 1.5,
        "expected w2 world width ~{expected_w2_w}, got {}",
        settled_w2.world_bounds.w
    );
    // w1 is shifted left by 1061px from center.
    assert!(
        settled_w1.world_bounds.x < -800.0,
        "expected w1 shifted left, got x={}",
        settled_w1.world_bounds.x
    );

    // Commit to ws 2: fade out ws 1, restore ws 2 to identity.
    let (_, res) = wm.run_commands("workspace 2");
    assert!(res.iter().all(Result::is_ok), "commit ws 2");
    reconciler.moved.show(&wm, "1", 0.8, 0.0, -1061.0, 0.0);
    reconciler.moved.show(&wm, "2", 1.0, 1.0, 0.0, 0.0);
    for step in 80..180 {
        scene.tick(1.0 / 60.0);
        reconciler.reconcile(&wm, &mut scene, step * 16);
    }
    let final_w1 = scene
        .get(reconciler.group_node_for_window(w1).unwrap())
        .unwrap();
    let final_w2_grp = scene
        .get(reconciler.group_node_for_window(w2).unwrap())
        .unwrap();
    let final_w2 = scene.get(reconciler.node_for_window(w2).unwrap()).unwrap();
    assert!(!final_w1.visible, "ws 1 must hide after fading to alpha 0");
    assert!(final_w2_grp.visible);
    assert!((final_w2_grp.opacity - 1.0).abs() < 0.01);
    assert_eq!(final_w2_grp.only_output, None);
    assert!(final_w2_grp.transform.is_identity());
    assert!(
        final_w2
            .local_rect
            .approx_eq(Rect::new(2.0, 2.0, 1276.0, 716.0), 1.0)
    );
}

#[test]
fn a_moved_fullscreen_workspace_is_above_the_panels_and_comes_back() {
    let mut wm = WmState::new();
    let out_rect = Rect::new(0.0, 0.0, 1280.0, 720.0);
    wm.add_output("eDP-1", out_rect, 1.0);
    let (fs_win, _) = wm.open_window("game", "Game");
    let (_, res) = wm.run_commands("fullscreen enable");
    assert!(res.iter().all(Result::is_ok), "fullscreen");

    let mut scene = SceneGraph::new();
    let mut reconciler = LookRig::new(ReconcilerConfig {
        animate_layout: false,
        ..ReconcilerConfig::default()
    });
    reconciler.reconcile(&wm, &mut scene, 0);
    let g_fs = scene
        .get(reconciler.group_node_for_window(fs_win).unwrap())
        .unwrap();
    assert!(
        g_fs.z_index >= 500,
        "untransformed fullscreen WindowGroup stays at fullscreen z"
    );

    reconciler.moved.show(&wm, "1", 0.8, 0.85, -1061.0, 0.0);
    reconciler.reconcile(&wm, &mut scene, 16);
    let g_tx = scene
        .get(reconciler.group_node_for_window(fs_win).unwrap())
        .unwrap();
    assert!(g_tx.visible);
    // The moved space is drawn in a group of its own, below the `top` layer.
    let space: SpaceId = wm.outputs.values().next().unwrap().active_workspace.into();
    let space_group = reconciler
        .space_group(space)
        .expect("a moved space has a group");
    assert_eq!(g_tx.parent, Some(space_group));
    // Panels are drawn below it, what stays above something fullscreen is above it too.
    let z = scene.get(space_group).unwrap().z_index;
    let output = *wm.outputs.keys().next().unwrap();
    let Some(Panels::Under { z: panels, opacity }) = reconciler.covers.panels(output) else {
        panic!("the panels are below it");
    };
    assert!(
        panels < z && z < 500,
        "panels at {panels}, workspace at {z}"
    );
    assert_eq!(opacity, 1.0);
    let paint_tx = scene.collect_paint_order();
    let surf_id = reconciler.node_for_window(fs_win).unwrap();
    let r_tx = paint_tx.iter().find(|n| n.id == surf_id).unwrap();
    assert!((r_tx.world_bounds.w - 1280.0 * 0.8).abs() < 1.0);
    assert!((r_tx.opacity - 0.85).abs() < 0.01);

    reconciler.moved.show(&wm, "1", 1.0, 1.0, 0.0, 0.0);
    reconciler.reconcile(&wm, &mut scene, 32);
    assert!(
        reconciler.space_group(space).is_none(),
        "a space at rest has no group"
    );
    let g_restored = scene
        .get(reconciler.group_node_for_window(fs_win).unwrap())
        .unwrap();
    assert!(
        g_restored.z_index >= 500,
        "restored fullscreen must return to fullscreen z, got {}",
        g_restored.z_index
    );
    assert!(g_restored.transform.is_identity());
    assert_eq!(g_restored.only_output, None);
    // Nothing is left to draw or to wait for, so the window can go straight to the display.
    assert_eq!(reconciler.covers.panels(output), None);
    assert!(!reconciler.has_running_effects());
    let r_restored = scene
        .collect_paint_order()
        .iter()
        .find(|n| n.id == surf_id)
        .unwrap()
        .world_bounds;
    assert!(r_restored.approx_eq(out_rect, 0.5));
}

#[test]
fn a_space_clipped_at_rest_is_drawn_only_on_its_output_and_counts_as_at_rest() {
    // A scrolling strip whose viewport is at its start: no view, but clipped to its output.
    let mut wm = WmState::new();
    let left = Rect::new(0.0, 0.0, 1000.0, 600.0);
    wm.add_output("O0", left, 1.0);
    wm.add_output("O1", Rect::new(1000.0, 0.0, 800.0, 600.0), 1.0);
    let (w, _) = wm.open_window("strip", "foot");
    let mut scene = SceneGraph::new();
    let mut fx = LookRig::new(ReconcilerConfig {
        animate_layout: false,
        ..ReconcilerConfig::default()
    });
    let styles = BTreeMap::new();
    let metrics = fx.look.output_metrics(wm.outputs.keys().copied()).clone();
    let mut desktop = fx.cache.desktop(&wm, &metrics, &styles).clone();
    let space: SpaceId = wm.containers[&wm.window_to_node[&w]].workspace.into();
    desktop
        .spaces
        .iter_mut()
        .find(|s| s.id == space)
        .expect("space")
        .clip = left;
    let world = poise_testkit::world_of(&wm);
    let held = BTreeSet::new();
    let around = Surroundings {
        held: &held,
        layer_effects: &wm.layer_effects,
        put_away: &wm.put_away_marks,
    };
    fx.look.reconcile(&desktop, &world, &around, &mut scene, 0);
    let group = fx
        .look
        .space_group(space)
        .expect("a clipped space has a group");
    assert_eq!(scene.get(group).unwrap().only_output, Some(left));
    assert!(fx.look.space_at_rest(space, &scene));
    let surface = fx.look.node_for_window(w).unwrap();
    let drawn = scene.collect_paint_order();
    let node = drawn.iter().find(|n| n.id == surface).expect("drawn");
    assert_eq!(node.only_output, Some(left));

    // Back to all outputs: the group gives the window back to the root.
    let desktop = fx.cache.desktop(&wm, &metrics, &styles).clone();
    fx.look.reconcile(&desktop, &world, &around, &mut scene, 16);
    assert!(fx.look.space_group(space).is_none());
}

#[test]
fn per_window_blur_and_shadow_overrides_respect_fullscreen_bypass() {
    let mut wm = WmState::new();
    wm.set_gaps(4.0, 0.0);
    wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
    let (w1, _) = wm.open_window("Term", "foot");
    let (w2, _) = wm.open_window("Browser", "firefox");

    let mut scene = SceneGraph::new();
    // Blur starts disabled, and a tile has no shadow: a rule gives w1 both.
    let mut reconciler = LookRig::new(ReconcilerConfig {
        animate_layout: false,
        blur: WindowBlur {
            enabled: false,
            ..WindowBlur::default()
        },
        edge: EdgeStyle {
            shadows: true,
            ..EdgeStyle::default()
        },
        ..ReconcilerConfig::default()
    });
    let (_, res) = wm.run_commands(r#"[app_id="foot"] blur enable, shadows enable"#);
    assert!(res.iter().all(Result::is_ok));
    reconciler.reconcile(&wm, &mut scene, 0);

    let w1_nodes = reconciler.window_nodes[&w1];
    let w2_nodes = reconciler.window_nodes[&w2];
    assert!(scene.get(w1_nodes.blur_node).unwrap().visible);
    assert!(scene.get(w1_nodes.shadow_node).unwrap().visible);
    assert!(!scene.get(w2_nodes.blur_node).unwrap().visible);
    assert!(!scene.get(w2_nodes.shadow_node).unwrap().visible);

    // Fullscreen bypasses both even when explicitly enabled per window.
    let (_, res) = wm.run_commands(r#"[app_id="foot"] fullscreen enable"#);
    assert!(res.iter().all(Result::is_ok));
    reconciler.reconcile(&wm, &mut scene, 16);
    assert!(!scene.get(w1_nodes.blur_node).unwrap().visible);
    assert!(!scene.get(w1_nodes.shadow_node).unwrap().visible);

    // Exiting fullscreen restores per-window effects; enabling blur and disabling w2 works too.
    let (_, res) = wm.run_commands(r#"[app_id="foot"] fullscreen disable"#);
    assert!(res.iter().all(Result::is_ok));
    reconciler.config.blur.enabled = true;
    let (_, res) = wm.run_commands(r#"[app_id="firefox"] blur disable, shadows disable"#);
    assert!(res.iter().all(Result::is_ok));
    reconciler.reconcile(&wm, &mut scene, 32);
    assert!(scene.get(w1_nodes.blur_node).unwrap().visible);
    assert!(scene.get(w1_nodes.shadow_node).unwrap().visible);
    assert!(!scene.get(w2_nodes.blur_node).unwrap().visible);
    assert!(!scene.get(w2_nodes.shadow_node).unwrap().visible);
}

#[test]
fn the_tab_strip_is_made_of_the_configured_glass() {
    let mut wm = WmState::new();
    wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
    let (_w1, _) = wm.open_window("Editor", "nvim");
    let (_w2, _) = wm.open_window("Terminal", "foot");
    wm.apply(WmCommand::SetLayout(poise_wm::LayoutMode::Tabbed));

    let mut scene = SceneGraph::new();
    let mut reconciler = LookRig::new(ReconcilerConfig {
        animate_layout: false,
        ..ReconcilerConfig::default()
    });
    let material = |scene: &mut SceneGraph| {
        let paint = scene.collect_paint_order();
        let strip = paint
            .iter()
            .find(|n| matches!(n.kind, SceneNodeKind::LiquidGlassRect { .. }))
            .expect("a strip of glass");
        let glass = strip.glass.as_ref().expect("resolved glass");
        (glass.material.fill_color.clone(), glass.material.fill_alpha)
    };
    // The look's own glass, in the tone of the desktop.
    reconciler.reconcile(&wm, &mut scene, 0);
    let own = material(&mut scene);

    // The fill of a material is often only a key, which the client paints itself.
    let (_, res) = wm.run_commands(
            r#"layer_effects "tab-strip" "liquid_glass enable; liquid_glass_surface squircle; liquid_glass_fill_key #405060; liquid_glass_fill_key_alpha 0.5""#,
        );
    assert!(res.iter().all(Result::is_ok));
    reconciler.reconcile(&wm, &mut scene, 16);
    assert_eq!(material(&mut scene), ("#405060".to_string(), 0.5));

    scene.damage.clear();
    reconciler.reconcile(&wm, &mut scene, 32);
    assert!(!scene.damage.is_dirty(), "nothing changed");

    let (_, res) = wm.run_commands(r#"layer_effects "tab-strip" "liquid_glass disable""#);
    assert!(res.iter().all(Result::is_ok));
    reconciler.reconcile(&wm, &mut scene, 48);
    assert_eq!(material(&mut scene), own);
}

/// What a panel asks for to save power: glass is drawn again for everything that moves behind it.
#[test]
fn titles_without_a_material_have_their_fill_alone() {
    let mut wm = WmState::new();
    wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
    let (_w1, _) = wm.open_window("Editor", "nvim");
    let (_w2, _) = wm.open_window("Terminal", "foot");
    wm.apply(WmCommand::SetLayout(poise_wm::LayoutMode::Tabbed));
    let mut scene = SceneGraph::new();
    let mut reconciler = LookRig::new(ReconcilerConfig {
        animate_layout: false,
        ..ReconcilerConfig::default()
    });
    let mut shown = |wm: &WmState, now| {
        reconciler.config.parts = wm.overrides.parts.clone();
        reconciler.reconcile(wm, &mut scene, now);
        let paint = scene.collect_paint_order();
        let glass = |n: &&poise_scene::ResolvedNode| {
            matches!(n.kind, SceneNodeKind::LiquidGlassRect { .. })
        };
        let fill = poise_types::parse_hex_rgba("#405060").unwrap().to_linear();
        let strip = |n: &&poise_scene::ResolvedNode| matches!(n.kind, SceneNodeKind::SolidRect { color } if color == fill);
        (
            paint.iter().filter(glass).count(),
            paint.iter().filter(strip).count(),
        )
    };
    assert_eq!(shown(&wm, 0), (1, 0));
    let (_, res) = wm.run_commands(r##"poise_style title "material none; fill #405060""##);
    assert!(res.iter().all(Result::is_ok));
    assert_eq!(shown(&wm, 16), (0, 1));
    let (_, res) = wm.run_commands("poise_style reset");
    assert!(res.iter().all(Result::is_ok));
    assert_eq!(shown(&wm, 32), (1, 0));
}

/// `title_format` makes the words, and `poise_style` how they look.
#[test]
fn a_formatted_title_is_drawn_in_the_style_of_titles() {
    let mut wm = WmState::new();
    wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
    let (first, _) = wm.open_window("Editor", "nvim");
    let (_second, _) = wm.open_window("Terminal", "foot");
    wm.apply(WmCommand::SetLayout(poise_wm::LayoutMode::Tabbed));
    let mut scene = SceneGraph::new();
    let mut reconciler = LookRig::new(ReconcilerConfig {
        animate_layout: false,
        ..ReconcilerConfig::default()
    });
    let mut words = |wm: &WmState, now| {
        reconciler.config.parts = wm.overrides.parts.clone();
        reconciler.reconcile(wm, &mut scene, now);
        let paint = scene.collect_paint_order();
        let labels = paint.iter().filter_map(|node| match &node.kind {
            SceneNodeKind::TextLabel {
                text, font_size, ..
            } => Some((text.to_string(), *font_size)),
            _ => None,
        });
        labels.collect::<Vec<_>>()
    };
    let (_, res) = wm.run_commands(
        r#"poise_style title "font_size 15"; [title="."] title_format "%app_id: <b>%title</b>""#,
    );
    assert!(res.iter().all(Result::is_ok), "{res:?}");
    let shown = |a: &str| vec![(a.to_string(), 15.0), ("foot: Terminal".to_string(), 15.0)];
    assert_eq!(words(&wm, 0), shown("nvim: Editor"));
    wm.update_window_metadata(first, Some("<u>other</u>".into()), None);
    assert_eq!(words(&wm, 16), shown("nvim: <u>other</u>"));
}

#[test]
fn titles_take_the_shape_and_the_font_of_their_style() {
    let mut wm = WmState::new();
    wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
    let (_w1, _) = wm.open_window("Editor", "nvim");
    let (_w2, _) = wm.open_window("Terminal", "foot");
    wm.apply(WmCommand::SetLayout(poise_wm::LayoutMode::Tabbed));
    let mut scene = SceneGraph::new();
    let mut reconciler = LookRig::new(ReconcilerConfig {
        animate_layout: false,
        ..ReconcilerConfig::default()
    });
    // The corners of the strip and of the pills, the lines, and the words.
    let mut shown = |wm: &WmState, now| {
        reconciler.config.parts = wm.overrides.parts.clone();
        reconciler.reconcile(wm, &mut scene, now);
        let (mut strip, mut pills, mut words) = (0.0, Vec::new(), Vec::new());
        for node in scene.collect_paint_order().iter() {
            match &node.kind {
                SceneNodeKind::LiquidGlassRect { radii, .. } => strip = radii[0],
                SceneNodeKind::TabSlot { .. } => {
                    pills.push(node.clip.map_or(0.0, |c| c.radius));
                }
                SceneNodeKind::TextLabel {
                    font_size, font, ..
                } => words.push((*font_size, font.weight)),
                _ => {}
            }
        }
        (strip, pills, words)
    };
    let own = (
        12.0,
        vec![8.0, 8.0],
        vec![(13.0, Some(400)), (13.0, Some(600))],
    );
    assert_eq!(shown(&wm, 0), own);
    let (_, res) = wm.run_commands(
        r##"poise_style title "radius 10; font_size 15; font_weight 300 800"; poise_style title.focused "radius 3""##,
    );
    assert!(res.iter().all(Result::is_ok));
    let styled = (
        10.0,
        vec![6.0, 3.0],
        vec![(15.0, Some(300)), (15.0, Some(800))],
    );
    assert_eq!(shown(&wm, 16), styled);
    let (_, res) = wm.run_commands("poise_style reset");
    assert!(res.iter().all(Result::is_ok));
    assert_eq!(shown(&wm, 32), own);
}

#[test]
fn tiled_open_waits_for_buffer_and_scales_while_tabbed_fades_only() {
    let mut wm = WmState::new();
    let out_rect = Rect::new(0.0, 0.0, 1280.0, 720.0);
    wm.add_output("DP-1", out_rect, 1.0);

    let mut scene = SceneGraph::new();
    let mut reconciler = LookRig::new(ReconcilerConfig {
        border_width: 0.0,
        animate_layout: true,
        animation_duration_ms: 200.0,
        open_scale: 0.90,
        ..ReconcilerConfig::default()
    });

    // 1. Tiled window opens without a buffer yet: open anim waits for first buffer (correct
    //    size from frame 1).
    let (w1, _) = wm.open_window("term", "alacritty");
    reconciler.reconcile(&wm, &mut scene, 0);
    assert!(
        !reconciler.has_active_open_anim(w1),
        "must not waste open animation before first buffer commits"
    );
    let sid1 = reconciler.surface_for_window(w1).unwrap();
    let buf1 = BufferHandle {
        id: 101,
        width: 1280,
        height: 720,
        opaque: true,
        generation: 1,
        turn: OutputTransform::Normal,
    };
    scene.surfaces.commit_buffer(sid1, Some(buf1), vec![]);

    // First frame with buffer starts tiled scale+fade open animation at t=10ms via WindowGroup
    // Mat4.
    reconciler.reconcile(&wm, &mut scene, 10);
    assert!(reconciler.has_active_open_anim(w1));
    reconciler.reconcile(&wm, &mut scene, 60);
    let w1_surf = reconciler.node_for_window(w1).unwrap();
    let paint_open = scene.collect_paint_order();
    let r1 = paint_open.iter().find(|n| n.id == w1_surf).unwrap();
    let (sx, sy) = r1.world_transform.approx_2d_scale();
    assert!(
        sx > 0.90 && sx < 0.995 && (sx - sy).abs() < 1e-4,
        "tiled open should scale up smoothly via WindowGroup Mat4, got ({sx}, {sy})"
    );
    assert!(r1.opacity > 0.1 && r1.opacity < 0.99);

    // Settle open animation.
    reconciler.reconcile(&wm, &mut scene, 260);
    assert!(!reconciler.has_active_open_anim(w1));

    // 2. Switch container to Tabbed layout and open a new tab: must FADE ONLY (no scale!).
    let (_, res) = wm.run_commands("layout tabbed");
    assert!(res.iter().all(Result::is_ok));
    reconciler.reconcile(&wm, &mut scene, 300);
    for _ in 0..120 {
        scene.tick(1.0 / 60.0);
    }
    reconciler.reconcile(&wm, &mut scene, 700);

    let (w2, _) = wm.open_window("tab2", "foot");
    reconciler.reconcile(&wm, &mut scene, 710);
    let sid2 = reconciler.surface_for_window(w2).unwrap();
    let tab_rect = wm.window_rect(w2).unwrap();
    let buf2 = BufferHandle {
        id: 102,
        width: tab_rect.w as u32,
        height: tab_rect.h as u32,
        opaque: true,
        generation: 1,
        turn: OutputTransform::Normal,
    };
    scene.surfaces.commit_buffer(sid2, Some(buf2), vec![]);
    reconciler.reconcile(&wm, &mut scene, 720);
    assert!(reconciler.has_active_open_anim(w2));
    // Mid-flight tabbed open: opacity fades, scale stays strictly 1.0 and width flush with tab
    // bar!
    reconciler.reconcile(&wm, &mut scene, 770);
    let w2_surf = reconciler.node_for_window(w2).unwrap();
    let paint_tab = scene.collect_paint_order();
    let r2 = paint_tab.iter().find(|n| n.id == w2_surf).unwrap();
    let (sx2, sy2) = r2.world_transform.approx_2d_scale();
    assert!(
        (sx2 - 1.0).abs() < 1e-4 && (sy2 - 1.0).abs() < 1e-4,
        "new tab must NOT scale in, got ({sx2}, {sy2})"
    );
    assert!(
        r2.world_bounds.approx_eq(tab_rect, 0.5),
        "new tab must stay full size flush with tab bar: {:?} vs {:?}",
        r2.world_bounds,
        tab_rect
    );
    assert!(r2.opacity > 0.1 && r2.opacity < 0.99);

    // Settle tab 2, then close tab 2: closing ghost must also fade-only (scale == 1.0)!
    reconciler.reconcile(&wm, &mut scene, 1000);
    assert!(!reconciler.has_active_open_anim(w2));
    wm.close_window(w2);
    reconciler.reconcile(&wm, &mut scene, 1010);
    assert_eq!(reconciler.closing_animation_count(), 1);
    assert!(reconciler.retained_buffer_ids().contains(&buf2.id));
    reconciler.reconcile(&wm, &mut scene, 1060);
    let ghost = &reconciler.closing_windows[0];
    assert!(ghost.fade_only, "closing tab must be fade-only");
    let ghost_group = scene.get(ghost.group_node).unwrap();
    assert!(ghost_group.transform.is_identity());
    assert!(ghost_group.opacity < 0.95 && ghost_group.opacity > 0.05);

    // Once duration elapses, closing ghost is cleaned up and buffer ID released.
    reconciler.reconcile(&wm, &mut scene, 1300);
    assert_eq!(reconciler.closing_animation_count(), 0);
    assert!(!reconciler.retained_buffer_ids().contains(&buf2.id));
}

#[test]
fn resize_crossfade_shrink_grow_mixed_keyboard_and_interactive() {
    let mut wm = WmState::new();
    let out_rect = Rect::new(0.0, 0.0, 1280.0, 720.0);
    wm.add_output("DP-1", out_rect, 1.0);

    let mut scene = SceneGraph::new();
    let mut reconciler = LookRig::new(ReconcilerConfig {
        border_width: 0.0,
        animate_layout: true,
        animation_duration_ms: 250.0,
        ..ReconcilerConfig::default()
    });

    let (w1, _) = wm.open_window("spotify", "Spotify");
    reconciler.reconcile(&wm, &mut scene, 0);
    let sid1 = reconciler.surface_for_window(w1).unwrap();
    let buf_full = BufferHandle {
        id: 201,
        width: 1280,
        height: 720,
        opaque: true,
        generation: 1,
        turn: OutputTransform::Normal,
    };
    scene.surfaces.commit_buffer(sid1, Some(buf_full), vec![]);
    // Settle open animation.
    reconciler.reconcile(&wm, &mut scene, 10);
    reconciler.reconcile(&wm, &mut scene, 400);
    assert!(!reconciler.has_active_open_anim(w1));

    // 1. Pure Shrink (1 -> 2 split): adopts the pre-resize snapshot and starts from it.
    let (w2, _) = wm.open_window("term", "alacritty");
    reconciler.reconcile(&wm, &mut scene, 416);
    assert!(reconciler.has_active_resize_crossfade(w1));
    assert!(reconciler.retained_buffer_ids().contains(&buf_full.id));
    let n1_id = reconciler.node_for_window(w1).unwrap();
    match &scene.get(n1_id).unwrap().kind {
        SceneNodeKind::CrossfadeSurface { params, .. } => {
            assert_eq!(params.old_buffer, buf_full);
            assert!(params.blend < 1e-3, "the fade starts from the old snapshot");
        }
        other => panic!("expected CrossfadeSurface on shrink, got {other:?}"),
    }

    // Advance shrink to settle -> reverts to SurfaceInstance and releases old snapshot.
    let buf_half = BufferHandle {
        id: 202,
        width: 640,
        height: 720,
        opaque: true,
        generation: 2,
        turn: OutputTransform::Normal,
    };
    scene.surfaces.commit_buffer(sid1, Some(buf_half), vec![]);
    for step in 1..=60 {
        scene.tick(1.0 / 60.0);
        reconciler.reconcile(&wm, &mut scene, 416 + step * 16);
    }
    assert!(!reconciler.has_active_resize_crossfade(w1));
    assert!(matches!(
        scene.get(n1_id).unwrap().kind,
        SceneNodeKind::SurfaceInstance { .. }
    ));

    // 2. Pure Grow (close w2 -> w1 grows 640 -> 1280): the old content's last pixels fill
    //    what the old snapshot leaves uncovered, and the new frame fades in over it.
    wm.close_window(w2);
    reconciler.reconcile(&wm, &mut scene, 1500);
    assert!(reconciler.has_active_resize_crossfade(w1));
    match &scene.get(n1_id).unwrap().kind {
        SceneNodeKind::CrossfadeSurface { params, .. } => {
            assert_eq!(params.old_buffer, buf_half);
        }
        other => panic!("expected CrossfadeSurface on grow, got {other:?}"),
    }

    // The new frame arrives and fades in.
    scene.tick(1.0 / 60.0);
    scene.surfaces.commit_buffer(
        sid1,
        Some(BufferHandle {
            id: 203,
            width: 1280,
            height: 720,
            opaque: true,
            generation: 3,
            turn: OutputTransform::Normal,
        }),
        vec![],
    );
    let blend_at = |scene: &SceneGraph| match &scene.get(n1_id).unwrap().kind {
        SceneNodeKind::CrossfadeSurface { params, .. } => params.blend,
        _ => 1.0,
    };
    reconciler.reconcile(&wm, &mut scene, 1516);
    let early = blend_at(&scene);
    scene.tick(1.0 / 60.0);
    reconciler.reconcile(&wm, &mut scene, 1600);
    assert!(blend_at(&scene) > early, "the new frame fades in");

    // Settle grow.
    for step in 1..=60 {
        scene.tick(1.0 / 60.0);
        reconciler.reconcile(&wm, &mut scene, 1532 + step * 16);
    }

    // 3. Mixed-sign resize (`layout toggle split`: 640x720 -> 1280x360): cross-fades too, each
    //    frame 1:1 (nothing scales), the last pixels filling what neither covers.
    let (_w3, _) = wm.open_window("side", "foot");
    for step in 0..=60 {
        scene.tick(1.0 / 60.0);
        reconciler.reconcile(&wm, &mut scene, 2600 + step * 16);
    }
    let (_, res) = wm.run_commands("layout toggle split");
    assert!(res.iter().all(Result::is_ok));
    reconciler.reconcile(&wm, &mut scene, 3600);
    match &scene.get(n1_id).unwrap().kind {
        SceneNodeKind::CrossfadeSurface { .. } => {}
        other => panic!("expected CrossfadeSurface on mixed-sign resize, got {other:?}"),
    }

    // 5. Incremental keyboard `resize grow` engages the resize spring on all affected siblings.
    let (_, res) = wm.run_commands("layout toggle split");
    assert!(res.iter().all(Result::is_ok));
    for step in 0..=60 {
        scene.tick(1.0 / 60.0);
        reconciler.reconcile(&wm, &mut scene, 3700 + step * 16);
    }
    let (_, res) = wm.run_commands("resize grow width 40px");
    assert!(res.iter().all(Result::is_ok));
    reconciler.reconcile(&wm, &mut scene, 4800);
    assert!(
        reconciler
            .resize_crossfades
            .get(&w1)
            .is_some_and(|rc| rc.duration_ms < 20.0),
        "incremental keyboard resize must activate the resize spring"
    );
    // The clip is there within two frames.
    let node = reconciler.node_for_window(w1).unwrap();
    for _ in 0..2 {
        scene.tick(1.0 / 60.0);
    }
    let (drawn, to) = (
        scene.get(node).unwrap().local_rect,
        reconciler.resize_crossfades[&w1].to_rect,
    );
    assert!(drawn.approx_eq(to, 0.5), "{drawn:?} is not yet {to:?}");
}

/// The look rule "Never stretch": until the client draws its new size, the old snapshot
/// shows unfaded, clipped; the fade starts when the new buffer arrives, or for a client that
/// never draws when the settle timeout passes; the cross-fade ends only once the fade is done
/// and the clip has arrived.
#[test]
fn resize_crossfade_holds_the_old_snapshot_until_the_new_buffer_arrives() {
    let mut wm = WmState::new();
    wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
    let mut scene = SceneGraph::new();
    let mut reconciler = LookRig::new(ReconcilerConfig {
        border_width: 0.0,
        animate_layout: true,
        animation_duration_ms: 250.0,
        settle_timeout_ms: 200,
        ..ReconcilerConfig::default()
    });
    let buffer = |id, width, height| BufferHandle {
        id,
        width,
        height,
        opaque: true,
        generation: id,
        turn: OutputTransform::Normal,
    };
    let (w1, _) = wm.open_window("a", "a");
    reconciler.reconcile(&wm, &mut scene, 0);
    let s1 = reconciler.surface_for_window(w1).unwrap();
    scene
        .surfaces
        .commit_buffer(s1, Some(buffer(1, 1280, 720)), vec![]);
    let (w2, _) = wm.open_window("b", "b");
    reconciler.reconcile(&wm, &mut scene, 16);
    let s2 = reconciler.surface_for_window(w2).unwrap();
    scene
        .surfaces
        .commit_buffer(s2, Some(buffer(2, 640, 720)), vec![]);
    scene
        .surfaces
        .commit_buffer(s1, Some(buffer(3, 640, 720)), vec![]);
    let mut now = 16;
    for _ in 0..80 {
        now += 16;
        scene.tick(1.0 / 60.0);
        reconciler.reconcile(&wm, &mut scene, now);
    }
    assert!(!reconciler.has_active_resize_crossfade(w1));

    let (_, res) = wm.run_commands("resize grow width 100px");
    assert!(res.iter().all(Result::is_ok));
    let start = now + 16;
    reconciler.reconcile(&wm, &mut scene, start);
    assert!(reconciler.has_active_resize_crossfade(w1));
    assert!(reconciler.has_active_resize_crossfade(w2));
    assert!(reconciler.is_settling(), "waits for the new buffers");
    let n1 = reconciler.node_for_window(w1).unwrap();
    let n2 = reconciler.node_for_window(w2).unwrap();
    let blend = |scene: &SceneGraph, node| match &scene.get(node).unwrap().kind {
        SceneNodeKind::CrossfadeSurface { params, .. } => Some(params.blend),
        _ => None,
    };

    // No new buffer yet: the clip moves, the old snapshot shows unfaded.
    now = start;
    for _ in 0..5 {
        now += 16;
        scene.tick(1.0 / 60.0);
        reconciler.reconcile(&wm, &mut scene, now);
        assert_eq!(blend(&scene, n1), Some(0.0), "w1 holds its old snapshot");
        assert_eq!(blend(&scene, n2), Some(0.0), "w2 holds its old snapshot");
    }

    // w1 draws its new size: it fades in; w2 still holds.
    let to = reconciler.resize_crossfades[&w1].to_rect;
    scene
        .surfaces
        .commit_buffer(s1, Some(buffer(4, to.w as u32, to.h as u32)), vec![]);
    now += 16;
    scene.tick(1.0 / 60.0);
    reconciler.reconcile(&wm, &mut scene, now);
    // The fade of a resize key is over in a few ms: look inside it.
    now += 2;
    scene.tick(0.002);
    reconciler.reconcile(&wm, &mut scene, now);
    assert!(blend(&scene, n1).is_some_and(|b| b > 0.0), "w1 fades in");
    assert_eq!(blend(&scene, n2), Some(0.0), "w2 still holds");

    // The settle timeout passes for w2, which never draws: it fades too.
    while now < start + 200 {
        now += 16;
        scene.tick(1.0 / 60.0);
        reconciler.reconcile(&wm, &mut scene, now);
    }
    // The fade of a resize key is over in a few ms: look inside it.
    now += 2;
    scene.tick(0.002);
    reconciler.reconcile(&wm, &mut scene, now);
    assert!(
        blend(&scene, n2).is_some_and(|b| b > 0.0),
        "w2 fades after the timeout"
    );
    assert!(!reconciler.is_settling());

    // Both settle and go back to plain surfaces.
    for _ in 0..80 {
        now += 16;
        scene.tick(1.0 / 60.0);
        reconciler.reconcile(&wm, &mut scene, now);
    }
    assert!(!reconciler.has_active_resize_crossfade(w1));
    assert!(!reconciler.has_active_resize_crossfade(w2));
}

#[test]
fn a_window_resized_by_the_pointer_follows_it_with_no_lag_and_no_crossfade() {
    let mut wm = WmState::new();
    wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
    wm.open_window("tiled", "foot");
    let (f, _) = wm.open_window("float", "foot");
    let (_, res) = wm.run_commands("floating enable");
    assert!(res.iter().all(Result::is_ok));

    let mut scene = SceneGraph::new();
    let mut reconciler = LookRig::new(ReconcilerConfig::default());
    reconciler.reconcile(&wm, &mut scene, 0);
    for step in 1..=60 {
        scene.tick(1.0 / 60.0);
        reconciler.reconcile(&wm, &mut scene, step * 16);
    }
    let node = reconciler.node_for_window(f).expect("drawn");

    let start = wm.begin_floating_drag(f).expect("floats");
    for (i, grow) in [40.0, 90.0, 150.0].into_iter().enumerate() {
        let rect = Rect::new(start.x, start.y, start.w + grow, start.h + grow / 2.0);
        wm.update_floating_drag(f, rect);
        reconciler.reconcile(&wm, &mut scene, 2000 + i as u64 * 16);
        assert!(!reconciler.has_active_resize_crossfade(f));
        let content = reconciler.content_of(&wm, f);
        assert!(
            (content.w - rect.w).abs() < 8.0,
            "the content is the dragged rect"
        );
        let drawn = scene.get(node).unwrap().local_rect;
        assert!(
            drawn.approx_eq(content, 0.5),
            "a pointer resize must follow 1:1 with no animation lag: {drawn:?} vs {content:?}"
        );
    }
    wm.end_floating_drag(f);
}

#[test]
fn a_window_scaled_by_the_wm_is_drawn_smaller_in_its_place() {
    let mut wm = WmState::new();
    wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
    let (w1, _) = wm.open_window("video", "mpv");
    let mut scene = SceneGraph::new();
    let mut fx = LookRig::new(ReconcilerConfig::default());
    fx.reconcile(&wm, &mut scene, 0);
    let group = fx.look.group_node_for_window(w1).expect("group");
    let scale = |scene: &SceneGraph| {
        let transform = scene.world_transform(group).expect("transform");
        transform.approx_2d_scale().0
    };

    wm.run_commands("poise_window_scale 0.5");
    let mut now = 16;
    fx.reconcile(&wm, &mut scene, now);
    scene.tick(1.0 / 60.0);
    let first = scale(&scene);
    assert!(first > 0.9 && first < 1.0, "the scale goes from 1: {first}");
    let mut settle = |fx: &mut LookRig, wm: &WmState, scene: &mut SceneGraph| {
        for _ in 0..240 {
            now += 16;
            fx.reconcile(wm, scene, now);
            scene.tick(1.0 / 60.0);
        }
    };
    settle(&mut fx, &wm, &mut scene);
    assert!((scale(&scene) - 0.5).abs() < 0.01);
    // The surface is drawn at half size around the window's center.
    let surface = fx.look.node_for_window(w1).expect("surface");
    let drawn = scene.world_bounds(surface).expect("bounds");
    let rect = wm.window_rect(w1).expect("rect");
    let center = rect.center();
    let half = Rect::new(
        center.x - rect.w / 4.0,
        center.y - rect.h / 4.0,
        rect.w / 2.0,
        rect.h / 2.0,
    );
    assert!(drawn.approx_eq(half, 2.0), "{drawn:?} is not {half:?}");

    wm.run_commands("poise_window_scale reset");
    settle(&mut fx, &wm, &mut scene);
    assert!((scale(&scene) - 1.0).abs() < 1e-6);
}

/// A strip is cut to `Space.clip`, its output, by a still parent of its space group: the
/// cut stays on the output while the strip scrolls under it, and a column off screen is
/// neither drawn nor hit outside it.
#[test]
fn a_strip_is_cut_to_its_output_while_it_scrolls() {
    let output = Rect::new(0.0, 0.0, 1280.0, 720.0);
    let mut wm = WmState::new();
    wm.add_output("DP-1", output, 1.0);
    wm.run_commands("poise_engine scrolling");
    let (w1, _) = wm.open_window("a", "foot");
    let (_w2, _) = wm.open_window("b", "foot");
    let (w3, _) = wm.open_window("c", "foot");
    let space: SpaceId = wm.active_workspace_id().expect("a workspace").into();
    let mut scene = SceneGraph::new();
    let mut fx = LookRig::new(ReconcilerConfig::default());
    let mut now = 0;
    let mut settle = |fx: &mut LookRig, wm: &WmState, scene: &mut SceneGraph| {
        for _ in 0..240 {
            now += 16;
            fx.reconcile(wm, scene, now);
            scene.tick(1.0 / 60.0);
        }
    };
    settle(&mut fx, &wm, &mut scene);

    let group = fx
        .look
        .space_group(space)
        .expect("a scrolled strip has a group");
    let clip = scene.get(group).unwrap().parent.expect("a parent");
    assert_ne!(clip, scene.root);
    let cut = |scene: &SceneGraph| {
        let n = scene.get(clip).expect("the clip node");
        (n.parent, n.clip_rect, n.transform)
    };
    assert_eq!(
        cut(&scene),
        (Some(scene.root), Some(output), Mat4::IDENTITY)
    );
    assert_ne!(
        scene.node_view(group).expect("a view").offset,
        poise_math::Point::ZERO,
        "the strip is scrolled to its last column"
    );

    // The first column is off screen to the left: nothing of it shows inside the cut.
    let shown = |scene: &SceneGraph, w: WindowId| -> Vec<Rect> {
        scene
            .collect_paint_order()
            .iter()
            .filter(|n| n.window_id() == Some(w))
            .filter_map(|n| {
                n.clip_rect
                    .map_or(Some(n.world_bounds), |c| c.intersection(n.world_bounds))
            })
            .filter(|r| r.w > 0.0 && r.h > 0.0)
            .collect()
    };
    assert!(shown(&scene, w1).is_empty(), "{:?}", shown(&scene, w1));
    let last = shown(&scene, w3);
    assert!(!last.is_empty());
    assert!(
        last.iter().all(|r| output.intersection(*r) == Some(*r)),
        "{last:?}"
    );

    // Scrolled back to the start, the cut has not moved with the strip.
    wm.run_commands("focus left");
    wm.run_commands("focus left");
    settle(&mut fx, &wm, &mut scene);
    if fx.look.space_group(space).is_some() {
        assert_eq!(
            cut(&scene),
            (Some(scene.root), Some(output), Mat4::IDENTITY)
        );
    }
    assert!(
        !shown(&scene, w1).is_empty(),
        "the first column shows again"
    );
}

#[test]
fn a_snap_preview_fades_in_above_its_space_and_out_again() {
    let mut wm = WmState::new();
    wm.add_output("DP-1", Rect::new(0.0, 0.0, 1000.0, 600.0), 1.0);
    let (w1, _) = wm.open_window("a", "foot");
    wm.run_commands("floating enable; floating_snap on");
    let mut scene = SceneGraph::new();
    let mut fx = LookRig::new(ReconcilerConfig::default());
    fx.reconcile(&wm, &mut scene, 0);
    let start = wm.begin_floating_drag(w1).expect("floats");
    wm.pointer = Some(poise_math::Point::new(2.0, 300.0));
    wm.update_floating_drag(w1, Rect::new(-100.0, start.y, start.w, start.h));
    let mut now = 0;
    for _ in 0..60 {
        now += 16;
        fx.reconcile(&wm, &mut scene, now);
        scene.tick(1.0 / 60.0);
    }
    let preview = fx.look.edge.preview_groups().next().expect("drawn");
    let node = scene.get(preview).expect("node");
    assert_eq!(node.local_rect, wm.snap.preview.expect("preview").rect);
    let group = fx.look.group_node_for_window(w1).expect("group");
    assert!(
        node.z_index < scene.get(group).unwrap().z_index,
        "below what is carried"
    );
    assert!(scene.node_view(preview).expect("view").opacity > 0.95);

    wm.end_floating_drag(w1);
    for _ in 0..120 {
        now += 16;
        fx.reconcile(&wm, &mut scene, now);
        scene.tick(1.0 / 60.0);
    }
    assert_eq!(fx.look.edge.preview_groups().count(), 0);
    assert!(scene.get(preview).is_none());
}

/// Step 7b draws only what changed: a frame where only time moved skips the windows that
/// nothing animates, and the scene reuses what did not change. Every frame of an open and a
/// close must still look exactly as main drew it, with the whole look run every frame.
#[test]
fn open_and_close_draw_every_frame_as_a_full_pass_does() {
    let config = ReconcilerConfig {
        border_width: 2.0,
        animate_layout: true,
        animation_duration_ms: 250.0,
        open_scale: 0.9,
        blur: poise_types::WindowBlur {
            enabled: true,
            ..poise_types::WindowBlur::default()
        },
        ..ReconcilerConfig::default()
    };
    let mut wm = WmState::new();
    wm.add_output("DP-1", Rect::new(0.0, 0.0, 1920.0, 1080.0), 1.0);
    let mut fast = (LookRig::new(config.clone()), SceneGraph::new());
    let mut full = (LookRig::new(config), SceneGraph::new());
    let mut next_buffer = 1000u64;
    let mut now = 0u64;

    // Every client draws at the size it is told, a frame after it is told.
    let mut frame = |wm: &WmState, now: u64, next_buffer: &mut u64, commit: bool| {
        for (fx, scene, is_full) in [
            (&mut fast.0, &mut fast.1, false),
            (&mut full.0, &mut full.1, true),
        ] {
            if commit {
                let windows: Vec<WindowId> = wm.window_to_node.keys().copied().collect();
                for (i, w) in windows.into_iter().enumerate() {
                    let Some(sid) = fx.surface_for_window(w) else {
                        continue;
                    };
                    let content = fx.content_of(wm, w);
                    let buffer = BufferHandle {
                        id: *next_buffer + i as u64,
                        width: content.w.max(1.0) as u32,
                        height: content.h.max(1.0) as u32,
                        opaque: false,
                        generation: 1,
                        turn: OutputTransform::Normal,
                    };
                    scene.surfaces.commit_buffer(sid, Some(buffer), vec![]);
                }
            }
            if is_full {
                fx.draw_full(wm, scene, now, 1.0 / 60.0);
            } else {
                fx.draw(wm, scene, now, 1.0 / 60.0);
            }
        }
        if commit {
            *next_buffer += 100;
        }
        let (a, b) = (fast.1.collect_paint_order(), full.1.collect_paint_order());
        assert_eq!(a.len(), b.len(), "frame at {now} ms: node count");
        for (x, y) in a.iter().zip(b.iter()) {
            assert_eq!(x, y, "frame at {now} ms differs from a full pass");
        }
    };

    // A desktop of six tiles in two columns, at rest.
    for i in 0..6 {
        wm.open_window(format!("w{i}"), "foot");
        if i == 2 {
            let _ = wm.run_commands("splith");
        }
    }
    for step in 0..60 {
        frame(&wm, now, &mut next_buffer, step % 20 == 1);
        now += 16;
    }

    // A window opens next to the focused one: it settles, zooms in, and its neighbours move.
    let (opened, _) = wm.open_window("new", "foot");
    for step in 0..40 {
        frame(&wm, now, &mut next_buffer, step == 2 || step == 3);
        now += 16;
    }

    // It closes again: its ghost zooms out and the neighbours take its place.
    wm.close_window(opened);
    for step in 0..40 {
        frame(&wm, now, &mut next_buffer, step == 2);
        now += 16;
    }
}

/// The settle rule: while the engine holds a layout change, the held windows and
/// the tiled windows of their spaces keep the rects they were drawn with; when it lets them
/// go they take their new rects in one frame, and that frame's damage covers both the old
/// and the new rects. Every frame matches a full pass.
#[test]
fn a_held_layout_applies_in_one_frame_and_damages_old_and_new_rects() {
    let config = ReconcilerConfig {
        animate_layout: false,
        ..ReconcilerConfig::default()
    };
    let mut wm = WmState::new();
    wm.add_output("DP-1", Rect::new(0.0, 0.0, 1920.0, 1080.0), 1.0);
    let mut fast = (LookRig::new(config.clone()), SceneGraph::new());
    let mut full = (LookRig::new(config), SceneGraph::new());
    let (a, _) = wm.open_window("a", "foot");
    let (b, _) = wm.open_window("b", "foot");
    let (c, _) = wm.open_window("c", "foot");
    let _ = wm.run_commands("move to workspace 2");
    let _ = wm.run_commands("workspace 1");
    let mut now = 0u64;
    fn frame(
        fast: &mut (LookRig, SceneGraph),
        full: &mut (LookRig, SceneGraph),
        wm: &WmState,
        now: u64,
        held: &[WindowId],
    ) -> Vec<Rect> {
        let mut damage = Vec::new();
        for (fx, scene, is_full) in [
            (&mut fast.0, &mut fast.1, false),
            (&mut full.0, &mut full.1, true),
        ] {
            fx.held = held.iter().copied().collect();
            for w in wm.window_to_node.keys().copied() {
                if let Some(sid) = fx.surface_for_window(w)
                    && scene
                        .surfaces
                        .get(sid)
                        .and_then(|s| s.live_buffer)
                        .is_none()
                {
                    let buffer = BufferHandle {
                        id: 5000 + w.raw(),
                        width: 400,
                        height: 400,
                        opaque: false,
                        generation: 1,
                        turn: OutputTransform::Normal,
                    };
                    scene.surfaces.commit_buffer(sid, Some(buffer), vec![]);
                }
            }
            if is_full {
                fx.draw_full(wm, scene, now, 1.0 / 60.0);
            } else {
                damage = fx.draw(wm, scene, now, 1.0 / 60.0);
            }
        }
        let (x, y) = (fast.1.collect_paint_order(), full.1.collect_paint_order());
        assert_eq!(x, y, "frame at {now} ms differs from a full pass");
        damage
    }
    let drawn = |fx: &LookRig, scene: &SceneGraph, w: WindowId| -> Rect {
        let node = poise_desktop::Look::anchor_node(&fx.look, w).expect("drawn");
        scene.world_bounds(node).expect("bounds")
    };
    for _ in 0..4 {
        frame(&mut fast, &mut full, &wm, now, &[]);
        now += 16;
    }
    let old = (drawn(&fast.0, &fast.1, a), drawn(&fast.0, &fast.1, b));

    // `b` (focused) grows; the engine holds `b` alone, and `a` waits with it as a tile of its
    // space. `c`, on another space, is not held.
    let _ = wm.run_commands("resize grow width 200 px");
    for _ in 0..6 {
        frame(&mut fast, &mut full, &wm, now, &[b]);
        now += 16;
        assert_eq!(drawn(&fast.0, &fast.1, a), old.0, "a keeps its rect");
        assert_eq!(drawn(&fast.0, &fast.1, b), old.1, "b keeps its rect");
    }
    assert!(!fast.0.look.settle.is_held(c));

    let damage = frame(&mut fast, &mut full, &wm, now, &[]);
    let new = (drawn(&fast.0, &fast.1, a), drawn(&fast.0, &fast.1, b));
    assert!(
        new.0.w < old.0.w - 100.0 && new.1.w > old.1.w + 100.0,
        "{old:?} -> {new:?}"
    );
    let covered = |r: Rect| {
        (0..5).all(|i| {
            (0..5).all(|j| {
                let p = poise_math::Point::new(
                    r.x + 1.0 + (r.w - 2.0) * i as f32 / 4.0,
                    r.y + 1.0 + (r.h - 2.0) * j as f32 / 4.0,
                );
                damage.iter().any(|d| d.contains(p))
            })
        })
    };
    for r in [old.0, old.1, new.0, new.1] {
        assert!(covered(r), "the apply frame damages {r:?}: {damage:?}");
    }
}

/// A stack that is zoomed out or in stands still on screen, also while its clients have not drawn
/// their new sizes: the old rect is not shown at the new zoom.
#[test]
fn a_held_window_keeps_the_zoom_of_its_rect() {
    let mut wm = WmState::new();
    wm.add_output("DP-1", Rect::new(0.0, 0.0, 1920.0, 1080.0), 1.0);
    let _ = wm.run_commands("poise_engine master-stack");
    wm.open_window("a", "foot");
    let (b, _) = wm.open_window("b", "foot");
    let (mut fx, mut scene) = (LookRig::new(ReconcilerConfig::default()), SceneGraph::new());
    let mut now = 0;
    let mut frame = |wm: &WmState, held: &[WindowId]| {
        fx.held = held.iter().copied().collect();
        fx.draw(wm, &mut scene, now, 1.0 / 60.0);
        now += 16;
        for w in wm.window_to_node.keys().copied() {
            let sid = fx.surface_for_window(w).expect("a surface");
            let content = fx.content_of(wm, w);
            let buffer = BufferHandle {
                id: 5000 + w.raw(),
                width: content.w as u32,
                height: content.h as u32,
                opaque: false,
                generation: now,
                turn: OutputTransform::Normal,
            };
            if !held.contains(&w) {
                scene.surfaces.commit_buffer(sid, Some(buffer), vec![]);
            }
        }
        let node = poise_desktop::Look::anchor_node(&fx.look, b).expect("drawn");
        scene.world_bounds(node).expect("bounds")
    };
    for _ in 0..90 {
        frame(&wm, &[]);
    }
    let place = frame(&wm, &[]);
    for command in ["stack_zoom 80", "stack_zoom 50", "stack_zoom off"] {
        let (_, results) = wm.run_commands(&format!("poise_layout {command}"));
        assert!(results.iter().all(Result::is_ok), "{results:?}");
        for i in 0..12 {
            let held: &[WindowId] = if i < 4 { &[b] } else { &[] };
            let drawn = frame(&wm, held);
            assert!(
                drawn.approx_eq(place, 0.5),
                "{command}, frame {i}: {drawn:?}, not {place:?}"
            );
        }
    }
}

/// Between two layouts, of which one shows its stack zoomed out, every window goes straight from
/// its old place to its new one: no side of it jumps, turns back or passes its goal. Its border
/// stays as wide on screen all the way.
#[test]
fn a_zoomed_stack_goes_straight_to_its_places() {
    let mut wm = WmState::new();
    wm.add_output("DP-1", Rect::new(0.0, 0.0, 1920.0, 1080.0), 1.0);
    let windows: Vec<WindowId> = (0..4)
        .map(|i| wm.open_window(format!("w{i}"), "foot").0)
        .collect();
    for command in [
        "poise_engine master-stack",
        "poise_layout stack_zoom 50",
        "poise_engine manual",
    ] {
        let (_, results) = wm.run_commands(command);
        assert!(results.iter().all(Result::is_ok), "{command}: {results:?}");
    }
    let mut fx = LookRig::new(ReconcilerConfig {
        border_width: 4.0,
        ..ReconcilerConfig::default()
    });
    let mut scene = SceneGraph::new();
    let mut now = 0;
    let mut frame = |wm: &WmState, held: bool| -> Vec<([f32; 4], f32)> {
        fx.held = windows.iter().copied().filter(|_| held).collect();
        now += 8;
        fx.draw(wm, &mut scene, now, 0.008);
        let of = |&w: &WindowId| {
            let nodes = fx.look.window_nodes[&w];
            let r = scene.world_bounds(nodes.group_node).expect("drawn");
            let scale = scene
                .world_transform(nodes.border_node)
                .expect("drawn")
                .approx_2d_scale()
                .0;
            let SceneNodeKind::HaloOutline { thickness, .. } =
                scene.get(nodes.border_node).expect("a border").kind
            else {
                panic!("not a border");
            };
            ([r.x, r.y, r.right(), r.bottom()], thickness * scale)
        };
        windows.iter().map(of).collect()
    };
    for _ in 0..300 {
        frame(&wm, false);
    }
    for command in [
        "poise_engine master-stack",
        "poise_layout promote",
        "poise_layout master_ratio 70",
        "poise_layout stack_zoom 80",
        "poise_engine dwindle",
        "poise_engine master-stack",
        "poise_engine manual",
    ] {
        let start = frame(&wm, false);
        let (_, results) = wm.run_commands(command);
        assert!(results.iter().all(Result::is_ok), "{command}: {results:?}");
        let mut frames = vec![start];
        for i in 0..300 {
            frames.push(frame(&wm, i < 4));
        }
        let end: Vec<Rect> = (windows.iter())
            .map(|&w| wm.window_rect(w).expect("placed"))
            .collect();
        for (w, goal) in end.iter().enumerate() {
            let goal = [goal.x, goal.y, goal.right(), goal.bottom()];
            for side in 0..4 {
                let way = goal[side] - frames[0][w].0[side];
                for (i, pair) in frames.windows(2).enumerate() {
                    let (a, b) = (pair[0][w].0[side], pair[1][w].0[side]);
                    let what = format!("{command}: window {w}, side {side}, frame {i}");
                    let step = (b - a) * way.signum();
                    assert!(step > -0.6, "{what}: turns back, {a} to {b} for {goal:?}");
                    assert!(
                        step <= way.abs() * 0.25 + 0.6,
                        "{what}: jumps, {a} to {b} for {goal:?}"
                    );
                    assert!(
                        (goal[side] - b) * way.signum() > -0.6,
                        "{what}: passes its goal, {b} for {goal:?}"
                    );
                }
                let last = frames.last().expect("drawn")[w].0[side];
                assert!(
                    (last - goal[side]).abs() < 0.3,
                    "{command}: {last} {goal:?}"
                );
            }
            for (i, f) in frames.iter().enumerate() {
                let border = f[w].1;
                assert!(
                    (border - 4.0).abs() < 0.4,
                    "{command}: window {w}, frame {i}: a border of {border}"
                );
            }
        }
    }
}

/// A switcher fades workspace 1 out and workspace 2 in (Posture's Meta+Tab), as
/// `poise-harness/tests/workspace_switch_visible.rs` does: the windows of a fading space are
/// drawn or hidden as the space's fade, a spring in the scene, crosses zero, with nothing else
/// changed. A pass that skips windows at rest must still see that.
#[test]
fn a_switcher_fade_draws_every_frame_as_a_full_pass_does() {
    let config = ReconcilerConfig::default();
    let mut wm = WmState::new();
    wm.add_output("DP-1", Rect::new(0.0, 0.0, 1920.0, 1080.0), 1.0);
    let mut fast = (LookRig::new(config.clone()), SceneGraph::new());
    let mut full = (LookRig::new(config), SceneGraph::new());
    let mut next_buffer = 1000u64;
    let mut now = 0u64;

    // Every client draws at the size it is told, a frame after it is told.
    let mut frame = |wm: &WmState, now: u64, next_buffer: &mut u64, commit: bool| {
        for (fx, scene, is_full) in [
            (&mut fast.0, &mut fast.1, false),
            (&mut full.0, &mut full.1, true),
        ] {
            if commit {
                let windows: Vec<WindowId> = wm.window_to_node.keys().copied().collect();
                for (i, w) in windows.into_iter().enumerate() {
                    let Some(sid) = fx.surface_for_window(w) else {
                        continue;
                    };
                    let content = fx.content_of(wm, w);
                    let buffer = BufferHandle {
                        id: *next_buffer + i as u64,
                        width: content.w.max(1.0) as u32,
                        height: content.h.max(1.0) as u32,
                        opaque: false,
                        generation: 1,
                        turn: OutputTransform::Normal,
                    };
                    scene.surfaces.commit_buffer(sid, Some(buffer), vec![]);
                }
            }
            if is_full {
                fx.draw_full(wm, scene, now, 1.0 / 60.0);
            } else {
                fx.draw(wm, scene, now, 1.0 / 60.0);
            }
        }
        if commit {
            *next_buffer += 100;
        }
        let (a, b) = (fast.1.collect_paint_order(), full.1.collect_paint_order());
        assert_eq!(a.len(), b.len(), "frame at {now} ms: node count");
        for (x, y) in a.iter().zip(b.iter()) {
            assert_eq!(x, y, "frame at {now} ms differs from a full pass");
        }
    };

    wm.open_window("term", "foot");
    let _ = wm.run_commands("workspace 2");
    wm.open_window("other", "foot");
    let _ = wm.run_commands("workspace 1");
    for step in 0..90 {
        frame(&wm, now, &mut next_buffer, step == 2);
        now += 16;
    }
    for cmd in ["workspace 1", "workspace 2"] {
        let _ = wm.run_commands(cmd);
        for _ in 0..90 {
            frame(&wm, now, &mut next_buffer, false);
            now += 16;
        }
    }
}

#[test]
fn window_group_wraps_all_visuals_and_idle_reconcile_preserves_paint_cache_and_zero_damage() {
    let mut wm = WmState::new();
    wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
    let (w1, _) = wm.open_window("editor", "nvim");
    wm.annotate_window(
        w1,
        poise_wm::AgentAnnotation {
            status: Some("done".into()),
            badge: Some("OK".into()),
            ..poise_wm::AgentAnnotation::default()
        },
    );

    let mut scene = SceneGraph::new();
    let mut reconciler = LookRig::new(ReconcilerConfig {
        animate_layout: false,
        corner_radius: 12.0,
        ..ReconcilerConfig::default()
    });
    reconciler.reconcile(&wm, &mut scene, 0);

    let group_id = reconciler.group_node_for_window(w1).expect("WindowGroup");
    let group = scene.get(group_id).unwrap();
    assert!(matches!(group.kind, SceneNodeKind::Group { .. }));
    assert_eq!(group.parent, Some(scene.root));
    assert!(
        group.clip.is_some(),
        "WindowGroup must hold shared squircle clip"
    );

    // Every visual child of the window must be parented directly under its WindowGroup.
    for child_id in [
        reconciler.node_for_window(w1),
        reconciler.border_node_for_window(w1),
        reconciler.tag_node_for_window(w1),
    ] {
        let child_id = child_id.expect("drawn");
        assert_eq!(
            scene.get(child_id).unwrap().parent,
            Some(group_id),
            "window visual child must live inside unified WindowGroup"
        );
    }

    // Prime paint cache and clear initial damage.
    let _ = scene.collect_paint_order();
    scene.damage.clear();
    let rebuilds = scene.paint_order_cache_rebuilds();

    // Repeated idle reconciles must neither rebuild the paint cache nor emit damage.
    reconciler.reconcile(&wm, &mut scene, 16);
    reconciler.reconcile(&wm, &mut scene, 32);
    let _ = scene.collect_paint_order();
    assert_eq!(
        scene.paint_order_cache_rebuilds(),
        rebuilds,
        "idle reconciles must keep generation-cached paint list hot"
    );
    assert!(
        !scene.damage.is_dirty(),
        "idle reconciles must emit zero world-space diff damage"
    );
}

fn settle_rig() -> LookRig {
    LookRig::new(ReconcilerConfig {
        border_width: 4.0,
        settle_timeout_ms: crate::settle::SETTLE_TIMEOUT_MS,
        ..ReconcilerConfig::default()
    })
}

fn commit(scene: &mut SceneGraph, reconciler: &LookRig, window: WindowId, id: u64, w: u32) {
    let sid = reconciler.surface_for_window(window).unwrap();
    let buf = BufferHandle {
        id,
        width: w,
        height: 720,
        opaque: true,
        generation: 1,
        turn: OutputTransform::Normal,
    };
    scene.surfaces.commit_buffer(sid, Some(buf), vec![]);
}

fn group_of(scene: &SceneGraph, reconciler: &LookRig, window: WindowId) -> (bool, Rect) {
    let n = scene
        .get(reconciler.window_nodes[&window].group_node)
        .unwrap();
    (n.visible, n.local_rect)
}

/// Reconcile and step springs a frame at a time from `t`, `frames` times, checking every frame
/// that where `new` and `old` overlap, `new` is below. Returns the time after.
fn run_frames(
    scene: &mut SceneGraph,
    reconciler: &mut LookRig,
    wm: &WmState,
    (old, new): (WindowId, WindowId),
    mut t: u64,
    frames: usize,
) -> u64 {
    for _ in 0..frames {
        reconciler.reconcile(wm, scene, t);
        let (new_shown, new_rect) = group_of(scene, reconciler, new);
        let border_shown = scene
            .get(reconciler.border_node_for_window(new).unwrap())
            .is_some_and(|b| b.visible);
        let (_, old_rect) = group_of(scene, reconciler, old);
        let z = |w| {
            scene
                .get(reconciler.window_nodes[&w].group_node)
                .map(|n| n.z_index)
        };
        if old != new && new_shown && border_shown {
            assert!(
                z(new) < z(old) || old_rect.intersection(new_rect).is_none_or(|i| i.w <= 1.0),
                "t={t}: new ring at {new_rect:?} drawn over the old window at {old_rect:?}"
            );
        }
        scene.tick(1.0 / 60.0);
        t += 16;
    }
    t
}

#[test]
fn a_new_window_holds_the_layout_until_it_commits_and_opens_below_the_old_one() {
    let mut wm = WmState::new();
    wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
    let mut scene = SceneGraph::new();
    let mut reconciler = settle_rig();
    let (w1, _) = wm.open_window("one", "app");
    reconciler.reconcile(&wm, &mut scene, 0);
    assert!(
        !group_of(&scene, &reconciler, w1).0,
        "no buffer yet: nothing drawn"
    );
    commit(&mut scene, &reconciler, w1, 1, 1280);
    let t = run_frames(&mut scene, &mut reconciler, &wm, (w1, w1), 16, 60);
    assert!(group_of(&scene, &reconciler, w1).0);

    let (w2, _) = wm.open_window("two", "app");
    let t = run_frames(&mut scene, &mut reconciler, &wm, (w1, w2), t, 5);
    let (shown, _) = group_of(&scene, &reconciler, w2);
    assert!(!shown, "the new window waits for its first buffer");
    assert!(
        group_of(&scene, &reconciler, w1)
            .1
            .approx_eq(Rect::new(0.0, 0.0, 1280.0, 720.0), 0.5),
        "the old window keeps its rect while the new one settles"
    );
    assert!(reconciler.is_settling());

    commit(&mut scene, &reconciler, w2, 2, 640);
    let z = |scene: &SceneGraph, reconciler: &LookRig, w: WindowId| {
        let group = reconciler.window_nodes[&w].group_node;
        scene.get(group).unwrap().z_index
    };
    let t = run_frames(&mut scene, &mut reconciler, &wm, (w1, w2), t, 1);
    assert!(
        group_of(&scene, &reconciler, w2).0 && reconciler.has_active_open_anim(w2),
        "it opens in the first frame that has its buffer"
    );
    assert!(!reconciler.settle.is_settling());
    let t = run_frames(&mut scene, &mut reconciler, &wm, (w1, w2), t, 1);
    assert!(
        group_of(&scene, &reconciler, w1).1.w < 1280.0,
        "the layout applies once the new window committed"
    );
    assert!(
        z(&scene, &reconciler, w2) < z(&scene, &reconciler, w1),
        "below the old window while that moves away"
    );
    let _ = run_frames(&mut scene, &mut reconciler, &wm, (w1, w2), t, 90);
    assert_eq!(
        z(&scene, &reconciler, w2),
        z(&scene, &reconciler, w1),
        "its normal height once the old window arrived"
    );
    assert!(!reconciler.settle.has_below());
}

/// A floating window that is hidden (the scratchpad) fades out with its ring, not without it.
#[test]
fn a_hidden_window_fades_out_with_its_ring() {
    let mut wm = WmState::new();
    wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
    let mut scene = SceneGraph::new();
    let mut reconciler = settle_rig();
    // A ring needs a choice of windows.
    let (tile, _) = wm.open_window("tile", "app");
    reconciler.reconcile(&wm, &mut scene, 0);
    commit(&mut scene, &reconciler, tile, 1, 1280);
    let (w, _) = wm.open_window("loose", "app");
    let (_, res) = wm.run_commands("floating enable");
    assert!(res.iter().all(Result::is_ok));
    reconciler.reconcile(&wm, &mut scene, 16);
    commit(&mut scene, &reconciler, w, 2, 640);
    let t = run_frames(&mut scene, &mut reconciler, &wm, (tile, tile), 32, 60);
    let border = reconciler.border_node_for_window(w).unwrap();
    let ring = scene.get(border).unwrap();
    assert!(ring.visible);
    let ring = ring.local_rect;

    let (_, res) = wm.run_commands("move scratchpad");
    assert!(res.iter().all(Result::is_ok));
    reconciler.reconcile(&wm, &mut scene, t);
    reconciler.reconcile(&wm, &mut scene, t + 60);
    let ghost = &reconciler.closing_windows[0];
    assert_eq!(ghost.source_window, Some(w));
    let group = scene.get(ghost.group_node).unwrap();
    assert!(group.opacity > 0.05 && group.opacity < 0.95);
    let shown = scene.collect_paint_order();
    let of_ghost = |outline: bool| {
        shown.iter().find(|n| {
            group.children.contains(&n.id)
                && matches!(n.kind, SceneNodeKind::HaloOutline { .. }) == outline
                && matches!(
                    n.kind,
                    SceneNodeKind::HaloOutline { .. } | SceneNodeKind::SurfaceInstance { .. }
                )
        })
    };
    let (drawn, content) = (of_ghost(true).expect("a ring"), of_ghost(false).unwrap());
    assert_eq!(drawn.opacity, content.opacity);
    assert_eq!(drawn.local_rect, ring);
}

/// Another tab shows in one frame: nothing of the old one stays, and nothing fades.
#[test]
fn another_tab_shows_in_one_frame() {
    let mut wm = WmState::new();
    wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
    let mut scene = SceneGraph::new();
    let mut reconciler = settle_rig();
    let (w1, _) = wm.open_window("one", "app");
    let (_, res) = wm.run_commands("layout tabbed");
    assert!(res.iter().all(Result::is_ok));
    reconciler.reconcile(&wm, &mut scene, 0);
    commit(&mut scene, &reconciler, w1, 1, 1280);
    // Both have opened: the first time a window shows, it fades in.
    let t = run_frames(&mut scene, &mut reconciler, &wm, (w1, w1), 16, 60);
    let (w2, _) = wm.open_window("two", "app");
    reconciler.reconcile(&wm, &mut scene, t);
    commit(&mut scene, &reconciler, w2, 2, 1280);
    let t = run_frames(&mut scene, &mut reconciler, &wm, (w1, w2), t + 16, 60);
    assert!(group_of(&scene, &reconciler, w2).0);

    wm.apply(WmCommand::FocusWindow(w1));
    reconciler.reconcile(&wm, &mut scene, t);
    assert!(group_of(&scene, &reconciler, w1).0 && !group_of(&scene, &reconciler, w2).0);
    assert!(reconciler.closing_windows.is_empty());
    let group = reconciler.window_nodes[&w1].group_node;
    assert_eq!(scene.get(group).unwrap().opacity, 1.0);
}

/// Two tabs that have opened, `w2` in front. Returns the time after.
fn two_tabs(
    wm: &mut WmState,
    scene: &mut SceneGraph,
    reconciler: &mut LookRig,
) -> (WindowId, WindowId, u64) {
    wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
    let (w1, _) = wm.open_window("one", "app");
    run(wm, "layout tabbed");
    reconciler.reconcile(wm, scene, 0);
    commit(scene, reconciler, w1, 1, 1280);
    let t = run_frames(scene, reconciler, wm, (w1, w1), 16, 60);
    let (w2, _) = wm.open_window("two", "app");
    reconciler.reconcile(wm, scene, t);
    commit(scene, reconciler, w2, 2, 1280);
    let t = run_frames(scene, reconciler, wm, (w1, w2), t + 16, 60);
    (w1, w2, t)
}

fn run(wm: &mut WmState, command: &str) {
    let (_, res) = wm.run_commands(command);
    assert!(res.iter().all(Result::is_ok), "{command}: {res:?}");
}

/// The frame of `w` as it is drawn, without the scale it opens with.
fn frame_of(scene: &SceneGraph, reconciler: &LookRig, w: WindowId) -> Rect {
    let group = reconciler.window_nodes[&w].group_node;
    scene.frame(group).unwrap().rect()
}

/// A window behind a tab that gets a tile fades in there. The one that showed glides to its own.
#[test]
fn a_hidden_tab_appears_in_its_tile() {
    for held in [false, true] {
        let mut wm = WmState::new();
        let mut scene = SceneGraph::new();
        let mut reconciler = settle_rig();
        let (w1, w2, mut t) = two_tabs(&mut wm, &mut scene, &mut reconciler);
        let tab = frame_of(&scene, &reconciler, w2);

        run(&mut wm, "layout splith");
        if held {
            // The clients have not drawn their tiles: the old layout stays whole.
            reconciler.held = BTreeSet::from([w1, w2]);
            for _ in 0..3 {
                reconciler.reconcile(&wm, &mut scene, t);
                assert!(!group_of(&scene, &reconciler, w1).0, "still behind the tab");
                assert!(group_of(&scene, &reconciler, w2).0);
                assert_eq!(frame_of(&scene, &reconciler, w2), tab);
                scene.tick(1.0 / 60.0);
                t += 16;
            }
            reconciler.held.clear();
        }
        let tile = wm.window_rect(w1).unwrap();
        let group = reconciler.window_nodes[&w1].group_node;
        let (mut faded, mut last) = (false, 0.0);
        for frame in 0..60 {
            reconciler.reconcile(&wm, &mut scene, t);
            assert!(group_of(&scene, &reconciler, w1).0);
            assert!(
                frame_of(&scene, &reconciler, w1).approx_eq(tile, 0.5),
                "it never moves"
            );
            assert!(!reconciler.resize_crossfades.contains_key(&w1));
            let opacity = scene.get(group).unwrap().opacity;
            assert!(opacity >= last, "held {held}, frame {frame}");
            faded |= opacity > 0.05 && opacity < 0.95;
            last = opacity;
            let other = frame_of(&scene, &reconciler, w2);
            if frame == 2 {
                let goal = wm.window_rect(w2).unwrap();
                assert!(!other.approx_eq(goal, 1.0) && !other.approx_eq(tab, 1.0));
            }
            let over = other.intersection(tile).is_some_and(|i| i.w > 1.0);
            let z = |w| scene.get(reconciler.window_nodes[&w].group_node).unwrap();
            assert!(!over || z(w1).z_index < z(w2).z_index, "frame {frame}");
            scene.tick(1.0 / 60.0);
            t += 16;
        }
        assert!(faded && last == 1.0, "held {held}");
        assert!(!reconciler.settle.has_below());
    }
}

/// The way back: it fades out in its tile, and only the one in front glides.
#[test]
fn a_tile_that_goes_behind_a_tab_disappears_where_it_is() {
    for held in [false, true] {
        let mut wm = WmState::new();
        let mut scene = SceneGraph::new();
        let mut reconciler = settle_rig();
        let (w1, w2, t) = two_tabs(&mut wm, &mut scene, &mut reconciler);
        run(&mut wm, "layout splith");
        let mut t = run_frames(&mut scene, &mut reconciler, &wm, (w1, w1), t, 90);
        let tile = frame_of(&scene, &reconciler, w1);
        let other = frame_of(&scene, &reconciler, w2);

        run(&mut wm, "layout tabbed");
        if held {
            reconciler.held = BTreeSet::from([w1, w2]);
            for _ in 0..3 {
                reconciler.reconcile(&wm, &mut scene, t);
                assert!(group_of(&scene, &reconciler, w1).0, "the old layout stays");
                assert_eq!(frame_of(&scene, &reconciler, w1), tile);
                let group = reconciler.window_nodes[&w1].group_node;
                assert_eq!(scene.get(group).unwrap().opacity, 1.0);
                assert_eq!(frame_of(&scene, &reconciler, w2), other);
                assert!(reconciler.closing_windows.is_empty());
                scene.tick(1.0 / 60.0);
                t += 16;
            }
            reconciler.held.clear();
        }
        reconciler.reconcile(&wm, &mut scene, t);
        assert!(!group_of(&scene, &reconciler, w1).0);
        scene.tick(1.0 / 60.0);
        reconciler.reconcile(&wm, &mut scene, t + 60);
        let [ghost] = &reconciler.closing_windows[..] else {
            panic!("held {held}: one picture fades out");
        };
        assert_eq!(ghost.source_window, Some(w1));
        assert_eq!(scene.frame(ghost.group_node).unwrap().rect(), tile);
        let drawn = scene.get(ghost.group_node).unwrap();
        assert!(drawn.opacity > 0.05 && drawn.opacity < 0.95);
        let front = scene.get(reconciler.window_nodes[&w2].group_node).unwrap();
        assert!(drawn.z_index < front.z_index);
        assert!(scene.frame_moves(reconciler.window_nodes[&w2].group_node));
        reconciler.reconcile(&wm, &mut scene, t + 1000);
        assert!(reconciler.closing_windows.is_empty());
    }
}

/// Windows hide in 200 ms here.
fn hiding_rig() -> (WmState, SceneGraph, LookRig, WindowId, u64) {
    let (mut wm, mut scene) = (WmState::new(), SceneGraph::new());
    let mut reconciler = settle_rig();
    reconciler.config.animation_duration_ms = 300.0;
    let (w1, _, t) = two_tabs(&mut wm, &mut scene, &mut reconciler);
    (wm, scene, reconciler, w1, t)
}

/// How large `w` is drawn and how much of it shows: the window, or the picture of it that hides.
fn shown_as(scene: &SceneGraph, reconciler: &LookRig, w: WindowId) -> (f32, f32) {
    let group = reconciler.window_nodes[&w].group_node;
    let ghost = (reconciler.closing_windows.iter()).find(|c| c.source_window == Some(w));
    let visible = scene.get(group).unwrap().visible;
    assert!(!visible || ghost.is_none(), "it is drawn once");
    let drawn = if visible {
        Some(group)
    } else {
        ghost.map(|g| g.group_node)
    };
    drawn.map_or((0.92, 0.0), |id| {
        let n = scene.get(id).unwrap();
        (n.transform.cols[0][0], n.opacity)
    })
}

/// Run `command`, and see how `w` is drawn every 10 ms from then on, `frames` times. What the
/// reconciler holds waits for its clients first.
fn watch(
    (wm, scene, reconciler): (&mut WmState, &mut SceneGraph, &mut LookRig),
    w: WindowId,
    command: &str,
    t: &mut u64,
    frames: usize,
) -> Vec<(f32, f32)> {
    let before = shown_as(scene, reconciler, w);
    run(wm, command);
    if !reconciler.held.is_empty() {
        for _ in 0..5 {
            reconciler.reconcile(wm, scene, *t);
            assert_eq!(shown_as(scene, reconciler, w), before, "{command} waits");
            scene.tick(0.01);
            *t += 10;
        }
        reconciler.held.clear();
    }
    let mut seen = Vec::new();
    for _ in 0..frames {
        reconciler.reconcile(wm, scene, *t);
        seen.push(shown_as(scene, reconciler, w));
        scene.tick(0.01);
        *t += 10;
    }
    // The time of the last one.
    *t -= 10;
    seen
}

fn assert_same(a: &[(f32, f32)], b: impl Iterator<Item = (f32, f32)>, what: &str) {
    for (i, (a, b)) in a.iter().zip(b).enumerate() {
        let near = (a.0 - b.0).abs() < 2e-3 && (a.1 - b.1).abs() < 2e-3;
        assert!(near, "{what}, {} ms: {a:?} and {b:?}", i * 10);
    }
}

/// Behind a tab and out, into the scratchpad and out.
const HIDE_AND_SHOW: [(&str, &str, &str); 3] = [
    ("layout splith", "layout tabbed", "layout splith"),
    ("layout splitv", "layout stacking", "layout splitv"),
    (
        "[title=one] floating enable",
        "[title=one] move scratchpad",
        "[title=one] scratchpad show",
    ),
];

/// A window shows as it hides, backwards: as long, as large, and as much of it. So it does when the
/// layout first waits for the apps to draw their new sizes, as it does with real ones.
#[test]
fn a_window_shows_as_it_hides_backwards() {
    for ((first, hide, show), waits) in
        (HIDE_AND_SHOW.into_iter()).flat_map(|c| [(c, false), (c, true)])
    {
        let (mut wm, mut scene, mut reconciler, w1, mut t) = hiding_rig();
        // Of a floating window nothing waits when it comes and goes.
        let waits = waits && first.starts_with("layout");
        let mut at = |command, frames| {
            if waits {
                reconciler.held = reconciler.window_nodes.keys().copied().collect();
            }
            let rig = (&mut wm, &mut scene, &mut reconciler);
            let seen = watch(rig, w1, command, &mut t, frames);
            t += 10;
            seen
        };
        at(first, 90);
        let goes = at(hide, 90);
        let comes = at(show, 90);
        assert_eq!((goes[0], goes[20]), ((1.0, 1.0), (0.92, 0.0)), "{hide}");
        assert!(goes[10].1 > 0.3 && goes[10].1 < 0.9 && goes[10].0 < 1.0);
        let what = format!("{show}, waits: {waits}");
        assert_same(&comes[..=20], goes[..=20].iter().rev().copied(), &what);
        assert!(comes[20..].iter().all(|s| *s == (1.0, 1.0)), "{what}");
        assert!(reconciler.open_anims.is_empty() && reconciler.closing_windows.is_empty());
    }
}

/// Turned round on its way, it goes back the way it came, from where it is.
#[test]
fn a_window_that_hides_or_shows_turns_round_where_it_is() {
    for (first, hide, show) in HIDE_AND_SHOW {
        for (rest, away, back) in [(first, hide, show), (hide, show, hide)] {
            let (mut wm, mut scene, mut reconciler, w1, mut t) = hiding_rig();
            let mut at = |command, frames| {
                let rig = (&mut wm, &mut scene, &mut reconciler);
                watch(rig, w1, command, &mut t, frames)
            };
            if rest != first {
                at(first, 90);
            }
            at(rest, 90);
            let out = at(away, 11);
            // The pass that turns it is at the time of the last one.
            let home = at(back, 60);
            assert_same(&home, out.iter().rev().copied(), back);
            let end = if rest == hide { 0.0 } else { 1.0 };
            assert!(home[10..].iter().all(|s| s.1 == end), "{away}, {back}");
        }
    }
}

/// It hides in one place and shows in another: the picture of it fades out where it was.
#[test]
fn a_window_that_shows_elsewhere_does_not_take_its_picture_along() {
    let (mut wm, mut scene, mut reconciler, w1, t) = hiding_rig();
    run(&mut wm, "layout splith");
    let t = run_frames(&mut scene, &mut reconciler, &wm, (w1, w1), t, 90);
    let tile = frame_of(&scene, &reconciler, w1);
    run(&mut wm, "layout tabbed");
    reconciler.reconcile(&wm, &mut scene, t);
    run(&mut wm, "layout splitv");
    reconciler.reconcile(&wm, &mut scene, t + 100);
    let [ghost] = &reconciler.closing_windows[..] else {
        panic!("its picture goes on")
    };
    assert_eq!(scene.frame(ghost.group_node).unwrap().rect(), tile);
    assert!(scene.get(ghost.group_node).unwrap().opacity > 0.3);
    let group = scene.get(reconciler.window_nodes[&w1].group_node).unwrap();
    assert!(group.visible && group.opacity < 0.01);
    reconciler.reconcile(&wm, &mut scene, t + 210);
    assert!(reconciler.closing_windows.is_empty());
}

#[test]
fn a_window_shows_at_once_where_nothing_moves() {
    type Still = fn(&mut ReconcilerConfig);
    let stills: [Still; 3] = [
        |c| c.animate_layout = false,
        |c| c.animation_duration_ms = 0.0,
        |c| c.edge.settings.animation.close = Some(poise_types::MotionTime(0.0)),
    ];
    for (n, still) in stills.into_iter().enumerate() {
        for (first, hide, show) in HIDE_AND_SHOW {
            let (mut wm, mut scene, mut reconciler, w1, mut t) = hiding_rig();
            still(&mut reconciler.config);
            for (command, opacity) in [(first, 1.0), (hide, 0.0), (show, 1.0)] {
                let rig = (&mut wm, &mut scene, &mut reconciler);
                // The first frame of `first` still opens nothing.
                let seen = watch(rig, w1, command, &mut t, 3);
                assert!(
                    seen.iter().all(|s| s.1 == opacity),
                    "{n}, {command}: {seen:?}"
                );
                t += 10;
            }
        }
    }
}

/// Turned off on its way, it is there at once.
#[test]
fn a_window_that_shows_is_there_once_animations_stop() {
    let (mut wm, mut scene, mut reconciler, w1, mut t) = hiding_rig();
    let rig = (&mut wm, &mut scene, &mut reconciler);
    let seen = watch(rig, w1, "layout splith", &mut t, 6);
    assert!(seen[5].1 < 0.9);
    reconciler.config.animate_layout = false;
    reconciler.reconcile(&wm, &mut scene, t + 10);
    assert_eq!(shown_as(&scene, &reconciler, w1), (1.0, 1.0));
    assert!(reconciler.open_anims.is_empty());
}

/// A workspace that comes into sight shows what is on it, it does not open it again.
#[test]
fn a_floating_window_does_not_open_again_with_its_workspace() {
    let (mut wm, mut scene, mut reconciler, w1, mut t) = hiding_rig();
    for command in ["[title=one] floating enable", "workspace 2", "workspace 1"] {
        run(&mut wm, command);
        for _ in 0..90 {
            reconciler.reconcile(&wm, &mut scene, t);
            assert!(
                reconciler.open_anims.is_empty() || command.contains("floating"),
                "{command}"
            );
            scene.tick(0.01);
            t += 10;
        }
    }
    assert_eq!(shown_as(&scene, &reconciler, w1), (1.0, 1.0));
}

#[test]
fn a_new_window_that_never_commits_applies_the_layout_after_the_timeout() {
    let mut wm = WmState::new();
    wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
    let mut scene = SceneGraph::new();
    let mut reconciler = settle_rig();
    let (w1, _) = wm.open_window("one", "app");
    reconciler.reconcile(&wm, &mut scene, 0);
    commit(&mut scene, &reconciler, w1, 1, 1280);
    let t = run_frames(&mut scene, &mut reconciler, &wm, (w1, w1), 16, 60);

    let (w2, _) = wm.open_window("two", "app");
    let start = t;
    let t = run_frames(&mut scene, &mut reconciler, &wm, (w1, w2), t, 10);
    assert!(t - start < crate::settle::SETTLE_TIMEOUT_MS);
    assert!(!group_of(&scene, &reconciler, w2).0);
    assert!(group_of(&scene, &reconciler, w1).1.w > 1279.0);
    let _ = run_frames(&mut scene, &mut reconciler, &wm, (w1, w2), t, 80);
    assert!(
        group_of(&scene, &reconciler, w1)
            .1
            .approx_eq(Rect::new(0.0, 0.0, 640.0, 720.0), 0.5),
        "the layout applied after the timeout"
    );
    assert!(group_of(&scene, &reconciler, w2).0, "its frame shows");
    assert!(!reconciler.is_settling());
}

#[test]
fn a_window_that_opens_on_a_hidden_space_stops_settling() {
    let mut wm = WmState::new();
    wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
    let mut scene = SceneGraph::new();
    let mut reconciler = settle_rig();
    let (w1, _) = wm.open_window("one", "app");
    reconciler.reconcile(&wm, &mut scene, 0);
    commit(&mut scene, &reconciler, w1, 1, 1280);
    wm.apply(WmCommand::FocusWorkspace("2".into()));
    let (w2, _) = wm.open_window("two", "app");
    wm.apply(WmCommand::FocusWorkspace("1".into()));
    let t = run_frames(&mut scene, &mut reconciler, &wm, (w1, w2), 16, 5);
    assert!(reconciler.is_settling(), "waits for its buffer first");
    commit(&mut scene, &reconciler, w2, 2, 1280);
    let _ = run_frames(&mut scene, &mut reconciler, &wm, (w1, w2), t, 2);
    assert!(
        !reconciler.is_settling(),
        "a committed window on a hidden space must not keep the loop awake"
    );
}

#[test]
fn without_a_settle_timeout_new_windows_draw_at_once() {
    let mut wm = WmState::new();
    wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
    let mut scene = SceneGraph::new();
    let mut reconciler = LookRig::new(ReconcilerConfig::default());
    let (w1, _) = wm.open_window("one", "app");
    reconciler.reconcile(&wm, &mut scene, 0);
    assert!(group_of(&scene, &reconciler, w1).0);
    assert!(!reconciler.is_settling());
}

/// A drag step that writes one window alone leaves the scene as a full pass does, node for
/// node, also with a tag on the window.
#[test]
fn moving_the_held_window_alone_draws_what_a_full_pass_draws() {
    let mut wm = WmState::new();
    wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
    let mut windows = Vec::new();
    for _ in 0..3 {
        let (w, _) = wm.open_window("w", "app");
        wm.run_commands("floating enable");
        windows.push(w);
    }
    let held = windows[2];
    wm.annotate_window(
        held,
        AgentAnnotation {
            badge: Some("AI".into()),
            status: Some("done".into()),
            owner: Some("claude".into()),
            ..AgentAnnotation::default()
        },
    );
    let config = ReconcilerConfig {
        border_width: 3.0,
        corner_radius: 10.0,
        edge: EdgeStyle {
            shadows: true,
            ..EdgeStyle::default()
        },
        ..ReconcilerConfig::default()
    };
    let (mut cheap, mut full) = (LookRig::new(config.clone()), LookRig::new(config));
    let (mut scene, mut whole) = (SceneGraph::new(), SceneGraph::new());
    let mut now = 0;
    let mut both = |wm: &WmState, cheap: &mut LookRig, scene: &mut SceneGraph, frames: u32| {
        for _ in 0..frames {
            now += 16;
            cheap.draw(wm, scene, now, 1.0 / 60.0);
            full.draw_full(wm, &mut whole, now, 1.0 / 60.0);
        }
        let rects = |look: &SceneReconciler, scene: &SceneGraph| {
            let mut all = Vec::new();
            for nodes in look.window_nodes.values() {
                let mut stack = vec![nodes.group_node];
                while let Some(id) = stack.pop() {
                    let n = scene.get(id).expect("node");
                    all.push((n.local_rect, n.visible, n.z_index, scene.rect_moves(id)));
                    stack.extend(n.children.iter().copied());
                }
            }
            all
        };
        assert_eq!(rects(cheap, scene), rects(&full, &whole));
    };
    // Everything opened, and at rest.
    both(&wm, &mut cheap, &mut scene, 120);

    let start = wm.begin_floating_drag(held).expect("floats");
    let at = |x: f32, y: f32| Rect::new(start.x + x, start.y + y, start.w, start.h);
    wm.update_floating_drag(held, at(1.0, 0.0));
    // The window is lifted at first, which takes full passes.
    both(&wm, &mut cheap, &mut scene, 30);
    for step in 1_u8..30 {
        let from = cheap.cache.builds();
        // Two motions before the frame count as one move.
        wm.update_floating_drag(held, at(f32::from(step) * 3.0, 0.0));
        wm.update_floating_drag(held, at(f32::from(step) * 5.0, f32::from(step) * 2.0));
        let _ = scene.commit_damage_diff();
        let patches = scene.paint_order_patches();
        assert!(
            cheap.move_held(&wm, &mut scene, from, u64::from(step)),
            "step {step} moves one window"
        );
        // The paint order follows by a patch where the window's nodes are, not a walk.
        let _ = scene.commit_damage_diff();
        assert_eq!(
            scene.paint_order_patches(),
            patches + 1,
            "step {step} patches the paint order"
        );
        both(&wm, &mut cheap, &mut scene, 1);
    }

    // A new size, and another build than the one drawn, need the full pass.
    let from = cheap.cache.builds();
    assert!(!cheap.move_held(&wm, &mut scene, from, 0), "nothing moved");
    wm.update_floating_drag(held, at(200.0, 60.0));
    assert!(!cheap.move_held(&wm, &mut scene, from - 1, 0), "not drawn");
    let grown = Rect::new(start.x, start.y, start.w + 40.0, start.h);
    wm.update_floating_drag(held, grown);
    assert!(!cheap.move_held(&wm, &mut scene, from, 0), "a resize");
    both(&wm, &mut cheap, &mut scene, 60);
}

/// The kept surface facts are what the surfaces say, after any change in any order: buffers
/// that come and go, subsurfaces, windows bound to other surfaces.
#[test]
fn kept_surface_facts_follow_every_surface_change() {
    let mut state = 0x2545_f491_4f6c_dd1d_u64;
    let mut next = move |n: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state % n
    };
    let mut look = SceneReconciler::new(ReconcilerConfig::default());
    let mut scene = SceneGraph::new();
    let surfaces: Vec<SurfaceId> = (0..8).map(|_| scene.surfaces.create_surface()).collect();
    let mut buffer = 0;
    let mut kept = 0;
    for step in 0..2000 {
        let sid = surfaces[next(8) as usize];
        match next(7) {
            0 => look.bind_surface(WindowId(next(5)), sid),
            1 => look.unbind_surface(WindowId(next(5))),
            2 | 3 => {
                buffer += 1;
                scene.surfaces.commit_buffer(
                    sid,
                    Some(poise_scene::BufferHandle {
                        id: buffer,
                        width: 10,
                        height: 10,
                        opaque: true,
                        generation: 1,
                        turn: OutputTransform::Normal,
                    }),
                    vec![],
                );
            }
            4 => scene.surfaces.clear_buffers(sid),
            5 => {
                let child = surfaces[next(8) as usize];
                let children = if next(2) == 0 { vec![] } else { vec![child] };
                scene.surfaces.set_subsurfaces(sid, children);
            }
            // Nothing changes: the kept value answers.
            _ => kept += 1,
        }
        assert_eq!(
            look.surface_facts(&scene),
            look.surface_facts_anew(&scene),
            "step {step}"
        );
        // Asked twice, as the engine does.
        assert_eq!(look.surface_facts(&scene), look.surface_facts_anew(&scene));
    }
    assert!(kept > 100);
}

/// Two tiles beside each other, drawn and at rest.
fn two_tiles(engine: Option<&str>) -> (WmState, WindowId, WindowId, LookRig, SceneGraph, u64) {
    let mut wm = WmState::new();
    wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
    if let Some(engine) = engine {
        wm.run_commands(&format!("poise_engine {engine}"));
    }
    let (w1, _) = wm.open_window("one", "app");
    let (w2, _) = wm.open_window("two", "app");
    let mut fx = LookRig::new(ReconcilerConfig {
        corner_radius: 10.0,
        ..ReconcilerConfig::default()
    });
    let mut scene = SceneGraph::new();
    let mut now = 0;
    for _ in 0..200 {
        now += 8;
        fx.draw(&wm, &mut scene, now, 0.008);
    }
    (wm, w1, w2, fx, scene, now)
}

/// Where the window is drawn on screen.
fn drawn(fx: &LookRig, scene: &SceneGraph, window: WindowId) -> Rect {
    let group = fx.look.group_node_for_window(window).expect("group");
    scene.world_bounds(group).expect("bounds")
}

/// The point of the window that the pointer has it by is under the pointer in every frame,
/// while the copy gets small around it; and when it is let go or given back, on a strip as
/// anywhere, no frame shows it jump.
#[test]
fn a_carried_tile_is_under_the_pointer_and_goes_on_from_there() {
    for engine in [None, Some("scrolling")] {
        for drop in [true, false] {
            let (mut wm, w1, w2, mut fx, mut scene, mut now) = two_tiles(engine);
            let start = drawn(&fx, &scene, w2);
            // A quarter into the window.
            let from = Point::new(start.x + start.w / 4.0, start.y + start.h / 4.0);
            assert!(wm.begin_tiled_drag(w2, from), "{engine:?}");
            let goal = drawn(&fx, &scene, w1).center();
            let mut last = start;
            for step in 0..=60_u8 {
                let t = f32::from(step) / 60.0;
                let at = Point::new(
                    (from.x + (goal.x - from.x) * t).round(),
                    (from.y + (goal.y - from.y) * t).round(),
                );
                wm.carry_tile(at);
                now += 8;
                fx.draw(&wm, &mut scene, now, 0.008);
                last = drawn(&fx, &scene, w2);
                let held = Point::new(last.x + last.w / 4.0, last.y + last.h / 4.0);
                assert!(
                    (held.x - at.x).abs() < 0.6 && (held.y - at.y).abs() < 0.6,
                    "{engine:?} step {step}: {held:?} for {at:?}"
                );
            }
            assert!((last.w / start.w - 0.55).abs() < 0.03, "a small copy");
            assert_eq!(
                drawn(&fx, &scene, w1).size(),
                start.size(),
                "the other stays"
            );

            if drop {
                assert!(!wm.end_tiled_drag().is_empty(), "it lands");
            } else {
                wm.cancel_tiled_drag();
            }
            // The engine waits for the clients for some frames.
            fx.held = if drop {
                BTreeSet::from([w1, w2])
            } else {
                BTreeSet::new()
            };
            let mut before = last;
            for frame in 0..400 {
                if frame == 4 {
                    fx.held.clear();
                }
                now += 8;
                fx.draw(&wm, &mut scene, now, 0.008);
                let is = drawn(&fx, &scene, w2);
                let (a, b) = (before.center(), is.center());
                let step = (a.x - b.x).hypot(a.y - b.y);
                assert!(
                    step < 90.0,
                    "{engine:?} {drop} frame {frame}: jumped {step}"
                );
                before = is;
            }
            let rest = if drop { fx.content_of(&wm, w2) } else { start };
            let (a, b) = (before.center(), rest.center());
            let scroll = engine.is_some() && drop;
            assert!(scroll || (a.x - b.x).abs() < 1.0, "{before:?} {rest:?}");
            let nodes = fx.look.window_nodes[&w2];
            assert!(!nodes.loose, "at rest again");
            assert!(!fx.look.edge.running() && !scene.has_active_animations());
            assert_eq!(fx.look.edge.preview_groups().count(), 0);
        }
    }
}

/// A step of the drag writes the view of the copy alone, and that is what a full pass draws.
/// Held still, nothing runs.
#[test]
fn a_step_with_a_carried_tile_draws_what_a_full_pass_draws() {
    let (mut wm, w1, w2, mut cheap, mut scene, mut now) = two_tiles(None);
    let (_, _, _, mut full, mut whole, _) = two_tiles(None);
    let from = drawn(&cheap, &scene, w2).center();
    assert!(wm.begin_tiled_drag(w2, from));
    let on = drawn(&cheap, &scene, w1).center();
    wm.carry_tile(on);
    let bounds = |look: &SceneReconciler, scene: &SceneGraph| {
        let nodes = look.window_nodes[&w2];
        [nodes.group_node, nodes.surface_node, nodes.shadow_node]
            .map(|id| scene.world_bounds(id).expect("bounds"))
    };
    for _ in 0..200 {
        now += 8;
        cheap.draw(&wm, &mut scene, now, 0.008);
        full.draw_full(&wm, &mut whole, now, 0.008);
    }
    assert!(!cheap.look.edge.running() && !scene.has_active_animations());
    for step in 1..30_u8 {
        let from = cheap.cache.builds();
        wm.carry_tile(Point::new(on.x + f32::from(step), on.y));
        now += 8;
        assert!(cheap.move_held(&wm, &mut scene, from, now), "step {step}");
        cheap.draw(&wm, &mut scene, now, 0.008);
        full.draw_full(&wm, &mut whole, now, 0.008);
        assert_eq!(bounds(&cheap.look, &scene), bounds(&full.look, &whole));
    }
    // Another target needs the preview drawn as well.
    let from = cheap.cache.builds();
    wm.carry_tile(Point::new(3.0, on.y));
    assert!(!cheap.move_held(&wm, &mut scene, from, now));
}

/// The desktop turns light while a tile is carried: the copy, its place and where it would
/// land fade like the rest, on a window as on a strip of tabs, also while the pointer moves,
/// and end as if the desktop had been light all along.
#[test]
fn a_tile_carried_through_a_change_of_colours_takes_the_new_ones() {
    let light = {
        let mut titles = TitleBars::default();
        titles.focused.child_border = Srgba::new(0.1, 0.3, 0.2, 1.0);
        titles.unfocused.child_border = Srgba::new(0.9, 0.9, 0.9, 1.0);
        titles
    };
    let kinds = |scene: &SceneGraph, from: SceneNodeId| {
        let (mut found, mut next) = (Vec::new(), vec![from]);
        while let Some(id) = next.pop() {
            let node = scene.get(id).expect("node");
            next.extend(node.children.iter().copied());
            found.push(node.kind.clone());
        }
        found
    };
    let parts = |rig: &LookRig, scene: &SceneGraph, window: WindowId| {
        let copy = rig.look.window_nodes[&window].group_node;
        let previews = rig.look.edge.preview_groups();
        let groups = previews.chain([copy]);
        groups.map(|id| kinds(scene, id)).collect::<Vec<_>>()
    };
    // On the window at the left, and on the strip of tabs at the right.
    for (at, target, drawn) in [
        (Point::new(320.0, 360.0), PreviewKind::Drop, 3),
        // Its title there as well.
        (Point::new(700.0, 10.0), PreviewKind::DropTitle, 4),
    ] {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        wm.open_window("left", "app");
        wm.open_window("tab", "app");
        wm.run_commands("splith; layout tabbed");
        let (carried, _) = wm.open_window("carried", "app");
        let rig = |titles: TitleBars| {
            LookRig::new(ReconcilerConfig {
                corner_radius: 10.0,
                titles: Some(titles),
                ..ReconcilerConfig::default()
            })
        };
        let (mut fx, mut scene) = (rig(TitleBars::default()), SceneGraph::new());
        let (mut other, mut whole) = (rig(light), SceneGraph::new());
        let mut now = 0;
        fx.draw(&wm, &mut scene, now, 0.008);
        other.draw(&wm, &mut whole, now, 0.008);
        assert!(wm.begin_tiled_drag(carried, Point::new(960.0, 400.0)));
        wm.carry_tile(at);
        for _ in 0..200 {
            now += 8;
            fx.draw(&wm, &mut scene, now, 0.008);
            other.draw(&wm, &mut whole, now, 0.008);
        }
        let (dark, wanted) = (parts(&fx, &scene, carried), parts(&other, &whole, carried));
        assert_eq!(
            dark.len(),
            drawn,
            "{target:?}: a well, a target and the copy"
        );
        fx.look.config.titles = Some(light);
        for step in 0..100_u8 {
            let from = fx.cache.builds();
            now += 8;
            if step % 2 == 1 {
                wm.carry_tile(Point::new(at.x + f32::from(step % 3), at.y));
                fx.move_held(&wm, &mut scene, from, now);
            }
            fx.draw(&wm, &mut scene, now, 0.008);
            if step == 25 {
                let half = parts(&fx, &scene, carried);
                for (i, half) in half.iter().enumerate() {
                    assert_ne!(half, &dark[i], "{target:?} {i} has not begun");
                    assert_ne!(half, &wanted[i], "{target:?} {i} does not fade");
                }
            }
        }
        assert_eq!(parts(&fx, &scene, carried), wanted, "{target:?}");
        assert!(!fx.look.edge.running() && !scene.has_active_animations());
    }
}

/// The copy is above the preview, that is above the tiles, and the well is below them.
#[test]
fn the_preview_of_a_drop_is_below_the_copy_and_the_well_below_the_tiles() {
    let (mut wm, w1, w2, mut fx, mut scene, mut now) = two_tiles(None);
    assert!(wm.begin_tiled_drag(w2, drawn(&fx, &scene, w2).center()));
    wm.carry_tile(drawn(&fx, &scene, w1).center());
    for _ in 0..200 {
        now += 8;
        fx.draw(&wm, &mut scene, now, 0.008);
    }
    let z = |id| scene.get(id).expect("node").z_index;
    let copy = z(fx.look.window_nodes[&w2].group_node);
    let tile = z(fx.look.window_nodes[&w1].group_node);
    let previews: Vec<_> = fx.look.edge.preview_groups().collect();
    let [well, drop] = previews[..] else {
        panic!("a well and a target: {previews:?}")
    };
    assert!(z(well) < tile && tile < z(drop) && z(drop) < copy);
    let rect = |id| scene.get(id).expect("node").local_rect;
    assert_eq!(rect(well), drawn_rest(&wm, w2));
    assert_eq!(
        rect(drop),
        wm.tiled_drag()
            .and_then(|d| d.landing())
            .expect("lands")
            .1
            .rect
    );
}

fn drawn_rest(wm: &WmState, window: WindowId) -> Rect {
    wm.window_rect(window).expect("rect")
}

/// Whatever the frame rate, the last step of the way to fullscreen and back is drawn: a full
/// pass afterwards has nothing to add, and no line or round corner is left on what is fullscreen.
#[test]
fn the_way_to_fullscreen_and_back_ends_in_full() {
    for dt_ms in [4, 8, 16, 33, 50, 80, 120, 200] {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (window, _) = wm.open_window("a", "a");
        wm.open_window("b", "b");
        wm.run_commands(r#"[app_id="a"] focus"#);
        let mut fx = LookRig::new(ReconcilerConfig {
            corner_radius: 16.0,
            animate_layout: true,
            titles: Some(TitleBars::default()),
            ..ReconcilerConfig::default()
        });
        let mut scene = SceneGraph::new();
        let mut now = 1000;
        let mut settle = |wm: &WmState, fx: &mut LookRig, scene: &mut SceneGraph| {
            for _ in 0..(4000 / dt_ms) {
                now += dt_ms;
                fx.draw(wm, scene, now, dt_ms as f32 / 1000.0);
            }
            assert!(!fx.look.has_active_visual_effects(), "{dt_ms} ms: at rest");
            fx.look.invalidate();
            fx.draw(wm, scene, now, 0.0)
        };
        settle(&wm, &mut fx, &mut scene);

        for (command, full) in [("fullscreen enable", true), ("fullscreen disable", false)] {
            let (_, res) = wm.run_commands(command);
            assert!(res.iter().all(Result::is_ok), "{command}");
            let missed = settle(&wm, &mut fx, &mut scene);
            assert_eq!(
                missed,
                [],
                "{dt_ms} ms, {command}: something was left undrawn"
            );
            if full {
                let group = fx.look.group_node_for_window(window).expect("drawn");
                let left: Vec<_> = scene
                    .get(group)
                    .expect("in the scene")
                    .children
                    .iter()
                    .filter_map(|&id| scene.get(id))
                    .filter(|n| n.visible && n.opacity > 0.0)
                    .filter(|n| {
                        n.clip.is_some() || matches!(n.kind, SceneNodeKind::HaloOutline { .. })
                    })
                    .collect();
                assert!(left.is_empty(), "{dt_ms} ms: {left:?}");
            }
        }
    }
}

/// A bar that is on its way when its window goes out of sight keeps nothing running.
#[test]
fn a_bar_on_its_way_stops_when_its_window_is_out_of_sight() {
    for (there, away) in [
        ("floating enable", "workspace 2"),
        ("floating enable", "move scratchpad"),
        ("floating disable", "workspace 2"),
        ("floating disable", "fullscreen enable"),
        ("poise_window_zoom 50", "workspace 2"),
    ] {
        let (mut wm, _, _, mut fx, mut scene, mut now) = two_tiles(None);
        if there != "floating enable" {
            wm.run_commands("floating enable");
        }
        let mut run = |wm: &WmState, frames: u32| {
            for _ in 0..frames {
                now += 8;
                fx.draw(wm, &mut scene, now, 0.008);
            }
            fx.look.edge.running() || scene.has_active_animations()
        };
        assert!(!run(&wm, 400));
        wm.run_commands(there);
        assert!(run(&wm, 4), "{there}: on its way");
        wm.run_commands(away);
        assert!(!run(&wm, 600), "{there}, then {away}");
    }
}

/// Where the middle of `w` is drawn, how large and how much of it: the window, or the picture of it
/// that hides.
fn drawn_at(scene: &SceneGraph, reconciler: &LookRig, w: WindowId) -> Option<(Point, f32, f32)> {
    let group = reconciler.window_nodes[&w].group_node;
    let ghost = (reconciler.closing_windows.iter()).find(|c| c.source_window == Some(w));
    let visible = scene.get(group).unwrap().visible;
    assert!(!visible || ghost.is_none(), "it is drawn once");
    let id = if visible { group } else { ghost?.group_node };
    let n = scene.get(id).unwrap();
    let c = n.local_rect.center();
    let m = n.transform.cols;
    let at = Point::new(m[0][0] * c.x + m[3][0], m[1][1] * c.y + m[3][1]);
    Some((at, m[0][0], n.opacity))
}

/// [`watch`] for [`drawn_at`].
fn fly(
    (wm, scene, reconciler): (&mut WmState, &mut SceneGraph, &mut LookRig),
    w: WindowId,
    command: &str,
    t: &mut u64,
    frames: usize,
) -> Vec<Option<(Point, f32, f32)>> {
    run(wm, command);
    (0..frames)
        .map(|_| {
            reconciler.reconcile(wm, scene, *t);
            let seen = drawn_at(scene, reconciler, w);
            scene.tick(0.01);
            *t += 10;
            seen
        })
        .collect()
}

/// With a panel that has a mark for it, a window goes there when it is put away, and comes out of it
/// the same way backwards.
#[test]
fn a_window_goes_to_its_mark_and_comes_out_of_it() {
    let (mut wm, mut scene, mut reconciler, w1, mut t) = hiding_rig();
    let id = wm.window_to_node[&w1].raw();
    let mut at = |command: &str, frames| {
        let rig = (&mut wm, &mut scene, &mut reconciler);
        fly(rig, w1, command, &mut t, frames)
    };
    at("[title=one] floating enable", 90);
    let home = at("nop", 1)[0].unwrap().0;
    // A panel that says where the next one goes, and none of its own for this one yet.
    at("poise_put_away_marks DP-1 100 690 24 24", 1);
    let goes = at("[title=one] move scratchpad", 60);
    let near = |a: Point, b: Point, px: f32| (a.x - b.x).abs() < px && (a.y - b.y).abs() < px;
    let (first, scale, alpha) = goes[0].unwrap();
    assert!(near(first, home, 0.5) && scale == 1.0 && alpha == 1.0);
    assert_eq!(goes.iter().flatten().count(), 30, "300 ms of 60 frames");
    let (last, scale, alpha) = goes[29].unwrap();
    assert!(near(last, Point::new(112.0, 702.0), 4.0), "{last:?}");
    assert!(scale < 0.06 && alpha < 0.05, "{scale} {alpha}");
    // Whole while the eye follows it, and always on the way.
    assert!(goes[15].unwrap().2 == 1.0);
    let ways = goes.iter().flatten().map(|(p, ..)| p.x);
    assert!(ways.clone().zip(ways.skip(1)).all(|(a, b)| b <= a));

    // Its own mark, where another one is next.
    at(
        &format!("poise_put_away_marks DP-1 400 690 24 24 {id} 100 690 24 24"),
        1,
    );
    let comes = at("[title=one] scratchpad show", 60);
    for i in 1..30 {
        let (a, b) = (goes[30 - i].unwrap(), comes[i].unwrap());
        assert!(near(a.0, b.0, 0.5), "{i}: {a:?} {b:?}");
        assert!((a.1 - b.1).abs() < 2e-3 && (a.2 - b.2).abs() < 2e-3);
    }
    assert_eq!(comes[31].unwrap(), (home, 1.0, 1.0));

    // Called back on its way, it turns round where it is.
    let goes = at("[title=one] move scratchpad", 15)[14].unwrap();
    let back = at("[title=one] scratchpad show", 60);
    let turned = back[0].unwrap();
    assert!(near(goes.0, turned.0, 40.0), "{goes:?} {turned:?}");
    assert_eq!(back[20].unwrap(), (home, 1.0, 1.0));

    // Without marks it fades in its place.
    at("poise_put_away_marks DP-1", 1);
    let fades = at("[title=one] move scratchpad", 10)[9].unwrap();
    assert!(near(fades.0, home, 0.5) && fades.1 > 0.9);
}

/// The title bar goes along, with all that is on it: the picture that hides has every part that the
/// window had, in the same place.
#[test]
fn the_title_bar_goes_with_a_window_that_hides() {
    let (mut wm, mut scene, mut reconciler, _, t) = hiding_rig();
    let metrics = reconciler.output_metrics(wm.outputs.keys().copied());
    wm.take_look_metrics(metrics.values().next().expect("one output"));
    let w = wm.fresh_window_id();
    let options = poise_wm::OpenWindowOptions {
        decoration: poise_shell::DecorationWish::Server,
        ..Default::default()
    };
    wm.open_window_with_options(w, "Title", "app", options);
    run(&mut wm, "floating enable");
    reconciler.reconcile(&wm, &mut scene, t);
    commit(&mut scene, &reconciler, w, 9, 640);
    let t = run_frames(&mut scene, &mut reconciler, &wm, (w, w), t + 16, 60);
    let parts = |scene: &SceneGraph, group| {
        let mut parts: Vec<String> = (scene.collect_paint_order().iter())
            .filter(|n| {
                let up = |id| scene.get(id).and_then(|n| n.parent);
                std::iter::successors(Some(n.id), |id| up(*id)).any(|id| id == group)
            })
            .filter(|n| {
                use SceneNodeKind::{HaloOutline, SolidRect, TextLabel};
                matches!(n.kind, SolidRect { color } if color.a > 0.0)
                    || matches!(n.kind, HaloOutline { .. } | TextLabel { .. })
            })
            .map(|n| format!("{:?} {:?} {}", n.kind, n.local_rect, n.opacity))
            .collect();
        parts.sort();
        parts
    };
    let window = parts(&scene, reconciler.window_nodes[&w].group_node);
    let titles = |parts: &[String]| parts.iter().filter(|p| p.contains("\"Title\"")).count();
    assert_eq!(titles(&window), 1, "{window:#?}");

    run(&mut wm, "move scratchpad");
    reconciler.reconcile(&wm, &mut scene, t);
    let ghost = parts(&scene, reconciler.closing_windows[0].group_node);
    let missing: Vec<_> = window.iter().filter(|p| !ghost.contains(p)).collect();
    assert!(
        missing.is_empty(),
        "{missing:#?}
{ghost:#?}"
    );
}

/// A window that closes on its way out of its mark closes there, not at its place.
#[test]
fn a_window_that_closes_on_its_way_stays_where_it_is() {
    let (mut wm, mut scene, mut reconciler, w1, mut t) = hiding_rig();
    for (command, frames) in [
        ("[title=one] floating enable", 90),
        ("poise_put_away_marks DP-1 100 690 24 24", 1),
        ("[title=one] move scratchpad", 60),
        ("[title=one] scratchpad show", 10),
    ] {
        let rig = (&mut wm, &mut scene, &mut reconciler);
        fly(rig, w1, command, &mut t, frames);
    }
    let group = reconciler.window_nodes[&w1].group_node;
    let before = scene.get(group).unwrap().transform;
    wm.close_window(w1);
    t -= 10;
    reconciler.reconcile(&wm, &mut scene, t);
    let after = scene.get(group).unwrap().transform;
    for i in 0..2 {
        let step = (after.cols[3][i] - before.cols[3][i]).abs();
        assert!(step < 40.0, "{before:?} {after:?}");
    }
}
