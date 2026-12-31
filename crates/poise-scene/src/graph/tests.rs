//! The graph as a whole: what it draws, what it keeps and what it calls damage.

use super::*;
use crate::BufferHandle;
use crate::EffectShape;
use crate::SurfaceEffectShapeState;
use poise_math::{LinearRgba, SpringConfig, Squircle};
use poise_types::OutputTransform;

/// A node's place rests within a quarter of a physical pixel: 0.2 logical px is that at scale
/// 1, but almost half a pixel at scale 2, where it goes on. Its opacity is not touched.
#[test]
fn places_rest_within_a_quarter_of_a_physical_pixel() {
    for (scale, rests) in [(1.0, true), (2.0, false)] {
        let mut graph = SceneGraph::new();
        graph.set_rest_scale(scale);
        let id = graph.add_node(
            graph.root,
            SceneNodeKind::Group {
                offscreen_required: false,
            },
            Rect::new(0.0, 0.0, 100.0, 100.0),
        );
        // 0.2 px from its goal, and slow, after this long.
        graph.animate_rect_to(
            id,
            Rect::new(100.0, 0.0, 100.0, 100.0),
            SpringConfig::critically_damped(420.0),
        );
        let still = graph.tick_f64(0.435);
        let node = &graph.nodes[&id];
        assert_eq!(!still, rests, "scale {scale}");
        assert_eq!(
            node.local_rect.x == 100.0,
            rests,
            "scale {scale}: {}",
            node.local_rect.x
        );
    }
}

#[test]
fn clone_node_shares_surface_source_without_duplicating_buffers() {
    let mut graph = SceneGraph::new();
    let surf = graph.surfaces.create_surface();
    let buf = BufferHandle {
        id: 42,
        width: 640,
        height: 480,
        opaque: true,
        generation: 1,
        turn: OutputTransform::Normal,
    };
    graph.surfaces.commit_buffer(surf, Some(buf), vec![]);

    let primary = graph.add_node(
        graph.root,
        SceneNodeKind::SurfaceInstance {
            surface: surf,
            window: Some(WindowId(1)),
            use_frozen_snapshot: false,
        },
        Rect::new(0.0, 0.0, 640.0, 480.0),
    );
    let clone = graph.add_clone(
        graph.root,
        surf,
        Some(WindowId(1)),
        Rect::new(700.0, 50.0, 320.0, 240.0),
        true,
    );
    assert_ne!(primary, clone);

    let list = graph.collect_paint_order();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].buffer, Some(buf));
    assert_eq!(list[1].buffer, Some(buf));
    assert!(!list[0].is_clone());
    assert!(list[1].is_clone());
}

#[test]
fn rounded_multi_subsurface_flags_offscreen_group_clip() {
    let mut graph = SceneGraph::new();
    let parent_surf = graph.surfaces.create_surface();
    let child_surf = graph.surfaces.create_surface();
    graph.surfaces.attach_subsurface(parent_surf, child_surf);

    let node_id = graph.add_node(
        graph.root,
        SceneNodeKind::SurfaceInstance {
            surface: parent_surf,
            window: Some(WindowId(7)),
            use_frozen_snapshot: false,
        },
        Rect::new(0.0, 0.0, 400.0, 300.0),
    );
    graph.get_mut(node_id).unwrap().clip = Some(Squircle::smooth(12.0));

    let list = graph.collect_paint_order();
    assert!(list[0].needs_offscreen_clip);
}

#[test]
fn surface_instance_clips_one_to_one_and_scales_cleanly_through_window_group_mat4() {
    let mut graph = SceneGraph::new();
    let surf = graph.surfaces.create_surface();
    let buf = BufferHandle {
        id: 7,
        width: 800,
        height: 600,
        opaque: true,
        generation: 1,
        turn: OutputTransform::Normal,
    };
    graph.surfaces.commit_buffer(surf, Some(buf), vec![]);

    graph.add_node(
        graph.root,
        SceneNodeKind::SurfaceInstance {
            surface: surf,
            window: Some(WindowId(1)),
            use_frozen_snapshot: false,
        },
        Rect::new(10.0, 20.0, 640.0, 720.0),
    );
    graph.add_clone(
        graph.root,
        surf,
        Some(WindowId(1)),
        Rect::new(700.0, 50.0, 320.0, 240.0),
        true,
    );

    let list = graph.collect_paint_order();
    assert_eq!(list.len(), 2);
    // Live SurfaceInstance: cropped to 640 wide, natural 600 tall (not squashed or stretched).
    assert_eq!(list[0].world_bounds, Rect::new(10.0, 20.0, 640.0, 720.0));
    assert_eq!(list[0].surface_bounds, Rect::new(10.0, 20.0, 640.0, 600.0));
    assert_eq!(list[0].src_rect, Some(Rect::new(0.0, 0.0, 640.0, 600.0)));
    // CloneNode thumbnail: scales the entire buffer into its 320x240 card.
    assert_eq!(list[1].surface_bounds, Rect::new(700.0, 50.0, 320.0, 240.0));
    assert_eq!(list[1].src_rect, None);

    // WindowGroup at 0.5x Mat4 scale scales the clipped surface without any `surface_scale` hack.
    let group = graph.add_node(
        graph.root,
        SceneNodeKind::Group {
            offscreen_required: false,
        },
        Rect::new(100.0, 100.0, 640.0, 720.0),
    );
    graph.get_mut(group).unwrap().transform =
        Mat4::scale_around(0.5, 0.5, poise_math::Point::new(100.0, 100.0));
    graph.add_node(
        group,
        SceneNodeKind::SurfaceInstance {
            surface: surf,
            window: Some(WindowId(2)),
            use_frozen_snapshot: false,
        },
        Rect::new(100.0, 100.0, 640.0, 720.0),
    );
    let list = graph.collect_paint_order();
    assert_eq!(list[2].world_bounds, Rect::new(100.0, 100.0, 320.0, 360.0));
    assert_eq!(
        list[2].surface_bounds,
        Rect::new(100.0, 100.0, 320.0, 300.0)
    );
    assert_eq!(list[2].src_rect, Some(Rect::new(0.0, 0.0, 640.0, 600.0)));
}

#[test]
fn collect_paint_order_caches_per_generation_and_invalidates_on_mutations() {
    let mut graph = SceneGraph::new();
    let surf = graph.surfaces.create_surface();
    let group = graph.add_node(
        graph.root,
        SceneNodeKind::Group {
            offscreen_required: false,
        },
        Rect::new(0.0, 0.0, 400.0, 300.0),
    );
    let node = graph.add_node(
        group,
        SceneNodeKind::SurfaceInstance {
            surface: surf,
            window: Some(WindowId(1)),
            use_frozen_snapshot: false,
        },
        Rect::new(0.0, 0.0, 400.0, 300.0),
    );

    let a = graph.collect_paint_order();
    assert_eq!(graph.paint_order_cache_rebuilds(), 1);
    let b = graph.collect_paint_order();
    assert_eq!(graph.paint_order_cache_rebuilds(), 1);
    assert!(
        Arc::ptr_eq(&a, &b),
        "cache hit must reuse the exact Arc allocation"
    );

    // Mutating group transform invalidates the cache.
    graph.get_mut(group).unwrap().transform = Mat4::translation(50.0, 25.0, 0.0);
    let c = graph.collect_paint_order();
    assert_eq!(graph.paint_order_cache_rebuilds(), 2);
    assert!(!Arc::ptr_eq(&b, &c));
    assert_eq!(c[0].world_bounds, Rect::new(50.0, 25.0, 400.0, 300.0));

    // Mutating surface store invalidates the cache.
    let buf = BufferHandle {
        id: 99,
        width: 400,
        height: 300,
        opaque: true,
        generation: 1,
        turn: OutputTransform::Normal,
    };
    graph.surfaces.commit_buffer(surf, Some(buf), vec![]);
    let d = graph.collect_paint_order();
    assert_eq!(graph.paint_order_cache_rebuilds(), 3);
    assert_eq!(d[0].buffer, Some(buf));

    // Mutating clip invalidates the cache.
    graph.get_mut(node).unwrap().clip = Some(Squircle::smooth(10.0));
    let e = graph.collect_paint_order();
    assert_eq!(graph.paint_order_cache_rebuilds(), 4);
    assert_eq!(e[0].local_clip, Some(Squircle::smooth(10.0)));

    // Repeated calls with identical overrides reuse the cache.
    graph.set_overrides(vec![]);
    let f = graph.collect_paint_order();
    assert_eq!(graph.paint_order_cache_rebuilds(), 4);
    assert!(Arc::ptr_eq(&e, &f));
}

/// `clip_rect` resolves to the world-space intersection of a node's and its ancestors'
/// clip rects, follows transforms, drops what it hides completely, and bounds the damage of
/// what moves under it, also a client's buffer damage.
#[test]
fn clip_rect_resolves_nested_drops_hidden_and_bounds_damage() {
    let mut graph = SceneGraph::new();
    let space = graph.add_node(
        graph.root,
        SceneNodeKind::Group {
            offscreen_required: false,
        },
        Rect::new(0.0, 0.0, 400.0, 200.0),
    );
    graph.get_mut(space).unwrap().clip_rect = Some(Rect::new(0.0, 0.0, 300.0, 200.0));
    let window = graph.add_node(
        space,
        SceneNodeKind::Group {
            offscreen_required: false,
        },
        Rect::new(200.0, 0.0, 200.0, 100.0),
    );
    graph.get_mut(window).unwrap().clip_rect = Some(Rect::new(200.0, 10.0, 200.0, 100.0));
    let surf = graph.surfaces.create_surface();
    graph.surfaces.commit_buffer(
        surf,
        Some(BufferHandle {
            id: 1,
            width: 200,
            height: 100,
            opaque: true,
            generation: 1,
            turn: OutputTransform::Normal,
        }),
        vec![],
    );
    let content = graph.add_node(
        window,
        SceneNodeKind::SurfaceInstance {
            surface: surf,
            window: Some(WindowId(1)),
            use_frozen_snapshot: false,
        },
        Rect::new(200.0, 0.0, 200.0, 100.0),
    );
    let hidden = graph.add_node(
        space,
        SceneNodeKind::SolidRect {
            color: LinearRgba::new(1.0, 0.0, 0.0, 1.0),
        },
        Rect::new(350.0, 0.0, 10.0, 10.0),
    );
    let hidden_child = graph.add_node(
        hidden,
        SceneNodeKind::SolidRect {
            color: LinearRgba::new(1.0, 0.0, 0.0, 1.0),
        },
        Rect::new(0.0, 0.0, 10.0, 10.0),
    );
    // `hidden` is drawn although it lies outside the clip: what decides is its clip rect.
    graph.get_mut(hidden).unwrap().clip_rect = Some(Rect::new(320.0, 0.0, 10.0, 10.0));

    let resolved = |g: &SceneGraph, id| {
        g.collect_paint_order()
            .iter()
            .find(|n| n.id == id)
            .map(|n| n.clip_rect)
    };
    assert_eq!(
        resolved(&graph, content),
        Some(Some(Rect::new(200.0, 10.0, 100.0, 100.0)))
    );
    assert_eq!(resolved(&graph, hidden), None, "clipped away entirely");
    assert_eq!(
        resolved(&graph, hidden_child),
        None,
        "and its children with it"
    );

    // The clip moves with its node's transform.
    graph.get_mut(space).unwrap().transform = Mat4::translation(-50.0, 0.0, 0.0);
    assert_eq!(
        resolved(&graph, content),
        Some(Some(Rect::new(150.0, 10.0, 100.0, 100.0)))
    );
    graph.get_mut(space).unwrap().transform = Mat4::IDENTITY;

    let _ = graph.commit_damage_diff();
    graph.damage.clear();
    // The window scrolls right, mostly out of the space: only the visible part is damaged.
    graph.get_mut(window).unwrap().transform = Mat4::translation(60.0, 0.0, 0.0);
    let rects = graph.commit_damage_diff();
    assert!(!rects.is_empty());
    for r in &rects {
        assert!(
            r.x >= 200.0 - 0.1 && r.right() <= 300.0 + 0.1 && r.y >= 10.0 - 0.1,
            "damage {r:?} leaves the clip"
        );
    }
    // A client's buffer damage outside the clip damages nothing.
    graph.damage.clear();
    graph.surfaces.commit_buffer(
        surf,
        Some(BufferHandle {
            id: 1,
            width: 200,
            height: 100,
            opaque: true,
            generation: 2,
            turn: OutputTransform::Normal,
        }),
        vec![Rect::new(150.0, 50.0, 20.0, 20.0)],
    );
    let rects = graph.commit_damage_diff();
    assert!(rects.is_empty(), "buffer damage past the clip: {rects:?}");
}

#[test]
fn commit_damage_diff_emits_world_space_old_union_new_and_subrect_buffer_damage() {
    let mut graph = SceneGraph::new();
    let surf = graph.surfaces.create_surface();
    let buf1 = BufferHandle {
        id: 1,
        width: 200,
        height: 100,
        opaque: true,
        generation: 1,
        turn: OutputTransform::Normal,
    };
    graph.surfaces.commit_buffer(surf, Some(buf1), vec![]);

    let group = graph.add_node(
        graph.root,
        SceneNodeKind::Group {
            offscreen_required: false,
        },
        Rect::new(0.0, 0.0, 200.0, 100.0),
    );
    let _child = graph.add_node(
        group,
        SceneNodeKind::SurfaceInstance {
            surface: surf,
            window: Some(WindowId(1)),
            use_frozen_snapshot: false,
        },
        Rect::new(0.0, 0.0, 200.0, 100.0),
    );

    // Baseline snapshot + clear initial full damage.
    let _ = graph.commit_damage_diff();
    graph.damage.clear();
    assert!(!graph.damage.is_dirty());

    // Move group by (+40, +20) via Mat4 transform -> diff emits old ∪ new in world space!
    graph.get_mut(group).unwrap().transform = Mat4::translation(40.0, 20.0, 0.0);
    let rects = graph.commit_damage_diff();
    assert_eq!(rects.len(), 1);
    assert!(rects[0].approx_eq(Rect::new(0.0, 0.0, 240.0, 120.0), 0.1));
    assert!(!graph.damage.is_full());

    // Second commit with no changes -> zero damage.
    graph.damage.clear();
    assert!(graph.commit_damage_diff().is_empty());
    assert!(!graph.damage.is_dirty());

    // Same-size buffer commit with tight 10x10 sub-rect damage at (10, 10) -> transformed to
    // world space (50, 30, 10, 10) without damaging the entire 200x100 window!
    let buf2 = BufferHandle {
        generation: 2,
        ..buf1
    };
    graph
        .surfaces
        .commit_buffer(surf, Some(buf2), vec![Rect::new(10.0, 10.0, 10.0, 10.0)]);
    let sub = graph.commit_damage_diff();
    assert_eq!(sub.len(), 1);
    assert!(sub[0].approx_eq(Rect::new(50.0, 30.0, 10.0, 10.0), 0.1));
}

/// A window with a 10 px shadow margin cropped by `set_window_geometry`, drawn at scale 2:
/// damage lands where the changed pixels are drawn, not where they would be if the node
/// showed the whole buffer.
#[test]
fn commit_damage_diff_maps_buffer_damage_through_the_window_geometry_crop() {
    let mut graph = SceneGraph::new();
    let surf = graph.surfaces.create_surface();
    let buf1 = BufferHandle {
        id: 1,
        width: 440,
        height: 240,
        opaque: false,
        generation: 1,
        turn: OutputTransform::Normal,
    };
    graph.surfaces.set_buffer_scale(surf, 2);
    graph
        .surfaces
        .set_window_geometry(surf, Some(Rect::new(10.0, 10.0, 200.0, 100.0)));
    graph.surfaces.commit_buffer(surf, Some(buf1), vec![]);
    let _node = graph.add_node(
        graph.root,
        SceneNodeKind::SurfaceInstance {
            surface: surf,
            window: Some(WindowId(1)),
            use_frozen_snapshot: false,
        },
        Rect::new(100.0, 50.0, 200.0, 100.0),
    );
    let _ = graph.commit_damage_diff();
    graph.damage.clear();

    // 40x20 logical at (30, 30) in the window: buffer pixels ((30 + 10) * 2, ...).
    let buf2 = BufferHandle {
        generation: 2,
        ..buf1
    };
    graph
        .surfaces
        .commit_buffer(surf, Some(buf2), vec![Rect::new(80.0, 80.0, 80.0, 40.0)]);
    let rects = graph.commit_damage_diff();
    assert_eq!(rects.len(), 1, "{rects:?}");
    assert!(
        rects[0].approx_eq(Rect::new(130.0, 80.0, 40.0, 20.0), 0.1),
        "{rects:?}"
    );

    // Damage only in the shadow margin is not on screen.
    let buf3 = BufferHandle {
        generation: 3,
        ..buf1
    };
    graph
        .surfaces
        .commit_buffer(surf, Some(buf3), vec![Rect::new(0.0, 0.0, 440.0, 10.0)]);
    assert!(graph.commit_damage_diff().is_empty());
}

/// A layer or window surface with liquid glass at `shape`, and no buffer yet.
fn glass_surface(layer: bool, shape: Rect) -> (SceneGraph, SurfaceId) {
    let mut graph = SceneGraph::new();
    let mut fx = LayerEffects::default();
    fx.apply_directives("liquid_glass enable").unwrap();
    graph.set_layer_effects(BTreeMap::from([("panel".to_string(), fx)]));
    let surface = graph.surfaces.create_surface();
    graph
        .surfaces
        .set_layer_namespace(surface, Some("panel".to_string()));
    set_shape(&mut graph, surface, shape);
    let kind = if layer {
        SceneNodeKind::LayerSurface {
            surface,
            namespace: "panel".to_string(),
        }
    } else {
        SceneNodeKind::SurfaceInstance {
            surface,
            window: None,
            use_frozen_snapshot: false,
        }
    };
    graph.add_node(graph.root, kind, Rect::new(0.0, 0.0, 1440.0, 900.0));
    (graph, surface)
}

fn set_shape(graph: &mut SceneGraph, surface: SurfaceId, rect: Rect) {
    graph.surfaces.set_effect_shape(
        surface,
        SurfaceEffectShapeState::Explicit(vec![EffectShape {
            rect,
            radii: [16.0; 4],
            feather: 0.0,
        }]),
    );
}

/// Where the glass of the scene is drawn, one rect per shape.
fn glass_rects(graph: &SceneGraph) -> Vec<Rect> {
    graph
        .collect_paint_order()
        .iter()
        .filter_map(|n| n.glass.as_ref())
        .flat_map(|g| g.shapes.iter().map(|s| s.rect))
        .collect()
}

#[test]
fn glass_is_as_large_as_its_view_shows_it() {
    let shape = Rect::new(40.0, 20.0, 400.0, 100.0);
    let (mut graph, surface) = glass_surface(false, shape);
    let buffer = BufferHandle {
        id: 7,
        width: 1440,
        height: 900,
        opaque: false,
        generation: 1,
        turn: OutputTransform::Normal,
    };
    graph.surfaces.commit_buffer(surface, Some(buffer), vec![]);
    let node = graph.get(graph.root).expect("root").children[0];
    let small = crate::NodeView {
        scale: 0.25,
        ..crate::NodeView::REST
    };
    graph.move_view(
        node,
        small,
        Rect::new(0.0, 0.0, 0.0, 0.0).center(),
        crate::Transition::Jump,
        0,
    );
    assert_eq!(glass_rects(&graph), vec![Rect::new(10.0, 5.0, 100.0, 25.0)]);
    let order = graph.collect_paint_order();
    let glass = order.iter().find_map(|n| n.glass.as_ref()).expect("glass");
    assert_eq!(glass.shapes[0].radii, [4.0; 4]);
}

#[test]
fn a_surface_has_glass_only_while_it_has_a_buffer() {
    let old = Rect::new(940.0, 300.0, 680.0, 66.0);
    let new = Rect::new(380.0, 216.0, 680.0, 66.0);
    let buffer = BufferHandle {
        id: 7,
        width: 1440,
        height: 900,
        opaque: false,
        generation: 1,
        turn: OutputTransform::Normal,
    };
    for layer in [true, false] {
        let (mut graph, surface) = glass_surface(layer, old);
        graph.surfaces.set_alpha_multiplier(surface, 0.8);
        assert!(glass_rects(&graph).is_empty(), "layer: {layer}");

        set_shape(&mut graph, surface, new);
        graph.surfaces.commit_buffer(surface, Some(buffer), vec![]);
        assert_eq!(glass_rects(&graph), vec![new], "layer: {layer}");

        graph.surfaces.clear_buffers(surface);
        assert!(glass_rects(&graph).is_empty(), "layer: {layer}");

        // Shown again without new shapes: the ones it had.
        graph.surfaces.commit_buffer(surface, Some(buffer), vec![]);
        assert_eq!(glass_rects(&graph), vec![new], "layer: {layer}");
    }
}
