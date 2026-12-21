//! `Desktop` against what is drawn and told today: random command sequences run through the WM,
//! then the reconciler draws them and `DesktopCache` describes them. Both must agree on outer and
//! content rects, borders, title slots, what is visible, the order it is drawn in, and focus.
//!
//! In step 3b the reconciler draws from `Desktop`, and this test becomes its guard.

use std::collections::{BTreeMap, BTreeSet};

use poise_desktop::{
    Desktop, FrameKind, FrameMetrics, Item, ItemKey, LookMetrics, Motion, Shown, StyleOverrides,
};
use poise_look_fx::{AgentStatus, ReconcilerConfig, SceneReconciler};
use poise_math::{Rect, Size};
use poise_scene::{SceneGraph, SceneNodeKind, SpotlightConfig};
use poise_shell::{Edges, Focus, SizeRule};
use poise_types::{OutputId, WindowId};
use poise_wm::desktop::DesktopCache;
use poise_wm::{
    AgentAnnotation, FullscreenMode, HideEdgeBorders, NodeId, OpenWindowOptions, SmartBorders,
    SmartGaps, WmState,
};
use proptest::prelude::*;

/// Sway commands, and a few things that only the backend or a client does (`@...`). `%` is a
/// window picked by the test.
const STEPS: &[&str] = &[
    "@open",
    "@open",
    "@open",
    "@open-floating",
    "@open-dialog",
    "@close",
    "@annotate",
    "@unannotate",
    "@spotlight",
    "@drag",
    "@drag-end",
    "@title",
    "@output",
    "@tab-bar",
    "@settings",
    "@floating-border",
    "splith",
    "splitv",
    "layout tabbed",
    "layout stacking",
    "layout toggle split",
    "focus left",
    "focus right",
    "focus up",
    "focus down",
    "focus parent",
    "focus child",
    "[title=%] focus",
    "move left",
    "move right",
    "move up",
    "floating toggle",
    "fullscreen toggle",
    "fullscreen toggle global",
    "sticky toggle",
    "workspace 1",
    "workspace 2",
    "workspace 3",
    "move container to workspace 2",
    "move container to workspace 3",
    "move container to output right",
    "focus output right",
    "move scratchpad",
    "scratchpad show",
    "border none",
    "border pixel 3",
    "title_format \"[%title]\"",
    "hide_lone_tab toggle",
    "resize grow width 40 px",
    "resize shrink height 30 px",
    "mark m1",
    "gaps inner all set 6",
    "gaps inner all set 0",
    "gaps outer all set 4",
    "workspace_transform current 0.5 1 120 0",
    "workspace_transform current 1 1",
    "workspace_transform 2 0.4 0.8 -300 0",
    "workspace_transform 2 0.4 0 -300 0",
    "workspace_transform 2 1 1",
    "blur toggle",
    "shadows toggle",
    "poise_engine master-stack",
    "poise_engine manual-tree",
];

struct World {
    wm: WmState,
    windows: Vec<WindowId>,
    names: usize,
    annotated: BTreeSet<WindowId>,
    spotlight: BTreeSet<WindowId>,
    reconciler: SceneReconciler,
    scene: SceneGraph,
    cache: DesktopCache,
}

impl World {
    fn new() -> Self {
        let mut wm = WmState::new();
        wm.add_output("O0", Rect::new(0.0, 0.0, 1000.0, 600.0), 1.0);
        let config = ReconcilerConfig {
            animate_layout: false,
            ..ReconcilerConfig::default()
        };
        Self {
            wm,
            windows: Vec::new(),
            names: 0,
            annotated: BTreeSet::new(),
            spotlight: BTreeSet::new(),
            reconciler: SceneReconciler::new(config),
            scene: SceneGraph::new(),
            cache: DesktopCache::default(),
        }
    }

    fn pick(&self, pick: usize) -> Option<WindowId> {
        (!self.windows.is_empty()).then(|| self.windows[pick % self.windows.len()])
    }

    fn open(&mut self, options: OpenWindowOptions) -> WindowId {
        let name = format!("w{}", self.names);
        self.names += 1;
        let (window, _) = self.wm.open_window_with_options(&name, "app", options);
        self.windows.push(window);
        window
    }

    fn step(&mut self, step: &str, pick: usize) {
        let picked = self.pick(pick);
        let wm = &mut self.wm;
        match step {
            "@open" => {
                self.open(OpenWindowOptions::default());
            }
            "@open-floating" => {
                self.open(OpenWindowOptions {
                    floating: Some(true),
                    ..OpenWindowOptions::default()
                });
            }
            "@open-dialog" => {
                let parent = self.pick(pick);
                let dialog = self.open(OpenWindowOptions::default());
                if let Some(parent) = parent {
                    self.wm.set_transient_for(dialog, Some(parent));
                }
            }
            "@close" => {
                if let Some(window) = picked {
                    self.windows.retain(|w| *w != window);
                    self.annotated.remove(&window);
                    self.spotlight.remove(&window);
                    wm.close_window(window);
                }
            }
            "@annotate" | "@unannotate" => {
                if let Some(window) = picked {
                    let on = step == "@annotate";
                    let status = ["working", "done", "needs_approval"][pick % 3];
                    let annotation = AgentAnnotation {
                        status: on.then(|| status.to_string()),
                        ..AgentAnnotation::default()
                    };
                    self.wm.annotate_window(window, annotation);
                    if on {
                        self.annotated.insert(window);
                    } else {
                        self.annotated.remove(&window);
                    }
                }
            }
            "@spotlight" => {
                if let Some(window) = self.pick(pick)
                    && !self.spotlight.remove(&window)
                {
                    self.spotlight.insert(window);
                }
            }
            "@drag" => {
                if let Some(window) = picked {
                    match wm.begin_floating_drag(window) {
                        Some(start) => {
                            let to =
                                Rect::new(start.x + 25.0, start.y + 5.0, start.w + 10.0, start.h);
                            wm.update_floating_drag(window, to);
                        }
                        None => {
                            wm.end_floating_drag(window);
                        }
                    }
                }
            }
            "@drag-end" => {
                if let Some(window) = picked {
                    wm.end_floating_drag(window);
                }
            }
            "@title" => {
                if let Some(window) = picked {
                    let title = format!("title {pick}");
                    wm.update_window_metadata(window, Some(title), None);
                }
            }
            "@output" => {
                let right = OutputId(2);
                if wm.outputs.contains_key(&right) {
                    wm.remove_output(right);
                } else {
                    wm.add_output("O1", Rect::new(1000.0, 0.0, 800.0, 600.0), 1.0);
                }
            }
            "@tab-bar" => {
                let height = if wm.tab_bar_height > 0.0 { 0.0 } else { 26.0 };
                wm.set_tab_bar_height(height);
            }
            "@settings" => {
                wm.smart_borders =
                    [SmartBorders::Off, SmartBorders::On, SmartBorders::NoGaps][pick % 3];
                wm.hide_edge_borders = [
                    HideEdgeBorders::None,
                    HideEdgeBorders::Smart,
                    HideEdgeBorders::SmartNoGaps,
                ][pick / 3 % 3];
                wm.smart_gaps = [SmartGaps::Off, SmartGaps::On, SmartGaps::InverseOuter][pick % 3];
                wm.set_gaps(wm.inner_gap, wm.outer_gap);
            }
            "@floating-border" => {
                wm.floating_border_width = [None, Some(0.0), Some(5.0)][pick % 3];
            }
            command => {
                let name = picked
                    .and_then(|w| wm.window_to_node.get(&w))
                    .and_then(|n| wm.containers[n].as_leaf())
                    .map_or_else(|| "nothing".to_string(), |m| m.title.clone());
                let command = command.replace('%', &format!("\"^{name}$\""));
                let _ = wm.run_commands(&command);
            }
        }
    }

    fn metrics(&self) -> BTreeMap<OutputId, LookMetrics> {
        let mut metrics = LookMetrics::default();
        let frame = FrameMetrics {
            border: self.reconciler.config.border_width,
            ..FrameMetrics::default()
        };
        metrics.frames.insert(FrameKind::Normal, frame);
        self.wm
            .outputs
            .keys()
            .map(|&o| (o, metrics.clone()))
            .collect()
    }

    /// What the backend turns annotations and the spotlight into until step 6.
    fn styles(&self) -> BTreeMap<WindowId, StyleOverrides> {
        let annotated = self.wm.window_to_node.iter().filter_map(|(&w, n)| {
            let meta = self.wm.containers[n].as_leaf()?;
            AgentStatus::from_annotation(&meta.annotation).map(|_| w)
        });
        let mut styles: BTreeMap<WindowId, StyleOverrides> = BTreeMap::new();
        for window in annotated {
            styles.entry(window).or_default().min_border = Some(3.0);
        }
        for &window in &self.spotlight {
            styles.entry(window).or_default().raise = true;
        }
        styles
    }

    fn draw(&mut self) {
        self.reconciler.config.floating_border_width = self.wm.floating_border_width;
        self.reconciler.overlays_mut().spotlight = SpotlightConfig {
            enabled: !self.spotlight.is_empty(),
            focus_windows: self.spotlight.iter().copied().collect(),
            ..SpotlightConfig::default()
        };
        self.reconciler.reconcile(&self.wm, &mut self.scene, 0);
    }

    fn check(&mut self, history: &[String]) -> Result<(), TestCaseError> {
        self.draw();
        let metrics = self.metrics();
        let styles = self.styles();
        let fresh = DesktopCache::default()
            .desktop(&self.wm, &metrics, &styles)
            .clone();
        let cached = self.cache.desktop(&self.wm, &metrics, &styles).clone();
        prop_assert_eq!(
            without_motion(&cached),
            without_motion(&fresh),
            "cached and fresh differ after {:?}",
            history
        );
        let builds = self.cache.builds();
        self.cache.desktop(&self.wm, &metrics, &styles);
        prop_assert_eq!(self.cache.builds(), builds, "an idle desktop was made anew");

        let context = format!("after {history:?}");
        compare(
            &self.wm,
            &self.reconciler,
            &self.scene,
            &fresh,
            &metrics,
            &context,
        )
    }
}

fn without_motion(desktop: &Desktop) -> Desktop {
    let mut desktop = desktop.clone();
    for space in &mut desktop.spaces {
        space.view.motion = Motion::Jump;
    }
    for item in &mut desktop.items {
        match item {
            Item::Window(p) => p.motion = Motion::Jump,
            Item::Group(g) => g.motion = Motion::Jump,
        }
    }
    desktop
}

fn child_node(wm: &WmState, item: ItemKey) -> u64 {
    match item {
        ItemKey::Window(w) => wm.window_to_node[&w].raw(),
        ItemKey::Group(id) => id.raw(),
    }
}

fn compare(
    wm: &WmState,
    reconciler: &SceneReconciler,
    scene: &SceneGraph,
    desktop: &Desktop,
    metrics: &BTreeMap<OutputId, LookMetrics>,
    context: &str,
) -> Result<(), TestCaseError> {
    let focus = wm.focused_window().map_or(Focus::None, Focus::Window);
    prop_assert_eq!(desktop.focus, focus, "{}", context);
    let placed: BTreeSet<WindowId> = desktop.placements().map(|p| p.window).collect();
    let open: BTreeSet<WindowId> = wm.window_to_node.keys().copied().collect();
    prop_assert_eq!(&placed, &open, "every open window is placed, {}", context);

    for p in desktop.placements() {
        let window = p.window;
        let node = wm.window_to_node[&window];
        let outer = wm.containers[&node].rect;
        prop_assert_eq!(p.outer, outer, "outer of {}, {}", window, context);
        let content = reconciler.window_content_rect(wm, window, outer);
        prop_assert_eq!(p.content, content, "content of {}, {}", window, context);
        let output = p.plan.output.expect("a test always has an output");
        let border = metrics[&output].border_width(p.frame.kind, &p.frame.style);
        let drawn_border = reconciler.window_border_width(wm, window).max(0.0);
        prop_assert_eq!(border, drawn_border, "border of {}, {}", window, context);

        // What the backend tells the client in `send_toplevel_configure`.
        let (_, _, w, h) = content.to_i32_rounded();
        let size = Size::new(w.max(1) as f32, h.max(1) as f32);
        prop_assert_eq!(
            p.plan.size,
            SizeRule::Exact(size),
            "size of {}, {}",
            window,
            context
        );
        let fullscreen = wm.is_window_fullscreen(window);
        let tiled = !fullscreen && !wm.is_floating(node);
        prop_assert_eq!(p.plan.states.fullscreen, fullscreen);
        prop_assert_eq!(p.plan.states.tiled == Edges::ALL, tiled);
        prop_assert_eq!(p.plan.states.activated, wm.focused_window() == Some(window));

        // Visibility is what the reconciler sets on the window's group node.
        let group = reconciler.group_node_for_window(window).expect("drawn");
        let drawn = scene.get(group).expect("node").visible;
        let item = Item::Window(p.clone());
        prop_assert_eq!(
            desktop.is_visible(&item),
            drawn,
            "{} visible, {}",
            window,
            context
        );
        prop_assert_eq!(p.plan.live, drawn, "{} live, {}", window, context);
        let in_focus = wm
            .focused_node
            .is_some_and(|f| f == node || wm.has_ancestor(node, f));
        prop_assert_eq!(p.in_focus, in_focus);
    }

    // The title slots of the visible groups are those that the WM reports for drawing.
    let mut bars = wm.visible_tab_bars();
    let covers_all = wm
        .containers
        .values()
        .any(|c| c.fullscreen == FullscreenMode::Global);
    for space in &desktop.spaces {
        let peeking = space.view.is_visible() && !wm.is_workspace_shown(space.id.into());
        if peeking && !covers_all {
            bars.extend(wm.tab_bars_for_workspace(space.id.into()));
        }
    }
    type SlotRow = (u64, u64, Option<WindowId>, Rect, bool, bool, String);
    // Of those, the ones the reconciler draws: it skips the titles of a workspace that is faded
    // out, also below a container that covers all outputs and is drawn at rest.
    let drawn: BTreeSet<(u64, u64)> = scene
        .collect_paint_order()
        .iter()
        .filter_map(|node| match &node.kind {
            SceneNodeKind::TabSlot {
                container, child, ..
            } => Some((*container, *child)),
            _ => None,
        })
        .collect();
    let mut want: Vec<SlotRow> = bars
        .iter()
        .flat_map(|bar| bar.tabs.iter())
        .filter(|t| drawn.contains(&(t.container_id.raw(), t.child_id.raw())))
        .map(|t| {
            let (container, child) = (t.container_id.raw(), t.child_id.raw());
            let flags = (t.is_active, t.is_focused);
            (
                container,
                child,
                t.target_window,
                t.rect,
                flags.0,
                flags.1,
                t.title.clone(),
            )
        })
        .collect();
    let mut have: Vec<SlotRow> = desktop
        .groups()
        .filter(|g| desktop.is_visible(&Item::Group((*g).clone())))
        .flat_map(|g| g.slots.iter().map(move |s| (g, s)))
        .map(|(g, s)| {
            let child = child_node(wm, s.item);
            (
                g.id.raw(),
                child,
                s.window,
                s.rect,
                s.active,
                s.focused,
                s.label.clone(),
            )
        })
        .collect();
    want.sort_by_key(|row| (row.0, row.1));
    have.sort_by_key(|row| (row.0, row.1));
    prop_assert_eq!(&have, &want, "slots, {}", context);

    // The order things are drawn in: windows, and how many windows come before each slot. Where
    // a slot and a window are at the same height, the scene draws them in the order their nodes
    // were made, which the desktop cannot know: either order is right then.
    let height = |id| {
        let mut node = scene.get(id);
        let mut z = 0;
        while let Some(n) = node {
            z = n.z_index;
            node = n
                .parent
                .and_then(|p| scene.get(p))
                .filter(|p| p.parent.is_some());
        }
        z
    };
    let mut drawn_windows = Vec::new();
    let mut window_heights = Vec::new();
    let mut drawn_slots = Vec::new();
    for node in scene.collect_paint_order().iter() {
        match &node.kind {
            SceneNodeKind::SurfaceInstance {
                window: Some(w), ..
            }
            | SceneNodeKind::CrossfadeSurface {
                window: Some(w), ..
            } => {
                drawn_windows.push(*w);
                window_heights.push(height(node.id));
            }
            SceneNodeKind::TabSlot {
                container, child, ..
            } => {
                drawn_slots.push(((*container, *child), height(node.id)));
            }
            _ => {}
        }
    }
    let mut listed_windows = Vec::new();
    let mut listed_slots = BTreeMap::new();
    for item in desktop.items.iter().filter(|item| desktop.is_visible(item)) {
        match item {
            Item::Window(p) => listed_windows.push(p.window),
            Item::Group(g) => {
                for s in &g.slots {
                    let child = child_node(wm, s.item);
                    listed_slots.insert((g.id.raw(), child), listed_windows.len());
                }
            }
        }
    }
    prop_assert_eq!(
        &listed_windows,
        &drawn_windows,
        "drawing order, {}",
        context
    );
    let drawn_keys: BTreeSet<_> = drawn_slots.iter().map(|(key, ..)| *key).collect();
    let listed_keys: BTreeSet<_> = listed_slots.keys().copied().collect();
    prop_assert_eq!(&listed_keys, &drawn_keys, "slots drawn, {}", context);
    for &(key, z) in &drawn_slots {
        let below = window_heights.iter().filter(|h| **h < z).count();
        let at_or_below = window_heights.iter().filter(|h| **h <= z).count();
        let listed = listed_slots[&key];
        prop_assert!(
            (below..=at_or_below).contains(&listed),
            "slot {:?} after {} windows, drawn after {}..={}, {}",
            key,
            listed,
            below,
            at_or_below,
            context
        );
    }

    for g in desktop.groups() {
        let node: NodeId = g.id.into();
        prop_assert_eq!(g.outer, wm.containers[&node].rect);
        prop_assert!(g.shown != Shown::Minimised);
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(300))]

    #[test]
    fn desktop_agrees_with_what_is_drawn(
        steps in prop::collection::vec((0..STEPS.len(), 0usize..9), 1..70)
    ) {
        let mut world = World::new();
        let mut history = Vec::new();
        for (step, pick) in steps {
            history.push(format!("{}:{pick}", STEPS[step]));
            world.step(STEPS[step], pick);
            world.check(&history)?;
        }
    }
}
