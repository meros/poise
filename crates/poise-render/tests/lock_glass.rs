//! The lock screen's glass bends the wallpaper and never the desktop.
//!
//! posture's locker draws a transparent `ext-session-lock-v1` surface with its cards and asks
//! the compositor for the glass behind them (`layer_effects "session-lock"`, as the owner's
//! SwayFX does). The glass samples the scene drawn beneath it, so the locked scene must have
//! nothing beneath it but the wallpaper: the compositor's own (`output * bg`) and the
//! background-plane layer surfaces. These tests lock a desktop with a window and a glass panel
//! in a canary green that no backdrop pixel can produce, and check every locked frame — the
//! partial frame that takes the lock and the partial frame of a clock tick after it — at
//! scales 1, 1.5 and 2.
//!
//! `POISE_LOCK_GLASS_DUMP=<dir>` saves each scale's locked frame there.

use crate::support::mirror;

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use mirror::Mirror;
use poise_math::Rect;
use poise_render::{KmsCapabilities, RenderGraph, RgbaFrame};
use poise_scene::{
    BufferHandle, EffectShape, SESSION_LOCK_NAMESPACE, SceneGraph, SceneNodeKind,
    SurfaceEffectShapeState, SurfaceId, session_lock_fade_overrides, session_lock_overrides,
};
use poise_wm::{LayerEffects, Wallpaper};

const OUTPUT: Rect = Rect {
    x: 0.0,
    y: 0.0,
    w: 1280.0,
    h: 720.0,
};
/// A moving wallpaper on the background plane (mpvpaper), over the bottom of the output.
const BG_LAYER: Rect = Rect {
    x: 0.0,
    y: 420.0,
    w: 1280.0,
    h: 300.0,
};
/// A window right behind the lock card.
const WINDOW: Rect = Rect {
    x: 200.0,
    y: 120.0,
    w: 880.0,
    h: 520.0,
};
/// A glass panel (posture) on the top plane.
const PANEL: Rect = Rect {
    x: 0.0,
    y: 0.0,
    w: 1280.0,
    h: 40.0,
};
/// The lock card, as posture's locker lays it out.
const CARD: Rect = Rect {
    x: 400.0,
    y: 210.0,
    w: 480.0,
    h: 300.0,
};
/// What the clock's digits occupy on the card.
const CLOCK: Rect = Rect {
    x: 470.0,
    y: 240.0,
    w: 340.0,
    h: 70.0,
};

/// The colour of everything the lock must hide.
const CANARY: [u8; 4] = [0, 255, 0, 255];

/// A pixel that only the canary can have made. Every backdrop pixel has green at most 90 and
/// red and blue at least 100, so no mix of them, channel by channel (dispersion samples each
/// channel at its own offset), and no frost, tint or specular over them reaches this.
fn is_canary(px: [u8; 4]) -> bool {
    let [r, g, b, _] = px.map(i32::from);
    g > r + 60 && g > b + 60
}

/// Diagonal stripes in two colours with low green: refraction and frost show against them.
fn stripes(w: u32, h: u32, scale: f32, a: [u8; 3], b: [u8; 3]) -> Vec<u8> {
    let mut px = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let (lx, ly) = (x as f32 / scale, y as f32 / scale);
            let c = if ((lx + ly) / 14.0) as u32 % 2 == 0 {
                a
            } else {
                b
            };
            px.extend_from_slice(&[c[0], c[1], c[2], 255]);
        }
    }
    px
}

fn solid(w: u32, h: u32, c: [u8; 4]) -> Vec<u8> {
    c.repeat((w * h) as usize)
}

/// The locker's surface: transparent, the card in the fill-key colour at 0.375 (premultiplied),
/// and the clock's digits as light bars that move with `tick`.
fn lock_buffer(w: u32, h: u32, scale: f32, tick: u32) -> Vec<u8> {
    let mut px = vec![0u8; (w * h * 4) as usize];
    let premul = |c: [u8; 3], a: f32| -> [u8; 4] {
        [
            (f32::from(c[0]) * a).round() as u8,
            (f32::from(c[1]) * a).round() as u8,
            (f32::from(c[2]) * a).round() as u8,
            (a * 255.0).round() as u8,
        ]
    };
    let card = premul([0x43, 0x40, 0x3f], 0.375);
    let digit = premul([0xe8, 0xe0, 0xe8], 0.9);
    for y in 0..h {
        for x in 0..w {
            let (lx, ly) = (x as f32 / scale, y as f32 / scale);
            let inside = |r: Rect| lx >= r.x && lx < r.right() && ly >= r.y && ly < r.bottom();
            let mut c = [0u8; 4];
            if inside(CARD) {
                c = card;
            }
            if inside(CLOCK) {
                let col = ((lx - CLOCK.x) / 20.0) as u32;
                if (col + tick) % 3 != 0 {
                    c = digit;
                }
            }
            let o = ((y * w + x) * 4) as usize;
            px[o..o + 4].copy_from_slice(&c);
        }
    }
    px
}

/// The owner's material for a block, from `~/.config/sway/config` (theme/glass-config.nix).
fn owner_glass(extra: &str) -> LayerEffects {
    let mut fx = LayerEffects::default();
    fx.apply_directives(&format!(
        "liquid_glass enable; liquid_glass_absorb 0; liquid_glass_bezel 30; \
         liquid_glass_contact_angle 85; liquid_glass_dispersion 0.012; liquid_glass_fill_alpha 0; \
         liquid_glass_fill_key #32302f; liquid_glass_fill_key_alpha 0.5; \
         liquid_glass_fill_key_tolerance 0.003922; liquid_glass_frost 0.35; \
         liquid_glass_frost_radius 18; liquid_glass_lensing 0.05; \
         liquid_glass_mask_threshold 0.4; liquid_glass_photochromic 0.89; \
         liquid_glass_reflect_blur 0.07; liquid_glass_reflection 0.08; \
         liquid_glass_refraction 1.56; liquid_glass_samples 8; liquid_glass_shine 4096; \
         liquid_glass_specular 0; liquid_glass_surface droplet; liquid_glass_tail 0.25; \
         liquid_glass_tail_length 0.15; liquid_glass_thickness 150; \
         blur_ignore_transparent enable{extra}"
    ))
    .expect("owner directives parse");
    fx
}

fn px(r: Rect, scale: f32) -> (u32, u32) {
    ((r.w * scale).round() as u32, (r.h * scale).round() as u32)
}

struct Desk {
    scene: SceneGraph,
    lock: SurfaceId,
    bg: SurfaceId,
    buffers: Vec<(u64, u32, u32, Vec<u8>)>,
    wallpaper: PathBuf,
}

const LOCK_BUFFER: u64 = 40;

/// Each desk writes its own wallpaper file, which it removes when dropped.
static NEXT_WALLPAPER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// The desktop at `scale`: with the window and the panel when `desktop`, and without them for
/// the reference the locked frames must equal. Surfaces are made in the same order either way.
fn build(scale: f32, desktop: bool, lock_glass: bool) -> Desk {
    let mut scene = SceneGraph::new();
    let (ow, oh) = px(OUTPUT, scale);
    let (bw, bh) = px(BG_LAYER, scale);
    let (ww, wh) = px(WINDOW, scale);
    let (pw, ph) = px(PANEL, scale);
    let mut buffers = vec![
        (
            1,
            bw,
            bh,
            stripes(bw, bh, scale, [240, 80, 120], [120, 70, 200]),
        ),
        (2, ww, wh, solid(ww, wh, CANARY)),
        (3, pw, ph, solid(pw, ph, CANARY)),
    ];
    for tick in 0..2 {
        buffers.push((
            LOCK_BUFFER + u64::from(tick),
            ow,
            oh,
            lock_buffer(ow, oh, scale, tick),
        ));
    }

    // The compositor's wallpaper, `output * bg <image> fill`.
    let wallpaper = std::env::temp_dir().join(format!(
        "poise-lock-glass-wallpaper-{}-{}.png",
        std::process::id(),
        NEXT_WALLPAPER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    RgbaFrame::from_rgba(
        ow,
        oh,
        stripes(ow, oh, scale, [200, 40, 220], [110, 60, 140]),
    )
    .unwrap()
    .save_png(&wallpaper)
    .unwrap();

    let commit = |scene: &mut SceneGraph, id: u64, (w, h): (u32, u32), opaque: bool, r: Rect| {
        let s = scene.surfaces.create_surface();
        scene.surfaces.commit_buffer(
            s,
            Some(BufferHandle {
                id,
                width: w,
                height: h,
                opaque,
                generation: 1,
            }),
            vec![],
        );
        scene.surfaces.set_viewport(s, None, Some((r.w, r.h)));
        s
    };
    let bg = commit(&mut scene, 1, (bw, bh), true, BG_LAYER);
    let window = commit(&mut scene, 2, (ww, wh), true, WINDOW);
    let panel = commit(&mut scene, 3, (pw, ph), true, PANEL);
    let lock = commit(&mut scene, LOCK_BUFFER, (ow, oh), false, OUTPUT);

    let mut fx = BTreeMap::from([("posture".to_string(), owner_glass(""))]);
    if lock_glass {
        fx.insert(
            SESSION_LOCK_NAMESPACE.to_string(),
            owner_glass("; corner_radius 33"),
        );
    }
    scene.set_layer_effects(fx);
    scene
        .surfaces
        .set_layer_namespace(bg, Some("mpvpaper".to_string()));
    scene
        .surfaces
        .set_layer_namespace(panel, Some("posture".to_string()));
    for (s, r) in [(panel, PANEL), (lock, CARD)] {
        scene.surfaces.set_effect_shape(
            s,
            SurfaceEffectShapeState::Explicit(vec![EffectShape {
                rect: r,
                radii: [33.0; 4],
                feather: 1.0,
            }]),
        );
    }

    let bg_node = scene.add_node(
        scene.root,
        SceneNodeKind::LayerSurface {
            surface: bg,
            namespace: "mpvpaper".into(),
        },
        BG_LAYER,
    );
    scene.get_mut(bg_node).unwrap().z_index = -500;
    if desktop {
        let win_node = scene.add_node(
            scene.root,
            SceneNodeKind::SurfaceInstance {
                surface: window,
                window: None,
                use_frozen_snapshot: false,
            },
            WINDOW,
        );
        scene.get_mut(win_node).unwrap().z_index = 100;
        let panel_node = scene.add_node(
            scene.root,
            SceneNodeKind::LayerSurface {
                surface: panel,
                namespace: "posture".into(),
            },
            PANEL,
        );
        scene.get_mut(panel_node).unwrap().z_index = 800;
    }
    Desk {
        scene,
        lock,
        bg,
        buffers,
        wallpaper,
    }
}

impl Desk {
    fn lock(&mut self) {
        self.scene.set_overrides(session_lock_overrides(
            &[(self.lock, OUTPUT)],
            &[(self.bg, BG_LAYER)],
        ));
    }

    /// A frame of the cross-fade: the client's multiplier is `alpha`.
    fn fade(&mut self, alpha: f32) {
        self.scene.surfaces.set_alpha_multiplier(self.lock, alpha);
        self.scene.set_overrides(session_lock_fade_overrides(
            &[(self.lock, OUTPUT, alpha)],
            &[(self.bg, BG_LAYER)],
        ));
    }

    /// The clock moves: the locker commits its next buffer, damaging the digits.
    fn tick(&mut self, scale: f32) {
        self.scene.surfaces.commit_buffer(
            self.lock,
            Some(BufferHandle {
                id: LOCK_BUFFER + 1,
                width: (OUTPUT.w * scale).round() as u32,
                height: (OUTPUT.h * scale).round() as u32,
                opaque: false,
                generation: 2,
            }),
            vec![Rect::new(
                CLOCK.x * scale,
                CLOCK.y * scale,
                CLOCK.w * scale,
                CLOCK.h * scale,
            )],
        );
    }

    fn renderer(&self) -> Mirror {
        let mut gpu = Mirror::new_software().expect("llvmpipe EGL init");
        for (id, w, h, rgba) in &self.buffers {
            gpu.import_rgba(*id, *w, *h, rgba).expect("upload");
        }
        let wallpaper = Wallpaper::Image(self.wallpaper.clone());
        gpu.set_wallpaper(&wallpaper);
        gpu
    }
}

impl Drop for Desk {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.wallpaper);
    }
}

fn graph(scene: &SceneGraph, scale: f32, damage: Vec<Rect>) -> RenderGraph {
    RenderGraph::compile_for_output(
        scene,
        OUTPUT,
        damage,
        KmsCapabilities {
            scale,
            session_locked: true,
            ..KmsCapabilities::default()
        },
        None,
    )
}

fn render(gpu: &mut Mirror, g: &RenderGraph, age: u8) -> RgbaFrame {
    let textures: HashMap<_, _> = std::mem::take(&mut gpu.textures);
    let result = gpu.render_rgba_with_age(g, &textures, age);
    gpu.textures = textures;
    result.expect("render").1
}

/// A full redraw of the locked scene, in a fresh renderer.
fn full(d: &Desk, scale: f32) -> RgbaFrame {
    render(&mut d.renderer(), &graph(&d.scene, scale, vec![OUTPUT]), 0)
}

fn assert_no_canary(frame: &RgbaFrame, what: &str) {
    let mut seen = 0usize;
    let mut first = None;
    for y in 0..frame.height {
        for x in 0..frame.width {
            if is_canary(frame.pixel(x, y)) {
                seen += 1;
                first.get_or_insert((x, y));
            }
        }
    }
    assert_eq!(
        seen, 0,
        "{what}: {seen} pixels of the desktop reach the locked frame, first at {first:?}"
    );
}

fn assert_same(got: &RgbaFrame, want: &RgbaFrame, tolerance: u8, what: &str) {
    let (diff, mask) = got.diff(want, tolerance).expect("same size");
    if diff.differing_pixels > 0
        && let Some(dir) = std::env::var_os("POISE_LOCK_GLASS_DUMP")
    {
        let name = what.replace([' ', ','], "-");
        RgbaFrame::horizontal_strip(&[got, want, &mask], 8, [255, 0, 255, 255])
            .downscale_max_width(2400)
            .save_png(PathBuf::from(dir).join(format!("diff-{name}.png")))
            .expect("dump");
    }
    assert_eq!(
        diff.differing_pixels,
        0,
        "{what}: differs from the lock over no desktop by up to {} in {:.4}% of the pixels",
        diff.max_channel_delta,
        diff.diff_ratio() * 100.0
    );
}

fn check(scale: f32) {
    let mut d = build(scale, true, true);
    let mut reference = build(scale, false, true);
    let mut gpu = d.renderer();

    // The unlocked desktop: the canary is on screen, so a leak has something to show.
    let unlocked = render(&mut gpu, &graph(&d.scene, scale, vec![OUTPUT]), 0);
    let _ = d.scene.commit_damage_diff();
    let probe = unlocked.pixel(
        ((WINDOW.x + 10.0) * scale) as u32,
        ((WINDOW.y + 10.0) * scale) as u32,
    );
    assert!(
        is_canary(probe),
        "scale {scale}: the window is not drawn before the lock ({probe:?})"
    );

    // Take the lock, drawing only what the scene's own damage says changed.
    d.lock();
    reference.lock();
    let damage = d.scene.commit_damage_diff();
    let locked = render(&mut gpu, &graph(&d.scene, scale, damage), 1);
    assert_no_canary(&locked, &format!("scale {scale}, taking the lock"));
    let want = full(&reference, scale);
    assert_same(
        &locked,
        &want,
        2,
        &format!("scale {scale}, taking the lock"),
    );
    // A full redraw over the desktop is the same frame as one over nothing, to the bit.
    assert_same(
        &full(&d, scale),
        &want,
        0,
        &format!("scale {scale}, full redraw"),
    );

    if let Some(dir) = std::env::var_os("POISE_LOCK_GLASS_DUMP") {
        let dir = PathBuf::from(dir);
        std::fs::create_dir_all(&dir).expect("dump dir");
        locked
            .save_png(dir.join(format!("lock-glass-{scale}.png")))
            .expect("dump");
        let mut bare = build(scale, false, false);
        bare.lock();
        RgbaFrame::horizontal_strip(
            &[&unlocked, &locked, &full(&bare, scale)],
            8,
            [255, 0, 255, 255],
        )
        .downscale_max_width(2400)
        .save_png(dir.join(format!("lock-glass-strip-{scale}.png")))
        .expect("dump");
    }

    // The clock ticks: a partial frame of the digits, the glass under them read again.
    d.tick(scale);
    reference.tick(scale);
    let damage = d.scene.commit_damage_diff();
    assert!(
        !damage.is_empty() && damage.iter().all(|r| r.w < OUTPUT.w),
        "scale {scale}: a tick should damage the clock only, got {damage:?}"
    );
    let ticked = render(&mut gpu, &graph(&d.scene, scale, damage), 1);
    assert_no_canary(&ticked, &format!("scale {scale}, clock tick"));
    assert_same(
        &ticked,
        &full(&reference, scale),
        2,
        &format!("scale {scale}, clock tick"),
    );
}

#[test]
fn locked_frames_show_no_window_pixel_through_the_glass() {
    for scale in [1.0, 1.5, 2.0] {
        check(scale);
    }
}

/// The glass is there: the card bends the wallpaper, so it differs from the same lock without
/// the `session-lock` material, and only on the card.
#[test]
fn lock_card_takes_the_session_lock_glass() {
    for scale in [1.0, 1.5, 2.0] {
        let mut glass = build(scale, true, true);
        let mut bare = build(scale, true, false);
        glass.lock();
        bare.lock();
        let with = full(&glass, scale);
        let without = full(&bare, scale);
        let (diff, _) = with.diff(&without, 8).expect("same size");
        let card_share = (CARD.w * CARD.h) / (OUTPUT.w * OUTPUT.h);
        assert!(
            diff.diff_ratio() > card_share * 0.3,
            "scale {scale}: the card shows no glass ({:.2}% of the pixels differ)",
            diff.diff_ratio() * 100.0
        );
        // Away from the card (and its bezel and frost reach), glass changes nothing.
        for (x, y) in [(40.0, 60.0), (1200.0, 680.0), (100.0, 400.0)] {
            let (x, y) = ((x * scale) as u32, (y * scale) as u32);
            assert_eq!(
                with.pixel(x, y),
                without.pixel(x, y),
                "scale {scale}: ({x}, {y}) is far from the card"
            );
        }
    }
}

/// The cross-fade starts as the desktop and ends as the locked picture, so neither end jumps, and
/// in between a window goes evenly from one to the other.
#[test]
fn the_lock_fades_over_the_desktop() {
    for scale in [1.0, 2.0] {
        let mut d = build(scale, true, true);
        let desktop = full(&d, scale);
        d.fade(0.0);
        assert_same(&full(&d, scale), &desktop, 0, "alpha 0 is the desktop");

        let at = |f: &RgbaFrame| {
            f.pixel(
                ((WINDOW.x + 30.0) * scale) as u32,
                ((WINDOW.y + 30.0) * scale) as u32,
            )
        };
        let mut green = vec![at(&desktop)[1]];
        for alpha in [0.25, 0.5, 0.75, 1.0] {
            d.fade(alpha);
            green.push(at(&full(&d, scale))[1]);
        }
        assert!(
            green.is_sorted_by(|a, b| a > b),
            "scale {scale}: the window fades evenly, got {green:?}"
        );

        let last = full(&d, scale);
        assert_no_canary(&last, "alpha 1");
        d.lock();
        // At most one step apart, but for a few pixels in a million: llvmpipe rounds a little
        // differently on each kind of processor.
        let locked = full(&d, scale);
        assert_same(&last, &locked, 2, "alpha 1 is the locked picture");
        let (diff, _) = last.diff(&locked, 1).expect("same size");
        assert!(
            diff.diff_ratio() < 0.0001,
            "alpha 1 is the locked picture: {} pixels are two steps off",
            diff.differing_pixels
        );
    }
}

/// A lock at rest frees the hidden desktop's targets (the DRM backend's `hidden_release`): the
/// clock frame after that makes and draws only the lock over the wallpaper, and the unlock draws
/// the desktop as it was, its targets made anew.
#[test]
fn a_lock_at_rest_frees_the_desktop_and_the_unlock_draws_it_again() {
    let scale = 1.0;
    let mut d = build(scale, true, true);
    let mut reference = build(scale, false, true);
    let mut gpu = d.renderer();

    let desktop = render(&mut gpu, &graph(&d.scene, scale, vec![OUTPUT]), 0);
    let _ = d.scene.commit_damage_diff();
    let with_desktop = gpu.backend.gpu_memory();
    assert!(
        with_desktop.glass > 0,
        "the panel's glass: {with_desktop:?}"
    );

    d.lock();
    reference.lock();
    let damage = d.scene.commit_damage_diff();
    render(&mut gpu, &graph(&d.scene, scale, damage), 1);

    // At rest: freed.
    gpu.release_rebuildable().expect("release");
    let freed = gpu.backend.gpu_memory();
    assert_eq!(
        (
            freed.scene,
            freed.glass,
            freed.blur_pyramid,
            freed.mipmap,
            freed.band_save
        ),
        (0, 0, 0, 0, 0),
        "{freed:?}"
    );

    // The clock ticks: a whole frame (its history is gone), the lock and nothing of the desktop.
    d.tick(scale);
    reference.tick(scale);
    let _ = d.scene.commit_damage_diff();
    let tick = render(&mut gpu, &graph(&d.scene, scale, vec![OUTPUT]), 0);
    assert_no_canary(&tick, "the clock frame after the release");
    assert_same(
        &tick,
        &full(&reference, scale),
        2,
        "the clock frame after the release",
    );
    let locked = gpu.backend.gpu_memory();
    // The lock card has glass as the panel does; its copies hold only the region it reads, so
    // never more than copies over the whole output, and the scene is the desktop's.
    let (w, h) = (OUTPUT.w as u64, OUTPUT.h as u64);
    let whole_glass = w * h * 4 + 2 * w.div_ceil(2) * h.div_ceil(2) * 4;
    assert!(
        locked.glass < whole_glass && locked.scene == with_desktop.scene,
        "the lock holds only its region: {locked:?}, whole-output copies {whole_glass} bytes"
    );

    // Unlocked: the desktop again, as before the lock.
    d.scene.set_overrides(Vec::new());
    let _ = d.scene.commit_damage_diff();
    let started = std::time::Instant::now();
    let unlocked = render(&mut gpu, &graph(&d.scene, scale, vec![OUTPUT]), 0);
    let took = started.elapsed();
    assert_same(&unlocked, &desktop, 2, "the desktop after the unlock");
    println!(
        "GPU memory: desktop {:.1} MiB, freed {:.1}, lock alone {:.1}; first desktop frame \
         after the release {took:?} (llvmpipe, readback included)",
        with_desktop.total as f64 / 1048576.0,
        freed.total as f64 / 1048576.0,
        locked.total as f64 / 1048576.0,
    );
}
