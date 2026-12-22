//! `Desktop` against what is drawn and told: random command sequences run through the WM, then
//! `DesktopCache` describes them and the look draws that. The desktop must agree with the WM and
//! with what the look drew before it read the desktop (step 3b) on outer and content rects,
//! borders, title slots, focus and sizes; the scene must agree with the desktop on what is visible
//! and the order it is drawn in.

use std::collections::{BTreeMap, BTreeSet};

use poise_desktop::{Desktop, Item, ItemKey, LookMetrics, Motion, Shown, StyleOverrides};
use poise_look_fx::ReconcilerConfig;
use poise_math::{Rect, Size};
use poise_presence::AgentStatus;
use poise_scene::{SceneGraph, SceneNodeKind, SpotlightConfig};
use poise_shell::{Edges, Focus, SizeRule};
use poise_testkit::Fx;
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
    reconciler: Fx,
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
            reconciler: Fx::new(config),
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
        let window = self.wm.fresh_window_id();
        self.wm
            .open_window_with_options(window, &name, "app", options);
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

    /// What the look tells layout, for each output.
    fn metrics(&mut self) -> BTreeMap<OutputId, LookMetrics> {
        self.reconciler
            .output_metrics(self.wm.outputs.keys().copied())
            .clone()
    }

    /// What the backend turns annotations, pulses and the spotlight into until step 6.
    fn styles(&self) -> BTreeMap<WindowId, StyleOverrides> {
        self.reconciler
            .presence
            .styles(&self.wm, &self.reconciler.overlays().spotlight, 0)
    }

    fn draw(&mut self) {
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
        let border = self.reconciler.config.border_width;
        compare(
            &self.wm,
            &self.reconciler,
            &self.scene,
            &fresh,
            &metrics,
            border,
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

/// The `child` of a title slot in the scene: the window of a window, else the group.
fn slot_child(item: ItemKey) -> u64 {
    match item {
        ItemKey::Window(w) => w.raw(),
        ItemKey::Group(id) => id.raw(),
    }
}

/// The border the look drew around `window` before step 3b, worked out from the WM.
fn border_before_3b(wm: &WmState, border_width: f32, window: WindowId) -> f32 {
    let node_id = wm.window_to_node[&window];
    let container = &wm.containers[&node_id];
    if container.fullscreen.is_fullscreen() {
        return 0.0;
    }
    let has_agent_status = container
        .as_leaf()
        .and_then(|meta| AgentStatus::from_annotation(&meta.annotation))
        .is_some();
    if container.as_leaf().is_some_and(|meta| meta.border_none) && !has_agent_status {
        return 0.0;
    }
    let base = if wm.is_floating(node_id) {
        wm.floating_border_width.unwrap_or(border_width)
    } else {
        let tiled_count = wm.tiled_window_count(container.workspace);
        let suppress_smart = tiled_count <= 1 && {
            let (inner, outer) = wm.effective_workspace_gaps(container.workspace);
            let gaps_zero = inner <= 0.0 && outer <= 0.0;
            matches!(wm.smart_borders, SmartBorders::On)
                || (matches!(wm.smart_borders, SmartBorders::NoGaps) && gaps_zero)
                || matches!(wm.hide_edge_borders, HideEdgeBorders::Smart)
                || (matches!(wm.hide_edge_borders, HideEdgeBorders::SmartNoGaps) && gaps_zero)
        };
        if suppress_smart { 0.0 } else { border_width }
    };
    if has_agent_status {
        base.max(3.0)
    } else {
        base
    }
}

fn compare(
    wm: &WmState,
    reconciler: &Fx,
    scene: &SceneGraph,
    desktop: &Desktop,
    metrics: &BTreeMap<OutputId, LookMetrics>,
    border_width: f32,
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
        let before = border_before_3b(wm, border_width, window).max(0.0);
        let content = if before > 0.0 {
            outer.inset(before)
        } else {
            outer
        };
        prop_assert_eq!(p.content, content, "content of {}, {}", window, context);
        let output = p.plan.output.expect("a test always has an output");
        let metrics = &metrics[&output];
        let border = metrics.border_width(p.frame.kind, &p.frame.style);
        prop_assert_eq!(border, before, "border of {}, {}", window, context);
        prop_assert_eq!(
            metrics.content_rect(p.frame.kind, &p.frame.style, outer),
            content,
            "content the backend configures, {}",
            context
        );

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
        .filter(|t| {
            let child = if t.is_leaf {
                t.target_window.map_or(0, WindowId::raw)
            } else {
                t.child_id.raw()
            };
            drawn.contains(&(t.container_id.raw(), child))
        })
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

    // The order things are drawn in: windows, and how many windows come before each slot.
    let mut drawn_windows = Vec::new();
    let mut drawn_slots = Vec::new();
    // A title and a window never share a height, so a fresh scene and a long-lived one draw them
    // in the same order (3a case 14).
    let slot_height = |node: &poise_scene::ResolvedNode| {
        let n = scene.get(node.id).expect("node");
        let space = n
            .parent
            .filter(|&p| p != scene.root)
            .map_or(i32::MAX, |p| scene.get(p).expect("space group").z_index);
        (space, n.z_index)
    };
    let mut slot_heights = BTreeSet::new();
    for node in scene.collect_paint_order().iter() {
        if matches!(node.kind, SceneNodeKind::TabSlot { .. }) {
            slot_heights.insert(slot_height(node));
        }
        match &node.kind {
            SceneNodeKind::SurfaceInstance {
                window: Some(w), ..
            }
            | SceneNodeKind::CrossfadeSurface {
                window: Some(w), ..
            } => drawn_windows.push(*w),
            SceneNodeKind::TabSlot {
                container, child, ..
            } => drawn_slots.push((*container, *child, drawn_windows.len())),
            _ => {}
        }
    }
    // What the desktop lists, in its order, then the spaces that show moved first (they are
    // drawn in groups of their own, below the root), in the order of their groups.
    let height = |space: Option<poise_desktop::SpaceId>| {
        space
            .and_then(|s| reconciler.space_group(s))
            .map_or(i32::MAX, |g| scene.get(g).expect("group").z_index)
    };
    let mut listed: Vec<(i32, &Item)> = desktop
        .items
        .iter()
        .filter(|item| desktop.is_visible(item))
        .map(|item| (height(item.space()), item))
        .collect();
    listed.sort_by_key(|(h, _)| *h);
    let mut listed_windows = Vec::new();
    let mut listed_slots = Vec::new();
    for (_, item) in listed {
        match item {
            Item::Window(p) => listed_windows.push(p.window),
            Item::Group(g) => {
                for s in &g.slots {
                    listed_slots.push((g.id.raw(), slot_child(s.item), listed_windows.len()));
                }
            }
        }
    }
    // Tiles next to each other share a height and never overlap: among them, any order is
    // right. So compare the heights in the listed order, and the windows as sets.
    let height_of = |w: &WindowId| {
        let node = reconciler.group_node_for_window(*w).expect("drawn");
        let n = scene.get(node).expect("node");
        let space = n
            .parent
            .filter(|&p| p != scene.root)
            .map_or(i32::MAX, |p| scene.get(p).expect("space group").z_index);
        (space, n.z_index)
    };
    let heights: Vec<(i32, i32)> = listed_windows.iter().map(height_of).collect();
    prop_assert!(
        heights.windows(2).all(|pair| pair[0] <= pair[1]),
        "heights in drawing order {:?} of {:?}, {}",
        heights,
        listed_windows,
        context
    );
    let drawn_heights: Vec<(i32, i32)> = drawn_windows.iter().map(height_of).collect();
    for h in &drawn_heights {
        prop_assert!(
            !slot_heights.contains(h),
            "a title shares the height {:?} with a window, {}",
            h,
            context
        );
    }
    prop_assert_eq!(&drawn_heights, &heights, "drawing order, {}", context);
    let listed_set: BTreeSet<WindowId> = listed_windows.iter().copied().collect();
    let drawn_set: BTreeSet<WindowId> = drawn_windows.iter().copied().collect();
    prop_assert_eq!(listed_set, drawn_set, "drawn windows, {}", context);
    drawn_slots.sort_unstable();
    listed_slots.sort_unstable();
    prop_assert_eq!(
        &listed_slots,
        &drawn_slots,
        "slots among windows, {}",
        context
    );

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
