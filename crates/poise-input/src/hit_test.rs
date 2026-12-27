//! What is under a point: the scene is walked from the top, through the transform of each node.

use poise_math::Point;
use poise_scene::{HitTag, ResolvedClip, SceneGraph, SceneNodeId, SceneNodeKind, SurfaceId};
use poise_types::WindowId;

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

/// Unified paint-order hit-test result: a Wayland surface, or a node the shell tagged.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SceneHit {
    Surface(HitResult),
    /// A node the shell tagged [`HitTag::Shell`] (a tab slot, a title bar, a window in an
    /// overview): the hit is the shell's, never a client's. The shell decodes `tag`.
    Shell {
        node_id: SceneNodeId,
        tag: u64,
        /// Where in the node's own rectangle, from its top-left corner.
        local: Point,
    },
}

/// Verify that `world_point` lies inside every ancestor `WindowGroup` squircle clip mask.
fn ancestor_clips_contain(clips: &[ResolvedClip], world_point: Point) -> bool {
    for ac in clips {
        let Some(local) = ac.world_transform.unproject_to_z0(world_point) else {
            return false;
        };
        if !ac.local_rect.contains(local) || !ac.clip.contains(local, ac.local_rect) {
            return false;
        }
    }
    true
}

/// Verify that `world_point` lies inside the node's resolved `clip_rect` and every ancestor
/// `WindowGroup` squircle clip: what is clipped away is neither drawn nor hit.
///
/// `ahead`: the point is one of [`aim`], which has looked at what cuts the picture on the screen.
fn node_clips_contain(node: &poise_scene::ResolvedNode, world_point: Point, ahead: bool) -> bool {
    (ahead || node.clip_rect.is_none_or(|c| c.contains(world_point)))
        && ancestor_clips_contain(&node.ancestor_clips, world_point)
}

/// Where a hit at `world_point` meets `node` as it is drawn now, and whether that is another point
/// because the node takes hits where it goes ([`SceneGraph::set_hits_ahead`]). `None`: no hits.
fn aim(
    scene: &SceneGraph,
    node: &poise_scene::ResolvedNode,
    world_point: Point,
) -> Option<(Point, bool)> {
    match scene.hit_ahead(node.id, world_point) {
        Some(at) => Some((at?, true)),
        None => Some((world_point, false)),
    }
}

/// Single source of truth for pointer/touch hit-testing across surfaces and the shell's tagged
/// nodes (contract 1: [`HitTag`]).
///
/// Walks the generation-cached paint list in reverse order (topmost visible node first), honors
/// ancestor `WindowGroup` transforms & $C^2$ squircle clips, and unprojects `world_point` onto
/// each node's $z = 0$ local plane via `Mat4::unproject_to_z0`, so scaled, rotated, perspective-
/// transformed, and cloned surfaces receive exact surface-local coordinates.
#[must_use]
pub fn hit_test_scene(scene: &SceneGraph, world_point: Point) -> Option<SceneHit> {
    let paint_list = scene.collect_paint_order();
    for node in paint_list.iter().rev() {
        match node.hit {
            HitTag::Inert => continue,
            HitTag::Shell(tag) => {
                if let Some(local) = node_local_point(scene, node, world_point) {
                    return Some(SceneHit::Shell {
                        node_id: node.id,
                        tag,
                        local: Point::new(local.x - node.local_rect.x, local.y - node.local_rect.y),
                    });
                }
                continue;
            }
            HitTag::Auto | HitTag::Client => {}
        }
        match node.kind {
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

/// `world_point` in the node's local plane, when it falls inside the node and its clips.
fn node_local_point(
    scene: &SceneGraph,
    node: &poise_scene::ResolvedNode,
    world_point: Point,
) -> Option<Point> {
    let (world_point, ahead) = aim(scene, node, world_point)?;
    if !node_clips_contain(node, world_point, ahead) {
        return None;
    }
    let local = node.world_transform.unproject_to_z0(world_point)?;
    if !node.local_rect.contains(local) {
        return None;
    }
    if let Some(clip) = node.local_clip
        && !clip.contains(local, node.local_rect)
    {
        return None;
    }
    Some(local)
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
    let (world_point, ahead) = aim(scene, node, world_point)?;
    let hit_place = scene.hit_place(node.id);
    // The clips first: a rectangle or two, where the unprojection solves the node's transform.
    // Most windows under a moving pointer are out of their clip, and each motion tests them all.
    // Before them, the box around the node (`world_bounds`, with a pixel for rounding): a
    // point outside it is outside the node, whatever the clips say.
    if hit_place.is_none()
        && (!node.world_bounds.expand(1.0).contains(world_point)
            || !node_clips_contain(node, world_point, ahead))
    {
        return None;
    }
    let mut local = node.world_transform.unproject_to_z0(world_point)?;
    if let Some((at, place)) = hit_place {
        // On its way to `place`: it takes the hits there, not where it is drawn now.
        if !place.contains(local)
            || (!ahead && node.clip_rect.is_some_and(|c| !c.contains(world_point)))
        {
            return None;
        }
        let drawn = scene.get(at)?.local_rect;
        local = Point::new(local.x + drawn.x - place.x, local.y + drawn.y - place.y);
        if at != node.id && !node.local_rect.contains(local) {
            return None;
        }
    } else {
        if !node.local_rect.contains(local) {
            return None;
        }
        if let Some(clip) = node.local_clip
            && !clip.contains(local, node.local_rect)
        {
            return None;
        }
    }

    let src = scene.surfaces.get(surface_id);
    let offset = src.map_or(Point::ZERO, poise_scene::SurfaceSource::content_offset);
    let surface_local = if is_clone
        && let Some(s) = src
        && let Some(buf) = node.buffer
        && node.local_rect.w > 0.0
        && node.local_rect.h > 0.0
    {
        // Clones scale the entire source surface into `local_rect`: map normalized UVs back
        // into the source surface's logical content space.
        let content = s.content_bounds(buf);
        let u = (local.x - node.local_rect.x) / node.local_rect.w;
        let v = (local.y - node.local_rect.y) / node.local_rect.h;
        Point::new(u * content.w + offset.x, v * content.h + offset.y)
    } else {
        Point::new(
            local.x - node.local_rect.x + offset.x,
            local.y - node.local_rect.y + offset.y,
        )
    };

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

/// Surface-only hit-test convenience wrapper. Returns `None` if a node of the shell occludes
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
    use std::f32::consts::{FRAC_PI_2, FRAC_PI_6};

    use poise_math::{Mat4, Rect, Squircle};
    use poise_scene::{BufferHandle, SceneNodeKind};

    use super::*;

    /// A node tagged for the shell takes the hit, also over a window, and a node tagged inert
    /// lets it through to what is below.
    #[test]
    fn hit_tags_decide_who_gets_the_hit() {
        let mut scene = SceneGraph::new();
        let surf = scene.surfaces.create_surface();
        let window = scene.add_node(
            scene.root,
            SceneNodeKind::SurfaceInstance {
                surface: surf,
                window: Some(WindowId(1)),
                use_frozen_snapshot: false,
            },
            Rect::new(0.0, 0.0, 400.0, 300.0),
        );
        let title = scene.add_node(
            scene.root,
            SceneNodeKind::SolidRect {
                color: poise_math::LinearRgba::new(1.0, 1.0, 1.0, 1.0),
            },
            Rect::new(0.0, 0.0, 400.0, 24.0),
        );
        scene.get_mut(title).unwrap().z_index = 1;
        let p = Point::new(10.0, 10.0);
        // Auto: a solid rect takes no hit, the window below does.
        assert!(
            matches!(hit_test_scene(&scene, p), Some(SceneHit::Surface(h)) if h.node_id == window)
        );
        scene.get_mut(title).unwrap().hit = HitTag::Shell(7);
        assert_eq!(
            hit_test_scene(&scene, Point::new(30.0, 12.0)),
            Some(SceneHit::Shell {
                node_id: title,
                tag: 7,
                local: Point::new(30.0, 12.0)
            })
        );
        assert!(
            hit_test(&scene, p).is_none(),
            "the shell's part covers the client"
        );
        // A window drawn for the shell (an overview) gives the client no hit.
        scene.get_mut(title).unwrap().hit = HitTag::Inert;
        scene.get_mut(window).unwrap().hit = HitTag::Shell(9);
        assert!(matches!(
            hit_test_scene(&scene, p),
            Some(SceneHit::Shell { tag: 9, .. })
        ));
        scene.get_mut(window).unwrap().hit = HitTag::Inert;
        assert_eq!(hit_test_scene(&scene, p), None);
    }

    /// What a `clip_rect` hides is not hit: the window under the next one shows through there.
    /// A window on its way to another place takes hits there at once, with what is below its
    /// node, and lets through those where it is only drawn still.
    #[test]
    fn a_window_on_its_way_is_hit_where_it_goes() {
        let mut scene = SceneGraph::new();
        let root = scene.root;
        let mut add = |parent, rect, id| {
            let surface = scene.surfaces.create_surface();
            let kind = SceneNodeKind::SurfaceInstance {
                surface,
                window: Some(WindowId(id)),
                use_frozen_snapshot: false,
            };
            scene.add_node(parent, kind, rect)
        };
        let under = add(root, Rect::new(0.0, 0.0, 800.0, 600.0), 1);
        let window = add(root, Rect::new(400.0, 0.0, 400.0, 600.0), 2);
        let child = add(window, Rect::new(410.0, 10.0, 20.0, 20.0), 3);
        let at = |scene: &SceneGraph, x, y| hit_test(scene, Point::new(x, y)).map(|h| h.node_id);
        assert_eq!(at(&scene, 100.0, 300.0), Some(under));

        scene.set_hit_place(window, Some(Rect::new(0.0, 0.0, 800.0, 600.0)));
        let hit = hit_test(&scene, Point::new(100.0, 300.0)).expect("hit");
        assert_eq!(
            (hit.node_id, hit.local_pos),
            (window, Point::new(100.0, 300.0))
        );
        assert_eq!(at(&scene, 15.0, 15.0), Some(child));

        scene.set_hit_place(window, Some(Rect::new(600.0, 0.0, 200.0, 600.0)));
        assert_eq!(at(&scene, 450.0, 300.0), Some(under));
        assert_eq!(at(&scene, 700.0, 300.0), Some(window));
        scene.set_hit_place(window, Some(Rect::ZERO));
        assert_eq!(at(&scene, 700.0, 300.0), Some(under));
        scene.set_hit_place(window, None);
        assert_eq!(at(&scene, 450.0, 300.0), Some(window));
    }

    /// A workspace that slides in takes hits where it will be, only on its own screen, and one
    /// that slides out takes none.
    #[test]
    fn what_slides_is_hit_where_it_goes() {
        let mut scene = SceneGraph::new();
        let screen = Rect::new(0.0, 0.0, 800.0, 600.0);
        let mut slide = |from: f32, to: f32, part, id| {
            let kind = SceneNodeKind::Group {
                offscreen_required: false,
            };
            let group = scene.add_node(scene.root, kind, screen);
            scene.get_mut(group).unwrap().clip_rect = Some(screen);
            let surface = scene.surfaces.create_surface();
            let kind = SceneNodeKind::SurfaceInstance {
                surface,
                window: Some(WindowId(id)),
                use_frozen_snapshot: false,
            };
            // Wider than the screen, as a strip is.
            scene.add_node(group, kind, Rect::new(0.0, 0.0, 1000.0, 600.0));
            let at = |x| poise_scene::NodeView {
                offset: Point::new(x, 0.0),
                ..poise_scene::NodeView::REST
            };
            let spring = poise_scene::Transition::Spring(poise_math::SpringConfig::snappy());
            let jump = poise_scene::Transition::Jump;
            scene.move_view(group, at(from), Point::ZERO, jump, 0);
            scene.move_view(group, at(to), Point::ZERO, spring, 0);
            scene.set_hits_ahead(group, Some(part));
        };
        slide(-300.0, -800.0, Rect::ZERO, 1);
        slide(500.0, 0.0, screen, 2);
        let hit = hit_test(&scene, Point::new(100.0, 300.0)).expect("hit");
        assert_eq!(hit.window_id, Some(WindowId(2)));
        assert_eq!(hit.local_pos, Point::new(100.0, 300.0));
        assert!(hit_test(&scene, Point::new(900.0, 300.0)).is_none());
    }

    #[test]
    fn hit_test_honors_clip_rect() {
        let mut scene = SceneGraph::new();
        let below = scene.surfaces.create_surface();
        let below_node = scene.add_node(
            scene.root,
            SceneNodeKind::SurfaceInstance {
                surface: below,
                window: Some(WindowId(1)),
                use_frozen_snapshot: false,
            },
            Rect::new(0.0, 0.0, 400.0, 100.0),
        );
        let space = scene.add_node(
            scene.root,
            SceneNodeKind::Group {
                offscreen_required: false,
            },
            Rect::new(0.0, 0.0, 400.0, 100.0),
        );
        scene.get_mut(space).unwrap().clip_rect = Some(Rect::new(0.0, 0.0, 200.0, 100.0));
        scene.get_mut(space).unwrap().z_index = 1;
        let surf = scene.surfaces.create_surface();
        let strip = scene.add_node(
            space,
            SceneNodeKind::SurfaceInstance {
                surface: surf,
                window: Some(WindowId(2)),
                use_frozen_snapshot: false,
            },
            Rect::new(100.0, 0.0, 300.0, 100.0),
        );

        let hit = hit_test(&scene, Point::new(150.0, 50.0)).expect("inside the clip");
        assert_eq!(hit.node_id, strip);
        let hit = hit_test(&scene, Point::new(250.0, 50.0)).expect("past the clip");
        assert_eq!(
            hit.node_id, below_node,
            "the clipped strip is not hit past its clip"
        );
    }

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
    fn hit_test_unprojects_3d_perspective_surface_and_honors_window_group_clip() {
        let mut scene = SceneGraph::new();
        let surf = scene.surfaces.create_surface();
        let rect = Rect::new(100.0, 100.0, 400.0, 300.0);
        let group = scene.add_node(
            scene.root,
            SceneNodeKind::Group {
                offscreen_required: false,
            },
            rect,
        );
        let pivot = rect.center();
        let persp = Mat4::translation(pivot.x, pivot.y, 0.0)
            * Mat4::perspective_z(1200.0)
            * Mat4::rotation_y(FRAC_PI_6)
            * Mat4::scale(0.75, 0.75, 1.0)
            * Mat4::translation(-pivot.x, -pivot.y, 0.0);
        {
            let g = scene.get_mut(group).unwrap();
            g.transform = persp;
            g.clip = Some(Squircle::smooth(32.0));
        }
        let child = scene.add_node(
            group,
            SceneNodeKind::SurfaceInstance {
                surface: surf,
                window: Some(WindowId(7)),
                use_frozen_snapshot: false,
            },
            rect,
        );

        // Interior point (local offset 120, 90 -> local (220, 190)) projects and unprojects cleanly.
        let world_inside = persp.transform_point_2d(Point::new(220.0, 190.0));
        let hit = hit_test(&scene, world_inside).expect("interior point must hit");
        assert_eq!(hit.node_id, child);
        assert!((hit.local_pos.x - 120.0).abs() < 0.05);
        assert!((hit.local_pos.y - 90.0).abs() < 0.05);

        // Corner point clipped out by ancestor WindowGroup's Squircle(32.0) must miss even though
        // the child itself has `clip = None`.
        let world_corner = persp.transform_point_2d(Point::new(101.0, 101.0));
        assert!(
            hit_test(&scene, world_corner).is_none(),
            "ancestor WindowGroup squircle clip must reject corner hits"
        );

        // Repeated hit tests must reuse the generation-cached paint list (zero extra rebuilds).
        let rebuilds_before = scene.paint_order_cache_rebuilds();
        let _ = hit_test(&scene, world_inside);
        let _ = hit_test(&scene, world_corner);
        assert_eq!(scene.paint_order_cache_rebuilds(), rebuilds_before);
    }

    #[test]
    fn hit_test_clone_with_buffer_maps_into_source_surface_coordinates() {
        let mut scene = SceneGraph::new();
        let surf = scene.surfaces.create_surface();
        scene.surfaces.commit_buffer(
            surf,
            Some(BufferHandle {
                id: 5,
                width: 800,
                height: 600,
                opaque: true,
                generation: 1,
            }),
            vec![],
        );
        // Thumbnail card at (700, 50, 320, 240) displaying an 800x600 surface.
        scene.add_clone(
            scene.root,
            surf,
            Some(WindowId(3)),
            Rect::new(700.0, 50.0, 320.0, 240.0),
            true,
        );
        let hit = hit_test(&scene, Point::new(860.0, 170.0)).expect("center of thumbnail");
        assert!(hit.is_clone);
        assert!((hit.local_pos.x - 400.0).abs() < 0.1);
        assert!((hit.local_pos.y - 300.0).abs() < 0.1);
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
                namespace: "posture-bar".to_string(),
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
    fn hit_test_scene_hits_tagged_tab_slots_and_respects_floating_window_occlusion() {
        let mut scene = SceneGraph::new();
        let tab_node = scene.add_node(
            scene.root,
            SceneNodeKind::TabSlot {
                container: 1,
                child: 2,
                window: Some(WindowId(10)),
                is_leaf: true,
                active: false,
                focused: false,
                color: poise_math::LinearRgba::new(0.1, 0.1, 0.15, 1.0),
            },
            Rect::new(0.0, 0.0, 300.0, 26.0),
        );
        scene.get_mut(tab_node).unwrap().z_index = 19;
        // Untagged, a tab slot takes no hit: only what a look tags is the shell's.
        assert_eq!(hit_test_scene(&scene, Point::new(150.0, 12.0)), None);
        scene.get_mut(tab_node).unwrap().hit = HitTag::Shell(12);

        // Uncovered tab slot hits SceneHit::Shell, while surface-only hit_test returns None.
        match hit_test_scene(&scene, Point::new(150.0, 12.0)) {
            Some(SceneHit::Shell { node_id, tag, .. }) => {
                assert_eq!(node_id, tab_node);
                assert_eq!(tag, 12);
            }
            other => panic!("expected SceneHit::Shell, got {other:?}"),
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
            Some(SceneHit::Shell { tag: 12, .. })
        ));
    }
}
