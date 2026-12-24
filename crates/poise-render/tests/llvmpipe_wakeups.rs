#![cfg(feature = "gles")]
//! Measurement, not a gate: how often llvmpipe's rasterizer threads wake per small-damage frame.
//! Run with `cargo nextest run -p poise-render --features gles --test llvmpipe_wakeups
//! --run-ignored all --no-capture`.

use poise_look_edge::ReconcilerConfig;
use poise_math::Rect;
use poise_render::RenderGraph;
use poise_render::gles::OffscreenGlesRenderer;
use poise_scene::{BufferHandle, SceneGraph};
use poise_testkit::LookRig;
use poise_wm::WmState;

const OUTPUT: Rect = Rect {
    x: 0.0,
    y: 0.0,
    w: 1280.0,
    h: 720.0,
};

/// Voluntary switches of each `llvmpipe*` thread of this process, by `name/tid`.
fn per_thread() -> std::collections::BTreeMap<String, u64> {
    let mut out = std::collections::BTreeMap::new();
    for t in std::fs::read_dir("/proc/self/task").unwrap().flatten() {
        let comm = std::fs::read_to_string(t.path().join("comm")).unwrap_or_default();
        let status = std::fs::read_to_string(t.path().join("status")).unwrap_or_default();
        for line in status.lines() {
            if let Some(v) = line.strip_prefix("voluntary_ctxt_switches:") {
                out.insert(
                    format!("{}/{}", comm.trim(), t.file_name().to_string_lossy()),
                    v.trim().parse::<u64>().unwrap_or(0),
                );
            }
        }
    }
    out
}

/// `(threads, voluntary switches summed)` of this process's `llvmpipe-*` threads.
fn llvmpipe_switches() -> (usize, u64) {
    let mut n = 0;
    let mut sum = 0;
    for t in std::fs::read_dir("/proc/self/task").unwrap().flatten() {
        let comm = std::fs::read_to_string(t.path().join("comm")).unwrap_or_default();
        if !comm.starts_with("llvmpipe") {
            continue;
        }
        n += 1;
        let status = std::fs::read_to_string(t.path().join("status")).unwrap_or_default();
        for line in status.lines() {
            if let Some(v) = line.strip_prefix("voluntary_ctxt_switches:") {
                sum += v.trim().parse::<u64>().unwrap_or(0);
            }
        }
    }
    (n, sum)
}

#[test]
#[ignore = "measurement"]
fn llvmpipe_wakeups_per_small_damage_frame() {
    let mut gpu = OffscreenGlesRenderer::new_software_sized(1280, 720).expect("llvmpipe");
    let mut wm = WmState::new();
    wm.add_output("HEADLESS-1", OUTPUT, 1.0);
    let (w1, _) = wm.open_window("terminal", "foot");
    let mut scene = SceneGraph::new();
    let mut fx = LookRig::new(ReconcilerConfig {
        animate_layout: false,
        ..ReconcilerConfig::default()
    });
    fx.reconcile(&wm, &mut scene, 0);
    let r = wm.window_rect(w1).unwrap();
    let (bw, bh) = (r.w.round() as u32, r.h.round() as u32);
    let sid = fx.surface_for_window(w1).unwrap();
    let mut buf = vec![40u8; (bw * bh * 4) as usize];
    gpu.import_rgba(1, bw, bh, &buf).unwrap();
    scene.surfaces.commit_buffer(
        sid,
        Some(BufferHandle {
            id: 1,
            width: bw,
            height: bh,
            opaque: true,
            generation: 1,
        }),
        vec![],
    );
    let graph = RenderGraph::compile(&scene, OUTPUT, vec![OUTPUT]);
    gpu.render_graph(&graph).unwrap();
    gpu.render_graph(&graph).unwrap();

    let (threads, _) = llvmpipe_switches();
    let frames = 20u64;
    // A blinking cursor: a 10x20 block in the window, re-uploaded each frame.
    let cursor = Rect::new(r.x + 40.0, r.y + 60.0, 10.0, 20.0);
    let (_, before) = llvmpipe_switches();
    let threads_before = per_thread();
    for i in 0..frames {
        let v = if i % 2 == 0 { 220 } else { 40 };
        for y in 60..80u32 {
            for x in 40..50u32 {
                let o = ((y * bw + x) * 4) as usize;
                buf[o..o + 3].fill(v);
            }
        }
        gpu.import_rgba(1, bw, bh, &buf).unwrap();
        scene.surfaces.commit_buffer(
            sid,
            Some(BufferHandle {
                id: 1,
                width: bw,
                height: bh,
                opaque: true,
                generation: 2 + i,
            }),
            vec![Rect::new(40.0, 60.0, 10.0, 20.0)],
        );
        let graph = RenderGraph::compile(&scene, OUTPUT, vec![cursor]);
        gpu.render_graph(&graph).unwrap();
    }
    let (_, after) = llvmpipe_switches();
    for (name, n) in per_thread() {
        let d = n - threads_before.get(&name).copied().unwrap_or(0);
        if d > 0 {
            println!("  {name}: {:.1} per frame", d as f64 / frames as f64);
        }
    }
    println!(
        "llvmpipe threads {threads}, wakeups per frame {:.1} (render_graph adds a readback)",
        (after - before) as f64 / frames as f64
    );

    // Variants: one rasterizer thread's wakeups per frame is the number of llvmpipe scenes.
    let scenes = |gpu: &mut OffscreenGlesRenderer,
                  f: &mut dyn FnMut(&mut OffscreenGlesRenderer)| {
        let key = |m: &std::collections::BTreeMap<String, u64>| {
            m.iter()
                .find(|(k, _)| k.starts_with("llvmpipe-0/"))
                .map(|(_, v)| *v)
                .unwrap_or(0)
        };
        let b = key(&per_thread());
        for _ in 0..frames {
            f(gpu);
        }
        (key(&per_thread()) - b) as f64 / frames as f64
    };
    let no_upload = RenderGraph::compile(&scene, OUTPUT, vec![cursor]);
    println!(
        "scenes/frame, small damage, no upload: {:.1}",
        scenes(&mut gpu, &mut |g| {
            g.render_graph(&no_upload).unwrap();
        })
    );
    let no_damage = RenderGraph::compile(&scene, OUTPUT, vec![]);
    println!(
        "scenes/frame, no damage: {:.1}",
        scenes(&mut gpu, &mut |g| {
            g.render_graph(&no_damage).unwrap();
        })
    );
    let full = RenderGraph::compile(&scene, OUTPUT, vec![OUTPUT]);
    let t = std::time::Instant::now();
    let sleeps = scenes(&mut gpu, &mut |g| {
        g.render_graph(&full).unwrap();
    });
    println!(
        "full damage 1280x720: {sleeps:.1} sleeps/frame per thread, {:.2} ms/frame",
        t.elapsed().as_secs_f64() * 1000.0 / frames as f64
    );
    let t = std::time::Instant::now();
    let small = RenderGraph::compile(&scene, OUTPUT, vec![cursor]);
    let _ = scenes(&mut gpu, &mut |g| {
        g.render_graph(&small).unwrap();
    });
    println!(
        "small damage: {:.2} ms/frame",
        t.elapsed().as_secs_f64() * 1000.0 / frames as f64
    );
    let empty = SceneGraph::new();
    let bare = RenderGraph::compile(&empty, OUTPUT, vec![cursor]);
    println!(
        "scenes/frame, empty scene, small damage: {:.1}",
        scenes(&mut gpu, &mut |g| {
            g.render_graph(&bare).unwrap();
        })
    );
}
