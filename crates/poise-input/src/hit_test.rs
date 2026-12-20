use poise_math::Point;
use poise_scene::{SceneGraph, SceneNodeId, SceneNodeKind, SurfaceId};
use poise_wm::{NodeId, WindowId};

/// Result of hit-testing a pointer/touch point against a Wayland surface in `poise-scene`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HitResult {
    pub node_id: SceneNodeId,
    pub surface_id: SurfaceId,
    pub window_id: Option<WindowId>,
    /// Surface-local coordinates of the hit (including any client-side shadow margin).
    pub local_pos: Point,
    pub is_clone: bool,
    pub is_layer: bool,
}

/// Result of hit-testing a pointer/touch point against an interactive tab/stack header slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TabHit {
    pub node_id: SceneNodeId,
    pub container_id: NodeId,
    pub child_id: NodeId,
    pub window_id: Option<WindowId>,
    pub is_leaf: bool,
    pub active: bool,
    pub focused: bool,
}

/// Unified paint-order hit-test result covering both Wayland surfaces and compositor tab chrome.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SceneHit {
    Surface(HitResult),
    Tab(TabHit),
}

/// Single source of truth for pointer/touch hit-testing across surfaces AND compositor tab chrome.
///
/// Walks `scene` in reverse paint order (topmost visible node first) and transforms
/// `world_point` through each node's inverse `world_transform` (`Mat4`), so floating windows,
/// popups, layer-shell overlays, and scaled clones accurately occlude tab bars underneath them.
#[must_use]
pub fn hit_test_scene(scene: &SceneGraph, world_point: Point) -> Option<SceneHit> {
    let paint_list = scene.collect_paint_order();
    for node in paint_list.iter().rev() {
        match node.kind {
            SceneNodeKind::TabSlot {
                container,
                child,
                window,
                is_leaf,
                active,
                focused,
                ..
            } => {
                let Some(local) = node.world_transform.inverse_transform_point_2d(world_point)
                else {
                    continue;
                };
                if !node.local_rect.contains(local) {
                    continue;
                }
                if let Some(clip) = node.clip
                    && !clip.contains(local, node.local_rect)
                {
                    continue;
                }
                return Some(SceneHit::Tab(TabHit {
                    node_id: node.id,
                    container_id: container,
                    child_id: child,
                    window_id: window,
                    is_leaf,
                    active,
                    focused,
                }));
            }
            SceneNodeKind::SurfaceInstance {
                surface, window, ..
            }
            | SceneNodeKind::CrossfadeSurface {
                surface, window, ..
            } => {
                if let Some(hit) =
                    test_surface_node(scene, node, world_point, surface, window, false, false)
                {
                    return Some(SceneHit::Surface(hit));
                }
            }
            SceneNodeKind::LayerSurface { surface, .. } => {
                if let Some(hit) =
                    test_surface_node(scene, node, world_point, surface, None, false, true)
                {
                    return Some(SceneHit::Surface(hit));
                }
            }
            SceneNodeKind::CloneNode { source, window, .. } => {
                if let Some(hit) =
                    test_surface_node(scene, node, world_point, source, window, true, false)
                {
                    return Some(SceneHit::Surface(hit));
                }
            }
            _ => continue,
        }
    }
    None
}

fn test_surface_node(
    scene: &SceneGraph,
    node: &poise_scene::ResolvedNode,
    world_point: Point,
    surface_id: SurfaceId,
    window_id: Option<WindowId>,
    is_clone: bool,
    is_layer: bool,
) -> Option<HitResult> {
    let local = node
        .world_transform
        .inverse_transform_point_2d(world_point)?;
    if !node.local_rect.contains(local) {
        return None;
    }
    if let Some(clip) = node.clip
        && !clip.contains(local, node.local_rect)
    {
        return None;
    }
    let offset = scene
        .surfaces
        .get(surface_id)
        .map_or(Point::ZERO, poise_scene::SurfaceSource::content_offset);
    let surface_local = Point::new(
        local.x - node.local_rect.x + offset.x,
        local.y - node.local_rect.y + offset.y,
    );
    if !node.input_region.contains(surface_local) {
        return None;
    }
    Some(HitResult {
        node_id: node.id,
        surface_id,
        window_id,
        local_pos: surface_local,
        is_clone,
        is_layer,
    })
}

/// Surface-only hit-test convenience wrapper. Returns `None` if compositor tab chrome occludes
/// surfaces at `world_point`.
#[must_use]
pub fn hit_test(scene: &SceneGraph, world_point: Point) -> Option<HitResult> {
    match hit_test_scene(scene, world_point) {
        Some(SceneHit::Surface(hit)) => Some(hit),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::f32::consts::FRAC_PI_2;

    use poise_math::{Mat4, Rect, Squircle};
    use poise_scene::SceneNodeKind;

    use super::*;

    #[test]
    fn hit_test_handles_scaled_and_rotated_clones() {
        let mut scene = SceneGraph::new();
        let surf = scene.surfaces.create_surface();
        let clone_id = scene.add_clone(
            scene.root,
            surf,
            Some(WindowId(9)),
            Rect::new(0.0, 0.0, 200.0, 100.0),
            true,
        );
        // Scale by 0.5 and rotate 90° around origin, then translate to (300, 100).
        // Local (100, 50) -> scaled (50, 25) -> rotated (-25, 50) -> translated (275, 150).
        let transform = Mat4::translation(300.0, 100.0, 0.0)
            * Mat4::rotation_z(FRAC_PI_2)
            * Mat4::scale(0.5, 0.5, 1.0);
        scene.get_mut(clone_id).unwrap().transform = transform;

        let hit = hit_test(&scene, Point::new(275.0, 150.0)).expect("should hit transformed clone");
        assert_eq!(hit.node_id, clone_id);
        assert_eq!(hit.window_id, Some(WindowId(9)));
        assert!(hit.is_clone);
        assert!((hit.local_pos.x - 100.0).abs() < 1e-2);
        assert!((hit.local_pos.y - 50.0).abs() < 1e-2);

        assert!(hit_test(&scene, Point::new(10.0, 10.0)).is_none());
    }

    #[test]
    fn hit_test_respects_squircle_clip_corners() {
        let mut scene = SceneGraph::new();
        let surf = scene.surfaces.create_surface();
        let id = scene.add_node(
            scene.root,
            SceneNodeKind::SurfaceInstance {
                surface: surf,
                window: Some(WindowId(1)),
                use_frozen_snapshot: false,
            },
            Rect::new(0.0, 0.0, 100.0, 100.0),
        );
        scene.get_mut(id).unwrap().clip = Some(Squircle::smooth(24.0));

        assert!(hit_test(&scene, Point::new(50.0, 50.0)).is_some());
        assert!(hit_test(&scene, Point::new(1.0, 1.0)).is_none());
    }

    #[test]
    fn hit_test_layer_input_region_passes_through_to_window_below() {
        let mut scene = SceneGraph::new();
        let win_surf = scene.surfaces.create_surface();
        let layer_surf = scene.surfaces.create_surface();
        scene.surfaces.set_input_region(
            layer_surf,
            poise_scene::InputRegion::from_rects(vec![Rect::new(100.0, 10.0, 200.0, 40.0)]),
        );

        let win_node = scene.add_node(
            scene.root,
            SceneNodeKind::SurfaceInstance {
                surface: win_surf,
                window: Some(WindowId(42)),
                use_frozen_snapshot: false,
            },
            Rect::new(0.0, 0.0, 1280.0, 720.0),
        );
        scene.get_mut(win_node).unwrap().z_index = 10;

        let layer_node = scene.add_node(
            scene.root,
            SceneNodeKind::LayerSurface {
                surface: layer_surf,
                namespace: "swaypplet-bar".to_string(),
            },
            Rect::new(0.0, 0.0, 1280.0, 60.0),
        );
        scene.get_mut(layer_node).unwrap().z_index = 600;

        // Inside layer's input region -> hits layer surface.
        let hit_bar = hit_test(&scene, Point::new(150.0, 25.0)).expect("hits bar pill");
        assert!(hit_bar.is_layer);
        assert_eq!(hit_bar.surface_id, layer_surf);
        assert_eq!(hit_bar.window_id, None);

        // Outside layer's input region (e.g. x=20, y=25) -> passes through to window 42 underneath!
        let hit_win = hit_test(&scene, Point::new(20.0, 25.0)).expect("passes through to window");
        assert!(!hit_win.is_layer);
        assert_eq!(hit_win.window_id, Some(WindowId(42)));
    }

    #[test]
    fn hit_test_scene_hits_tab_slots_and_respects_floating_window_occlusion() {
        let mut scene = SceneGraph::new();
        let tab_node = scene.add_node(
            scene.root,
            SceneNodeKind::TabSlot {
                container: NodeId(1),
                child: NodeId(2),
                window: Some(WindowId(10)),
                is_leaf: true,
                active: false,
                focused: false,
                color: poise_math::LinearRgba::new(0.1, 0.1, 0.15, 1.0),
            },
            Rect::new(0.0, 0.0, 300.0, 26.0),
        );
        scene.get_mut(tab_node).unwrap().z_index = 19;

        // Uncovered tab slot hits SceneHit::Tab, while surface-only hit_test returns None.
        match hit_test_scene(&scene, Point::new(150.0, 12.0)) {
            Some(SceneHit::Tab(tab)) => {
                assert_eq!(tab.container_id, NodeId(1));
                assert_eq!(tab.child_id, NodeId(2));
                assert_eq!(tab.window_id, Some(WindowId(10)));
                assert!(tab.is_leaf);
            }
            other => panic!("expected SceneHit::Tab, got {other:?}"),
        }
        assert!(hit_test(&scene, Point::new(150.0, 12.0)).is_none());

        // Floating window at z=100 overlapping x=100..250 must occlude the tab slot underneath!
        let float_surf = scene.surfaces.create_surface();
        let float_node = scene.add_node(
            scene.root,
            SceneNodeKind::SurfaceInstance {
                surface: float_surf,
                window: Some(WindowId(99)),
                use_frozen_snapshot: false,
            },
            Rect::new(100.0, 0.0, 150.0, 120.0),
        );
        scene.get_mut(float_node).unwrap().z_index = 100;

        match hit_test_scene(&scene, Point::new(150.0, 12.0)) {
            Some(SceneHit::Surface(hit)) => assert_eq!(hit.window_id, Some(WindowId(99))),
            other => panic!("expected floating window to occlude tab bar, got {other:?}"),
        }
        // Left of the floating window (x=50, y=12) still hits the tab slot!
        assert!(matches!(
            hit_test_scene(&scene, Point::new(50.0, 12.0)),
            Some(SceneHit::Tab(_))
        ));
    }
}
