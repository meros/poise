//! A frame drawn only where the damage diff says must look like a full redraw, while nodes come,
//! go, change order and change: a damage that misses something leaves old pixels behind. Each
//! frame is drawn by both renderers ([`Mirror`]) and compared with a fresh full redraw. The partial
//! frames come from a kept graph ([`KeptGraph`]), patched where only nodes changed in place, as the
//! backends draw.

#[path = "support/mirror.rs"]
mod mirror;

use std::collections::HashMap;

use mirror::Mirror;
use poise_math::{LinearRgba, Rect, Srgba};
use poise_render::{KeptGraph, KmsCapabilities, RenderGraph, RgbaFrame};
use poise_scene::{SceneGraph, SceneNodeId, SceneNodeKind};

const OUTPUT: Rect = Rect {
    x: 0.0,
    y: 0.0,
    w: 320.0,
    h: 200.0,
};

/// xorshift64*: the same frames on every run.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn unit(&mut self) -> f32 {
        (self.next() >> 40) as f32 / (1u64 << 24) as f32
    }

    fn rect(&mut self) -> Rect {
        let w = 10.0 + self.unit() * 120.0;
        let h = 10.0 + self.unit() * 90.0;
        let x = self.unit() * (OUTPUT.w + 40.0) - 20.0 - w / 2.0;
        let y = self.unit() * (OUTPUT.h + 40.0) - 20.0 - h / 2.0;
        Rect::new(x.round(), y.round(), w.round(), h.round())
    }

    fn color(&mut self) -> LinearRgba {
        LinearRgba {
            r: self.unit(),
            g: self.unit(),
            b: self.unit(),
            a: 1.0,
        }
    }

    fn kind(&mut self) -> SceneNodeKind {
        match self.below(3) {
            0 => SceneNodeKind::SolidRect {
                color: self.color(),
            },
            1 => SceneNodeKind::HaloOutline {
                color: self.color(),
                thickness: 1.0 + self.below(4) as f32,
                rim_highlight: 0.0,
                heavy: None,
            },
            _ => SceneNodeKind::WindowShadow {
                color: Srgba::new(0.0, 0.0, 0.0, 0.5),
                blur_radius: 4.0 + self.below(12) as f32,
                offset: [0.0, 2.0],
            },
        }
    }
}

fn graph(scene: &SceneGraph, damage: Vec<Rect>) -> RenderGraph {
    RenderGraph::compile_for_output(scene, OUTPUT, damage, KmsCapabilities::default(), None)
}

fn add(scene: &mut SceneGraph, rng: &mut Rng, nodes: &mut Vec<SceneNodeId>) {
    let kind = rng.kind();
    let rect = rng.rect();
    let id = scene.add_node(scene.root, kind, rect);
    let node = scene.get_mut(id).expect("added");
    node.z_index = rng.below(40) as i32;
    node.opacity = if rng.below(3) == 0 { 0.5 } else { 1.0 };
    nodes.push(id);
}

/// One change to the scene: a node comes or goes, moves in the paint order, moves, shows or
/// hides, or changes colour.
fn change(scene: &mut SceneGraph, rng: &mut Rng, nodes: &mut Vec<SceneNodeId>) {
    let pick = |rng: &mut Rng, nodes: &[SceneNodeId]| nodes[rng.below(nodes.len() as u64) as usize];
    match rng.below(7) {
        0 | 1 if nodes.len() < 40 => add(scene, rng, nodes),
        2 if nodes.len() > 4 => {
            let id = nodes.swap_remove(rng.below(nodes.len() as u64) as usize);
            scene.remove_node(id);
        }
        3 => {
            let id = pick(rng, nodes);
            let z = rng.below(40) as i32;
            scene.get_mut(id).expect("live").z_index = z;
        }
        4 => {
            let id = pick(rng, nodes);
            let rect = rng.rect();
            scene.get_mut(id).expect("live").local_rect = rect;
        }
        5 => {
            let id = pick(rng, nodes);
            let node = scene.get_mut(id).expect("live");
            node.visible = !node.visible;
        }
        _ => {
            let id = pick(rng, nodes);
            let kind = rng.kind();
            scene.get_mut(id).expect("live").kind = kind;
        }
    }
}

fn render(gpu: &mut Mirror, graph: &RenderGraph, age: u8) -> RgbaFrame {
    let textures = HashMap::new();
    let (stats, frame) = gpu
        .render_rgba_with_age(graph, &textures, age)
        .expect("render");
    // A frame whose damage covers most of the output is drawn in full, whatever its age.
    assert!(age != 0 || !stats.partial_damage_active);
    frame
}

/// Returns how many partial frames were drawn from a patched graph.
fn churn(seed: u64, frames: usize) -> u64 {
    let mut rng = Rng(seed);
    let mut scene = SceneGraph::new();
    let mut nodes = Vec::new();
    for _ in 0..16 {
        add(&mut scene, &mut rng, &mut nodes);
    }
    let _ = scene.commit_damage_diff();
    let _ = scene.damage.take_clipped(OUTPUT);
    let (w, h) = (OUTPUT.w as u32, OUTPUT.h as u32);
    let mut gpu = Mirror::new_software_sized(w, h).expect("software renderers");
    let mut kept = KeptGraph::new();
    let caps = KmsCapabilities::default();
    render(
        &mut gpu,
        kept.compile(&scene, OUTPUT, vec![OUTPUT], caps.clone(), None),
        0,
    );
    // Draws every frame in full, from nothing.
    let mut fresh = Mirror::new_software_sized(w, h).expect("software renderers");

    for frame in 0..frames {
        for _ in 0..=rng.below(3) {
            change(&mut scene, &mut rng, &mut nodes);
        }
        let _ = scene.commit_damage_diff();
        let damage = scene.damage.take_clipped(OUTPUT);
        if damage.is_empty() {
            continue;
        }
        let partial_graph = kept.compile(&scene, OUTPUT, damage.clone(), caps.clone(), None);
        let partial = render(&mut gpu, partial_graph, 1);
        let full = render(&mut fresh, &graph(&scene, vec![OUTPUT]), 0);
        // Shadows round a little differently when drawn in pieces: the mirror's tolerance for
        // effects. A leftover is far beyond it.
        let (diff, mask) = partial.diff(&full, 4).expect("same size");
        if diff.diff_ratio() > 0.0
            && let Some(dir) = std::env::var_os("POISE_DAMAGE_CHURN_DUMP")
        {
            let path = std::path::PathBuf::from(dir).join(format!("{seed}-{frame}.png"));
            RgbaFrame::horizontal_strip(&[&partial, &full, &mask], 4, [255, 0, 255, 255])
                .save_png(path)
                .expect("dump");
        }
        assert!(
            diff.diff_ratio() == 0.0,
            "seed {seed}, frame {frame}: the partial frame (damage {damage:?}) differs from a \
             full redraw in {:.3}% of the pixels",
            diff.diff_ratio() * 100.0
        );
    }
    kept.patches()
}

#[test]
fn partial_frames_match_full_redraws_while_nodes_come_go_and_reorder() {
    let mut patched = 0;
    for seed in [
        0x9E37_79B9_7F4A_7C15,
        0xD1B5_4A32_D192_ED03,
        0x2545_F491_4F6C_DD1D,
    ] {
        patched += churn(seed, 60);
    }
    // Moves and new kinds are patched; nodes that come, go or change order compile in full.
    assert!(
        patched > 10,
        "{patched} partial frames came from a patched graph"
    );
}
