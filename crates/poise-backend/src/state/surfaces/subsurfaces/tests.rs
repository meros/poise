//! Subsurfaces that come, move and go.

use poise_scene::BufferHandle;

use super::*;

/// What the sync did before it compared first: every update made, then each written unless
/// its node already is there.
fn reference(scene: &mut SceneGraph, subsurfaces: &poise_scene::SurfaceMap<TrackedSubsurface>) {
    let all: Vec<SubsurfaceUpdate> = subsurfaces
        .values()
        .filter_map(|sub| subsurface_update(scene, sub))
        .collect();
    for u in all {
        if !subsurface_unchanged(scene, &u)
            && let Some(node) = scene.get_mut(u.node_id)
        {
            node.local_rect = u.rect;
            node.z_index = u.z_index;
            node.below_parent = u.below_parent;
            node.visible = u.visible;
            node.opacity = 1.0;
            node.only_output = None;
        }
    }
}

/// A node, its rectangle, its height and whether it lies below its parent, and how it shows.
type Placed = (SceneNodeId, [f32; 4], (i32, bool), bool, f32, bool);

fn placed(scene: &SceneGraph) -> Vec<Placed> {
    scene
        .nodes
        .values()
        .map(|n| {
            let r = n.local_rect;
            (
                n.id,
                [r.x, r.y, r.w, r.h],
                (n.z_index, n.below_parent),
                n.visible,
                n.opacity,
                n.only_output.is_some(),
            )
        })
        .collect()
}

/// Over random windows with subsurfaces, nested ones too, and random changes, the sync that
/// compares first places every node as the one before it did, frame after frame.
#[test]
fn comparing_first_places_subsurfaces_as_before() {
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let mut next = move |n: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state % n.max(1)
    };
    let mut writes_saved = 0;
    for _ in 0..40 {
        let mut scene = SceneGraph::new();
        let mut subsurfaces = poise_scene::SurfaceMap::default();
        let mut surface_nodes = Vec::new();
        let mut buffer = 0;
        let mut commit = |scene: &mut SceneGraph, sid: SurfaceId, w: u32, h: u32| {
            buffer += 1;
            scene.surfaces.commit_buffer(
                sid,
                Some(BufferHandle {
                    id: buffer,
                    width: w,
                    height: h,
                    opaque: true,
                    generation: 1,
                    turn: poise_types::OutputTransform::Normal,
                }),
                vec![],
            );
        };
        for _ in 0..1 + next(5) {
            let group = scene.add_node(
                scene.root,
                SceneNodeKind::Group {
                    offscreen_required: false,
                },
                Rect::new(0.0, 0.0, 400.0, 300.0),
            );
            let sid = scene.surfaces.create_surface();
            commit(&mut scene, sid, 400, 300);
            let node = scene.add_node(
                group,
                SceneNodeKind::SurfaceInstance {
                    surface: sid,
                    window: None,
                    use_frozen_snapshot: false,
                },
                Rect::new(next(50) as f32, next(50) as f32, 400.0, 300.0),
            );
            surface_nodes.push((node, sid));
        }
        for _ in 0..next(8) {
            let (parent_node, parent_sid) =
                surface_nodes[next(surface_nodes.len() as u64) as usize];
            let sid = scene.surfaces.create_surface();
            commit(&mut scene, sid, 1 + next(200) as u32, 1 + next(100) as u32);
            let node = scene.add_node(
                parent_node,
                SceneNodeKind::SurfaceInstance {
                    surface: sid,
                    window: None,
                    use_frozen_snapshot: false,
                },
                Rect::ZERO,
            );
            subsurfaces.insert(
                sid,
                TrackedSubsurface {
                    parent_surface: parent_sid,
                    surface_id: sid,
                    scene_node: node,
                    offset: Point::new(next(100) as f32, next(100) as f32),
                    z_order: next(3) as i32 - 1,
                    hidden: false,
                },
            );
            // A subsurface may have subsurfaces of its own.
            surface_nodes.push((node, sid));
        }
        let mut updates = Vec::new();
        for _frame in 0..30 {
            // Changes between frames.
            for _ in 0..next(4) {
                let (node, sid) = surface_nodes[next(surface_nodes.len() as u64) as usize];
                match next(6) {
                    0 => {
                        let n = scene.get_mut(node).expect("in");
                        n.local_rect.x += next(20) as f32 - 10.0;
                    }
                    1 => commit(&mut scene, sid, 1 + next(300) as u32, 1 + next(200) as u32),
                    2 => scene.surfaces.set_viewport(
                        sid,
                        None,
                        (next(2) == 0).then(|| (10.0 + next(90) as f32, 10.0 + next(90) as f32)),
                    ),
                    3 => {
                        let n = scene.get_mut(node).expect("in");
                        n.visible = !n.visible;
                    }
                    4 => scene.get_mut(node).expect("in").z_index = next(4) as i32,
                    _ => {
                        if let Some(sub) = subsurfaces.get_mut(&sid) {
                            sub.offset.y += 3.0;
                        }
                    }
                }
            }
            let mut old = scene.clone();
            reference(&mut old, &subsurfaces);
            subsurface_updates(&scene, &subsurfaces, &mut updates);
            if updates.is_empty() {
                writes_saved += 1;
            }
            apply_subsurface_updates(&mut scene, &updates);
            assert_eq!(placed(&scene), placed(&old));
        }
    }
    assert!(
        writes_saved > 100,
        "{writes_saved} frames had nothing to place"
    );
}
