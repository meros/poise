use poise_math::Point;
use poise_scene::{SceneGraph, SceneNodeId, SceneNodeKind, SurfaceId};
use poise_wm::WindowId;

/// Result of hit-testing a pointer/touch point against `poise-scene`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HitResult {
    pub node_id: SceneNodeId,
    pub surface_id: SurfaceId,
    pub window_id: Option<WindowId>,
    /// Coordinates in the hit node's local surface space `(0..w, 0..h)`.
    pub local_pos: Point,
    pub is_clone: bool,
}

/// Single source of truth for pointer/touch hit-testing.
///
/// Walks `scene` in reverse paint order (topmost visible surface first) and transforms
/// `world_point` through each node's inverse `world_transform` (`Mat4`), so scaled,
/// rotated, tilted, or cloned windows hit-test accurately.
#[must_use]
pub fn hit_test(scene: &SceneGraph, world_point: Point) -> Option<HitResult> {
    let paint_list = scene.collect_paint_order();
    for node in paint_list.iter().rev() {
        let (surface_id, window_id, is_clone) = match node.kind {
            SceneNodeKind::SurfaceInstance {
                surface, window, ..
            } => (surface, window, false),
            SceneNodeKind::CloneNode { source, window, .. } => (source, window, true),
            _ => continue,
        };

        let Some(local) = node.world_transform.inverse_transform_point_2d(world_point) else {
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
        let surface_local = Point::new(local.x - node.local_rect.x, local.y - node.local_rect.y);
        return Some(HitResult {
            node_id: node.id,
            surface_id,
            window_id,
            local_pos: surface_local,
            is_clone,
        });
    }
    None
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
}
