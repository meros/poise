use std::collections::{BTreeMap, BTreeSet};

use poise_math::{LinearRgba, Oklch, Rect, SpringConfig, Squircle};
use poise_wm::{WindowId, WmState};

use crate::graph::{SceneGraph, SceneNodeId, SceneNodeKind};
use crate::surface::SurfaceId;

/// Visual tuning for `SceneReconciler`.
#[derive(Debug, Clone)]
pub struct ReconcilerConfig {
    pub spring: SpringConfig,
    pub border_width: f32,
    pub corner_radius: f32,
    pub focused_border: Oklch,
    pub unfocused_border: Oklch,
    pub background_color: LinearRgba,
    pub animate_layout: bool,
}

impl Default for ReconcilerConfig {
    fn default() -> Self {
        Self {
            spring: SpringConfig::snappy(),
            border_width: 2.0,
            corner_radius: 0.0,
            focused_border: Oklch::new(0.74, 0.14, 235.0, 1.0),
            unfocused_border: Oklch::new(0.36, 0.02, 240.0, 1.0),
            background_color: LinearRgba::new(0.025, 0.03, 0.045, 1.0),
            animate_layout: true,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct WindowNodes {
    border_node: SceneNodeId,
    surface_node: SceneNodeId,
}

/// Diffs `poise-wm` logical state into `poise-scene` spring-animated presentation nodes.
#[derive(Debug, Clone)]
pub struct SceneReconciler {
    pub config: ReconcilerConfig,
    background_node: Option<SceneNodeId>,
    window_nodes: BTreeMap<WindowId, WindowNodes>,
    window_surfaces: BTreeMap<WindowId, SurfaceId>,
}

impl SceneReconciler {
    #[must_use]
    pub fn new(config: ReconcilerConfig) -> Self {
        Self {
            config,
            background_node: None,
            window_nodes: BTreeMap::new(),
            window_surfaces: BTreeMap::new(),
        }
    }

    pub fn bind_surface(&mut self, window: WindowId, surface: SurfaceId) {
        self.window_surfaces.insert(window, surface);
    }

    pub fn unbind_surface(&mut self, window: WindowId) {
        self.window_surfaces.remove(&window);
    }

    #[must_use]
    pub fn surface_for_window(&self, window: WindowId) -> Option<SurfaceId> {
        self.window_surfaces.get(&window).copied()
    }

    #[must_use]
    pub fn node_for_window(&self, window: WindowId) -> Option<SceneNodeId> {
        self.window_nodes.get(&window).map(|n| n.surface_node)
    }

    /// Reconcile `wm` into `scene`, updating spring targets, z-order, borders, and snapshot flags.
    pub fn reconcile(&mut self, wm: &WmState, scene: &mut SceneGraph, now_ms: u64) {
        if scene.layer_effects != wm.layer_effects {
            scene.layer_effects = wm.layer_effects.clone();
            scene.damage.mark_full();
        }
        // Compute output bounds (active output or union of all outputs).
        let output_rect = wm
            .focused_output
            .and_then(|oid| wm.outputs.get(&oid))
            .map(|o| o.rect)
            .unwrap_or_else(|| Rect::new(0.0, 0.0, 1280.0, 720.0));

        if let Some(root) = scene.get_mut(scene.root) {
            root.local_rect = output_rect;
        }

        // Ensure background node exists at bottom z_index.
        let bg_id = match self.background_node {
            Some(id) if scene.get(id).is_some() => id,
            _ => {
                let id = scene.add_node(
                    scene.root,
                    SceneNodeKind::SolidRect {
                        color: self.config.background_color,
                    },
                    output_rect,
                );
                if let Some(n) = scene.get_mut(id) {
                    n.z_index = -1000;
                }
                self.background_node = Some(id);
                id
            }
        };
        if let Some(bg) = scene.get_mut(bg_id) {
            bg.local_rect = output_rect;
            bg.kind = SceneNodeKind::SolidRect {
                color: self.config.background_color,
            };
        }

        let live_windows: BTreeSet<WindowId> = wm.window_to_node.keys().copied().collect();

        // Remove stale window nodes.
        let stale: Vec<WindowId> = self
            .window_nodes
            .keys()
            .copied()
            .filter(|w| !live_windows.contains(w))
            .collect();
        for win in stale {
            if let Some(nodes) = self.window_nodes.remove(&win) {
                scene.remove_node(nodes.border_node);
                scene.remove_node(nodes.surface_node);
            }
            self.window_surfaces.remove(&win);
        }

        let focused_win = wm.focused_window();
        let focused_color = self.config.focused_border.to_linear_rgba();
        let unfocused_color = self.config.unfocused_border.to_linear_rgba();

        for (&win, &node_id) in &wm.window_to_node {
            let Some(container) = wm.containers.get(&node_id) else {
                continue;
            };
            let Some(meta) = container.as_leaf() else {
                continue;
            };
            let visible = wm.is_window_visible(win);
            let target_rect = container.rect;
            let surface_id = *self
                .window_surfaces
                .entry(win)
                .or_insert_with(|| scene.surfaces.create_surface());

            let use_frozen = wm.configures.should_hold_snapshot(win, now_ms);
            let is_focused = focused_win == Some(win);
            let base_z = if meta.fullscreen {
                500
            } else if meta.floating {
                100 + if is_focused { 10 } else { 0 }
            } else {
                10
            };

            let border_w = if meta.fullscreen {
                0.0
            } else {
                self.config.border_width
            };
            let content_rect = if border_w > 0.0 {
                target_rect.inset(border_w)
            } else {
                target_rect
            };
            let outer_clip = if self.config.corner_radius > 0.0 && !meta.fullscreen {
                Some(Squircle::smooth(self.config.corner_radius))
            } else {
                None
            };
            let inner_radius = (self.config.corner_radius - border_w).max(0.0);
            let inner_clip = if inner_radius > 0.0 && !meta.fullscreen {
                Some(Squircle::smooth(inner_radius))
            } else {
                None
            };

            let entry = *self.window_nodes.entry(win).or_insert_with(|| {
                let border_node = scene.add_node(
                    scene.root,
                    SceneNodeKind::SolidRect {
                        color: if is_focused {
                            focused_color
                        } else {
                            unfocused_color
                        },
                    },
                    target_rect,
                );
                let surface_node = scene.add_node(
                    scene.root,
                    SceneNodeKind::SurfaceInstance {
                        surface: surface_id,
                        window: Some(win),
                        use_frozen_snapshot: use_frozen,
                    },
                    content_rect,
                );
                WindowNodes {
                    border_node,
                    surface_node,
                }
            });

            if let Some(bn) = scene.get_mut(entry.border_node) {
                bn.visible = visible && border_w > 0.0;
                bn.z_index = base_z;
                bn.clip = outer_clip;
                bn.kind = SceneNodeKind::SolidRect {
                    color: if is_focused {
                        focused_color
                    } else {
                        unfocused_color
                    },
                };
            }
            if let Some(sn) = scene.get_mut(entry.surface_node) {
                sn.visible = visible;
                sn.z_index = base_z + 1;
                sn.clip = inner_clip;
                sn.kind = SceneNodeKind::SurfaceInstance {
                    surface: surface_id,
                    window: Some(win),
                    use_frozen_snapshot: use_frozen,
                };
            }

            if self.config.animate_layout {
                scene.animate_rect_to(entry.border_node, target_rect, self.config.spring);
                scene.animate_rect_to(entry.surface_node, content_rect, self.config.spring);
            } else {
                if let Some(bn) = scene.get_mut(entry.border_node) {
                    bn.local_rect = target_rect;
                    bn.anim_rect = None;
                }
                if let Some(sn) = scene.get_mut(entry.surface_node) {
                    sn.local_rect = content_rect;
                    sn.anim_rect = None;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use poise_wm::{SplitOrientation, WmCommand};

    use super::*;

    #[test]
    fn reconciler_drives_springs_smoothly_across_split() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (w1, _) = wm.open_window("one", "app");

        let mut scene = SceneGraph::new();
        let mut reconciler = SceneReconciler::new(ReconcilerConfig {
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

        // Mid-flight interruption: split vertically and open a 3rd window; velocity persists and settles cleanly.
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
}
