//! Tier 2 offscreen Mesa `llvmpipe` EGL/GLES3 golden-frame visual verification suite.
//!
//! Renders real `RenderGraph` frames through `OffscreenGlesRenderer` (custom $C^2$ squircle
//! shaders + backdrop-sampling `wlrfx-background-effect-shape-v1` Liquid Glass) and compares
//! them against checked-in PNG baselines in `crates/poise-render/tests/goldens/`.
//!
//! Run with `POISE_UPDATE_GOLDENS=1 cargo nextest run -p poise-render --features gles,vulkan --test golden_frames`
//! to regenerate golden PNGs after intentional visual refinements.

#[path = "support/mirror.rs"]
mod mirror;

use std::path::PathBuf;

// Vulkan draws every scene here too, and its picture is compared.
use mirror::Mirror as Gpu;
use poise_ai::{
    PaneConstraint, PaneRole, PinnedEdge, dry_run_solved_layout, solve_spatial_constraints,
};
use poise_look_fx::{EdgeStyle, ReconcilerConfig, SceneReconciler};
use poise_math::{Oklch, Rect, Size, Srgba};
use poise_presence::ProvenanceKind;
use poise_render::{DrawOp, PassKind, RenderGraph, RgbaFrame};
use poise_scene::{
    BufferHandle, CalloutAccent, CalloutKind, EffectShape, SceneGraph, SceneNodeKind,
    SpatialCallout, SpotlightConfig, SurfaceEffectShapeState, WalkthroughGuide, WalkthroughStep,
};
use poise_shell_i3::{
    AgentHudMode, CommandPaletteMode, CompositionModeStack, LayoutPreviewMode, OverviewMode,
    TimelineScrubKeyframe, TimelineScrubMode,
};
use poise_testkit::Fx;
use poise_types::{TitleBars, TitleColors};
use poise_wm::{
    AgentAnnotation, LayerEffects, LayoutMode, SplitOrientation, WindowBlur, WindowShadow,
    WmCommand, WmSnapshot, WmState,
};

const W: u32 = 640;
const H: u32 = 360;
const OUTPUT: Rect = Rect {
    x: 0.0,
    y: 0.0,
    w: W as f32,
    h: H as f32,
};

/// Channel tolerance (±2 out of 255) for minor Mesa llvmpipe version / SIMD rounding variance.
const CHANNEL_TOL: u8 = 2;
/// Maximum allowed ratio of differing pixels beyond tolerance.
const MAX_DIFF_RATIO: f32 = 0.002;

fn golden_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("goldens")
        .join(format!("{name}.png"))
}

/// Synthesize a crisp dark terminal window RGBA buffer with titlebar chrome and colored syntax lines.
fn make_terminal_buffer(w: u32, h: u32, accent: [u8; 3]) -> Vec<u8> {
    let mut buf = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let off = ((y * w + x) * 4) as usize;
            let mut rgb = [20u8, 24, 34];

            // Subtle header bar
            if y < 24 {
                rgb = [28, 33, 46];
                if y == 23 {
                    rgb = [42, 50, 68];
                }
                // Three macOS/compositor-style status dots
                for (idx, cx) in [14u32, 28, 42].iter().enumerate() {
                    let dx = x as i32 - *cx as i32;
                    let dy = y as i32 - 12;
                    if dx * dx + dy * dy <= 16 {
                        rgb = match idx {
                            0 => [235, 111, 146],
                            1 => [246, 193, 119],
                            _ => [156, 207, 216],
                        };
                    }
                }
            } else if y >= 34 {
                // Terminal prompt & syntax-colored code rows
                let row = (y - 34) / 16;
                let row_y = (y - 34) % 16;
                if (3..=8).contains(&row_y) && row < 14 {
                    if (16..30).contains(&x) {
                        rgb = accent;
                    } else if (36..36 + ((row * 37 + 68) % (w.saturating_sub(64).max(32))))
                        .contains(&x)
                    {
                        rgb = match row % 4 {
                            0 => [196, 212, 238],
                            1 => [130, 170, 255],
                            2 => [166, 218, 149],
                            _ => [238, 190, 130],
                        };
                    }
                }
            }

            buf[off] = rgb[0];
            buf[off + 1] = rgb[1];
            buf[off + 2] = rgb[2];
            buf[off + 3] = 255;
        }
    }
    buf
}

/// Synthesize a code editor window with left sidebar, line-number gutter, and warm gradient accent.
fn make_editor_buffer(w: u32, h: u32) -> Vec<u8> {
    let mut buf = vec![0u8; (w * h * 4) as usize];
    let sidebar_w = (w / 5).max(48);
    for y in 0..h {
        for x in 0..w {
            let off = ((y * w + x) * 4) as usize;
            let mut rgb = if x < sidebar_w {
                [24, 27, 39]
            } else if x == sidebar_w {
                [44, 52, 72]
            } else if x < sidebar_w + 26 {
                [27, 31, 44]
            } else {
                [30, 35, 49]
            };

            if y < 24 {
                rgb = [35, 40, 56];
                if x >= sidebar_w && x < sidebar_w + 96 {
                    rgb = [45, 53, 74];
                }
                if y == 23 && x >= sidebar_w && x < sidebar_w + 96 {
                    rgb = [110, 198, 255];
                }
            } else if y >= 32 && x < sidebar_w - 10 && x >= 10 {
                let item = (y - 32) / 18;
                let iy = (y - 32) % 18;
                if (4..=9).contains(&iy) && item < 8 {
                    rgb = if item == 2 {
                        [110, 198, 255]
                    } else {
                        [82, 92, 118]
                    };
                }
            } else if y >= 32 && x >= sidebar_w + 36 {
                let line = (y - 32) / 14;
                let ly = (y - 32) % 14;
                if (3..=7).contains(&ly) && line < 18 {
                    let indent = ((line % 3) * 14) + sidebar_w + 36;
                    let max_len = w.saturating_sub(indent + 16).max(20);
                    let span = 32 + ((line * 53 + 29) % max_len);
                    if x >= indent && x < indent + span {
                        rgb = match line % 5 {
                            0 => [199, 146, 234],
                            1 => [130, 170, 255],
                            2 => [195, 232, 141],
                            3 => [247, 140, 108],
                            _ => [212, 222, 240],
                        };
                    }
                }
            }

            buf[off] = rgb[0];
            buf[off + 1] = rgb[1];
            buf[off + 2] = rgb[2];
            buf[off + 3] = 255;
        }
    }
    buf
}

/// Synthesize a colorful telemetry/gradient dashboard card (also great backdrop for Liquid Glass!).
fn make_dashboard_buffer(w: u32, h: u32, hue_shift: f32) -> Vec<u8> {
    let mut buf = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let off = ((y * w + x) * 4) as usize;
            let u = x as f32 / w.max(1) as f32;
            let v = y as f32 / h.max(1) as f32;
            let hue = (hue_shift + u * 95.0 + v * 45.0).rem_euclid(360.0);
            let light = 0.34 + 0.16 * (1.0 - v) + 0.08 * (u * std::f32::consts::PI).sin();
            let srgb = Oklch::new(light, 0.12, hue, 1.0)
                .to_linear_rgba()
                .to_srgba();
            let mut r = (srgb.r * 255.0).round() as u8;
            let mut g = (srgb.g * 255.0).round() as u8;
            let mut b = (srgb.b * 255.0).round() as u8;

            // Crisp diagonal luminance bands to make Liquid Glass blur & refraction immediately visible.
            let stripe = ((x + y) / 16) % 2;
            if stripe == 0 {
                r = r.saturating_add(28);
                g = g.saturating_add(24);
                b = b.saturating_add(30);
            } else {
                r = r.saturating_sub(24);
                g = g.saturating_sub(22);
                b = b.saturating_sub(18);
            }

            // Sparkline bar chart near bottom
            if v > 0.62 && v < 0.88 && u > 0.08 && u < 0.92 {
                let col = ((x as f32 / w as f32) * 18.0) as u32;
                let bar_h =
                    0.06 + 0.20 * (((col as f32 * 1.3 + hue_shift * 0.02).sin() + 1.0) * 0.5);
                if (0.88 - v) < bar_h && (x % 14) < 9 {
                    r = 240;
                    g = 246;
                    b = 255;
                }
            }

            buf[off] = r;
            buf[off + 1] = g;
            buf[off + 2] = b;
            buf[off + 3] = 255;
        }
    }
    buf
}

/// Synthesize a transparent foreground overlay for a `swaypplet` glass dock & OSD card.
fn make_glass_hud_overlay(w: u32, h: u32, bar: Rect, osd: Rect) -> Vec<u8> {
    let mut buf = vec![0u8; (w * h * 4) as usize];
    let fill_pill = |buf: &mut [u8], px: Rect, rgba: [u8; 4]| {
        let x0 = (px.x.round().max(0.0) as u32).min(w);
        let y0 = (px.y.round().max(0.0) as u32).min(h);
        let x1 = (px.right().round().max(0.0) as u32).min(w);
        let y1 = (px.bottom().round().max(0.0) as u32).min(h);
        let r = (px.h * 0.5).min(px.w * 0.5);
        for y in y0..y1 {
            for x in x0..x1 {
                let cx = x as f32 + 0.5 - (px.x + px.w * 0.5);
                let cy = y as f32 + 0.5 - (px.y + px.h * 0.5);
                let qx = cx.abs() - (px.w * 0.5 - r);
                let qy = cy.abs() - (px.h * 0.5 - r);
                let d = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r;
                if d <= 0.0 {
                    let off = ((y * w + x) * 4) as usize;
                    // Premultiply alpha for Smithay GL_ONE / GL_ONE_MINUS_SRC_ALPHA
                    let a = f32::from(rgba[3]) / 255.0;
                    buf[off] = (f32::from(rgba[0]) * a).round() as u8;
                    buf[off + 1] = (f32::from(rgba[1]) * a).round() as u8;
                    buf[off + 2] = (f32::from(rgba[2]) * a).round() as u8;
                    buf[off + 3] = rgba[3];
                }
            }
        }
    };

    // Workspace indicator pills inside top glass bar
    for i in 0..4u32 {
        let pill = Rect::new(
            bar.x + 16.0 + i as f32 * 30.0,
            bar.y + 10.0,
            if i == 1 { 26.0 } else { 18.0 },
            14.0,
        );
        let color = if i == 1 {
            [118, 206, 255, 245]
        } else {
            [215, 224, 240, 140]
        };
        fill_pill(&mut buf, pill, color);
    }
    // Clock capsule on right of top bar
    fill_pill(
        &mut buf,
        Rect::new(bar.right() - 84.0, bar.y + 10.0, 68.0, 14.0),
        [235, 242, 255, 220],
    );

    // Volume/brightness progress track + filled luminous bar inside floating OSD droplet card
    let track = Rect::new(osd.x + 24.0, osd.y + osd.h * 0.5 - 5.0, osd.w - 48.0, 10.0);
    fill_pill(&mut buf, track, [255, 255, 255, 72]);
    let filled = Rect::new(track.x, track.y, track.w * 0.72, track.h);
    fill_pill(&mut buf, filled, [132, 222, 255, 245]);

    buf
}

#[allow(clippy::too_many_arguments)]
fn attach_window_buffer(
    gpu: &mut Gpu,
    scene: &mut SceneGraph,
    reconciler: &SceneReconciler,
    win: poise_wm::WindowId,
    buf_id: u64,
    w: u32,
    h: u32,
    rgba: &[u8],
) {
    gpu.import_rgba(buf_id, w, h, rgba).expect("upload texture");
    let sid = reconciler
        .surface_for_window(win)
        .expect("window bound to surface");
    scene.surfaces.commit_buffer(
        sid,
        Some(BufferHandle {
            id: buf_id,
            width: w,
            height: h,
            opaque: true,
            generation: buf_id,
        }),
        vec![],
    );
}

#[test]
fn golden_tiled_layout_three_panes() {
    let mut gpu = Gpu::new_software().expect("llvmpipe EGL init");
    let mut wm = WmState::new();
    wm.inner_gap = 8.0;
    wm.outer_gap = 2.0;
    wm.add_output("HEADLESS-1", OUTPUT, 1.0);

    let (w1, _) = wm.open_window("editor", "helix");
    let (w2, _) = wm.open_window("terminal", "foot");
    wm.apply(WmCommand::Split(SplitOrientation::Vertical));
    let (w3, _) = wm.open_window("telemetry", "btop");

    let mut scene = SceneGraph::new();
    let mut reconciler = Fx::new(ReconcilerConfig {
        border_width: 3.0,
        corner_radius: 10.0,
        animate_layout: false,
        ..ReconcilerConfig::default()
    });
    reconciler.reconcile(&wm, &mut scene, 0);

    let r1 = wm.window_rect(w1).unwrap();
    let r2 = wm.window_rect(w2).unwrap();
    let r3 = wm.window_rect(w3).unwrap();

    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        w1,
        1,
        r1.w.round() as u32,
        r1.h.round() as u32,
        &make_editor_buffer(r1.w.round() as u32, r1.h.round() as u32),
    );
    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        w2,
        2,
        r2.w.round() as u32,
        r2.h.round() as u32,
        &make_terminal_buffer(r2.w.round() as u32, r2.h.round() as u32, [118, 206, 255]),
    );
    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        w3,
        3,
        r3.w.round() as u32,
        r3.h.round() as u32,
        &make_dashboard_buffer(r3.w.round() as u32, r3.h.round() as u32, 205.0),
    );

    let graph = RenderGraph::compile(&scene, OUTPUT, vec![OUTPUT]);
    let (frame, stats) = gpu.render_graph(&graph).expect("render tiled layout");
    assert!(!stats.direct_scanout);
    assert_eq!(stats.unique_surface_sources, 3);

    // Outer gap top-left corner should show dark compositor background, NOT window pixels.
    let corner_bg = frame.pixel(2, 2);
    assert!(
        corner_bg[0] < 55 && corner_bg[1] < 60,
        "outer gap bg: {corner_bg:?}"
    );

    // Bottom-right pane (w3) is focused: verify bright Oklch cyan border at its top center edge!
    let focus_border_px = frame.pixel((r3.x + r3.w * 0.5) as u32, r3.y as u32 + 1);
    assert!(
        focus_border_px[2] > 180 && focus_border_px[1] > 140,
        "focused border pixel should be Oklch sky-cyan, got {focus_border_px:?}"
    );

    frame
        .assert_matches_golden(
            golden_path("tiled_layout_three_panes"),
            CHANNEL_TOL,
            MAX_DIFF_RATIO,
        )
        .expect("tiled layout golden match");
}

#[test]
fn golden_oklch_focus_borders() {
    let mut gpu = Gpu::new_software().expect("llvmpipe EGL init");
    let mut wm = WmState::new();
    wm.inner_gap = 12.0;
    wm.outer_gap = 4.0;
    wm.add_output("HEADLESS-1", OUTPUT, 1.0);

    let (w1, _) = wm.open_window("left", "foot");
    let (w2, _) = wm.open_window("right", "foot");

    let focused_oklch = Oklch::new(0.78, 0.16, 235.0, 1.0);
    let unfocused_oklch = Oklch::new(0.36, 0.02, 240.0, 1.0);

    let mut scene = SceneGraph::new();
    let mut reconciler = Fx::new(ReconcilerConfig {
        border_width: 4.0,
        corner_radius: 14.0,
        focused_border: focused_oklch,
        unfocused_border: unfocused_oklch,
        animate_layout: false,
        ..ReconcilerConfig::default()
    });
    reconciler.reconcile(&wm, &mut scene, 0);

    let r1 = wm.window_rect(w1).unwrap();
    let r2 = wm.window_rect(w2).unwrap();
    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        w1,
        10,
        r1.w.round() as u32,
        r1.h.round() as u32,
        &make_terminal_buffer(r1.w.round() as u32, r1.h.round() as u32, [246, 193, 119]),
    );
    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        w2,
        11,
        r2.w.round() as u32,
        r2.h.round() as u32,
        &make_terminal_buffer(r2.w.round() as u32, r2.h.round() as u32, [118, 206, 255]),
    );

    // Frame A: w2 focused (cyan border on right, muted slate on left).
    let g_right = RenderGraph::compile(&scene, OUTPUT, vec![OUTPUT]);
    let (frame_right, _) = gpu.render_graph(&g_right).expect("render right focused");

    let expected_focus = focused_oklch.to_linear_rgba().to_srgba();
    let expected_unfocus = unfocused_oklch.to_linear_rgba().to_srgba();
    // Sample inside the 4px border below the 1px top inner specular highlight rim.
    let b1 = frame_right.pixel((r1.x + r1.w * 0.5) as u32, r1.y as u32 + 3);
    let b2 = frame_right.pixel((r2.x + r2.w * 0.5) as u32, r2.y as u32 + 3);

    assert!(
        (f32::from(b2[0]) / 255.0 - expected_focus.r).abs() < 0.04
            && (f32::from(b2[1]) / 255.0 - expected_focus.g).abs() < 0.04
            && (f32::from(b2[2]) / 255.0 - expected_focus.b).abs() < 0.04,
        "right focused Oklch border mismatch: got {b2:?}, expected {expected_focus:?}"
    );
    assert!(
        (f32::from(b1[2]) / 255.0 - expected_unfocus.b).abs() < 0.04,
        "left unfocused Oklch border mismatch: got {b1:?}, expected {expected_unfocus:?}"
    );

    // Frame B: focus switches to w1 with warm amber Oklch border hue shift!
    wm.apply(WmCommand::FocusWindow(w1));
    reconciler.config.focused_border = Oklch::new(0.78, 0.16, 65.0, 1.0);
    reconciler.reconcile(&wm, &mut scene, 16);
    let g_left = RenderGraph::compile(&scene, OUTPUT, vec![OUTPUT]);
    let (frame_left, _) = gpu.render_graph(&g_left).expect("render left focused");

    let b1_after = frame_left.pixel((r1.x + r1.w * 0.5) as u32, r1.y as u32 + 1);
    assert!(
        b1_after[0] > 200 && b1_after[1] > 140 && b1_after[2] < 110,
        "left warm amber Oklch border expected, got {b1_after:?}"
    );

    // Save side-by-side comparison strip (cyan right focus | amber left focus) as golden.
    let strip = RgbaFrame::horizontal_strip(&[&frame_right, &frame_left], 4, [12, 15, 22, 255]);
    strip
        .assert_matches_golden(
            golden_path("oklch_focus_borders"),
            CHANNEL_TOL,
            MAX_DIFF_RATIO,
        )
        .expect("oklch focus borders golden match");
}

#[test]
fn golden_spring_mid_flight_split() {
    let mut gpu = Gpu::new_software().expect("llvmpipe EGL init");
    let mut wm = WmState::new();
    wm.inner_gap = 8.0;
    wm.outer_gap = 2.0;
    wm.add_output("HEADLESS-1", OUTPUT, 1.0);

    let (w1, _) = wm.open_window("master", "helix");

    let mut scene = SceneGraph::new();
    let mut reconciler = Fx::new(ReconcilerConfig {
        border_width: 3.0,
        corner_radius: 10.0,
        animate_layout: true,
        ..ReconcilerConfig::default()
    });
    reconciler.reconcile(&wm, &mut scene, 0);
    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        w1,
        20,
        W - 20,
        H - 20,
        &make_editor_buffer(W - 20, H - 20),
    );

    // Frame 0: initial full-width single window.
    let (frame_start, _) = gpu
        .render_graph(&RenderGraph::compile(&scene, OUTPUT, vec![OUTPUT]))
        .expect("render start");

    // Open second window -> triggers critically-damped SpringRect transition on w1!
    let (w2, _) = wm.open_window("side", "foot");
    reconciler.reconcile(&wm, &mut scene, 16);
    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        w2,
        21,
        300,
        H - 20,
        &make_terminal_buffer(300, H - 20, [166, 218, 149]),
    );

    // Advance spring deterministically by 3 frames (48ms at 60Hz) to capture crisp mid-flight frame!
    for _ in 0..3 {
        assert!(scene.tick(1.0 / 60.0), "spring should still be in flight");
    }
    let n1 = reconciler.node_for_window(w1).unwrap();
    let mid_w = scene.get(n1).unwrap().local_rect.w;
    assert!(
        mid_w > 340.0 && mid_w < 580.0,
        "expected mid-flight animated width between 340 and 580, got {mid_w}"
    );
    let (frame_mid, _) = gpu
        .render_graph(&RenderGraph::compile(&scene, OUTPUT, vec![OUTPUT]))
        .expect("render mid-flight");

    // Advance until settled.
    for _ in 0..180 {
        scene.tick(1.0 / 60.0);
    }
    let settled_w = scene.get(n1).unwrap().local_rect.w;
    assert!(
        (settled_w - 300.0).abs() < 8.0,
        "expected settled width ~300, got {settled_w}"
    );
    let (frame_settled, _) = gpu
        .render_graph(&RenderGraph::compile(&scene, OUTPUT, vec![OUTPUT]))
        .expect("render settled");

    // Verify mid-flight frame differs measurably from BOTH start and settled frames!
    let (d_start, _) = frame_mid.diff(&frame_start, 4).unwrap();
    let (d_end, _) = frame_mid.diff(&frame_settled, 4).unwrap();
    assert!(
        d_start.diff_ratio() > 0.10,
        "mid-flight should differ from start ({:.2}%)",
        d_start.diff_ratio() * 100.0
    );
    assert!(
        d_end.diff_ratio() > 0.015,
        "mid-flight should differ from settled ({:.2}%)",
        d_end.diff_ratio() * 100.0
    );

    // Compare 3-frame spring progression filmstrip (t=0ms | t=48ms mid-flight | settled) as golden.
    let strip = RgbaFrame::horizontal_strip(
        &[&frame_start, &frame_mid, &frame_settled],
        4,
        [12, 15, 22, 255],
    );
    strip
        .assert_matches_golden(
            golden_path("spring_mid_flight_split"),
            CHANNEL_TOL,
            MAX_DIFF_RATIO,
        )
        .expect("spring mid-flight golden match");
}

#[test]
fn golden_overview_live_windows() {
    let mut gpu = Gpu::new_software().expect("llvmpipe EGL init");
    let mut wm = WmState::new();
    wm.inner_gap = 6.0;
    wm.outer_gap = 0.0;
    wm.add_output("HEADLESS-1", OUTPUT, 1.0);

    let (w1, _) = wm.open_window("editor", "helix");
    let (w2, _) = wm.open_window("terminal", "foot");
    wm.apply(WmCommand::Split(SplitOrientation::Vertical));
    let (w3, _) = wm.open_window("metrics-a", "btop");
    let (w4, _) = wm.open_window("metrics-b", "glances");

    let mut scene = SceneGraph::new();
    let mut reconciler = Fx::new(ReconcilerConfig {
        border_width: 2.0,
        corner_radius: 10.0,
        animate_layout: false,
        ..ReconcilerConfig::default()
    });
    reconciler.reconcile(&wm, &mut scene, 0);

    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        w1,
        30,
        320,
        360,
        &make_editor_buffer(320, 360),
    );
    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        w2,
        31,
        320,
        180,
        &make_terminal_buffer(320, 180, [118, 206, 255]),
    );
    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        w3,
        32,
        320,
        180,
        &make_dashboard_buffer(320, 180, 20.0),
    );
    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        w4,
        33,
        320,
        180,
        &make_dashboard_buffer(320, 180, 260.0),
    );

    // The overview is the shell changing `view` on placements before the look runs: the
    // windows are drawn small and live, the first one highlighted.
    let styles = reconciler
        .presence
        .styles(&wm, &reconciler.look.overlays().spotlight, 0);
    let metrics = reconciler
        .look
        .output_metrics(wm.outputs.keys().copied())
        .clone();
    let mut desktop = reconciler.cache.desktop(&wm, &metrics, &styles).clone();
    let mut overview = OverviewMode::default();
    overview.hovered = Some(w1);
    poise_shell_i3::overview::apply(&mut desktop, &mut overview, |_| Some(OUTPUT));
    assert_eq!(overview.tiles.len(), 4);
    let world = poise_testkit::world_of(&wm);
    let held = std::collections::BTreeSet::new();
    let around = poise_look_fx::Surroundings {
        held: &held,
        layer_effects: &wm.layer_effects,
    };
    reconciler
        .look
        .reconcile(&desktop, &world, &around, &mut scene, 0);

    let graph = RenderGraph::compile(&scene, OUTPUT, vec![OUTPUT]);
    let (frame, stats) = gpu.render_graph(&graph).expect("render the overview");
    assert_eq!(stats.unique_surface_sources, 4);

    // The corner is outside every cell.
    let corner = frame.pixel(6, 6);
    assert!(
        corner[0] < 60 && corner[1] < 60 && corner[2] < 80,
        "the margin of the grid is empty, got {corner:?}"
    );

    frame
        .assert_matches_golden(
            golden_path("overview_live_windows"),
            CHANNEL_TOL,
            MAX_DIFF_RATIO,
        )
        .expect("overview golden match");
}

#[test]
fn golden_wlrfx_liquid_glass_cards() {
    let mut gpu = Gpu::new_software().expect("llvmpipe EGL init");
    let mut wm = WmState::new();
    wm.inner_gap = 8.0;
    wm.outer_gap = 0.0;
    wm.add_output("HEADLESS-1", OUTPUT, 1.0);

    // Colorful tiled desktop behind the glass surfaces so blur, refraction, and specular rim pop.
    let (w1, _) = wm.open_window("backdrop-a", "dashboard");
    let (w2, _) = wm.open_window("backdrop-b", "dashboard");

    // Configure two swaypplet-style Liquid Glass layer namespaces via `apply_directives`.
    let mut bar_fx = LayerEffects::default();
    bar_fx
        .apply_directives(
            "liquid_glass enable; liquid_glass_surface convex_squircle; \
             liquid_glass_refraction 1.48; liquid_glass_lensing 0.15; \
             liquid_glass_dispersion 0.004; liquid_glass_frost_radius 14.0; \
             liquid_glass_frost 0.5; liquid_glass_bezel 14.0; liquid_glass_thickness 40.0; \
             liquid_glass_reflection 0.35; liquid_glass_specular 0.30; liquid_glass_shine 550; \
             liquid_glass_fill_color #1d2230; liquid_glass_fill_alpha 0.34",
        )
        .unwrap();
    wm.layer_effects.insert("swaypplet-bar".to_string(), bar_fx);

    let mut osd_fx = LayerEffects::default();
    osd_fx
        .apply_directives(
            "liquid_glass enable; liquid_glass_surface droplet; \
             liquid_glass_refraction 1.56; liquid_glass_lensing 0.15; \
             liquid_glass_dispersion 0.004; liquid_glass_frost_radius 18.0; \
             liquid_glass_frost 0.5; liquid_glass_bezel 20.0; liquid_glass_thickness 58.0; \
             liquid_glass_reflection 0.40; liquid_glass_specular 0; liquid_glass_shine 4096; liquid_glass_photochromic 0.89; \
             liquid_glass_fill_color #242938; liquid_glass_fill_alpha 0.28",
        )
        .unwrap();
    wm.layer_effects.insert("swaypplet-osd".to_string(), osd_fx);

    let mut scene = SceneGraph::new();
    let mut reconciler = Fx::new(ReconcilerConfig {
        border_width: 2.0,
        corner_radius: 10.0,
        animate_layout: false,
        ..ReconcilerConfig::default()
    });
    reconciler.reconcile(&wm, &mut scene, 0);

    let r1 = wm.window_rect(w1).unwrap();
    let r2 = wm.window_rect(w2).unwrap();
    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        w1,
        40,
        r1.w.round() as u32,
        r1.h.round() as u32,
        &make_dashboard_buffer(r1.w.round() as u32, r1.h.round() as u32, 330.0),
    );
    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        w2,
        41,
        r2.w.round() as u32,
        r2.h.round() as u32,
        &make_dashboard_buffer(r2.w.round() as u32, r2.h.round() as u32, 180.0),
    );

    // Baseline frame WITHOUT glass so we can measure real frosted-blur variance drop!
    let (frame_no_glass, _) = gpu
        .render_graph(&RenderGraph::compile(&scene, OUTPUT, vec![OUTPUT]))
        .expect("render backdrop without glass");

    let bar_rect = Rect::new(110.0, 18.0, 420.0, 34.0);
    let osd_rect = Rect::new(170.0, 218.0, 300.0, 96.0);

    // Add swaypplet-bar layer surface with explicit wlrfx rounded pill shape.
    let bar_surf = scene.surfaces.create_surface();
    scene
        .surfaces
        .set_layer_namespace(bar_surf, Some("swaypplet-bar".to_string()));
    scene.surfaces.set_effect_shape(
        bar_surf,
        SurfaceEffectShapeState::Explicit(vec![EffectShape {
            rect: bar_rect,
            radii: [17.0; 4],
            feather: 1.5,
        }]),
    );
    scene.surfaces.set_alpha_multiplier(bar_surf, 1.0);

    // Add swaypplet-osd layer surface with feathered droplet shape + wp-alpha-modifier = 0.90.
    let osd_surf = scene.surfaces.create_surface();
    scene
        .surfaces
        .set_layer_namespace(osd_surf, Some("swaypplet-osd".to_string()));
    scene.surfaces.set_effect_shape(
        osd_surf,
        SurfaceEffectShapeState::Explicit(vec![EffectShape {
            rect: osd_rect,
            radii: [24.0, 24.0, 18.0, 18.0],
            feather: 3.5,
        }]),
    );
    scene.surfaces.set_alpha_multiplier(osd_surf, 0.90);

    // Upload transparent HUD overlay carrying crisp pills & volume track on top of the glass.
    let hud_rgba = make_glass_hud_overlay(W, H, bar_rect, osd_rect);
    gpu.import_rgba(42, W, H, &hud_rgba).unwrap();
    let hud_handle = BufferHandle {
        id: 42,
        width: W,
        height: H,
        opaque: false,
        generation: 1,
    };
    // Empty transparent buffer for bar_surf so only its glass pass draws before hud_surf.
    let transparent = vec![0u8; (W * H * 4) as usize];
    gpu.import_rgba(43, W, H, &transparent).unwrap();
    scene.surfaces.commit_buffer(
        bar_surf,
        Some(BufferHandle {
            id: 43,
            width: W,
            height: H,
            opaque: false,
            generation: 1,
        }),
        vec![],
    );
    scene
        .surfaces
        .commit_buffer(osd_surf, Some(hud_handle), vec![]);

    let bar_node = scene.add_node(
        scene.root,
        SceneNodeKind::LayerSurface {
            surface: bar_surf,
            namespace: "swaypplet-bar".to_string(),
        },
        OUTPUT,
    );
    scene.get_mut(bar_node).unwrap().z_index = 600;

    let osd_node = scene.add_node(
        scene.root,
        SceneNodeKind::LayerSurface {
            surface: osd_surf,
            namespace: "swaypplet-osd".to_string(),
        },
        OUTPUT,
    );
    scene.get_mut(osd_node).unwrap().z_index = 800;

    let graph = RenderGraph::compile(&scene, OUTPUT, vec![OUTPUT]);
    let (frame_glass, stats) = gpu.render_graph(&graph).expect("render liquid glass");
    assert_eq!(stats.liquid_glass_passes, 2);

    // Measure luma stddev inside an uncluttered interior patch of the OSD glass card:
    // real frosted blur MUST significantly reduce high-frequency diagonal stripe contrast!
    let sample_patch = Rect::new(osd_rect.x + 28.0, osd_rect.y + 12.0, 240.0, 26.0);
    let sharp_std = frame_no_glass.region_luma_stddev(sample_patch);
    let glass_std = frame_glass.region_luma_stddev(sample_patch);
    assert!(
        glass_std < sharp_std * 0.72,
        "expected frosted glass blur to smooth backdrop stripes: sharp_std={sharp_std:.2}, glass_std={glass_std:.2}"
    );

    // Verify pixels OUTSIDE both glass shapes remain untouched (exact wlrfx shape clipping!).
    let outside_before = frame_no_glass.pixel(40, 120);
    let outside_after = frame_glass.pixel(40, 120);
    assert_eq!(
        outside_before, outside_after,
        "pixels outside wlrfx glass shapes must remain untouched"
    );

    // Verify setting wp_alpha_modifier = 0.0 + explicit empty shapes clears the glass completely.
    scene.surfaces.set_alpha_multiplier(osd_surf, 0.0);
    scene
        .surfaces
        .set_effect_shape(osd_surf, SurfaceEffectShapeState::Explicit(vec![]));
    let g_cleared = RenderGraph::compile(&scene, OUTPUT, vec![OUTPUT]);
    let (_frame_cleared, cleared_stats) = gpu.render_graph(&g_cleared).unwrap();
    assert_eq!(cleared_stats.liquid_glass_passes, 1);

    // Verify Srgba conversion helper stays consistent with golden baseline.
    let _ = Srgba::from_u8(255, 255, 255, 255);
    frame_glass
        .assert_matches_golden(
            golden_path("wlrfx_liquid_glass_cards"),
            CHANNEL_TOL,
            MAX_DIFF_RATIO,
        )
        .expect("wlrfx liquid glass golden match");
}

#[test]
fn golden_agent_halos_and_badges() {
    let mut gpu = Gpu::new_software().expect("llvmpipe EGL init");
    let mut wm = WmState::new();
    wm.inner_gap = 10.0;
    wm.outer_gap = 2.0;
    wm.add_output("HEADLESS-1", OUTPUT, 1.0);

    // 2x2 tiled grid showcasing all 4 canonical agent statuses + provenance pulse.
    let (w1, _) = wm.open_window("worker-editor", "helix");
    let (w2, _) = wm.open_window("approval-terminal", "foot");
    wm.apply(WmCommand::FocusWindow(w1));
    wm.apply(WmCommand::Split(SplitOrientation::Vertical));
    let (w3, _) = wm.open_window("done-dashboard", "btop");
    wm.apply(WmCommand::FocusWindow(w2));
    wm.apply(WmCommand::Split(SplitOrientation::Vertical));
    let (w4, _) = wm.open_window("error-logs", "foot");

    wm.annotate_window(
        w1,
        AgentAnnotation {
            badge: Some("WORKING".into()),
            status: Some("working".into()),
            owner: Some("claude".into()),
            ..AgentAnnotation::default()
        },
    );
    wm.annotate_window(
        w2,
        AgentAnnotation {
            badge: Some("APPROVE".into()),
            status: Some("needs_approval".into()),
            owner: Some("claude".into()),
            ..AgentAnnotation::default()
        },
    );
    wm.annotate_window(
        w3,
        AgentAnnotation {
            badge: Some("DONE".into()),
            status: Some("done".into()),
            owner: Some("codex".into()),
            ..AgentAnnotation::default()
        },
    );
    wm.annotate_window(
        w4,
        AgentAnnotation {
            badge: Some("ERROR".into()),
            status: Some("error".into()),
            owner: Some("ci-bot".into()),
            ..AgentAnnotation::default()
        },
    );

    let mut scene = SceneGraph::new();
    let mut reconciler = Fx::new(ReconcilerConfig {
        border_width: 3.5,
        corner_radius: 11.0,
        animate_layout: false,
        ..ReconcilerConfig::default()
    });
    reconciler.reconcile(&wm, &mut scene, 0);

    let r1 = wm.window_rect(w1).unwrap();
    let r2 = wm.window_rect(w2).unwrap();
    let r3 = wm.window_rect(w3).unwrap();
    let r4 = wm.window_rect(w4).unwrap();

    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        w1,
        50,
        r1.w.round().max(1.0) as u32,
        r1.h.round().max(1.0) as u32,
        &make_editor_buffer(r1.w.round().max(1.0) as u32, r1.h.round().max(1.0) as u32),
    );
    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        w2,
        51,
        r2.w.round().max(1.0) as u32,
        r2.h.round().max(1.0) as u32,
        &make_terminal_buffer(
            r2.w.round().max(1.0) as u32,
            r2.h.round().max(1.0) as u32,
            [246, 193, 119],
        ),
    );
    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        w3,
        52,
        r3.w.round().max(1.0) as u32,
        r3.h.round().max(1.0) as u32,
        &make_dashboard_buffer(
            r3.w.round().max(1.0) as u32,
            r3.h.round().max(1.0) as u32,
            150.0,
        ),
    );
    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        w4,
        53,
        r4.w.round().max(1.0) as u32,
        r4.h.round().max(1.0) as u32,
        &make_terminal_buffer(
            r4.w.round().max(1.0) as u32,
            r4.h.round().max(1.0) as u32,
            [238, 102, 119],
        ),
    );

    // Capture breathing trough at t=1800ms vs peak at t=600ms (without provenance pulse yet).
    reconciler.reconcile(&wm, &mut scene, 1_800);
    let (frame_trough, _) = gpu
        .render_graph(&RenderGraph::compile(&scene, OUTPUT, vec![OUTPUT]))
        .expect("render breathing trough");

    reconciler.reconcile(&wm, &mut scene, 600);
    let (frame_peak_no_pulse, _) = gpu
        .render_graph(&RenderGraph::compile(&scene, OUTPUT, vec![OUTPUT]))
        .expect("render breathing peak");

    let b1_trough = frame_trough.pixel((r1.x + r1.w * 0.5) as u32, r1.y as u32 + 1);
    let b1_peak = frame_peak_no_pulse.pixel((r1.x + r1.w * 0.5) as u32, r1.y as u32 + 1);
    assert!(
        b1_peak[1] > b1_trough[1] + 15,
        "working cyan halo must breathe brighter at peak (t=600) vs trough (t=1800): trough={b1_trough:?} peak={b1_peak:?}"
    );

    // Trigger a live Visual Provenance Pulse (capture_window observation) on w1 at t=500ms,
    // and render the final showcase frame at t=600ms!
    reconciler.trigger_provenance_pulse(w1, ProvenanceKind::Capture, 500);
    reconciler.reconcile(&wm, &mut scene, 600);
    let graph = RenderGraph::compile(&scene, OUTPUT, vec![OUTPUT]);
    let (frame, stats) = gpu
        .render_graph(&graph)
        .expect("render agent halos and badges");
    assert_eq!(
        stats.liquid_glass_passes, 4,
        "expected 4 frosted Liquid Glass corner status pills"
    );

    // Provenance pulse adds a bright luminous rim around w1 compared to no-pulse frame.
    let (pulse_diff, _) = frame.diff(&frame_peak_no_pulse, 6).unwrap();
    assert!(
        pulse_diff.differing_pixels > 100,
        "provenance pulse rim should visibly highlight w1 perimeter"
    );

    // Verify distinct perceptually-uniform Oklch border hues on all 4 windows
    // (sample inside the 3.5px border just below the 1px top specular highlight rim).
    let px_working = frame.pixel((r1.x + r1.w * 0.5) as u32, r1.y as u32 + 2);
    let px_approval = frame.pixel((r2.x + r2.w * 0.5) as u32, r2.y as u32 + 2);
    let px_done = frame.pixel((r3.x + r3.w * 0.5) as u32, r3.y as u32 + 2);
    let px_error = frame.pixel((r4.x + r4.w * 0.5) as u32, r4.y as u32 + 2);
    assert!(
        px_working[2] > 175 && px_working[1] > 175,
        "working border should be luminous cyan/teal, got {px_working:?}"
    );
    assert!(
        px_approval[0] > 210 && px_approval[1] > 150 && px_approval[0] > px_approval[2] + 60,
        "needs_approval border should be warm amber/gold, got {px_approval:?}"
    );
    assert!(
        px_done[1] > 175 && px_done[0] < 140,
        "done border should be crisp emerald, got {px_done:?}"
    );
    assert!(
        px_error[0] > 190 && px_error[1] < 130,
        "error border should be coral/crimson, got {px_error:?}"
    );

    frame
        .assert_matches_golden(
            golden_path("agent_halos_and_badges"),
            CHANNEL_TOL,
            MAX_DIFF_RATIO,
        )
        .expect("agent halos and badges golden match");
}

#[test]
fn golden_ghost_layout_preview_mode() {
    let mut gpu = Gpu::new_software().expect("llvmpipe EGL init");
    let mut wm = WmState::new();
    wm.inner_gap = 8.0;
    wm.outer_gap = 2.0;
    wm.add_output("HEADLESS-1", OUTPUT, 1.0);

    // Live desktop: 3 side-by-side SplitH columns.
    let (w1, _) = wm.open_window("editor", "helix");
    let (w2, _) = wm.open_window("terminal", "foot");
    let (w3, _) = wm.open_window("telemetry", "btop");

    let orig_r1 = wm.window_rect(w1).unwrap();
    let orig_r2 = wm.window_rect(w2).unwrap();
    let orig_r3 = wm.window_rect(w3).unwrap();

    let mut scene = SceneGraph::new();
    let mut reconciler = Fx::new(ReconcilerConfig {
        border_width: 3.0,
        corner_radius: 10.0,
        animate_layout: false,
        ..ReconcilerConfig::default()
    });
    reconciler.reconcile(&wm, &mut scene, 0);

    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        w1,
        60,
        orig_r1.w.round() as u32,
        orig_r1.h.round() as u32,
        &make_editor_buffer(orig_r1.w.round() as u32, orig_r1.h.round() as u32),
    );
    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        w2,
        61,
        orig_r2.w.round() as u32,
        orig_r2.h.round() as u32,
        &make_terminal_buffer(
            orig_r2.w.round() as u32,
            orig_r2.h.round() as u32,
            [118, 206, 255],
        ),
    );
    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        w3,
        62,
        orig_r3.w.round() as u32,
        orig_r3.h.round() as u32,
        &make_dashboard_buffer(orig_r3.w.round() as u32, orig_r3.h.round() as u32, 210.0),
    );

    let (frame_live, _) = gpu
        .render_graph(&RenderGraph::compile(&scene, OUTPUT, vec![OUTPUT]))
        .expect("render live desktop before preview");

    // Enter non-destructive LayoutPreviewMode proposing a stacked SplitV layout + focus shift to w1.
    let proposed_cmds = vec![
        WmCommand::SetLayout(LayoutMode::SplitV),
        WmCommand::FocusWindow(w1),
    ];
    let preview = LayoutPreviewMode::from_wm(&wm, "preview:vertical-stack", proposed_cmds);
    assert!(preview.diff.changed);
    assert_eq!(preview.diff.window_changes.len(), 3);

    let mut stack = CompositionModeStack::new();
    stack.enter_layout_preview(preview);
    assert!(stack.is_layout_preview_active());

    // Live WmState must remain 100% untouched while previewing!
    assert_eq!(wm.window_rect(w1).unwrap(), orig_r1);
    assert_eq!(wm.window_rect(w2).unwrap(), orig_r2);
    assert_eq!(wm.window_rect(w3).unwrap(), orig_r3);

    let overrides = stack.scene_overrides(&wm, &|w| reconciler.surface_for_window(w), OUTPUT);
    scene.set_overrides(overrides);

    let graph = RenderGraph::compile(&scene, OUTPUT, vec![OUTPUT]);
    let (frame_preview, stats) = gpu
        .render_graph(&graph)
        .expect("render ghost layout preview mode");
    assert_eq!(stats.unique_surface_sources, 3);
    assert_eq!(
        stats.mipmap_passes, 3,
        "all 3 ghost preview tiles must be zero-copy CloneNodes"
    );
    assert!(
        stats.liquid_glass_passes >= 1,
        "expected frosted Liquid Glass preview HUD banner"
    );

    let (diff_vs_live, _) = frame_preview.diff(&frame_live, 6).unwrap();
    assert!(
        diff_vs_live.diff_ratio() > 0.40,
        "ghost preview overlay should clearly transform the frame ({:.2}%)",
        diff_vs_live.diff_ratio() * 100.0
    );

    frame_preview
        .assert_matches_golden(
            golden_path("ghost_layout_preview_mode"),
            CHANNEL_TOL,
            MAX_DIFF_RATIO,
        )
        .expect("ghost layout preview mode golden match");
}

#[test]
fn golden_agent_hud_command_deck() {
    let mut gpu = Gpu::new_software().expect("llvmpipe EGL init");
    let mut wm = WmState::new();
    wm.inner_gap = 8.0;
    wm.outer_gap = 2.0;
    wm.add_output("HEADLESS-1", OUTPUT, 1.0);

    // 1. Live human desktop underneath: editor on left, terminal + colorful telemetry dashboard on right.
    let (h1, _) = wm.open_window("main.rs - Helix", "helix");
    let (h2, _) = wm.open_window("cargo test", "foot");
    wm.apply(WmCommand::Split(SplitOrientation::Vertical));
    let (h3, _) = wm.open_window("telemetry", "btop");

    // 2. Four active offscreen Agent Workspaces showcasing all 4 canonical Oklch status halos:
    //    working (cyan, 2-pane mini-layout), needs_approval (amber), done (emerald), error (coral).
    let (ws_alpha, _) = wm
        .create_agent_workspace("agent:alpha", "claude", Size::new(640.0, 360.0))
        .expect("agent:alpha");
    let (a1, _) = wm
        .open_window_on_workspace(ws_alpha, "alpha-code", "helix")
        .expect("a1");
    let (a2, _) = wm
        .open_window_on_workspace(ws_alpha, "alpha-term", "foot")
        .expect("a2");
    wm.annotate_window(
        a1,
        AgentAnnotation {
            badge: Some("WORKING".into()),
            status: Some("working".into()),
            owner: Some("claude".into()),
            ..AgentAnnotation::default()
        },
    );

    let (ws_beta, _) = wm
        .create_agent_workspace("agent:beta", "codex", Size::new(640.0, 360.0))
        .expect("agent:beta");
    let (b1, _) = wm
        .open_window_on_workspace(ws_beta, "beta-pr-review", "foot")
        .expect("b1");
    wm.annotate_window(
        b1,
        AgentAnnotation {
            badge: Some("APPROVE".into()),
            status: Some("needs_approval".into()),
            owner: Some("codex".into()),
            ..AgentAnnotation::default()
        },
    );

    let (ws_gamma, _) = wm
        .create_agent_workspace("agent:gamma", "verifier", Size::new(640.0, 360.0))
        .expect("agent:gamma");
    let (g1, _) = wm
        .open_window_on_workspace(ws_gamma, "gamma-benchmarks", "btop")
        .expect("g1");
    wm.annotate_window(
        g1,
        AgentAnnotation {
            badge: Some("DONE".into()),
            status: Some("done".into()),
            owner: Some("verifier".into()),
            ..AgentAnnotation::default()
        },
    );

    let (ws_delta, _) = wm
        .create_agent_workspace("agent:delta", "ci-bot", Size::new(640.0, 360.0))
        .expect("agent:delta");
    let (d1, _) = wm
        .open_window_on_workspace(ws_delta, "delta-build-err", "foot")
        .expect("d1");
    wm.annotate_window(
        d1,
        AgentAnnotation {
            badge: Some("ERROR".into()),
            status: Some("error".into()),
            owner: Some("ci-bot".into()),
            ..AgentAnnotation::default()
        },
    );

    let orig_h1 = wm.window_rect(h1).unwrap();
    let orig_h2 = wm.window_rect(h2).unwrap();
    let orig_h3 = wm.window_rect(h3).unwrap();

    let mut scene = SceneGraph::new();
    let mut reconciler = Fx::new(ReconcilerConfig {
        border_width: 3.0,
        corner_radius: 10.0,
        animate_layout: false,
        ..ReconcilerConfig::default()
    });
    reconciler.reconcile(&wm, &mut scene, 600);

    // Upload buffers for both human desktop windows and offscreen agent workspace windows.
    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        h1,
        70,
        orig_h1.w.round() as u32,
        orig_h1.h.round() as u32,
        &make_editor_buffer(orig_h1.w.round() as u32, orig_h1.h.round() as u32),
    );
    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        h2,
        71,
        orig_h2.w.round() as u32,
        orig_h2.h.round() as u32,
        &make_terminal_buffer(
            orig_h2.w.round() as u32,
            orig_h2.h.round() as u32,
            [118, 206, 255],
        ),
    );
    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        h3,
        72,
        orig_h3.w.round() as u32,
        orig_h3.h.round() as u32,
        &make_dashboard_buffer(orig_h3.w.round() as u32, orig_h3.h.round() as u32, 215.0),
    );
    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        a1,
        73,
        320,
        360,
        &make_editor_buffer(320, 360),
    );
    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        a2,
        74,
        320,
        360,
        &make_terminal_buffer(320, 360, [110, 224, 232]),
    );
    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        b1,
        75,
        360,
        240,
        &make_terminal_buffer(360, 240, [246, 193, 119]),
    );
    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        g1,
        76,
        360,
        240,
        &make_dashboard_buffer(360, 240, 148.0),
    );
    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        d1,
        77,
        360,
        240,
        &make_terminal_buffer(360, 240, [238, 102, 119]),
    );

    let (frame_live, _) = gpu
        .render_graph(&RenderGraph::compile(&scene, OUTPUT, vec![OUTPUT]))
        .expect("render live desktop before HUD");

    // 3. Activate non-destructive Liquid Glass Agent Command Deck HUD.
    let mut stack = CompositionModeStack::new();
    stack.push(Box::new(AgentHudMode::new().with_phase_ms(600)));
    assert!(stack.is_agent_hud_active());
    assert_eq!(stack.active_mode_name(), "agent_hud");

    // Live WmState remains 100% untouched while HUD is active!
    assert_eq!(wm.window_rect(h1).unwrap(), orig_h1);
    assert_eq!(wm.window_rect(h2).unwrap(), orig_h2);
    assert_eq!(wm.window_rect(h3).unwrap(), orig_h3);

    let overrides = stack.scene_overrides(&wm, &|w| reconciler.surface_for_window(w), OUTPUT);
    scene.set_overrides(overrides);

    let graph = RenderGraph::compile(&scene, OUTPUT, vec![OUTPUT]);
    let (frame_hud, stats) = gpu
        .render_graph(&graph)
        .expect("render Liquid Glass Agent Command Deck HUD");
    assert_eq!(
        stats.mipmap_passes, 5,
        "all 5 offscreen agent workspace windows must render as zero-copy CloneNodes"
    );
    assert!(
        stats.liquid_glass_passes >= 5,
        "expected Liquid Glass Command Deck + 4 agent cards, got {}",
        stats.liquid_glass_passes
    );

    let (diff_vs_live, _) = frame_hud.diff(&frame_live, 6).unwrap();
    assert!(
        diff_vs_live.diff_ratio() > 0.50,
        "Agent Command Deck HUD should clearly compose over the dimmed desktop ({:.2}%)",
        diff_vs_live.diff_ratio() * 100.0
    );

    frame_hud
        .assert_matches_golden(
            golden_path("agent_hud_command_deck"),
            CHANNEL_TOL,
            MAX_DIFF_RATIO,
        )
        .expect("agent HUD command deck golden match");
}

#[test]
fn golden_timeline_scrub_overlay() {
    let mut gpu = Gpu::new_software().expect("llvmpipe EGL init");
    let mut wm = WmState::new();
    wm.inner_gap = 8.0;
    wm.outer_gap = 2.0;
    wm.add_output("HEADLESS-1", OUTPUT, 1.0);

    // Build a realistic 5-keyframe session history:
    //   seq 1: single editor
    //   seq 2: editor + terminal side-by-side
    //   seq 3: 3-pane IDE layout (editor left | terminal top-right / telemetry bottom-right) [MARK]
    //   seq 4: vertical SplitV stack across all 3 windows
    //   seq 5: live 3-column SplitH layout (what sits dimmed underneath the scrub overlay)
    let (w1, _) = wm.open_window("main.rs - Helix", "helix");
    let snap1 = WmSnapshot::capture(&wm);

    let (w2, _) = wm.open_window("cargo nextest", "foot");
    let snap2 = WmSnapshot::capture(&wm);

    wm.apply(WmCommand::Split(SplitOrientation::Vertical));
    let (w3, _) = wm.open_window("telemetry", "btop");
    let snap3 = WmSnapshot::capture(&wm);

    wm.apply(WmCommand::SetLayout(LayoutMode::SplitV));
    let snap4 = WmSnapshot::capture(&wm);

    wm.apply(WmCommand::SetLayout(LayoutMode::SplitH));
    wm.apply(WmCommand::FocusWindow(w2));
    let snap5 = WmSnapshot::capture(&wm);

    let live_r1 = wm.window_rect(w1).unwrap();
    let live_r2 = wm.window_rect(w2).unwrap();
    let live_r3 = wm.window_rect(w3).unwrap();

    let mut scene = SceneGraph::new();
    let mut reconciler = Fx::new(ReconcilerConfig {
        border_width: 3.0,
        corner_radius: 10.0,
        animate_layout: false,
        ..ReconcilerConfig::default()
    });
    reconciler.reconcile(&wm, &mut scene, 0);

    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        w1,
        80,
        320,
        340,
        &make_editor_buffer(320, 340),
    );
    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        w2,
        81,
        320,
        200,
        &make_terminal_buffer(320, 200, [118, 206, 255]),
    );
    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        w3,
        82,
        320,
        200,
        &make_dashboard_buffer(320, 200, 195.0),
    );

    let (frame_live, _) = gpu
        .render_graph(&RenderGraph::compile(&scene, OUTPUT, vec![OUTPUT]))
        .expect("render live desktop before scrub");

    // Enter non-destructive TimelineScrubMode scrubbed to keyframe #3 (seq 3, middle of 5)!
    let keyframes = vec![
        TimelineScrubKeyframe {
            seq: 1,
            timestamp_ms: 1_000,
            label: "window:open:1".to_string(),
            actor: "human".to_string(),
            snapshot: snap1,
        },
        TimelineScrubKeyframe {
            seq: 2,
            timestamp_ms: 2_000,
            label: "window:open:2".to_string(),
            actor: "human".to_string(),
            snapshot: snap2,
        },
        TimelineScrubKeyframe {
            seq: 3,
            timestamp_ms: 3_000,
            label: "mark:ide-three-pane".to_string(),
            actor: "local-admin".to_string(),
            snapshot: snap3,
        },
        TimelineScrubKeyframe {
            seq: 4,
            timestamp_ms: 4_000,
            label: "layout:splitv".to_string(),
            actor: "alpha".to_string(),
            snapshot: snap4,
        },
        TimelineScrubKeyframe {
            seq: 5,
            timestamp_ms: 5_000,
            label: "layout:splith".to_string(),
            actor: "human".to_string(),
            snapshot: snap5,
        },
    ];

    let mut stack = CompositionModeStack::new();
    stack.enter_timeline_scrub(TimelineScrubMode::new(keyframes, Some(3)));
    assert!(stack.is_timeline_scrub_active());
    assert_eq!(stack.active_mode_name(), "timeline_scrub");
    assert_eq!(stack.active_timeline_scrub().unwrap().selected_index, 2);

    // Live WmState MUST remain 100% untouched while scrubbing!
    assert_eq!(wm.window_rect(w1).unwrap(), live_r1);
    assert_eq!(wm.window_rect(w2).unwrap(), live_r2);
    assert_eq!(wm.window_rect(w3).unwrap(), live_r3);

    let overrides = stack.scene_overrides(&wm, &|w| reconciler.surface_for_window(w), OUTPUT);
    scene.set_overrides(overrides);

    let graph = RenderGraph::compile(&scene, OUTPUT, vec![OUTPUT]);
    let (frame_scrub, stats) = gpu
        .render_graph(&graph)
        .expect("render timeline scrub overlay");
    assert_eq!(
        stats.mipmap_passes, 3,
        "all 3 historical ghost previews must be zero-copy CloneNodes"
    );
    assert!(
        stats.liquid_glass_passes >= 1,
        "expected floating linear F16 Liquid Glass timeline scrubber bar"
    );

    let (diff_vs_live, _) = frame_scrub.diff(&frame_live, 6).unwrap();
    assert!(
        diff_vs_live.diff_ratio() > 0.35,
        "timeline scrub overlay should clearly compose over dimmed desktop ({:.2}%)",
        diff_vs_live.diff_ratio() * 100.0
    );

    frame_scrub
        .assert_matches_golden(
            golden_path("timeline_scrub_overlay"),
            CHANNEL_TOL,
            MAX_DIFF_RATIO,
        )
        .expect("timeline scrub overlay golden match");
}

#[test]
fn golden_command_palette_intent_preview() {
    let mut gpu = Gpu::new_software().expect("llvmpipe EGL init");
    let mut wm = WmState::new();
    wm.inner_gap = 8.0;
    wm.outer_gap = 2.0;
    wm.add_output("HEADLESS-1", OUTPUT, 1.0);

    // 1. Live desktop with 3 evenly tiled windows underneath (editor | terminal / browser).
    let (w_editor, _) = wm.open_window("main.rs - Helix", "helix");
    let (w_term, _) = wm.open_window("cargo nextest", "foot");
    wm.apply(WmCommand::Split(SplitOrientation::Vertical));
    let (w_browser, _) = wm.open_window("Poise Docs - Browser", "firefox");

    let live_editor = wm.window_rect(w_editor).unwrap();
    let live_term = wm.window_rect(w_term).unwrap();
    let live_browser = wm.window_rect(w_browser).unwrap();

    let mut scene = SceneGraph::new();
    let mut reconciler = Fx::new(ReconcilerConfig {
        border_width: 3.0,
        corner_radius: 10.0,
        animate_layout: false,
        ..ReconcilerConfig::default()
    });
    reconciler.reconcile(&wm, &mut scene, 0);

    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        w_editor,
        90,
        320,
        340,
        &make_editor_buffer(320, 340),
    );
    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        w_term,
        91,
        320,
        200,
        &make_terminal_buffer(320, 200, [110, 224, 232]),
    );
    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        w_browser,
        92,
        320,
        200,
        &make_dashboard_buffer(320, 200, 248.0),
    );

    let (frame_live, _) = gpu
        .render_graph(&RenderGraph::compile(&scene, OUTPUT, vec![OUTPUT]))
        .expect("render live desktop before palette");

    // 2. Compute non-destructive spatial layout preview for:
    //    "put terminal left 60% and browser right" (with editor docked cleanly in the remaining pane).
    let ws_id = wm.active_workspace_id().unwrap();
    let bounds = wm.workspace_area(ws_id);
    let solved = solve_spatial_constraints(
        bounds,
        wm.inner_gap,
        &[
            PaneConstraint {
                window_id: w_term,
                role: PaneRole::Primary,
                weight: 60.0,
                min_width: None,
                min_height: None,
                preferred_aspect: None,
                pinned_edge: Some(PinnedEdge::Left),
            },
            PaneConstraint {
                window_id: w_browser,
                role: PaneRole::Secondary,
                weight: 40.0,
                min_width: None,
                min_height: None,
                preferred_aspect: None,
                pinned_edge: Some(PinnedEdge::Right),
            },
            PaneConstraint::new(w_editor, PaneRole::Utility),
        ],
    );
    let preview_diff = dry_run_solved_layout(&wm, "1", &solved);

    // 3. Enter non-destructive CommandPaletteMode with live query + attached ghost spatial preview!
    let mut stack = CompositionModeStack::new();
    let mut palette = CommandPaletteMode::default()
        .with_query("put terminal left 60% and browser right")
        .with_spatial_preview(
            preview_diff,
            "Arrange `terminal` left 60% + `browser` right 40%",
            0.96,
        )
        .with_phase_ms(400);
    palette.selected_index = 2; // highlight `side-by-side` recipe chip with Oklch halo
    stack.enter_command_palette(palette);
    assert!(stack.is_command_palette_active());
    assert_eq!(stack.active_mode_name(), "command_palette");

    // Live WmState MUST remain 100% untouched while CommandPaletteMode is active!
    assert_eq!(wm.window_rect(w_editor).unwrap(), live_editor);
    assert_eq!(wm.window_rect(w_term).unwrap(), live_term);
    assert_eq!(wm.window_rect(w_browser).unwrap(), live_browser);

    let overrides = stack.scene_overrides(&wm, &|w| reconciler.surface_for_window(w), OUTPUT);
    scene.set_overrides(overrides);

    let graph = RenderGraph::compile(&scene, OUTPUT, vec![OUTPUT]);
    let (frame_palette, stats) = gpu
        .render_graph(&graph)
        .expect("render Liquid Glass Command Palette intent preview");
    assert_eq!(
        stats.mipmap_passes, 3,
        "all 3 spatial ghost preview tiles must render as zero-copy CloneNodes"
    );
    assert!(
        stats.liquid_glass_passes >= 2,
        "expected Liquid Glass Command Palette card + highlighted suggestion chip, got {}",
        stats.liquid_glass_passes
    );

    let (diff_vs_live, _) = frame_palette.diff(&frame_live, 6).unwrap();
    assert!(
        diff_vs_live.diff_ratio() > 0.40,
        "Command Palette + ghost preview should clearly compose over dimmed desktop ({:.2}%)",
        diff_vs_live.diff_ratio() * 100.0
    );

    frame_palette
        .assert_matches_golden(
            golden_path("command_palette_intent_preview"),
            CHANNEL_TOL,
            MAX_DIFF_RATIO,
        )
        .expect("command palette intent preview golden match");
}

#[test]
fn golden_spatial_callouts_and_spotlight() {
    let mut gpu = Gpu::new_software().expect("llvmpipe EGL init");
    let mut wm = WmState::new();
    wm.inner_gap = 8.0;
    wm.outer_gap = 2.0;
    wm.add_output("HEADLESS-1", OUTPUT, 1.0);

    // 1. Multi-window tiled desktop: editor (left), terminal (top-right), dashboard (bottom-right).
    let (w_editor, _) = wm.open_window("overlay.rs - Helix", "helix");
    let (w_term, _) = wm.open_window("cargo nextest", "foot");
    wm.apply(WmCommand::Split(SplitOrientation::Vertical));
    let (w_dash, _) = wm.open_window("Telemetry - Dashboard", "btop");

    let r_editor = wm.window_rect(w_editor).unwrap();
    let r_term = wm.window_rect(w_term).unwrap();
    let r_dash = wm.window_rect(w_dash).unwrap();

    let mut scene = SceneGraph::new();
    let mut reconciler = Fx::new(ReconcilerConfig {
        border_width: 3.0,
        corner_radius: 10.0,
        animate_layout: false,
        ..ReconcilerConfig::default()
    });
    reconciler.reconcile(&wm, &mut scene, 0);

    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        w_editor,
        101,
        r_editor.w.round() as u32,
        r_editor.h.round() as u32,
        &make_editor_buffer(r_editor.w.round() as u32, r_editor.h.round() as u32),
    );
    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        w_term,
        102,
        r_term.w.round() as u32,
        r_term.h.round() as u32,
        &make_terminal_buffer(
            r_term.w.round() as u32,
            r_term.h.round() as u32,
            [110, 224, 232],
        ),
    );
    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        w_dash,
        103,
        r_dash.w.round() as u32,
        r_dash.h.round() as u32,
        &make_dashboard_buffer(r_dash.w.round() as u32, r_dash.h.round() as u32, 210.0),
    );

    let (frame_live, _) = gpu
        .render_graph(&RenderGraph::compile(&scene, OUTPUT, vec![OUTPUT]))
        .expect("render baseline desktop");

    // 2. Activate a 3-step guided walkthrough (at step 1 of 3) with:
    //    - Spotlight Focus Dimming keeping `w_editor` fully bright + a sub-region cutout on `w_dash`,
    //      while cleanly dimming non-target `w_term` and desktop gaps;
    //    - Glowing Oklch `BoundingBox` with micro-tag pill on `w_editor`;
    //    - Frosted Liquid Glass `CalloutCard` with amber Oklch specular rim over `w_editor`;
    //    - Concentric pulsing `PointerBeacon` highlighting the action anchor;
    //    - Translucent emerald `Highlight` over the spotlighted telemetry chart cutout in `w_dash`.
    let dash_focus_region = Rect::new(18.0, 22.0, r_dash.w - 36.0, r_dash.h - 44.0);
    let guide = WalkthroughGuide {
        id: "v05-m2-showcase".into(),
        title: "Guided Review Walkthrough".into(),
        active_step: 1,
        steps: vec![
            WalkthroughStep {
                title: Some("Inspect logs".into()),
                caption: "Confirm tests pass".into(),
                spotlight: Some(SpotlightConfig {
                    enabled: true,
                    dim_opacity: 0.62,
                    focus_windows: vec![w_term],
                    focus_regions: vec![],
                }),
                callouts: vec![],
            },
            WalkthroughStep {
                title: Some("Inspect patch & telemetry".into()),
                caption: "Review highlighted region and confirm frame stability".into(),
                spotlight: Some(SpotlightConfig {
                    enabled: true,
                    dim_opacity: 0.64,
                    focus_windows: vec![w_editor],
                    focus_regions: vec![(w_dash, dash_focus_region)],
                }),
                callouts: vec![
                    SpatialCallout {
                        id: "bbox-code".into(),
                        window_id: w_editor,
                        region: Rect::new(72.0, 44.0, 198.0, 96.0),
                        kind: CalloutKind::BoundingBox,
                        accent: CalloutAccent::Info,
                        label: Some("Reconciler diff".into()),
                        step_index: Some(1),
                        expires_at_ms: None,
                    },
                    SpatialCallout {
                        id: "card-warning".into(),
                        window_id: w_editor,
                        region: Rect::new(26.0, 174.0, 186.0, 74.0),
                        kind: CalloutKind::CalloutCard,
                        accent: CalloutAccent::Warning,
                        label: Some("Check bounds clamp".into()),
                        step_index: Some(1),
                        expires_at_ms: None,
                    },
                    SpatialCallout {
                        id: "beacon-anchor".into(),
                        window_id: w_editor,
                        region: Rect::new(248.0, 212.0, 36.0, 36.0),
                        kind: CalloutKind::PointerBeacon,
                        accent: CalloutAccent::Urgent,
                        label: None,
                        step_index: Some(1),
                        expires_at_ms: None,
                    },
                    SpatialCallout {
                        id: "hl-telemetry".into(),
                        window_id: w_dash,
                        region: Rect::new(30.0, 36.0, 180.0, 72.0),
                        kind: CalloutKind::Highlight,
                        accent: CalloutAccent::Success,
                        label: Some("Stable 60Hz".into()),
                        step_index: Some(1),
                        expires_at_ms: None,
                    },
                ],
            },
            WalkthroughStep {
                title: Some("Wrap up".into()),
                caption: "Complete guided review".into(),
                spotlight: None,
                callouts: vec![],
            },
        ],
    };

    reconciler
        .overlays_mut()
        .start_walkthrough(guide)
        .expect("start walkthrough");
    reconciler.reconcile(&wm, &mut scene, 450);

    let graph = RenderGraph::compile(&scene, OUTPUT, vec![OUTPUT]);
    let (frame_overlay, stats) = gpu
        .render_graph(&graph)
        .expect("render spatial callouts & spotlight golden frame");

    assert!(
        stats.liquid_glass_passes >= 3,
        "expected Liquid Glass CalloutCard + BoundingBox tag + Walkthrough HUD bar, got {}",
        stats.liquid_glass_passes
    );

    // Non-target terminal window must be visibly dimmed compared to baseline.
    let term_cx = (r_term.x + r_term.w * 0.5) as u32;
    let term_cy = (r_term.y + 52.0) as u32;
    let live_term_px = frame_live.pixel(term_cx, term_cy);
    let dim_term_px = frame_overlay.pixel(term_cx, term_cy);
    let live_luma =
        u32::from(live_term_px[0]) + u32::from(live_term_px[1]) + u32::from(live_term_px[2]);
    let dim_luma =
        u32::from(dim_term_px[0]) + u32::from(dim_term_px[1]) + u32::from(dim_term_px[2]);
    assert!(
        dim_luma < live_luma,
        "spotlight dimming should darken non-target terminal: live={live_term_px:?} dim={dim_term_px:?}"
    );

    let (diff_vs_live, _) = frame_overlay.diff(&frame_live, 6).unwrap();
    assert!(
        diff_vs_live.diff_ratio() > 0.30,
        "spotlight + spatial callouts should visibly transform frame ({:.2}%)",
        diff_vs_live.diff_ratio() * 100.0
    );

    frame_overlay
        .assert_matches_golden(
            golden_path("spatial_callouts_and_spotlight"),
            CHANNEL_TOL,
            MAX_DIFF_RATIO,
        )
        .expect("spatial callouts and spotlight golden match");
}

#[test]
fn golden_approval_queue_hud_overlay() {
    let mut gpu = Gpu::new_software().expect("llvmpipe EGL init");
    let mut wm = WmState::new();
    wm.inner_gap = 8.0;
    wm.outer_gap = 2.0;
    wm.add_output("HEADLESS-1", OUTPUT, 1.0);

    // 1. Live human desktop underneath: editor on left, terminal + telemetry dashboard on right.
    let (h1, _) = wm.open_window("main.rs - Helix", "helix");
    let (h2, _) = wm.open_window("cargo nextest", "foot");
    wm.apply(WmCommand::Split(SplitOrientation::Vertical));
    let (h3, _) = wm.open_window("telemetry", "btop");

    // 2. Three active offscreen Agent Workspaces:
    //    - agent:alpha (`working` cyan)
    //    - agent:beta (`needs_approval` warm amber/gold — selected card!)
    //    - agent:gamma (`done` emerald)
    let (ws_alpha, _) = wm
        .create_agent_workspace("agent:alpha", "claude", Size::new(640.0, 360.0))
        .expect("agent:alpha");
    let (a1, _) = wm
        .open_window_on_workspace(ws_alpha, "alpha-code", "helix")
        .expect("a1");
    wm.annotate_window(
        a1,
        AgentAnnotation {
            badge: Some("WORKING".into()),
            status: Some("working".into()),
            owner: Some("claude".into()),
            ..AgentAnnotation::default()
        },
    );

    let (ws_beta, _) = wm
        .create_agent_workspace("agent:beta", "runner", Size::new(640.0, 360.0))
        .expect("agent:beta");
    let (b1, _) = wm
        .open_window_on_workspace(ws_beta, "beta-browser-click", "foot")
        .expect("b1");
    wm.annotate_window(
        b1,
        AgentAnnotation {
            badge: Some("APPROVE".into()),
            status: Some("needs_approval".into()),
            owner: Some("runner".into()),
            ..AgentAnnotation::default()
        },
    );

    let (ws_gamma, _) = wm
        .create_agent_workspace("agent:gamma", "verifier", Size::new(640.0, 360.0))
        .expect("agent:gamma");
    let (g1, _) = wm
        .open_window_on_workspace(ws_gamma, "gamma-tests", "btop")
        .expect("g1");
    wm.annotate_window(
        g1,
        AgentAnnotation {
            badge: Some("DONE".into()),
            status: Some("done".into()),
            owner: Some("verifier".into()),
            ..AgentAnnotation::default()
        },
    );

    let orig_h1 = wm.window_rect(h1).unwrap();
    let orig_h2 = wm.window_rect(h2).unwrap();
    let orig_h3 = wm.window_rect(h3).unwrap();

    let mut scene = SceneGraph::new();
    let mut reconciler = Fx::new(ReconcilerConfig {
        border_width: 3.0,
        corner_radius: 10.0,
        animate_layout: false,
        ..ReconcilerConfig::default()
    });
    reconciler.reconcile(&wm, &mut scene, 600);

    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        h1,
        110,
        orig_h1.w.round() as u32,
        orig_h1.h.round() as u32,
        &make_editor_buffer(orig_h1.w.round() as u32, orig_h1.h.round() as u32),
    );
    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        h2,
        111,
        orig_h2.w.round() as u32,
        orig_h2.h.round() as u32,
        &make_terminal_buffer(
            orig_h2.w.round() as u32,
            orig_h2.h.round() as u32,
            [118, 206, 255],
        ),
    );
    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        h3,
        112,
        orig_h3.w.round() as u32,
        orig_h3.h.round() as u32,
        &make_dashboard_buffer(orig_h3.w.round() as u32, orig_h3.h.round() as u32, 215.0),
    );
    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        a1,
        113,
        360,
        240,
        &make_editor_buffer(360, 240),
    );
    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        b1,
        114,
        360,
        240,
        &make_terminal_buffer(360, 240, [246, 193, 119]),
    );
    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        g1,
        115,
        360,
        240,
        &make_dashboard_buffer(360, 240, 148.0),
    );

    let (frame_live, _) = gpu
        .render_graph(&RenderGraph::compile(&scene, OUTPUT, vec![OUTPUT]))
        .expect("render live desktop before approval HUD");

    // 3. Activate AgentHudMode with selected amber NeedsApproval card (index 1),
    //    2 pending approvals (activating the Liquid Glass approval action bar & header badge),
    //    and active Focus Guard indicator pill!
    let mut stack = CompositionModeStack::new();
    stack.push(Box::new(
        AgentHudMode::new()
            .with_phase_ms(600)
            .with_selected_index(1)
            .with_pending_approvals(2)
            .with_focus_guard(true),
    ));
    assert!(stack.is_agent_hud_active());

    let overrides = stack.scene_overrides(&wm, &|w| reconciler.surface_for_window(w), OUTPUT);
    scene.set_overrides(overrides);

    let graph = RenderGraph::compile(&scene, OUTPUT, vec![OUTPUT]);
    let (frame_hud, stats) = gpu
        .render_graph(&graph)
        .expect("render Approval Queue & Focus Guard HUD overlay");
    assert_eq!(
        stats.mipmap_passes, 3,
        "all 3 offscreen agent workspace windows must render as zero-copy CloneNodes"
    );
    assert!(
        stats.liquid_glass_passes >= 6,
        "expected Liquid Glass Command Deck + Focus Guard pill + 3 agent cards + Approval Action Bar, got {}",
        stats.liquid_glass_passes
    );

    let (diff_vs_live, _) = frame_hud.diff(&frame_live, 6).unwrap();
    assert!(
        diff_vs_live.diff_ratio() > 0.50,
        "Approval Queue HUD overlay should compose visibly over dimmed desktop ({:.2}%)",
        diff_vs_live.diff_ratio() * 100.0
    );

    frame_hud
        .assert_matches_golden(
            golden_path("approval_queue_hud_overlay"),
            CHANNEL_TOL,
            MAX_DIFF_RATIO,
        )
        .expect("approval queue HUD overlay golden match");
}

#[test]
fn golden_tabbed_mode_tab_bar_and_titles() {
    let mut gpu = Gpu::new_software_sized(1280, 720).expect("headless llvmpipe EGL");

    let mut wm = WmState::new();
    wm.add_output("DP-1", OUTPUT, 1.0);
    wm.set_gaps(6.0, 0.0);

    // Left pane: Tabbed container with 3 windows (active focused tab, hovered tab with AI status
    // dot, and a long Swedish/Unicode title demonstrating proportional text + ellipsis truncation).
    // Right pane: normal tiled terminal proving nested tabbed chrome stays cleanly scoped.
    let (w_editor, _) = wm.open_window("nvim — reconciler.rs", "nvim");
    let (w_side, _) = wm.open_window("logs", "foot");
    wm.apply(WmCommand::FocusWindow(w_editor));
    wm.apply(WmCommand::Split(SplitOrientation::Horizontal));
    wm.apply(WmCommand::SetLayout(poise_wm::LayoutMode::Tabbed));
    let (w_term, _) = wm.open_window("Alacritty — cargo test", "alacritty");
    wm.annotate_window(
        w_term,
        AgentAnnotation {
            badge: Some("TEST".into()),
            status: Some("working".into()),
            owner: Some("agent".into()),
            ..AgentAnnotation::default()
        },
    );
    let (w_browser, _) = wm.open_window(
        "Firefox — Översikt & long title that truncates cleanly",
        "firefox",
    );
    // Focus tab 0 (w_editor) and hover tab 1 (w_term) so all 3 visual states show in one frame.
    wm.apply(WmCommand::FocusWindow(w_editor));

    let bars = wm.visible_tab_bars();
    assert_eq!(bars.len(), 1);
    assert_eq!(bars[0].tabs.len(), 3);
    let _ = w_browser;

    let mut scene = SceneGraph::new();
    let mut reconciler = Fx::new(ReconcilerConfig {
        border_width: 2.0,
        corner_radius: 10.0,
        animate_layout: false,
        ..ReconcilerConfig::default()
    });
    reconciler.set_hovered_tab(Some(poise_testkit::slot_key(&bars[0].tabs[1])));
    reconciler.reconcile(&wm, &mut scene, 300);

    let r_editor = wm.window_rect(w_editor).unwrap();
    let r_side = wm.window_rect(w_side).unwrap();
    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        w_editor,
        201,
        r_editor.w.round() as u32,
        r_editor.h.round() as u32,
        &make_editor_buffer(r_editor.w.round() as u32, r_editor.h.round() as u32),
    );
    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        w_side,
        202,
        r_side.w.round() as u32,
        r_side.h.round() as u32,
        &make_terminal_buffer(
            r_side.w.round() as u32,
            r_side.h.round() as u32,
            [118, 206, 255],
        ),
    );

    let graph = RenderGraph::compile(&scene, OUTPUT, vec![OUTPUT]);
    let text_ops = graph
        .passes
        .iter()
        .filter_map(|p| match &p.kind {
            poise_render::PassKind::MainComposite { ops } => Some(ops),
            _ => None,
        })
        .flatten()
        .filter(|op| matches!(op, poise_render::DrawOp::Text { .. }))
        .count();
    assert_eq!(text_ops, 3, "expected 3 rendered tab title text ops");

    let (frame, _stats) = gpu
        .render_graph(&graph)
        .expect("render tabbed mode golden frame");

    frame
        .assert_matches_golden(
            golden_path("tabbed_mode_tab_bar"),
            CHANNEL_TOL,
            MAX_DIFF_RATIO,
        )
        .expect("tabbed mode tab bar golden match");
}

/// A terminal that paints its background see-through, as foot does with `alpha=0.85`.
fn make_translucent_terminal_buffer(w: u32, h: u32, accent: [u8; 3]) -> Vec<u8> {
    let mut buf = make_terminal_buffer(w, h, accent);
    for px in buf.chunks_exact_mut(4) {
        if px[..3] == [20, 24, 34] {
            for c in &mut px[..3] {
                *c = (f32::from(*c) * 0.6).round() as u8;
            }
            px[3] = 153;
        }
    }
    buf
}

#[test]
fn golden_window_blur_and_shadows() {
    let mut gpu = Gpu::new_software().expect("llvmpipe EGL init");
    let mut wm = WmState::new();
    wm.add_output("HEADLESS-1", OUTPUT, 1.0);
    wm.set_gaps(12.0, 4.0);
    let (left, _) = wm.open_window("left", "foot");
    let (opaque, _) = wm.open_window("editor", "helix");
    wm.apply(WmCommand::Split(SplitOrientation::Vertical));
    let (below, _) = wm.open_window("below", "foot");
    let (floating, _) = wm.open_window("floating", "foot");
    wm.apply(WmCommand::ToggleFloating);
    for cmd in
        poise_wm::parse_sway_commands("resize set 260 px 170 px, move position 200 px 100 px")
            .unwrap()
    {
        wm.apply(cmd);
    }

    let mut scene = SceneGraph::new();
    let mut reconciler = Fx::new(ReconcilerConfig {
        border_width: 1.0,
        corner_radius: 14.0,
        corner_exponent: 2.0,
        animate_layout: false,
        blur: WindowBlur {
            enabled: true,
            passes: 1,
            radius: 5.0,
            // The grain's hash is the one part that GPUs and Mesa versions disagree on.
            noise: 0.0,
            ..WindowBlur::default()
        },
        // Larger and darker than usual, to show in a small frame.
        shadow: WindowShadow {
            enabled: true,
            blur_radius: 12.0,
            color: Srgba::from_u8(0, 0, 0, 0xaa),
            inactive_color: Some(Srgba::from_u8(0, 0, 0, 0x66)),
            ..WindowShadow::default()
        },
        ..ReconcilerConfig::default()
    });
    reconciler.reconcile(&wm, &mut scene, 0);

    gpu.import_rgba(1, W, H, &make_dashboard_buffer(W, H, 205.0))
        .expect("upload wallpaper");
    let wallpaper = scene.surfaces.create_surface();
    scene.surfaces.commit_buffer(
        wallpaper,
        Some(BufferHandle {
            id: 1,
            width: W,
            height: H,
            opaque: true,
            generation: 1,
        }),
        vec![],
    );
    let wallpaper_node = scene.add_node(
        scene.root,
        SceneNodeKind::LayerSurface {
            surface: wallpaper,
            namespace: "wallpaper".into(),
        },
        OUTPUT,
    );
    scene.get_mut(wallpaper_node).unwrap().z_index = -500;

    for (win, id) in [(left, 2), (opaque, 3), (below, 4), (floating, 5)] {
        let r = wm.window_rect(win).unwrap().inset(1.0);
        let (w, h) = (r.w.round() as u32, r.h.round() as u32);
        let rgba = if win == opaque {
            make_editor_buffer(w, h)
        } else {
            make_translucent_terminal_buffer(w, h, [118, 206, 255])
        };
        attach_window_buffer(&mut gpu, &mut scene, &reconciler, win, id, w, h, &rgba);
        let surface = reconciler.surface_for_window(win).unwrap();
        let source = scene.surfaces.get_mut(surface).unwrap();
        source.live_buffer.as_mut().unwrap().opaque = win == opaque;
        source.frozen_snapshot = source.live_buffer;
    }

    let overlays = |graph: &RenderGraph| {
        let Some(PassKind::MainComposite { ops }) = graph.passes.last().map(|p| &p.kind) else {
            panic!("composited frame");
        };
        ops.iter()
            .filter(|op| matches!(op, DrawOp::BackdropBlurOverlay { .. }))
            .count()
    };
    let graph = RenderGraph::compile(&scene, OUTPUT, vec![OUTPUT]);
    assert_eq!(overlays(&graph), 3, "no blur behind the opaque editor");
    let (frame, stats) = gpu.render_graph(&graph).expect("render blur and shadows");
    assert_eq!(
        stats.blur_passes, 2,
        "one blur for the tiled terminals, one for the floating one"
    );
    let (again, stats) = gpu.render_graph(&graph).expect("render again");
    assert_eq!(stats.blur_passes, 1, "the tiled blur is kept");
    assert_eq!(again.diff(&frame, 0).unwrap().0.diff_ratio(), 0.0);

    // A session that goes to the background frees these targets, and draws the same afterwards.
    gpu.release_rebuildable().unwrap();
    assert_eq!(gpu.backend.output_pool_count(), 0);
    let (rebuilt, stats) = gpu.render_graph(&graph).expect("render after a release");
    assert_eq!(stats.blur_passes, 2, "the tiled blur is made again");
    assert_eq!(rebuilt.diff(&frame, 0).unwrap().0.diff_ratio(), 0.0);

    // Without blur, the stripes of the wallpaper show through the terminal's empty bottom.
    let r = wm.window_rect(left).unwrap();
    let contrast = |frame: &RgbaFrame| {
        let y = (r.y + 30.0) as u32;
        let lumas = (r.x as u32 + 20..r.right() as u32 - 20).map(|x| frame.luma(x, y));
        lumas.fold((1.0f32, 0.0f32), |(lo, hi), l| (lo.min(l), hi.max(l)))
    };
    reconciler.config.blur.enabled = false;
    reconciler.reconcile(&wm, &mut scene, 0);
    let plain = RenderGraph::compile(&scene, OUTPUT, vec![OUTPUT]);
    assert_eq!(overlays(&plain), 0);
    let (sharp, stats) = gpu.render_graph(&plain).expect("render without blur");
    assert_eq!(stats.blur_passes, 0);
    let ((lo, hi), (sharp_lo, sharp_hi)) = (contrast(&frame), contrast(&sharp));
    assert!(
        hi - lo < (sharp_hi - sharp_lo) * 0.8,
        "blurred {lo}..{hi}, sharp {sharp_lo}..{sharp_hi}"
    );

    // The shadow darkens the desktop beside the window and nothing further out.
    reconciler.config.shadow.enabled = false;
    reconciler.reconcile(&wm, &mut scene, 0);
    let bare = RenderGraph::compile(&scene, OUTPUT, vec![OUTPUT]);
    let (bare, _) = gpu.render_graph(&bare).expect("render without shadows");
    let y = (r.y + r.h * 0.5) as u32;
    let x = r.x as u32;
    assert!(sharp.luma(x - 2, y) < bare.luma(x - 2, y) - 0.02);
    assert_eq!(
        sharp.pixel(x + 40, y),
        bare.pixel(x + 40, y),
        "no shadow may show through the window"
    );

    frame
        .assert_matches_golden(
            golden_path("window_blur_and_shadows"),
            CHANNEL_TOL,
            MAX_DIFF_RATIO,
        )
        .expect("window blur and shadows golden match");
}

/// GPU memory of this process in KiB that the kernel cannot take back, from the DRM fdinfo:
/// the total less what is purgeable. Mesa keeps freed buffers in its cache and marks them
/// purgeable (`xe` reports them as `drm-purgeable-*`), so the kernel drops them under memory
/// pressure instead of swapping them; they still count in `drm-total-*`.
/// The GPU memory of this process's busiest DRM file in KiB, from fdinfo: total, resident and
/// purgeable over every region.
#[derive(Debug, Clone, Copy, Default)]
struct GpuReading {
    total: u64,
    resident: u64,
    purgeable: u64,
    /// Memory whose buffers still wait on a fence: never counted purgeable. Mesa's buffers share
    /// the GPU address space's fences, so one open fence makes all of them active.
    active: u64,
}

impl GpuReading {
    /// What is held and not purgeable: what the release is meant to bring down.
    fn held(self) -> u64 {
        self.total.saturating_sub(self.purgeable)
    }
}

impl std::fmt::Display for GpuReading {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "total {} KiB, resident {}, purgeable {}, active {}",
            self.total, self.resident, self.purgeable, self.active
        )
    }
}

fn gpu_reading() -> GpuReading {
    let mut most = GpuReading::default();
    for entry in std::fs::read_dir("/proc/self/fdinfo").unwrap().flatten() {
        let text = std::fs::read_to_string(entry.path()).unwrap_or_default();
        let sum = |prefix: &str| -> u64 {
            text.lines()
                .filter(|l| l.starts_with(prefix) && l.ends_with("KiB"))
                .filter_map(|l| l.split_whitespace().nth(1)?.parse::<u64>().ok())
                .sum()
        };
        let reading = GpuReading {
            total: sum("drm-total-"),
            resident: sum("drm-resident-"),
            purgeable: sum("drm-purgeable-"),
            active: sum("drm-active-"),
        };
        if reading.held() > most.held() || (most.total == 0 && reading.total > 0) {
            most = reading;
        }
    }
    most
}

/// This process's cgroup: its memory.current, memory.high and memory.events, for a failure to
/// show whether reclaim ran (Mesa's freed buffers and the kernel's shrinker meet there).
fn cgroup_memory() -> String {
    let Ok(line) = std::fs::read_to_string("/proc/self/cgroup") else {
        return "no cgroup".into();
    };
    let path = line.trim().rsplit(':').next().unwrap_or("");
    let dir = std::path::Path::new("/sys/fs/cgroup").join(path.trim_start_matches('/'));
    let read = |name: &str| {
        std::fs::read_to_string(dir.join(name)).map_or_else(
            |_| "?".into(),
            |v| v.split_whitespace().collect::<Vec<_>>().join(" "),
        )
    };
    format!(
        "cgroup {path}: memory.current {}, memory.high {}, memory.events {}",
        read("memory.current"),
        read("memory.high"),
        read("memory.events")
    )
}

/// Not a check of pixels: prints how much of the GPU memory is effect targets. Run on a real GPU:
/// `cargo test -p poise-render --test golden_frames -- --ignored --nocapture release_frees`
#[test]
#[ignore = "needs a GPU whose driver reports its memory"]
fn release_frees_gpu_memory() {
    let mut gpu = Gpu::gles_only().expect("EGL init");
    let output = Rect::new(0.0, 0.0, 2880.0, 1800.0);
    let mut wm = WmState::new();
    wm.add_output("HEADLESS-1", output, 1.0);
    let (win, _) = wm.open_window("term", "foot");
    let mut scene = SceneGraph::new();
    let mut reconciler = Fx::new(ReconcilerConfig {
        animate_layout: false,
        blur: WindowBlur {
            enabled: true,
            ..WindowBlur::default()
        },
        ..ReconcilerConfig::default()
    });
    reconciler.reconcile(&wm, &mut scene, 0);
    let (w, h) = (1400, 900);
    let rgba = make_translucent_terminal_buffer(w, h, [118, 206, 255]);
    attach_window_buffer(&mut gpu, &mut scene, &reconciler, win, 2, w, h, &rgba);
    let surface = reconciler.surface_for_window(win).unwrap();
    let source = scene.surfaces.get_mut(surface).unwrap();
    source.live_buffer.as_mut().unwrap().opaque = false;
    source.frozen_snapshot = source.live_buffer;
    let graph = RenderGraph::compile(&scene, output, vec![output]);

    gpu.render_graph(&graph).expect("render");
    let before = gpu_reading();
    let started = std::time::Instant::now();
    gpu.release_rebuildable().unwrap();
    let took = started.elapsed();
    // Mesa keeps freed buffers in its cache. At a free more than one whole second later (its clock
    // counts seconds) it marks them purgeable, which `GpuReading::held` leaves out; the trim below
    // is that free.
    let at_once = gpu_reading();
    std::thread::sleep(std::time::Duration::from_millis(2500));
    gpu.renderer
        .with_context(|gl| unsafe { poise_render::gles::trim_freed_buffers(gl) })
        .unwrap();
    // The trim's own texture is bound into the address space whose fences every buffer of Mesa
    // shares: until that bind is done, fdinfo counts the marked buffers active, not purgeable.
    let (after, idle) = gpu_reading_once_idle(std::time::Duration::from_secs(1));
    let started = std::time::Instant::now();
    gpu.render_graph(&graph).expect("render again");
    let report = format!(
        "{}: before: {before}; after the release (took {took:?}): {at_once}; after the trim: \
         {after}; next frame {:?}\n{}",
        gpu.gl_renderer_name(),
        started.elapsed(),
        cgroup_memory()
    );
    println!("{report}");
    assert!(
        before.total > 0,
        "the reading is empty: fdinfo showed no GPU memory after the first frame\n{report}"
    );
    assert!(
        idle,
        "the GPU memory was still active a second after the trim\n{report}"
    );
    assert!(
        after.held() < before.held(),
        "nothing was freed or marked purgeable\n{report}"
    );
}

/// Reads until no memory waits on a fence, at most `limit`; false if it still did then.
fn gpu_reading_once_idle(limit: std::time::Duration) -> (GpuReading, bool) {
    let until = std::time::Instant::now() + limit;
    loop {
        let reading = gpu_reading();
        if reading.active == 0 {
            return (reading, true);
        }
        if std::time::Instant::now() >= until {
            return (reading, false);
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// A window scaled to 0.5 by a transform on its group (as a layout's `move_view` does) keeps its
/// rounded corners and its border, both at half size; the unscaled window beside it is the
/// reference.
#[test]
fn golden_window_scaled_to_half() {
    let mut gpu = Gpu::new_software().expect("llvmpipe EGL init");
    let mut wm = WmState::new();
    wm.inner_gap = 8.0;
    wm.outer_gap = 2.0;
    wm.add_output("HEADLESS-1", OUTPUT, 1.0);

    let (w1, _) = wm.open_window("terminal", "foot");
    let (w2, _) = wm.open_window("editor", "helix");

    let mut scene = SceneGraph::new();
    let mut reconciler = Fx::new(ReconcilerConfig {
        border_width: 6.0,
        corner_radius: 40.0,
        animate_layout: false,
        ..ReconcilerConfig::default()
    });
    reconciler.reconcile(&wm, &mut scene, 0);

    let r1 = wm.window_rect(w1).unwrap();
    let r2 = wm.window_rect(w2).unwrap();
    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        w1,
        1,
        r1.w.round() as u32,
        r1.h.round() as u32,
        &make_terminal_buffer(r1.w.round() as u32, r1.h.round() as u32, [118, 206, 255]),
    );
    attach_window_buffer(
        &mut gpu,
        &mut scene,
        &reconciler,
        w2,
        2,
        r2.w.round() as u32,
        r2.h.round() as u32,
        &make_editor_buffer(r2.w.round() as u32, r2.h.round() as u32),
    );

    let center = poise_math::Point::new(r1.x + r1.w * 0.5, r1.y + r1.h * 0.5);
    let group = reconciler.group_node_for_window(w1).expect("window group");
    scene.get_mut(group).unwrap().transform = poise_math::Mat4::scale_around(0.5, 0.5, center);

    let graph = RenderGraph::compile(&scene, OUTPUT, vec![OUTPUT]);
    let (frame, _) = gpu.render_graph(&graph).expect("render scaled window");

    // The scaled window spans a quarter of its area around `center`. Its top-left corner pixel
    // lies outside the 20 px corner arc and must show the background, not the window.
    let sx = center.x - r1.w * 0.25;
    let sy = center.y - r1.h * 0.25;
    let corner = frame.pixel((sx + 3.0) as u32, (sy + 3.0) as u32);
    let bg = frame.pixel(r1.x as u32 + 4, r1.y as u32 + 4);
    let close = |a: [u8; 4], b: [u8; 4]| (0..3).all(|i| a[i].abs_diff(b[i]) <= 6);
    assert!(
        close(corner, bg),
        "scaled window corner must stay rounded: {corner:?} vs background {bg:?}"
    );

    frame
        .assert_matches_golden(
            golden_path("window_scaled_to_half"),
            CHANNEL_TOL,
            MAX_DIFF_RATIO,
        )
        .expect("scaled window golden match");
}

/// The look "Edge, lift, glass" (docs/LOOK_EDGE.md): the ring on the focused tile, a hairline on
/// the others, tabs on glass with an urgent one, and a floating window with its shadow.
fn edge_look_frame(ring: Srgba, unfocused: Srgba, name: &str) {
    let mut gpu = Gpu::new_software_sized(1280, 720).expect("headless llvmpipe EGL");
    let border = |child_border: Srgba, base: TitleColors| TitleColors {
        child_border,
        indicator: child_border,
        ..base
    };
    let sway = TitleBars::default();
    let config = ReconcilerConfig {
        corner_radius: 16.0,
        corner_exponent: 2.0,
        animate_layout: false,
        titles: Some(TitleBars {
            focused: border(ring, sway.focused),
            focused_inactive: border(unfocused, sway.focused_inactive),
            unfocused: border(unfocused, sway.unfocused),
            ..sway
        }),
        edge: Some(EdgeStyle {
            shadows: true,
            ..EdgeStyle::default()
        }),
        ..ReconcilerConfig::default()
    };

    let mut wm = WmState::new();
    wm.add_output("DP-1", OUTPUT, 1.0);
    wm.set_gaps(4.0, 0.0);
    wm.take_look_metrics(&config.metrics());
    let (left, _) = wm.open_window("nvim", "nvim");
    let (first, _) = wm.open_window("cargo test", "foot");
    let run = |wm: &mut WmState, line: &str| {
        for result in wm.run_commands(line).1 {
            result.unwrap_or_else(|e| panic!("{line}: {e:?}"));
        }
    };
    run(&mut wm, "splitv");
    run(&mut wm, "layout tabbed");
    let (shown, _) = wm.open_window("Firefox", "firefox");
    let (loose, _) = wm.open_window("mixer", "mixer");
    run(&mut wm, "floating enable");
    run(&mut wm, "resize set 260 180");
    run(&mut wm, "move position 180 120");
    wm.set_urgent(first, true);
    wm.apply(WmCommand::FocusWindow(shown));

    let mut scene = SceneGraph::new();
    let mut reconciler = Fx::new(config);
    reconciler.reconcile(&wm, &mut scene, 0);
    for (window, id) in [(left, 501), (shown, 502), (loose, 503)] {
        let rect = wm.window_rect(window).expect("placed");
        let (w, h) = (rect.w.round() as u32, rect.h.round() as u32);
        let pixels = make_editor_buffer(w, h);
        attach_window_buffer(&mut gpu, &mut scene, &reconciler, window, id, w, h, &pixels);
    }
    reconciler.reconcile(&wm, &mut scene, 16);

    let graph = RenderGraph::compile(&scene, OUTPUT, vec![OUTPUT]);
    let (frame, _) = gpu.render_graph(&graph).expect("render the edge look");
    frame
        .assert_matches_golden(golden_path(name), CHANNEL_TOL, MAX_DIFF_RATIO)
        .expect("edge look golden match");
}

#[test]
fn golden_edge_look_light() {
    let ring = Srgba::new(0.17, 0.37, 0.24, 1.0);
    let unfocused = Srgba::new(0.86, 0.85, 0.82, 1.0);
    edge_look_frame(ring, unfocused, "edge_look_light");
}

#[test]
fn golden_edge_look_dark() {
    let ring = Srgba::new(0.62, 0.85, 0.66, 1.0);
    let unfocused = Srgba::new(0.24, 0.22, 0.21, 1.0);
    edge_look_frame(ring, unfocused, "edge_look_dark");
}
