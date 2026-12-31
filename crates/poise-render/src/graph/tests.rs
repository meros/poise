//! Which passes a scene gives, what is left out, and what goes straight to the screen.

use poise_look_edge::ReconcilerConfig;
use poise_scene::SceneNodeKind;
use poise_testkit::LookRig;
use poise_types::OutputTransform;
use poise_wm::WmState;

use super::*;
use crate::graph::culling::{MAX_EXPANDED_DAMAGE_RECTS, rect_covers};

/// An outline's own opacity is part of its colour, as it is drawn at rest; only what it
/// inherits from a fading window is the op's opacity.
#[test]
fn an_outline_tells_its_own_opacity_from_the_windows() {
    let output = Rect::new(0.0, 0.0, 640.0, 360.0);
    let mut scene = SceneGraph::new();
    let group = scene.add_node(
        scene.root,
        SceneNodeKind::Group {
            offscreen_required: false,
        },
        output,
    );
    let outline = scene.add_node(
        group,
        SceneNodeKind::HaloOutline {
            color: LinearRgba::new(0.2, 0.4, 0.6, 1.0),
            thickness: 2.0,
            rim_highlight: 0.0,
            heavy: None,
        },
        Rect::new(10.0, 10.0, 100.0, 100.0),
    );
    for (own, window) in [(1.0, 1.0), (0.9, 1.0), (1.0, 0.3), (0.9, 0.3)] {
        scene.get_mut(outline).unwrap().opacity = own;
        scene.get_mut(group).unwrap().opacity = window;
        let graph = RenderGraph::compile(&scene, output, vec![output]);
        let drawn = graph
            .passes
            .iter()
            .find_map(|p| match &p.kind {
                PassKind::MainComposite { ops } => ops.iter().find_map(|op| match op {
                    DrawOp::HaloOutline { color, opacity, .. } => Some((color.a, *opacity)),
                    _ => None,
                }),
                _ => None,
            })
            .expect("the outline is drawn");
        assert!(
            (drawn.0 - own).abs() < 1e-5 && (drawn.1 - window).abs() < 1e-5,
            "own {own}, window {window}: {drawn:?}"
        );
    }
}

/// A clipped group brackets its nodes' ops with `Clip`; a fullscreen window still scans
/// out when its space's clip covers the output, and does not when the clip cuts it.
#[test]
fn clip_rect_emits_clip_ops_and_gates_direct_scanout() {
    let output = Rect::new(0.0, 0.0, 640.0, 360.0);
    let mut scene = SceneGraph::new();
    let surf = scene.surfaces.create_surface();
    scene.surfaces.commit_buffer(
        surf,
        Some(BufferHandle {
            id: 9,
            width: 640,
            height: 360,
            opaque: true,
            generation: 1,
            turn: OutputTransform::Normal,
        }),
        vec![],
    );
    let space = scene.add_node(
        scene.root,
        SceneNodeKind::Group {
            offscreen_required: false,
        },
        output,
    );
    scene.get_mut(space).unwrap().clip_rect = Some(output);
    scene.add_node(
        space,
        SceneNodeKind::SurfaceInstance {
            surface: surf,
            window: None,
            use_frozen_snapshot: false,
        },
        output,
    );
    let graph = RenderGraph::compile(&scene, output, vec![output]);
    assert!(graph.direct_scanout, "{:?}", graph.kms_plan.primary);

    scene.get_mut(space).unwrap().clip_rect = Some(Rect::new(0.0, 0.0, 320.0, 360.0));
    let graph = RenderGraph::compile(&scene, output, vec![output]);
    assert!(!graph.direct_scanout);
    assert_eq!(
        graph.kms_plan.primary,
        PrimaryPlanePlan::GpuComposite {
            reason: ScanoutDemotionReason::ClipRectCuts
        }
    );
    let ops = graph
        .passes
        .iter()
        .find_map(|p| match &p.kind {
            PassKind::MainComposite { ops } => Some(ops),
            _ => None,
        })
        .expect("main composite");
    let kinds: Vec<&str> = ops
        .iter()
        .map(|op| match op {
            DrawOp::Clip { rect: Some(_) } => "clip",
            DrawOp::Clip { rect: None } => "unclip",
            DrawOp::Surface { .. } => "surface",
            _ => "other",
        })
        .collect();
    assert_eq!(kinds, ["clip", "surface", "unclip"]);
    assert_eq!(
        ops[0],
        DrawOp::Clip {
            rect: Some(Rect::new(0.0, 0.0, 320.0, 360.0))
        }
    );
}

#[test]
fn a_moved_workspace_is_clipped_to_its_own_output() {
    let mut wm = WmState::new();
    let out1 = Rect::new(0.0, 0.0, 1280.0, 720.0);
    let out2 = Rect::new(1280.0, 0.0, 1280.0, 720.0);
    wm.add_output("eDP-1", out1, 1.0);
    let (w1, _) = wm.open_window("left", "Alacritty");
    wm.add_output("DP-1", out2, 1.0);
    let (_, res) = wm.run_commands("focus output DP-1");
    assert!(res.iter().all(Result::is_ok), "focus DP-1");
    let (w2, _) = wm.open_window("right", "Alacritty");
    let (_, res) = wm.run_commands("fullscreen enable");
    assert!(res.iter().all(Result::is_ok), "fullscreen on out2");

    let mut scene = SceneGraph::new();
    let mut reconciler = LookRig::new(ReconcilerConfig {
        animate_layout: false,
        ..ReconcilerConfig::default()
    });
    reconciler.reconcile(&wm, &mut scene, 0);

    let s1 = reconciler.surface_for_window(w1).unwrap();
    let s2 = reconciler.surface_for_window(w2).unwrap();
    scene.surfaces.commit_buffer(
        s1,
        Some(BufferHandle {
            id: 1,
            generation: 1,
            width: 1280,
            height: 720,
            opaque: true,
            turn: OutputTransform::Normal,
        }),
        Vec::new(),
    );
    scene.surfaces.commit_buffer(
        s2,
        Some(BufferHandle {
            id: 2,
            generation: 1,
            width: 1280,
            height: 720,
            opaque: true,
            turn: OutputTransform::Normal,
        }),
        Vec::new(),
    );

    // Push workspace 1 right by +1061px so its world_bounds overlap out2 (1280..2560).
    reconciler.moved.show(&wm, "1", 0.8, 0.85, 1061.0, 0.0);
    reconciler.reconcile(&wm, &mut scene, 16);

    let g1 = RenderGraph::compile(&scene, out1, vec![out1]);
    let g2 = RenderGraph::compile(&scene, out2, vec![out2]);

    let out1_has_s1 = g1.passes.iter().any(|p| match &p.kind {
        PassKind::MainComposite { ops } => ops
            .iter()
            .any(|op| matches!(op, DrawOp::Surface { surface, .. } if *surface == s1)),
        _ => false,
    });
    assert!(out1_has_s1, "ws 1 must still render on its own output");
    assert!(
        g2.direct_scanout,
        "ws 1 spilling past out1's right edge must not bleed into out2 or break its direct scanout"
    );
}

/// A window that fills one screen, and a small live picture of it on the other.
#[test]
fn a_view_on_another_screen_leaves_a_window_its_direct_scanout() {
    let out1 = Rect::new(0.0, 0.0, 1280.0, 720.0);
    let out2 = Rect::new(1280.0, 0.0, 1280.0, 720.0);
    let mut scene = SceneGraph::new();
    let source = scene.surfaces.create_surface();
    let buffer = BufferHandle {
        id: 1,
        generation: 1,
        width: 1280,
        height: 720,
        opaque: true,
        turn: OutputTransform::Normal,
    };
    let commit = |scene: &mut SceneGraph, generation| {
        let buffer = BufferHandle {
            generation,
            ..buffer
        };
        scene
            .surfaces
            .commit_buffer(source, Some(buffer), Vec::new());
    };
    commit(&mut scene, 1);
    let root = scene.root;
    let window = SceneNodeKind::SurfaceInstance {
        surface: source,
        window: None,
        use_frozen_snapshot: false,
    };
    scene.add_node(root, window, out2);
    assert!(RenderGraph::compile(&scene, out2, vec![out2]).direct_scanout);

    let view = SceneNodeKind::CloneNode {
        source,
        window: None,
        prefer_mipmapped: true,
        cut: None,
    };
    let at = Rect::new(20.0, 20.0, 320.0, 180.0);
    scene.add_node(root, view, at);
    let there = RenderGraph::compile(&scene, out2, vec![out2]);
    assert!(there.direct_scanout, "{:?}", there.kms_plan.primary);
    assert_eq!(there.passes.len(), 1, "no small copy for this screen");

    commit(&mut scene, 2);
    let here = RenderGraph::compile(&scene, out1, vec![out1]);
    assert!(!here.direct_scanout);
    let copies = here.passes.iter();
    let copies = copies.filter(|p| matches!(p.kind, PassKind::MipmapDownscale { .. }));
    assert_eq!(copies.count(), 1, "one small copy where the view is");
}

/// What is about to show gets its small copies, and nothing of it is drawn.
#[test]
fn what_is_too_faint_to_see_is_made_ready_only() {
    let output = Rect::new(0.0, 0.0, 1280.0, 720.0);
    let mut scene = SceneGraph::new();
    let source = scene.surfaces.create_surface();
    let buffer = BufferHandle {
        id: 1,
        generation: 1,
        width: 1280,
        height: 720,
        opaque: true,
        turn: OutputTransform::Normal,
    };
    (scene.surfaces).commit_buffer(source, Some(buffer), Vec::new());
    let group = SceneNodeKind::Group {
        offscreen_required: false,
    };
    let front = scene.add_node(scene.root, group, output);
    let dim = SceneNodeKind::SolidRect {
        color: LinearRgba::new(0.0, 0.0, 0.0, 1.0),
    };
    scene.add_node(front, dim, output);
    let view = SceneNodeKind::CloneNode {
        source,
        window: None,
        prefer_mipmapped: true,
        cut: None,
    };
    scene.add_node(front, view, Rect::new(20.0, 20.0, 320.0, 180.0));
    for (opacity, want) in [(0.0011, 0), (0.5, 2)] {
        scene.get_mut(front).unwrap().opacity = opacity;
        let graph = RenderGraph::compile(&scene, output, vec![output]);
        let copy = |p: &&RenderPass| matches!(p.kind, PassKind::MipmapDownscale { .. });
        assert_eq!(graph.passes.iter().filter(copy).count(), 1, "{opacity}");
        let drawn = graph.passes.iter().map(|p| match &p.kind {
            PassKind::MainComposite { ops } => ops.len(),
            _ => 0,
        });
        assert_eq!(drawn.sum::<usize>(), want, "{opacity}");
    }
}

#[test]
fn front_to_back_occlusion_culling_skips_covered_nodes_and_preserves_blur_backdrops() {
    let output = Rect::new(0.0, 0.0, 640.0, 360.0);
    let mut scene = SceneGraph::new();

    // Background solid rect + hidden window completely covered by a sharp opaque top window.
    let bg = scene.add_node(
        scene.root,
        SceneNodeKind::SolidRect {
            color: LinearRgba::new(0.1, 0.2, 0.3, 1.0),
        },
        output,
    );
    scene.get_mut(bg).unwrap().z_index = 0;

    let hidden_surf = scene.surfaces.create_surface();
    scene.surfaces.commit_buffer(
        hidden_surf,
        Some(BufferHandle {
            id: 10,
            generation: 1,
            width: 300,
            height: 200,
            opaque: true,
            turn: OutputTransform::Normal,
        }),
        Vec::new(),
    );
    let hidden_node = scene.add_node(
        scene.root,
        SceneNodeKind::SurfaceInstance {
            surface: hidden_surf,
            window: None,
            use_frozen_snapshot: false,
        },
        Rect::new(100.0, 80.0, 300.0, 200.0),
    );
    scene.get_mut(hidden_node).unwrap().z_index = 10;

    let cover_surf = scene.surfaces.create_surface();
    scene.surfaces.commit_buffer(
        cover_surf,
        Some(BufferHandle {
            id: 11,
            generation: 1,
            width: 640,
            height: 360,
            opaque: true,
            turn: OutputTransform::Normal,
        }),
        Vec::new(),
    );
    let cover_node = scene.add_node(
        scene.root,
        SceneNodeKind::SurfaceInstance {
            surface: cover_surf,
            window: None,
            use_frozen_snapshot: false,
        },
        output,
    );
    scene.get_mut(cover_node).unwrap().z_index = 20;

    let graph = RenderGraph::compile_for_output(
        &scene,
        output,
        vec![output],
        KmsCapabilities {
            direct_scanout_enabled: false,
            ..KmsCapabilities::default()
        },
        None,
    );
    assert_eq!(
        graph.culled_nodes, 2,
        "both background rect and hidden window must be culled behind sharp opaque cover"
    );
    let main_ops = graph
        .passes
        .iter()
        .find_map(|p| match &p.kind {
            PassKind::MainComposite { ops } => Some(ops),
            _ => None,
        })
        .expect("MainComposite pass");
    assert_eq!(
        main_ops.len(),
        1,
        "only the top cover surface should remain"
    );

    // Round corners show what is behind them: the background stays, the window in the middle goes.
    scene.get_mut(cover_node).unwrap().clip = Some(Squircle::new(12.0, 3.2));
    let graph_rounded = RenderGraph::compile_for_output(
        &scene,
        output,
        vec![output],
        KmsCapabilities {
            direct_scanout_enabled: false,
            ..KmsCapabilities::default()
        },
        None,
    );
    assert_eq!(
        graph_rounded.culled_nodes, 1,
        "a round cover hides what lies away from its corners, and no more"
    );
    scene.get_mut(cover_node).unwrap().clip = None;

    // Active BackdropBlur above preserves intersecting backdrop nodes below it.
    let blur_surf = scene.surfaces.create_surface();
    scene.surfaces.commit_buffer(
        blur_surf,
        Some(BufferHandle {
            id: 12,
            generation: 1,
            width: 300,
            height: 200,
            opaque: false,
            turn: OutputTransform::Normal,
        }),
        Vec::new(),
    );
    let blur_node = scene.add_node(
        scene.root,
        SceneNodeKind::BackdropBlur {
            surface: blur_surf,
            blur: poise_wm::WindowBlur::default(),
            xray: false,
        },
        Rect::new(100.0, 80.0, 300.0, 200.0),
    );
    scene.get_mut(blur_node).unwrap().z_index = 30;
    let graph_with_blur = RenderGraph::compile_for_output(
        &scene,
        output,
        vec![output],
        KmsCapabilities {
            direct_scanout_enabled: false,
            ..KmsCapabilities::default()
        },
        None,
    );
    assert_eq!(
        graph_with_blur.culled_nodes, 0,
        "active BackdropBlur above must conservatively preserve intersecting backdrop nodes"
    );
}

/// A window that changes its size hides what is below it all the way, as the two pictures fill its
/// frame. Unless something shows through one of them.
#[test]
fn a_fade_between_opaque_pictures_hides_what_is_below() {
    let output = Rect::new(0.0, 0.0, 640.0, 360.0);
    let picture = |id, (width, height), opaque| BufferHandle {
        id,
        generation: id,
        width,
        height,
        opaque,
        turn: OutputTransform::Normal,
    };
    for (old, new, says_opaque, hidden) in [
        (true, true, false, 1),
        (false, true, false, 0),
        (true, false, false, 0),
        // A format with alpha, and a client that says that nothing shows through.
        (true, false, true, 1),
    ] {
        let mut scene = SceneGraph::new();
        let color = LinearRgba::new(0.1, 0.2, 0.3, 1.0);
        scene.add_node(scene.root, SceneNodeKind::SolidRect { color }, output);
        let surface = scene.surfaces.create_surface();
        // Smaller than its frame, as its client has not drawn all of it yet.
        let shown = picture(2, (320, 360), new);
        (scene.surfaces).commit_buffer(surface, Some(shown), Vec::new());
        if says_opaque {
            let all = vec![poise_scene::InputRegionOp::Add(output)];
            scene.surfaces.set_opaque_region(surface, all);
        }
        let params = Box::new(poise_scene::CrossfadeParams {
            old_buffer: picture(1, (200, 100), old),
            old_src_rect: None,
            old_logical_size: (200.0, 100.0),
            blend: 0.5,
        });
        let kind = SceneNodeKind::CrossfadeSurface {
            surface,
            window: None,
            params,
        };
        let node = scene.add_node(scene.root, kind, output);
        scene.get_mut(node).unwrap().z_index = 10;
        let caps = KmsCapabilities {
            direct_scanout_enabled: false,
            ..KmsCapabilities::default()
        };
        let graph = RenderGraph::compile_for_output(&scene, output, vec![output], caps, None);
        let what = (old, new, says_opaque);
        assert_eq!(graph.culled_nodes, hidden, "{what:?}");
    }
}

/// An opening window damages its shadow, its lines, its content and the windows it moves,
/// many rectangles inside a few larger ones. Over 8 they reach the renderer as one
/// bounding box (`physical_damage_rects`), so a frame draws one slice: dropping the inner
/// ones would leave a few overlapping slices, each drawing the ops under it again (5982e378
/// made an open +75 % dearer on GLES that way).
#[cfg(any(feature = "gles", feature = "vulkan"))]
#[test]
fn nested_damage_of_an_opening_window_stays_one_slice() {
    let output = Rect::new(0.0, 0.0, 1280.0, 800.0);
    let mut scene = SceneGraph::new();
    scene.add_node(
        scene.root,
        SceneNodeKind::Group {
            offscreen_required: false,
        },
        output,
    );
    let mut damage = vec![
        Rect::new(0.0, 0.0, 600.0, 400.0),
        Rect::new(500.0, 0.0, 700.0, 400.0),
        Rect::new(300.0, 300.0, 600.0, 300.0),
    ];
    damage.extend((0..7).map(|i| Rect::new(20.0 + i as f32 * 60.0, 40.0, 50.0, 300.0)));
    let graph = RenderGraph::compile(&scene, output, damage);
    let slices = crate::damage::physical_damage_rects(
        &graph.expanded_damage,
        graph.output_rect,
        1.0,
        1280,
        800,
    );
    assert_eq!(slices.len(), 1, "one slice, got {slices:?}");
}

#[test]
fn many_overlapping_blur_nodes_keep_damage_bounded() {
    // 40 blurred tiled windows (8x5 at 1920x1080), damage in every one: each blur node used to
    // append a grown copy of every rectangle it met, doubling the list once per node.
    let output = Rect::new(0.0, 0.0, 1920.0, 1080.0);
    let mut scene = SceneGraph::new();
    let blur = poise_wm::WindowBlur {
        enabled: true,
        ..poise_wm::WindowBlur::default()
    };
    let reach = blur.reach();
    assert!(
        reach > 0.0,
        "the test needs a blur that reaches outside its window"
    );
    let (cols, rows) = (8, 5);
    let (w, h) = (output.w / cols as f32, output.h / rows as f32);
    let mut damage = Vec::new();
    for i in 0..cols * rows {
        let rect = Rect::new((i % cols) as f32 * w, (i / cols) as f32 * h, w, h);
        let surface = scene.surfaces.create_surface();
        scene.surfaces.commit_buffer(
            surface,
            Some(BufferHandle {
                id: 100 + i as u64,
                generation: 1,
                width: w as u32,
                height: h as u32,
                opaque: false,
                turn: OutputTransform::Normal,
            }),
            Vec::new(),
        );
        let node = scene.add_node(
            scene.root,
            SceneNodeKind::BackdropBlur {
                surface,
                blur,
                xray: false,
            },
            rect,
        );
        scene.get_mut(node).unwrap().z_index = 10 + i;
        damage.push(Rect::new(rect.x + 4.0, rect.y + 4.0, 8.0, 8.0));
    }

    let graph = RenderGraph::compile_for_output(
        &scene,
        output,
        damage.clone(),
        KmsCapabilities {
            direct_scanout_enabled: false,
            ..KmsCapabilities::default()
        },
        None,
    );

    assert!(
        graph.expanded_damage.len() <= MAX_EXPANDED_DAMAGE_RECTS,
        "expanded damage must stay bounded, got {} rectangles",
        graph.expanded_damage.len()
    );
    // Still conservative: every original rectangle and its blur reach stays covered.
    for d in &damage {
        let grown = d.expand(reach).intersection(output).unwrap();
        assert!(
            graph.expanded_damage.iter().any(|e| rect_covers(*e, grown)),
            "damage {d:?} grown by the blur reach must stay covered"
        );
    }
}

#[test]
fn expand_damage_for_region_skips_covered_pieces() {
    let output = Rect::new(0.0, 0.0, 1000.0, 1000.0);
    let region = Rect::new(100.0, 100.0, 200.0, 200.0);
    let mut damage = vec![Rect::new(150.0, 150.0, 10.0, 10.0)];
    expand_damage_for_region(&mut damage, region, 20.0, output);
    assert_eq!(damage.len(), 2);
    assert!(damage[1].approx_eq(Rect::new(130.0, 130.0, 50.0, 50.0), 1e-3));
    // Stacked blurs over the same region spread the damage until it fills the region and its
    // reach; after that a repeat adds nothing instead of another copy of every rectangle.
    for _ in 0..40 {
        expand_damage_for_region(&mut damage, region, 20.0, output);
    }
    let settled = damage.clone();
    assert!(
        settled.len() <= 12,
        "repeat regions must not pile up copies: {settled:?}"
    );
    assert!(
        settled
            .iter()
            .any(|d| d.approx_eq(region.expand(20.0), 1e-3)),
        "the damage must reach the whole region plus its reach: {settled:?}"
    );
    expand_damage_for_region(&mut damage, region, 20.0, output);
    assert_eq!(damage, settled, "a settled region must add nothing");
}

#[test]
fn overlay_plane_plan_and_tearing_async_flip_negotiation() {
    let output = Rect::new(0.0, 0.0, 1280.0, 720.0);
    let mut scene = SceneGraph::new();

    // Background desktop surface + floating opaque video surface above it.
    let bg_surf = scene.surfaces.create_surface();
    scene.surfaces.commit_buffer(
        bg_surf,
        Some(BufferHandle {
            id: 1,
            generation: 1,
            width: 1280,
            height: 720,
            opaque: true,
            turn: OutputTransform::Normal,
        }),
        Vec::new(),
    );
    let bg_node = scene.add_node(
        scene.root,
        SceneNodeKind::SurfaceInstance {
            surface: bg_surf,
            window: None,
            use_frozen_snapshot: false,
        },
        output,
    );
    scene.get_mut(bg_node).unwrap().z_index = 0;

    let video_surf = scene.surfaces.create_surface();
    scene.surfaces.commit_buffer(
        video_surf,
        Some(BufferHandle {
            id: 2,
            generation: 1,
            width: 640,
            height: 360,
            opaque: true,
            turn: OutputTransform::Normal,
        }),
        Vec::new(),
    );
    let video_node = scene.add_node(
        scene.root,
        SceneNodeKind::SurfaceInstance {
            surface: video_surf,
            window: None,
            use_frozen_snapshot: false,
        },
        Rect::new(320.0, 180.0, 640.0, 360.0),
    );
    scene.get_mut(video_node).unwrap().z_index = 10;

    let caps = KmsCapabilities {
        direct_scanout_enabled: true,
        overlay_planes_available: 1,
        async_flip_supported: true,
        tearing_requested: true,
        ..KmsCapabilities::default()
    };
    let graph = RenderGraph::compile_for_output(&scene, output, vec![output], caps.clone(), None);
    assert!(
        !graph.direct_scanout,
        "two stacked surfaces cannot direct-scanout"
    );
    let because = |reason| PrimaryPlanePlan::GpuComposite { reason };
    assert_eq!(
        graph.kms_plan.primary,
        because(ScanoutDemotionReason::MultipleVisibleSurfaces)
    );
    assert_eq!(
        graph.kms_plan.overlays.len(),
        1,
        "topmost opaque untransformed video surface should be promoted to overlay plane"
    );
    assert_eq!(graph.kms_plan.overlays[0].surface, video_surf);
    assert_eq!(
        graph.kms_plan.overlays[0].dst_rect,
        Rect::new(320.0, 180.0, 640.0, 360.0)
    );
    assert!(
        !graph.kms_plan.async_flip,
        "async flip only activates on fullscreen direct scanout"
    );

    // A plane would show a picture as its client stores it.
    let turned = BufferHandle {
        turn: OutputTransform::Rotate180,
        ..graph.kms_plan.overlays[0].buffer
    };
    (scene.surfaces).commit_buffer(video_surf, Some(turned), Vec::new());
    let graph = RenderGraph::compile_for_output(&scene, output, vec![output], caps, None);
    assert_eq!(graph.kms_plan.overlays.len(), 0);

    // Fullscreen single-surface scanout + tearing_requested + async_flip_supported => async_flip!
    let mut fs_scene = SceneGraph::new();
    let game_surf = fs_scene.surfaces.create_surface();
    fs_scene.surfaces.commit_buffer(
        game_surf,
        Some(BufferHandle {
            id: 99,
            generation: 1,
            width: 1280,
            height: 720,
            opaque: true,
            turn: OutputTransform::Normal,
        }),
        Vec::new(),
    );
    fs_scene.add_node(
        fs_scene.root,
        SceneNodeKind::SurfaceInstance {
            surface: game_surf,
            window: None,
            use_frozen_snapshot: false,
        },
        output,
    );
    let fs_graph = RenderGraph::compile_for_output(
        &fs_scene,
        output,
        vec![output],
        KmsCapabilities {
            direct_scanout_enabled: true,
            async_flip_supported: true,
            tearing_requested: true,
            ..KmsCapabilities::default()
        },
        None,
    );
    assert!(fs_graph.direct_scanout);
    assert!(
        fs_graph.kms_plan.async_flip,
        "fullscreen tearing game must negotiate async flip"
    );

    // When driver does not support async flip, gracefully fall back to vsync.
    let vsync_graph = RenderGraph::compile_for_output(
        &fs_scene,
        output,
        vec![output],
        KmsCapabilities {
            direct_scanout_enabled: true,
            async_flip_supported: false,
            tearing_requested: true,
            ..KmsCapabilities::default()
        },
        None,
    );
    assert!(vsync_graph.direct_scanout);
    assert!(!vsync_graph.kms_plan.async_flip);
}

#[test]
fn a_refusal_tells_subsurfaces_from_layer_surfaces() {
    let output = Rect::new(0.0, 0.0, 1280.0, 720.0);
    let mut scene = SceneGraph::new();
    let mut add = |id: u64, window: Option<u64>| {
        let surface = scene.surfaces.create_surface();
        let buffer = BufferHandle {
            id,
            generation: 1,
            width: 1280,
            height: 720,
            opaque: true,
            turn: OutputTransform::Normal,
        };
        scene
            .surfaces
            .commit_buffer(surface, Some(buffer), Vec::new());
        let kind = match window {
            Some(w) => SceneNodeKind::SurfaceInstance {
                surface,
                window: Some(poise_types::WindowId(w)),
                use_frozen_snapshot: false,
            },
            None => SceneNodeKind::LayerSurface {
                surface,
                namespace: "osd".to_owned(),
            },
        };
        // Beside the first one, so that both show.
        let at = Rect::new(id as f32 - 1.0, 0.0, 1280.0, 720.0);
        scene.add_node(scene.root, kind, at);
        match RenderGraph::compile(&scene, output, vec![output])
            .kms_plan
            .primary
        {
            PrimaryPlanePlan::GpuComposite { reason } => reason.as_str(),
            PrimaryPlanePlan::DirectScanout { .. } => "direct",
        }
    };
    assert_eq!(add(1, Some(1)), "direct");
    assert_eq!(add(2, Some(1)), "subsurfaces");
    assert_eq!(add(3, None), "layer_surface");
}

/// A part of a window below the window is drawn first, and not at all where nobody sees it.
#[test]
fn a_part_below_its_window_is_drawn_before_it() {
    let output = Rect::new(0.0, 0.0, 1280.0, 720.0);
    let mut scene = SceneGraph::new();
    let add = |scene: &mut SceneGraph, parent, id: u64| {
        let surface = scene.surfaces.create_surface();
        let buffer = BufferHandle {
            id,
            generation: 1,
            width: 640,
            height: 360,
            opaque: true,
            turn: OutputTransform::Normal,
        };
        scene
            .surfaces
            .commit_buffer(surface, Some(buffer), Vec::new());
        let kind = SceneNodeKind::SurfaceInstance {
            surface,
            window: None,
            use_frozen_snapshot: false,
        };
        (
            scene.add_node(parent, kind, Rect::new(0.0, 0.0, 640.0, 360.0)),
            surface,
        )
    };
    let root = scene.root;
    let (window, _) = add(&mut scene, root, 1);
    let (part, _) = add(&mut scene, window, 2);
    let (above, _) = add(&mut scene, window, 3);
    scene.get_mut(above).expect("above").local_rect.x = 320.0;
    let drawn = |scene: &SceneGraph| -> Vec<SceneNodeId> {
        let graph = RenderGraph::compile(scene, output, vec![output]);
        let ops = graph.passes.iter().find_map(|p| match &p.kind {
            PassKind::MainComposite { ops } => Some(ops.clone()),
            _ => None,
        });
        let id = |op: &DrawOp| match op {
            DrawOp::Surface { node_id, .. } => Some(*node_id),
            _ => None,
        };
        ops.expect("a pass").iter().filter_map(id).collect()
    };
    assert_eq!(drawn(&scene), [part, above], "the part hides the window");
    let _ = scene.commit_damage_diff();
    scene.damage.take_clipped(output);

    scene.get_mut(part).expect("part").below_parent = true;
    let _ = scene.commit_damage_diff();
    assert!(scene.damage.is_dirty(), "a new order is drawn");
    assert_eq!(drawn(&scene), [window, above], "the window hides the part");
    scene.get_mut(part).expect("part").local_rect.y = 10.0;
    assert_eq!(drawn(&scene), [part, window, above]);
}

/// Chrome and mpv draw in a format with alpha and say that all of the window is opaque.
#[test]
fn an_opaque_region_is_enough_for_direct_scanout() {
    use poise_scene::InputRegionOp::{Add, Subtract};
    let output = Rect::new(0.0, 0.0, 1440.0, 900.0);
    let mut scene = SceneGraph::new();
    let surface = scene.surfaces.create_surface();
    let buffer = BufferHandle {
        id: 1,
        generation: 1,
        width: 2880,
        height: 1800,
        opaque: false,
        turn: OutputTransform::Normal,
    };
    scene
        .surfaces
        .set_viewport(surface, None, Some((1440.0, 900.0)));
    scene
        .surfaces
        .commit_buffer(surface, Some(buffer), Vec::new());
    let kind = SceneNodeKind::SurfaceInstance {
        surface,
        window: None,
        use_frozen_snapshot: false,
    };
    let node = scene.add_node(scene.root, kind, output);
    let plan = |scene: &SceneGraph| {
        let caps = KmsCapabilities {
            scale: 2.0,
            ..KmsCapabilities::default()
        };
        RenderGraph::compile_for_output(scene, output, vec![output], caps, None)
            .kms_plan
            .primary
    };
    let refused = |reason| PrimaryPlanePlan::GpuComposite { reason };
    let alpha = refused(ScanoutDemotionReason::NonOpaqueBuffer);
    assert_eq!(plan(&scene), alpha, "no region");

    let mut region = vec![Add(output)];
    scene.surfaces.set_opaque_region(surface, region.clone());
    match plan(&scene) {
        PrimaryPlanePlan::DirectScanout { buffer, .. } => {
            assert!(buffer.opaque, "shown in the format without alpha");
        }
        other => panic!("{other:?}"),
    }

    // Rounded corners, or anything else left out.
    region.push(Subtract(Rect::new(0.0, 0.0, 4.0, 4.0)));
    scene.surfaces.set_opaque_region(surface, region);
    assert_eq!(plan(&scene), alpha, "a corner is see-through");
    let short = vec![Add(Rect::new(0.0, 0.0, 1440.0, 899.0))];
    scene.surfaces.set_opaque_region(surface, short);
    assert_eq!(plan(&scene), alpha, "the last row is see-through");

    scene.surfaces.set_opaque_region(surface, vec![Add(output)]);
    scene.surfaces.set_alpha_multiplier(surface, 0.5);
    let faded = refused(ScanoutDemotionReason::FractionalOpacity);
    assert_eq!(plan(&scene), faded);
    scene.surfaces.set_alpha_multiplier(surface, 1.0);

    // A solid over the window (a dimming) is drawn. One under it is not seen.
    let color = LinearRgba::new(0.0, 0.0, 0.0, 0.5);
    let dim = scene.add_node(scene.root, SceneNodeKind::SolidRect { color }, output);
    scene.get_mut(dim).expect("dim").z_index = 1;
    let two = refused(ScanoutDemotionReason::MultipleVisibleSurfaces);
    assert_eq!(plan(&scene), two);
    scene.get_mut(dim).expect("dim").z_index = -1;
    assert!(matches!(
        plan(&scene),
        PrimaryPlanePlan::DirectScanout { .. }
    ));

    // An opaque part of the window that covers it is all that shows: that one goes to the plane.
    let part = scene.surfaces.create_surface();
    let picture = BufferHandle {
        id: 77,
        width: 1440,
        height: 900,
        opaque: true,
        generation: 1,
        turn: OutputTransform::Normal,
    };
    scene
        .surfaces
        .commit_buffer(part, Some(picture), Vec::new());
    let kind = SceneNodeKind::SurfaceInstance {
        surface: part,
        window: None,
        use_frozen_snapshot: false,
    };
    let part_node = scene.add_node(scene.root, kind, output);
    scene.get_mut(part_node).expect("part").z_index = 2;
    match plan(&scene) {
        PrimaryPlanePlan::DirectScanout { surface, .. } => assert_eq!(surface, part),
        other => panic!("{other:?}"),
    }
    let smaller = Rect::new(0.0, 0.0, 1440.0, 899.0);
    scene.get_mut(part_node).expect("part").local_rect = smaller;
    assert_eq!(plan(&scene), two, "the window's last row shows");
    scene.remove_node(part_node);

    // The region says nothing about a frozen picture of the window.
    if let SceneNodeKind::SurfaceInstance {
        use_frozen_snapshot,
        ..
    } = &mut scene.get_mut(node).expect("node").kind
    {
        *use_frozen_snapshot = true;
    }
    scene.surfaces.freeze_current_frame(surface);
    let newer = BufferHandle { id: 2, ..buffer };
    scene
        .surfaces
        .commit_buffer(surface, Some(newer), Vec::new());
    assert_eq!(plan(&scene), alpha, "frozen");
}

/// A wallpaper that moves is drawn again only where it shows ([`shown_below`]).
mod moving_wallpaper {
    use poise_math::Point;

    use super::*;
    use crate::graph::shown_below;

    const OUTPUT: Rect = Rect::new(0.0, 0.0, 1000.0, 600.0);

    fn window(scene: &mut SceneGraph, id: u64, rect: Rect, opaque: bool, z: i32) -> SceneNodeId {
        let surface = scene.surfaces.create_surface();
        let buffer = BufferHandle {
            id,
            generation: 1,
            width: rect.w as u32,
            height: rect.h as u32,
            opaque,
            turn: OutputTransform::Normal,
        };
        (scene.surfaces).commit_buffer(surface, Some(buffer), Vec::new());
        let kind = SceneNodeKind::SurfaceInstance {
            surface,
            window: None,
            use_frozen_snapshot: false,
        };
        let node = scene.add_node(scene.root, kind, rect);
        scene.get_mut(node).unwrap().z_index = z;
        node
    }

    fn shown(scene: &SceneGraph, wallpaper: SceneNodeId) -> Vec<Rect> {
        let paint = scene.collect_paint_order();
        let at = paint.iter().position(|n| n.id == wallpaper).unwrap();
        shown_below(&paint, at, OUTPUT, 1.0)
    }

    fn area(parts: &[Rect]) -> f32 {
        parts.iter().map(|r| r.w * r.h).sum()
    }

    #[test]
    fn nothing_of_it_shows_under_a_window_over_all_of_it() {
        let mut scene = SceneGraph::new();
        let wallpaper = window(&mut scene, 1, OUTPUT, true, 0);
        assert_eq!(shown(&scene, wallpaper), vec![OUTPUT]);
        window(&mut scene, 2, OUTPUT, true, 10);
        assert_eq!(shown(&scene, wallpaper), Vec::new());
    }

    #[test]
    fn two_tiles_leave_the_gaps() {
        let mut scene = SceneGraph::new();
        let wallpaper = window(&mut scene, 1, OUTPUT, true, 0);
        for (id, x) in [(2, 10.0), (3, 505.0)] {
            window(&mut scene, id, Rect::new(x, 10.0, 485.0, 580.0), true, 10);
        }
        let gaps = 1000.0 * 600.0 - 2.0 * 485.0 * 580.0;
        assert!((area(&shown(&scene, wallpaper)) - gaps).abs() < 1.0);
    }

    #[test]
    fn round_corners_show_a_little_more() {
        let mut scene = SceneGraph::new();
        let wallpaper = window(&mut scene, 1, OUTPUT, true, 0);
        let cover = window(&mut scene, 2, OUTPUT, true, 10);
        scene.get_mut(cover).unwrap().clip = Some(Squircle::new(16.0, 2.0));
        let parts = shown(&scene, wallpaper);
        // The corner's outermost pixel shows, and all of it is less than a twentieth.
        assert!(parts.iter().any(|r| r.contains(Point::new(0.5, 0.5))));
        assert!(area(&parts) < 0.05 * OUTPUT.w * OUTPUT.h);
    }

    #[test]
    fn a_window_that_lets_light_through_hides_nothing() {
        let mut scene = SceneGraph::new();
        let wallpaper = window(&mut scene, 1, OUTPUT, true, 0);
        window(&mut scene, 2, OUTPUT, false, 10);
        assert_eq!(shown(&scene, wallpaper), vec![OUTPUT]);
    }

    /// A blur over an opaque window reads that window, not what the window hides. One behind the
    /// window reads the wallpaper beyond its own edge, also under the window.
    #[test]
    fn a_blur_brings_back_only_what_it_can_read() {
        let blur = |scene: &mut SceneGraph, z| {
            let surface = scene.surfaces.create_surface();
            let handle = BufferHandle {
                id: 9,
                generation: 1,
                width: 200,
                height: 200,
                opaque: false,
                turn: OutputTransform::Normal,
            };
            (scene.surfaces).commit_buffer(surface, Some(handle), Vec::new());
            let kind = SceneNodeKind::BackdropBlur {
                surface,
                blur: poise_wm::WindowBlur::default(),
                xray: false,
            };
            let node = scene.add_node(scene.root, kind, Rect::new(300.0, 200.0, 300.0, 200.0));
            scene.get_mut(node).unwrap().z_index = z;
        };
        let mut scene = SceneGraph::new();
        let wallpaper = window(&mut scene, 1, OUTPUT, true, 0);
        window(&mut scene, 2, OUTPUT, true, 10);
        blur(&mut scene, 20);
        assert_eq!(shown(&scene, wallpaper), Vec::new());

        let mut scene = SceneGraph::new();
        let wallpaper = window(&mut scene, 1, OUTPUT, true, 0);
        let left_half = Rect::new(0.0, 0.0, 500.0, 600.0);
        window(&mut scene, 2, left_half, true, 20);
        blur(&mut scene, 10);
        let parts = shown(&scene, wallpaper);
        assert!(parts.iter().any(|r| r.contains(Point::new(450.0, 300.0))));
        assert!(!parts.iter().any(|r| r.contains(Point::new(50.0, 300.0))));
    }
}
