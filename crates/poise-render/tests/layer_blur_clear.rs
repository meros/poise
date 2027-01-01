//! `blur_ignore_transparent`: the blur behind a layer surface shows only where the surface itself is
//! not clear.
//!
//! A bar with two parts and a clear gap lies on stripes that a blur evens out. [`Mirror`] draws
//! every picture with both renderers and compares them, so what holds for one holds for both.

use crate::support::mirror::Mirror;

use std::collections::BTreeMap;

use poise_math::Rect;
use poise_render::{KmsCapabilities, RenderGraph, RgbaFrame};
use poise_scene::{
    BufferHandle, EffectShape, SESSION_LOCK_NAMESPACE, SceneGraph, SceneNodeKind,
    SurfaceEffectShapeState, session_lock_overrides,
};
use poise_types::LayerEffects;
use poise_types::{OutputTransform, SurfaceId};

const OUTPUT: Rect = Rect::new(0.0, 0.0, 320.0, 120.0);
const BAR: Rect = Rect::new(20.0, 30.0, 280.0, 60.0);
/// The parts of the bar, from its corner. Between them and around them it is clear.
const PARTS: [Rect; 2] = [
    Rect::new(10.0, 10.0, 100.0, 40.0),
    Rect::new(170.0, 10.0, 100.0, 40.0),
];
/// Inside the clear gap and inside the first part, away from their edges, on the output.
const GAP: Rect = Rect::new(140.0, 45.0, 40.0, 30.0);
const PART: Rect = Rect::new(45.0, 45.0, 60.0, 30.0);
const WALLPAPER: u64 = 1;
const PICTURE: u64 = 2;

fn pixels(r: Rect, scale: f32) -> (u32, u32) {
    ((r.w * scale).round() as u32, (r.h * scale).round() as u32)
}

/// How much of the pixel around `(x, y)` a part with round corners covers.
fn covered(x: f32, y: f32, scale: f32) -> f32 {
    let distance = |part: &Rect| {
        let radius = 12.0;
        let qx = (x - part.center().x).abs() - part.w / 2.0 + radius;
        let qy = (y - part.center().y).abs() - part.h / 2.0 + radius;
        qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - radius
    };
    let nearest = PARTS.iter().map(distance).fold(f32::INFINITY, f32::min);
    (0.5 - nearest * scale).clamp(0.0, 1.0)
}

struct Desk {
    gpu: Mirror,
    scene: SceneGraph,
    wallpaper: SurfaceId,
    bar: SurfaceId,
    scale: f32,
    pictures: u64,
}

impl Desk {
    fn new(scale: f32, effects: &str) -> Self {
        let mut gpu = Mirror::new_software().expect("llvmpipe and Lavapipe");
        let mut scene = SceneGraph::new();
        let mut material = LayerEffects::default();
        material.apply_directives(effects).unwrap();
        scene.set_layer_effects(BTreeMap::from([
            ("bar".to_string(), material.clone()),
            (SESSION_LOCK_NAMESPACE.to_string(), material),
        ]));
        let (w, h) = pixels(OUTPUT, scale);
        let stripes: Vec<u8> = (0..w * h)
            .flat_map(|i| {
                let dark = ((i % w) as f32 / scale / 4.0) as u32 % 2 == 0;
                if dark {
                    [30, 40, 90, 255]
                } else {
                    [220, 190, 120, 255]
                }
            })
            .collect();
        gpu.import_rgba(WALLPAPER, w, h, &stripes).unwrap();
        let [wallpaper, bar] =
            [("wallpaper", OUTPUT, -500), ("bar", BAR, 1)].map(|(name, at, z)| {
                let surface = scene.surfaces.create_surface();
                let namespace = name.to_string();
                (scene.surfaces).set_layer_namespace(surface, Some(namespace.clone()));
                (scene.surfaces).set_viewport(surface, None, Some((at.w, at.h)));
                let kind = SceneNodeKind::LayerSurface { surface, namespace };
                let node = scene.add_node(scene.root, kind, at);
                scene.get_mut(node).unwrap().z_index = z;
                surface
            });
        let picture = BufferHandle {
            id: WALLPAPER,
            width: w,
            height: h,
            opaque: true,
            generation: 1,
            turn: OutputTransform::Normal,
        };
        (scene.surfaces).commit_buffer(wallpaper, Some(picture), vec![]);
        Self {
            gpu,
            scene,
            wallpaper,
            bar,
            scale,
            pictures: PICTURE,
        }
    }

    /// The bar commits a picture in which its parts are black with `alpha`.
    fn paint(&mut self, alpha: f32) {
        let scale = self.scale;
        let (w, h) = pixels(BAR, scale);
        let picture: Vec<u8> = (0..w * h)
            .flat_map(|i| {
                let (x, y) = ((i % w) as f32 + 0.5, (i / w) as f32 + 0.5);
                let a = covered(x / scale, y / scale, scale) * alpha;
                [0, 0, 0, (a * 255.0).round() as u8]
            })
            .collect();
        self.pictures += 1;
        self.gpu.import_rgba(self.pictures, w, h, &picture).unwrap();
        let shown = BufferHandle {
            id: self.pictures,
            width: w,
            height: h,
            opaque: false,
            generation: self.pictures,
            turn: OutputTransform::Normal,
        };
        // Only the parts are damaged, as a careful client says.
        let damage = PARTS
            .map(|r| Rect::new(r.x * scale, r.y * scale, r.w * scale, r.h * scale).expand(1.0));
        (self.scene.surfaces).commit_buffer(self.bar, Some(shown), damage.to_vec());
    }

    fn draw(&mut self, damage: Vec<Rect>, age: u8) -> RgbaFrame {
        let caps = KmsCapabilities {
            scale: self.scale,
            ..KmsCapabilities::default()
        };
        let graph = RenderGraph::compile_for_output(&self.scene, OUTPUT, damage, caps, None);
        let textures = std::mem::take(&mut self.gpu.textures);
        let drawn = self.gpu.render_rgba_with_age(&graph, &textures, age);
        self.gpu.textures = textures;
        drawn.expect("render").1
    }

    /// Everything drawn anew.
    fn full(&mut self) -> RgbaFrame {
        self.draw(vec![OUTPUT], 0)
    }

    /// Only what changed since the last frame.
    fn step(&mut self) -> RgbaFrame {
        let damage = self.scene.commit_damage_diff();
        self.draw(damage, 1)
    }

    fn at(&self, logical: Rect) -> impl Iterator<Item = (u32, u32)> + use<> {
        let s = self.scale;
        let (x0, x1) = ((logical.x * s) as u32, (logical.right() * s) as u32);
        let (y0, y1) = ((logical.y * s) as u32, (logical.bottom() * s) as u32);
        (y0..y1).flat_map(move |y| (x0..x1).map(move |x| (x, y)))
    }

    /// How far apart the brightest and the darkest red in `r` are: large on stripes, small on a blur.
    fn contrast(&self, frame: &RgbaFrame, r: Rect) -> u8 {
        let reds: Vec<u8> = self.at(r).map(|(x, y)| frame.pixel(x, y)[0]).collect();
        reds.iter().max().unwrap() - reds.iter().min().unwrap()
    }
}

fn furthest(a: &RgbaFrame, b: &RgbaFrame, at: impl Iterator<Item = (u32, u32)>) -> u8 {
    at.flat_map(|(x, y)| {
        let (a, b) = (a.pixel(x, y), b.pixel(x, y));
        (0..3).map(move |c| a[c].abs_diff(b[c]))
    })
    .max()
    .unwrap()
}

const SCALES: [f32; 3] = [1.0, 1.5, 2.0];

#[test]
fn a_gap_shows_the_wallpaper_as_it_is_and_the_parts_a_blur() {
    for scale in SCALES {
        let mut plain = Desk::new(scale, "blur disable");
        plain.paint(0.4);
        let plain = plain.full();
        let mut desk = Desk::new(scale, "blur enable");
        desk.paint(0.4);
        let drawn = desk.full();
        assert_eq!(furthest(&drawn, &plain, desk.at(GAP)), 0, "gap at {scale}");
        assert!(desk.contrast(&drawn, GAP) > 150, "stripes at {scale}");
        assert!(desk.contrast(&drawn, PART) < 40, "blur at {scale}");
    }
}

#[test]
fn off_blurs_the_whole_surface() {
    for scale in SCALES {
        let mut desk = Desk::new(scale, "blur enable; blur_ignore_transparent disable");
        desk.paint(0.4);
        let drawn = desk.full();
        assert!(desk.contrast(&drawn, GAP) < 40, "gap at {scale}");
        assert!(desk.contrast(&drawn, PART) < 40, "part at {scale}");
    }
}

/// A tint that one hardly sees is there on purpose: `rgba(0, 0, 0, 0.05)` keeps its whole blur.
#[test]
fn a_faint_tint_keeps_its_blur() {
    for alpha in [0.05, 0.1] {
        let mut whole = Desk::new(1.0, "blur enable; blur_ignore_transparent disable");
        whole.paint(alpha);
        let whole = whole.full();
        let mut desk = Desk::new(1.0, "blur enable");
        desk.paint(alpha);
        let drawn = desk.full();
        assert_eq!(furthest(&drawn, &whole, desk.at(PART)), 0, "alpha {alpha}");
    }
}

/// Every pixel of a smooth edge lies between the wallpaper and the full part, so no pixel stands out
/// along the round corners.
#[test]
fn round_corners_have_no_fringe() {
    for scale in SCALES {
        let picture = |effects: &str, alpha: f32| {
            let mut desk = Desk::new(scale, effects);
            desk.paint(alpha);
            desk.full()
        };
        let bare = picture("blur disable", 0.0);
        let blurred = picture("blur enable; blur_ignore_transparent disable", 0.0);
        let drawn = picture("blur enable", 0.4);
        let desk = Desk::new(scale, "blur enable");
        for (x, y) in desk.at(BAR) {
            let (bare, blurred) = (bare.pixel(x, y), blurred.pixel(x, y));
            for c in 0..3 {
                let got = f32::from(drawn.pixel(x, y)[c]);
                let low = f32::from(bare[c].min(blurred[c])) * 0.6;
                let high = f32::from(bare[c].max(blurred[c]));
                assert!(
                    got >= low - 3.0 && got <= high + 3.0,
                    "({x}, {y}) at {scale}: {got} outside {low}..{high}"
                );
            }
        }
    }
}

/// A client that fades in by drawing itself with more and more alpha: the blur comes with it and
/// never goes back, no step is a jump, and frames that draw only what changed equal whole ones.
#[test]
fn a_fade_in_brings_the_blur_smoothly() {
    let mut desk = Desk::new(1.0, "blur enable");
    desk.paint(0.0);
    let first = desk.full();
    let _ = desk.scene.commit_damage_diff();
    let mut before = desk.contrast(&first, PART);
    assert!(before > 150, "a clear bar has no blur: {before}");
    // In, and out again.
    let fade_in = (1..=20)
        .chain((30..=250).step_by(20))
        .map(|code| (code, true));
    for (code, fades_in) in fade_in.chain([12, 3, 0].map(|code| (code, false))) {
        desk.paint(code as f32 / 255.0);
        let partial = desk.step();
        let contrast = desk.contrast(&partial, PART);
        if fades_in {
            assert!(contrast <= before + 1, "alpha {code}: the blur goes back");
            assert!(before.abs_diff(contrast) < 40, "alpha {code}: a jump");
        } else {
            assert!(contrast >= before, "alpha {code}: the blur stays");
        }
        before = contrast;
        let mut fresh = Desk::new(1.0, "blur enable");
        fresh.paint(code as f32 / 255.0);
        let whole = fresh.full();
        let everywhere = desk.at(OUTPUT);
        assert!(
            furthest(&partial, &whole, everywhere) <= 2,
            "alpha {code}: what changed was not all drawn again"
        );
    }
}

/// `wp_alpha_modifier_v1` fades the blur and the picture together, and is no reason to leave the
/// blur out.
#[test]
fn a_faded_surface_keeps_its_share_of_the_blur() {
    let picture = |effects: &str| {
        let mut desk = Desk::new(1.0, effects);
        desk.paint(0.4);
        (desk.scene.surfaces).set_alpha_multiplier(desk.bar, 0.04);
        (desk.full(), desk)
    };
    let (drawn, desk) = picture("blur enable");
    let (whole, _) = picture("blur enable; blur_ignore_transparent disable");
    assert_eq!(furthest(&drawn, &whole, desk.at(PART)), 0);
}

/// A client that says where its blur is gets it there, also where it is clear.
#[test]
fn a_shape_from_the_client_wins() {
    let mut desk = Desk::new(1.0, "blur enable");
    desk.paint(0.4);
    let shape = EffectShape {
        rect: Rect::new(0.0, 0.0, BAR.w, BAR.h),
        radii: [0.0; 4],
        feather: 0.0,
    };
    let shapes = SurfaceEffectShapeState::Explicit(vec![shape]);
    (desk.scene.surfaces).set_effect_shape(desk.bar, shapes);
    let drawn = desk.full();
    assert!(desk.contrast(&drawn, GAP) < 40);
}

/// The buffer of a surface that is opaque can hold any alpha.
#[test]
fn an_opaque_surface_keeps_its_blur_while_it_fades() {
    let picture = |effects: &str| {
        let mut desk = Desk::new(1.0, effects);
        desk.paint(0.0);
        let shown = desk.scene.surfaces.get(desk.bar).unwrap().live_buffer;
        let opaque = shown.map(|b| BufferHandle { opaque: true, ..b });
        (desk.scene.surfaces).commit_buffer(desk.bar, opaque, vec![]);
        (desk.scene.surfaces).set_alpha_multiplier(desk.bar, 0.5);
        (desk.full(), desk)
    };
    let (drawn, desk) = picture("blur enable");
    let (whole, _) = picture("blur enable; blur_ignore_transparent disable");
    assert_eq!(furthest(&drawn, &whole, desk.at(BAR)), 0);
}

/// The lock's surfaces have a namespace of their own, and the setting means the same for them.
#[test]
fn a_lock_surface_follows_it_too() {
    for (effects, gap_is_sharp) in [
        ("blur enable", true),
        ("blur enable; blur_ignore_transparent disable", false),
    ] {
        let mut desk = Desk::new(1.0, effects);
        desk.paint(0.4);
        let locked = session_lock_overrides(&[(desk.bar, BAR)], &[(desk.wallpaper, OUTPUT)]);
        desk.scene.set_overrides(locked);
        let drawn = desk.full();
        assert_eq!(desk.contrast(&drawn, GAP) > 150, gap_is_sharp, "{effects}");
        assert!(desk.contrast(&drawn, PART) < 40, "{effects}");
    }
}
