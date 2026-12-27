//! Title bars of tabbed and stacked containers: where they are, what they say, and what a click or
//! the wheel on them does.

use poise_desktop::{GroupKind, LookMetrics};
use poise_math::Rect;
use serde::{Deserialize, Serialize};

use crate::command::CommandError;
use crate::exec::CommandResult;
use crate::id::{NodeId, WindowId, WorkspaceId};
use crate::layout::{LayoutEngineKind, tab_bar_metrics_ex};
use crate::state::{WmEvent, WmState};
use crate::tree::{Container, ContainerKind, LayoutMode};

/// One clickable tab or stacked title-bar slot inside a `Tabbed` or `Stacked` container.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TabSlotLayout {
    pub container_id: NodeId,
    pub child_id: NodeId,
    /// The window itself, or the one that was focused last in the child.
    pub target_window: Option<WindowId>,
    pub is_leaf: bool,
    pub rect: Rect,
    pub title: String,
    pub app_id: String,
    pub index: usize,
    pub is_active: bool,
    pub is_focused: bool,
}

/// Title bars of one visible `Tabbed` or `Stacked` container.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TabBarLayout {
    pub container_id: NodeId,
    pub workspace_id: WorkspaceId,
    pub layout: LayoutMode,
    pub bar_rect: Rect,
    pub tabs: Vec<TabSlotLayout>,
    pub is_focused_container: bool,
}

impl WmState {
    /// Take over what layout must know about the look, the same on every output: the height of one
    /// row of titles, and of the bar on a window that floats. Lays nothing out.
    pub fn take_look_metrics(&mut self, metrics: &LookMetrics) {
        self.look_metrics.clone_from(metrics);
        if let Some(titles) = metrics.groups.get(&GroupKind::Tabs) {
            self.tab_bar_height = titles.per_slot.max(0.0);
        }
    }

    /// Human-readable `(title, app_id)` label for a container shown in a tab or stacked header.
    #[must_use]
    pub fn container_tab_label(&self, node_id: NodeId) -> (String, String) {
        let Some(node) = self.containers.get(&node_id) else {
            return ("window".to_string(), String::new());
        };
        match &node.kind {
            ContainerKind::Leaf(meta) => {
                let raw = meta
                    .title_format
                    .as_deref()
                    .into_iter()
                    .chain([meta.title.as_str(), meta.app_id.as_str()])
                    .find(|s| !s.trim().is_empty())
                    .unwrap_or("window");
                (raw.to_string(), meta.app_id.clone())
            }
            ContainerKind::Branch { layout, children } => {
                let prefix = match layout {
                    LayoutMode::SplitH => "H",
                    LayoutMode::SplitV => "V",
                    LayoutMode::Tabbed => "T",
                    LayoutMode::Stacked => "S",
                };
                let parts: Vec<String> = children
                    .iter()
                    .take(4)
                    .map(|&cid| self.container_tab_label(cid).0)
                    .collect();
                let suffix = if children.len() > 4 { ", ..." } else { "" };
                (
                    format!("{prefix}[{}{suffix}]", parts.join(", ")),
                    String::new(),
                )
            }
        }
    }

    /// Title bar of child `index` of `parent`, relative to `parent`.
    fn tab_rect(&self, parent: NodeId, index: usize) -> Option<Rect> {
        let container = self.containers.get(&parent)?;
        let layout = self.layout_of(parent)?;
        let count = container.children().len();
        let (bar_h, row_h) = tab_bar_metrics_ex(
            layout,
            count,
            container.rect,
            self.tab_bar_height,
            self.hide_lone_tab,
        );
        if bar_h <= 0.5 || index >= count {
            return None;
        }
        let width = container.rect.w;
        Some(if layout == LayoutMode::Tabbed {
            let slot = width / count as f32;
            let x = index as f32 * slot;
            Rect::new(
                x,
                0.0,
                if index + 1 == count { width - x } else { slot },
                bar_h,
            )
        } else {
            Rect::new(0.0, index as f32 * row_h, width, row_h)
        })
    }

    /// `MasterStack` lays out windows without regard for the groups they are in, and has room for
    /// titles only in what floats or is fullscreen.
    pub(crate) fn has_titles(&self, container: &Container) -> bool {
        self.is_floating(container.id)
            || self.fullscreen_ancestor(container.id).is_some()
            || (self.workspaces.get(&container.workspace))
                .is_some_and(|ws| ws.layout_engine == LayoutEngineKind::ManualTree)
    }

    /// Whether the title of `id` is on a tab, in place of a title bar.
    pub(crate) fn has_tab(&self, id: NodeId) -> bool {
        let parent = self.parent(id).and_then(|p| self.containers.get(&p));
        parent.is_some_and(|p| self.has_titles(p)) && self.deco_rect_for_node(id).is_some()
    }

    /// Title bar of `id` relative to its parent, if that is tabbed or stacked.
    #[must_use]
    pub fn deco_rect_for_node(&self, id: NodeId) -> Option<Rect> {
        let parent = self.parent(id)?;
        let index = self.children(parent).iter().position(|n| *n == id)?;
        self.tab_rect(parent, index)
    }

    /// The title bars that show on the outputs: in tiled, floating and fullscreen containers.
    #[must_use]
    pub fn visible_tab_bars(&self) -> Vec<TabBarLayout> {
        let mut out = Vec::new();
        if self.tab_bar_height <= 0.0 {
            return out;
        }
        if let Some(global) = self.global_fullscreen() {
            self.collect_tab_bars(global, &mut out);
            if let Some(held) = self.shown_held_floating() {
                self.collect_tab_bars(held, &mut out);
            }
            return out;
        }
        for output in self.outputs.values() {
            self.collect_workspace_tab_bars(output.active_workspace, &mut out);
        }
        out
    }

    /// The title bars belonging to workspace `ws_id` (used both for active workspaces and for
    /// peeking workspaces rendered via `workspace_transform`).
    #[must_use]
    pub fn tab_bars_for_workspace(&self, ws_id: WorkspaceId) -> Vec<TabBarLayout> {
        let mut out = Vec::new();
        if self.tab_bar_height <= 0.0 || self.global_fullscreen().is_some() {
            return out;
        }
        self.collect_workspace_tab_bars(ws_id, &mut out);
        out
    }

    fn collect_workspace_tab_bars(&self, ws_id: WorkspaceId, out: &mut Vec<TabBarLayout>) {
        let Some(ws) = self.workspaces.get(&ws_id) else {
            return;
        };
        if let Some(fullscreen) = self.fullscreen_on(ws.id) {
            self.collect_tab_bars(fullscreen, out);
            // What the pointer holds shows above it.
            let held = self.shown_held_floating();
            if let Some(held) = held.filter(|held| ws.floating.contains(held)) {
                self.collect_tab_bars(held, out);
            }
            return;
        }
        if ws.layout_engine == LayoutEngineKind::ManualTree {
            self.collect_tab_bars(ws.root, out);
        }
        for &id in &ws.floating {
            self.collect_tab_bars(id, out);
        }
    }

    fn collect_tab_bars(&self, id: NodeId, out: &mut Vec<TabBarLayout>) {
        let Some(node) = self.containers.get(&id) else {
            return;
        };
        let ContainerKind::Branch { layout, children } = &node.kind else {
            return;
        };
        if layout.is_split() {
            for &child in children {
                self.collect_tab_bars(child, out);
            }
            return;
        }
        let active = self.active_child(id);
        let has_focus = |id: NodeId| {
            self.focused_node
                .is_some_and(|f| f == id || self.has_ancestor(f, id))
        };
        // With focus on this container or one around it, its active tab shows that.
        let inside_focus = self
            .focused_node
            .is_some_and(|f| f == id || self.has_ancestor(id, f));
        let tabs: Vec<TabSlotLayout> = children
            .iter()
            .enumerate()
            .filter_map(|(index, &child)| {
                let mut rect = self.tab_rect(id, index)?;
                rect.x += node.rect.x;
                rect.y += node.rect.y;
                let (title, app_id) = self.container_tab_label(child);
                let window = self.focus_inactive_window(child);
                Some(TabSlotLayout {
                    container_id: id,
                    child_id: child,
                    target_window: window
                        .and_then(|n| self.containers.get(&n)?.as_leaf().map(|m| m.window)),
                    is_leaf: self.is_window(child),
                    rect,
                    title,
                    app_id,
                    index,
                    is_active: active == Some(child),
                    is_focused: has_focus(child) || (inside_focus && active == Some(child)),
                })
            })
            .collect();
        if let Some(last) = tabs.last() {
            let height = last.rect.bottom() - node.rect.y;
            out.push(TabBarLayout {
                container_id: id,
                workspace_id: node.workspace,
                layout: *layout,
                bar_rect: Rect::new(node.rect.x, node.rect.y, node.rect.w, height),
                tabs,
                is_focused_container: has_focus(id) || inside_focus,
            });
        }
        if let Some(active) = active {
            self.collect_tab_bars(active, out);
        }
    }

    /// Show `child` of `container`, and focus what had focus last in it.
    pub(crate) fn activate_tab(
        &mut self,
        container: NodeId,
        child: NodeId,
        events: &mut Vec<WmEvent>,
    ) -> CommandResult {
        if !self.children(container).contains(&child) {
            return Err(CommandError::failed("No such tab"));
        }
        self.set_focus(self.focus_inactive(child), events);
        self.raise_floating(container);
        Ok(())
    }

    /// Show the tab `delta` places after the active one, going round at the ends.
    pub(crate) fn cycle_tab(
        &mut self,
        container: NodeId,
        delta: i32,
        events: &mut Vec<WmEvent>,
    ) -> CommandResult {
        let children = self.children(container);
        let at = self
            .active_child(container)
            .and_then(|active| children.iter().position(|n| *n == active))
            .ok_or_else(|| CommandError::failed("No such tabs"))?;
        let next = (at as i64 + i64::from(delta)).rem_euclid(children.len() as i64) as usize;
        self.activate_tab(container, children[next], events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::{Direction, SplitOrientation, WmCommand, parse_sway_commands};

    fn run(wm: &mut WmState, commands: &str) {
        for command in parse_sway_commands(commands).expect("valid commands") {
            let (_, result) = wm.try_apply(command);
            result.unwrap_or_else(|e| panic!("{commands}: {e}"));
        }
    }

    #[test]
    fn floating_and_fullscreen_containers_have_tab_bars() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        wm.open_window("tiled", "foot");
        wm.open_window("one", "foot");
        run(&mut wm, "split vertical; layout tabbed");
        wm.open_window("two", "foot");
        assert_eq!(wm.visible_tab_bars().len(), 1);

        run(&mut wm, "focus parent; floating enable");
        let bars = wm.visible_tab_bars();
        assert_eq!(bars.len(), 1);
        let container = &wm.containers[&bars[0].container_id];
        assert!(container.floating);
        let focused: Vec<bool> = bars[0].tabs.iter().map(|t| t.is_focused).collect();
        assert_eq!(focused, [false, true]);
        assert!((bars[0].bar_rect.y - container.rect.y).abs() < 0.5);

        // The container covers the output, with its tabs; only a window alone has none.
        run(&mut wm, "fullscreen enable");
        let bars = wm.visible_tab_bars();
        assert!(
            bars[0]
                .bar_rect
                .approx_eq(Rect::new(0.0, 0.0, 1280.0, 26.0), 0.5)
        );
        run(
            &mut wm,
            "fullscreen disable; focus child; fullscreen enable",
        );
        assert!(wm.visible_tab_bars().is_empty());
    }

    #[test]
    fn a_tab_gives_focus_to_what_had_it_last_inside() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (a, _) = wm.open_window("a", "foot");
        run(&mut wm, "layout tabbed");
        wm.open_window("b", "foot");
        run(&mut wm, "splith");
        let (c, _) = wm.open_window("c", "foot");
        let bar = wm.visible_tab_bars().remove(0);
        wm.apply(WmCommand::CycleTab {
            container: bar.container_id,
            delta: -1,
        });
        assert_eq!(wm.focused_window(), Some(a));
        wm.apply(WmCommand::ActivateTab {
            container: bar.container_id,
            child: bar.tabs[1].child_id,
        });
        assert_eq!(wm.focused_window(), Some(c));
        let wrong = WmCommand::ActivateTab {
            container: bar.tabs[1].child_id,
            child: bar.container_id,
        };
        assert!(wm.try_apply(wrong).1.is_err());
    }

    #[test]
    fn tabbed_mode_reserves_tab_bar_activates_cycles_wraps_and_hides_in_fullscreen() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (w1, _) = wm.open_window("Editor", "nvim");
        let (w2, _) = wm.open_window("Terminal", "foot");
        let (w3, _) = wm.open_window("Browser", "firefox");

        wm.apply(WmCommand::SetLayout(LayoutMode::Tabbed));
        assert!(wm.check_invariants().is_ok());

        // Every tab child sits strictly below the 26px reserved tab bar.
        let r3 = wm.window_rect(w3).unwrap();
        assert!(r3.approx_eq(Rect::new(0.0, 26.0, 1280.0, 694.0), 0.5));
        assert!(wm.is_window_visible(w3));
        assert!(!wm.is_window_visible(w1));
        assert!(!wm.is_window_visible(w2));

        let bars = wm.visible_tab_bars();
        assert_eq!(bars.len(), 1);
        let bar = &bars[0];
        assert_eq!(bar.layout, LayoutMode::Tabbed);
        assert!(
            bar.bar_rect
                .approx_eq(Rect::new(0.0, 0.0, 1280.0, 26.0), 0.5)
        );
        assert_eq!(bar.tabs.len(), 3);
        assert_eq!(bar.tabs[0].title, "Editor");
        assert_eq!(bar.tabs[1].title, "Terminal");
        assert_eq!(bar.tabs[2].title, "Browser");
        assert!(!bar.tabs[0].is_active && !bar.tabs[0].is_focused);
        assert!(bar.tabs[2].is_active && bar.tabs[2].is_focused);

        // deco_rect matches the tab slot geometry.
        let n1 = wm.window_to_node[&w1];
        let deco1 = wm.deco_rect_for_node(n1).expect("tab deco_rect");
        assert!((deco1.h - 26.0).abs() < 0.5);
        assert!((deco1.x - 0.0).abs() < 0.5);

        // ActivateTab switches active & focused window to w1.
        wm.apply(WmCommand::ActivateTab {
            container: bar.container_id,
            child: bar.tabs[0].child_id,
        });
        assert_eq!(wm.focused_window(), Some(w1));
        assert!(wm.is_window_visible(w1));
        assert!(!wm.is_window_visible(w3));

        // CycleTab +1 moves to w2; FocusDirection Left/Right wraps cleanly.
        wm.apply(WmCommand::CycleTab {
            container: bar.container_id,
            delta: 1,
        });
        assert_eq!(wm.focused_window(), Some(w2));
        wm.apply(WmCommand::FocusDirection(Direction::Right));
        assert_eq!(wm.focused_window(), Some(w3));
        wm.apply(WmCommand::FocusDirection(Direction::Right));
        assert_eq!(wm.focused_window(), Some(w1));

        // FocusSibling cycles siblings as well.
        wm.apply(WmCommand::FocusSibling {
            forward: false,
            descend: true,
        });
        assert_eq!(wm.focused_window(), Some(w3));

        // CloseWindow emits WindowCloseRequested for a specific tab window without stealing focus.
        let close_ev = wm.apply(WmCommand::CloseWindow(w1));
        assert!(close_ev.contains(&WmEvent::WindowCloseRequested { window: w1 }));

        // Fullscreen hides tab bars; unfullscreen restores them.
        wm.apply(WmCommand::SetFullscreen {
            enable: None,
            global: false,
        });
        assert!(wm.visible_tab_bars().is_empty());
        assert!(
            wm.window_rect(w3)
                .unwrap()
                .approx_eq(Rect::new(0.0, 0.0, 1280.0, 720.0), 0.5)
        );
        wm.apply(WmCommand::SetFullscreen {
            enable: None,
            global: false,
        });
        assert_eq!(wm.visible_tab_bars().len(), 1);
    }

    #[test]
    fn stacked_mode_reserves_rows_and_nested_container_tab_label() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (w1, _) = wm.open_window("Alpha", "foot");
        let (w2, _) = wm.open_window("Beta", "foot");
        wm.apply(WmCommand::SetLayout(LayoutMode::Stacked));

        let r2 = wm.window_rect(w2).unwrap();
        // 2 stacked rows * 26px = 52px reserved at top.
        assert!(r2.approx_eq(Rect::new(0.0, 52.0, 1280.0, 668.0), 0.5));
        let bars = wm.visible_tab_bars();
        assert_eq!(bars.len(), 1);
        assert_eq!(bars[0].tabs.len(), 2);
        assert!(
            bars[0].tabs[0]
                .rect
                .approx_eq(Rect::new(0.0, 0.0, 1280.0, 26.0), 0.5)
        );
        assert!(
            bars[0].tabs[1]
                .rect
                .approx_eq(Rect::new(0.0, 26.0, 1280.0, 26.0), 0.5)
        );

        // Split inside tab 2 to verify nested container label ("H[Beta, Gamma]").
        wm.apply(WmCommand::Split(SplitOrientation::Horizontal));
        let (_w3, _) = wm.open_window("Gamma", "foot");
        let bars_nested = wm.visible_tab_bars();
        assert_eq!(bars_nested.len(), 1);
        assert_eq!(bars_nested[0].tabs[0].title, "Alpha");
        assert_eq!(bars_nested[0].tabs[1].title, "H[Beta, Gamma]");
        assert!(!bars_nested[0].tabs[1].is_leaf);
        assert_eq!(bars_nested[0].tabs[0].target_window, Some(w1));
    }

    #[test]
    fn hide_lone_tab_hides_strip_for_single_window_and_shows_on_second() {
        let mut wm = WmState::new();
        wm.hide_lone_tab = true;
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (w1, _) = wm.open_window("Solo", "foot");
        wm.apply(WmCommand::SetLayout(LayoutMode::Tabbed));

        // Single window in tabbed container: no tab bar, no deco_rect, full height.
        assert!(wm.visible_tab_bars().is_empty());
        assert_eq!(wm.deco_rect_for_node(wm.window_to_node[&w1]), None);
        assert!(
            wm.window_rect(w1)
                .unwrap()
                .approx_eq(Rect::new(0.0, 0.0, 1280.0, 720.0), 0.5)
        );

        // Same for stacked mode.
        wm.apply(WmCommand::SetLayout(LayoutMode::Stacked));
        assert!(wm.visible_tab_bars().is_empty());
        assert!(
            wm.window_rect(w1)
                .unwrap()
                .approx_eq(Rect::new(0.0, 0.0, 1280.0, 720.0), 0.5)
        );

        // Opening a second window reveals the tab strip and insets windows below it.
        wm.apply(WmCommand::SetLayout(LayoutMode::Tabbed));
        let (w2, _) = wm.open_window("Second", "foot");
        assert_eq!(wm.visible_tab_bars().len(), 1);
        assert!(wm.deco_rect_for_node(wm.window_to_node[&w1]).is_some());
        assert!(
            wm.window_rect(w2)
                .unwrap()
                .approx_eq(Rect::new(0.0, 26.0, 1280.0, 694.0), 0.5)
        );

        // Closing the second window hides the strip again and restores full height.
        wm.close_window(w2);
        assert!(wm.visible_tab_bars().is_empty());
        assert!(
            wm.window_rect(w1)
                .unwrap()
                .approx_eq(Rect::new(0.0, 0.0, 1280.0, 720.0), 0.5)
        );

        // Runtime IPC `hide_lone_tab off` reveals the lone strip immediately.
        run(&mut wm, "hide_lone_tab off");
        assert_eq!(wm.visible_tab_bars().len(), 1);
        assert!(
            wm.window_rect(w1)
                .unwrap()
                .approx_eq(Rect::new(0.0, 26.0, 1280.0, 694.0), 0.5)
        );
    }
}
