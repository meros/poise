//! What goes to the screen without the GPU, and what the look adds to a picture, in the render graph.

use poise_look_edge::{EdgeStyle, ReconcilerConfig};
use poise_math::Rect;
use poise_render::{DrawOp, PassKind, RenderGraph};
use poise_scene::{BufferHandle, SceneGraph, SceneNodeKind};
use poise_testkit::LookRig;
use poise_types::{OutputTransform, WindowBlur};
use poise_wm::{LayoutMode, WmCommand, WmState, parse_sway_commands};

#[test]
fn window_effects_leave_fullscreen_to_direct_scanout() {
    let left = Rect::new(0.0, 0.0, 1920.0, 1080.0);
    let right = Rect::new(1920.0, 0.0, 1920.0, 1080.0);
    let mut wm = WmState::new();
    wm.set_gaps(4.0, 0.0);
    let (left_id, _) = wm.add_output("DP-1", left, 1.0);
    let (right_id, _) = wm.add_output("DP-2", right, 1.0);
    wm.focused_output = Some(right_id);
    let (neighbour, _) = wm.open_window("neighbour", "foot");
    // A tile casts no shadow by itself.
    wm.run_commands("shadows enable");
    wm.focused_output = Some(left_id);
    let (video, _) = wm.open_window("video", "mpv");
    wm.apply(WmCommand::FocusWindow(video));
    for cmd in parse_sway_commands("fullscreen enable").unwrap() {
        wm.apply(cmd);
    }
    assert!(wm.window_rect(neighbour).unwrap().x >= right.x);
    assert!(wm.window_rect(video).unwrap().approx_eq(left, 0.5));

    let mut scene = SceneGraph::new();
    let mut reconciler = LookRig::new(ReconcilerConfig {
        animate_layout: false,
        blur: WindowBlur {
            enabled: true,
            ..WindowBlur::default()
        },
        edge: EdgeStyle {
            shadows: true,
            ..EdgeStyle::default()
        },
        ..ReconcilerConfig::default()
    });
    reconciler.reconcile(&wm, &mut scene, 0);
    for (win, opaque) in [(neighbour, false), (video, true)] {
        scene.surfaces.commit_buffer(
            reconciler.surface_for_window(win).unwrap(),
            Some(BufferHandle {
                id: win.0,
                width: 1920,
                height: 1080,
                opaque,
                generation: 1,
                turn: OutputTransform::Normal,
            }),
            vec![],
        );
    }

    let shadow_reaches_left = scene.collect_paint_order().iter().any(|n| {
        matches!(n.kind, SceneNodeKind::WindowShadow { .. }) && n.world_bounds.intersects(left)
    });
    assert!(
        shadow_reaches_left,
        "the test needs a shadow across the edge"
    );
    assert!(RenderGraph::compile(&scene, left, vec![left]).direct_scanout);
    assert!(!RenderGraph::compile(&scene, right, vec![right]).direct_scanout);
}

#[test]
fn per_window_effects_preserve_fullscreen_direct_scanout_and_glass_tab_strip_compiles() {
    let output = Rect::new(0.0, 0.0, 1280.0, 720.0);
    let mut wm = WmState::new();
    wm.set_gaps(4.0, 0.0);
    wm.add_output("DP-1", output, 1.0);
    let (w1, _) = wm.open_window("Video", "mpv");
    let (w2, _) = wm.open_window("Docs", "firefox");

    // Explicitly enable blur & shadows per window on mpv, then fullscreen it: direct scanout
    // must still succeed.
    let (_, res) =
        wm.run_commands(r#"[app_id="mpv"] blur enable, shadows enable, fullscreen enable"#);
    assert!(res.iter().all(Result::is_ok));

    let mut scene = SceneGraph::new();
    let mut reconciler = LookRig::new(ReconcilerConfig {
        animate_layout: false,
        blur: WindowBlur {
            enabled: false,
            ..WindowBlur::default()
        },
        edge: EdgeStyle {
            shadows: true,
            ..EdgeStyle::default()
        },
        ..ReconcilerConfig::default()
    });
    reconciler.reconcile(&wm, &mut scene, 0);
    for win in [w1, w2] {
        scene.surfaces.commit_buffer(
            reconciler.surface_for_window(win).unwrap(),
            Some(BufferHandle {
                id: win.0,
                width: 1280,
                height: 720,
                opaque: true,
                generation: 1,
                turn: OutputTransform::Normal,
            }),
            vec![],
        );
    }
    assert!(
        RenderGraph::compile(&scene, output, vec![output]).direct_scanout,
        "per-window blur/shadow overrides must not block fullscreen direct scanout"
    );

    // Exit fullscreen, switch to tabbed mode with `tab-strip` glass material, and verify a
    // LiquidGlass render pass is compiled for the tab strip.
    let (_, res) = wm.run_commands(
        r#"[app_id="mpv"] fullscreen disable; layer_effects "tab-strip" "liquid_glass enable; liquid_glass_surface squircle; liquid_glass_frost_radius 14""#,
    );
    assert!(res.iter().all(Result::is_ok));
    wm.apply(WmCommand::SetLayout(LayoutMode::Tabbed));
    reconciler.reconcile(&wm, &mut scene, 16);

    let graph = RenderGraph::compile(&scene, output, vec![output]);
    assert!(
        graph
            .passes
            .iter()
            .any(|p| matches!(p.kind, PassKind::LiquidGlass { .. })),
        "expected LiquidGlass pass for frosted glass tab strip"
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
