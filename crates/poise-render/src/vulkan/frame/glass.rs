//! Blur and glass: the picture behind a window, made soft, and what is drawn from it.

use poise_math::{Mat4, Rect, Squircle};
use poise_scene::{EffectShape, MAX_EFFECT_SHAPES};
use poise_types::OutputTransform;
use poise_types::{GlassSurfaceKind, LayerEffects, WindowBlur};

use super::{Canvas, FrameContext, Limits, missing_target, quad_params};
use crate::backend::RenderError;
use crate::geometry::{Scissor, plain_blur};
use crate::spectrum::spectral_taps;
use crate::targets::MAX_KAWASE_LEVELS;
use crate::vulkan::Texture;
use crate::vulkan::device::ImageState;
use crate::vulkan::geometry::parse_hex_linear_rgb;
use crate::vulkan::pipelines::Program;
use crate::vulkan::pool::{EffectTargets, View};
use crate::vulkan::recorder::{Load, Recorder, Vertices};
use crate::vulkan::shaders::{self, Block, NoParams};

impl FrameContext<'_> {
    /// Runs `program` from `src` into `region` (output pixels) of `dst`: each texel reads the point
    /// that targets over the whole output would.
    fn region_pass<F: Block>(
        &self,
        rec: &mut Recorder,
        program: Program,
        frag: &F,
        src: &View<'_>,
        dst: &View<'_>,
        region: Rect,
    ) -> Result<(), RenderError> {
        let (x0, y0, x1, y1) = dst.win.texels(self.pool.out(), region);
        if x1 <= x0 || y1 <= y0 {
            return Ok(());
        }
        let window = shaders::region_vert::Params {
            u_uv_window: dst.win.read_map(&src.win),
        };
        let area: Scissor = (x0, y0, x1 - x0, y1 - y0);
        rec.use_image(self.dev, src.image, ImageState::Sampled);
        rec.open(self.dev, dst.image, Load::Keep, Some(area));
        self.draw(rec, program, &window, frag, &[src.image], Vertices::Quad)?;
        rec.close(self.dev);
        Ok(())
    }

    /// Copies `region` of the scene, encoded as sRGB, to where blur and glass read it.
    pub(super) fn encode_backdrop(
        &self,
        rec: &mut Recorder,
        region: Rect,
    ) -> Result<(), RenderError> {
        self.region_pass(
            rec,
            Program::EncodeSrgb,
            &NoParams,
            &View::whole(&self.pool.scene),
            &self.effects()?.sharp_view(self.pool.out(), region),
            region,
        )
    }

    /// Dual-kawase blur of the encoded backdrop into `dst`: `levels` halvings and back up. Every
    /// target holds only `region`, with the texels that one over the whole output would have there,
    /// so the blur is the same wherever the region is.
    pub(super) fn kawase_blur(
        &self,
        rec: &mut Recorder,
        levels: usize,
        offset: f32,
        dst: &View<'_>,
        region: Rect,
        sample_box: Option<Rect>,
    ) -> Result<(), RenderError> {
        let effects = self.effects()?;
        let levels = levels.clamp(1, MAX_KAWASE_LEVELS);
        let out = self.pool.out();
        // Half a target texel, in the source's texture coordinates.
        let halfpixel = |src: &View<'_>, target: &View<'_>| {
            let [su, sv, _, _] = src.win.uv_map();
            [
                0.5 / target.win.full.0 as f32 * su,
                0.5 / target.win.full.1 as f32 * sv,
            ]
        };
        let mut src = effects.sharp_view(out, region);
        for k in 0..levels {
            let target = EffectTargets::level(&effects.down, k, out, region);
            let (lo, hi) = tap_box(&src, out, region, sample_box);
            let params = shaders::kawase_down::Params {
                u_halfpixel: halfpixel(&src, &target),
                u_offset: offset,
                u_uv_min: lo,
                u_uv_max: hi,
            };
            self.region_pass(rec, Program::KawaseDown, &params, &src, &target, region)?;
            src = target;
        }
        let up = (0..levels - 1)
            .rev()
            .map(|k| EffectTargets::level(&effects.up, k, out, region));
        for target in up.chain([*dst]) {
            let (lo, hi) = tap_box(&src, out, region, sample_box);
            let params = shaders::kawase_up::Params {
                u_halfpixel: halfpixel(&src, &target),
                u_offset: offset,
                u_uv_min: lo,
                u_uv_max: hi,
            };
            self.region_pass(rec, Program::KawaseUp, &params, &src, &target, region)?;
            src = target;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_backdrop_blur(
        &self,
        rec: &mut Recorder,
        canvas: Canvas,
        rect: Rect,
        transform: Mat4,
        size: (f32, f32),
        blur: &WindowBlur,
        xray: bool,
        opacity: f32,
        clip: Option<Squircle>,
        limits: Limits,
    ) -> Result<(), RenderError> {
        rec.close(self.dev);
        let blurred = if xray {
            View::whole(self.pool.xray.as_ref().ok_or_else(missing_target)?)
        } else {
            let reach = blur.reach() + 16.0;
            let effects = self.effects()?;
            let region = limits.reached(rect.expand(reach), reach, canvas.size);
            let region = self.pool.fit(region);
            let frost = effects.frost_view(&effects.frost, self.pool.out(), region);
            self.encode_backdrop(rec, region)?;
            self.kawase_blur(
                rec,
                blur.passes as usize,
                blur.radius,
                &frost,
                region,
                limits.clip,
            )?;
            frost
        };
        rec.use_image(self.dev, blurred.image, ImageState::Sampled);
        self.reopen_scene(rec, limits);
        let shape = clip.unwrap_or(Squircle::SHARP);
        self.draw(
            rec,
            Program::BackdropBlur,
            &quad_params(&transform, size, canvas.size_f32()),
            &shaders::backdrop_blur::Params {
                u_opacity: opacity,
                u_rect_size: [size.0, size.1],
                u_corner_radius: shape.radius,
                u_squircle_exp: shape.exponent,
                u_past: shape.past,
                u_effects: [blur.brightness, blur.contrast, blur.saturation, blur.noise],
                u_blur_uv: blurred.win.uv_map(),
            },
            &[blurred.image],
            Vertices::Quad,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_liquid_glass(
        &self,
        rec: &mut Recorder,
        canvas: Canvas,
        origin: Rect,
        shapes: &[EffectShape],
        material: &LayerEffects,
        effective_alpha: f32,
        surface: Option<(&Texture, OutputTransform)>,
        surface_src: Option<Rect>,
        limits: Limits,
    ) -> Result<(), RenderError> {
        let scale = canvas.scale;
        let [out_w, out_h] = canvas.size_f32();
        let count = shapes.len().min(MAX_EFFECT_SHAPES);
        let mut rects = [[0.0f32; 4]; MAX_EFFECT_SHAPES];
        let mut radii = [[0.0f32; 4]; MAX_EFFECT_SHAPES];
        let mut feathers = [0.0f32; MAX_EFFECT_SHAPES];
        let (mut x0, mut y0) = (f32::INFINITY, f32::INFINITY);
        let (mut x1, mut y1) = (f32::NEG_INFINITY, f32::NEG_INFINITY);
        for (i, s) in shapes.iter().take(count).enumerate() {
            let (x, y) = (origin.x + s.rect.x * scale, origin.y + s.rect.y * scale);
            let (w, h) = (s.rect.w * scale, s.rect.h * scale);
            rects[i] = [x, y, x + w, y + h];
            let max_radius = 0.5 * w.min(h).max(0.0);
            radii[i] = s.radii.map(|r| (r * scale).clamp(0.0, max_radius));
            feathers[i] = s.feather * scale;
            x0 = x0.min(x - 2.0);
            y0 = y0.min(y - 2.0);
            x1 = x1.max(x + w + 2.0);
            y1 = y1.max(y + h + 2.0);
        }
        let (x0, y0) = (x0.max(0.0), y0.max(0.0));
        let bounds = Rect::new(
            x0,
            y0,
            (x1.min(out_w) - x0).max(0.0),
            (y1.min(out_h) - y0).max(0.0),
        );
        if bounds.w <= 0.0 || bounds.h <= 0.0 {
            return Ok(());
        }

        let effects = self.effects()?;
        let wide_target = effects.frost_wide.as_ref().ok_or_else(missing_target)?;
        let reach = material.backdrop_reach() * scale + 16.0;
        let margin = material.backdrop_margin() * scale + 16.0;
        let region = if self.blurs_all {
            Rect::new(0.0, 0.0, out_w, out_h)
        } else {
            limits.reached(bounds.expand(margin), reach, canvas.size)
        };
        let region = self.pool.fit(region);
        let out = self.pool.out();
        let sharp = effects.sharp_view(out, region);
        let frost = effects.frost_view(&effects.frost, out, region);
        let frost_wide = effects.frost_view(wide_target, out, region);
        rec.close(self.dev);
        self.encode_backdrop(rec, region)?;
        let (want, wide) = if material.liquid_glass {
            let want = material.frost_radius * scale * material.frost;
            (want, (material.frost_radius * scale).max(want * 1.6))
        } else {
            (material.effective_blur_radius() * scale, 0.0)
        };
        let has_frost = !material.liquid_glass || material.frost > 0.001;
        if has_frost {
            // SceneFX's two-pass dual kawase.
            let offset = |radius: f32| (radius / 4.0).max(1.0);
            self.kawase_blur(rec, 2, offset(want), &frost, region, limits.clip)?;
            if wide > 0.0 {
                self.kawase_blur(rec, 2, offset(wide), &frost_wide, region, limits.clip)?;
            }
        }
        for image in [&effects.sharp, &effects.frost, wide_target] {
            rec.use_image(self.dev, image, ImageState::Sampled);
        }
        self.reopen_scene(rec, limits);

        let (has_fill_color, fill) = parse_hex_linear_rgb(&material.fill_color);
        let (taps, spectrum) = spectral_taps(material);
        let sample = limits.clip.unwrap_or(Rect::new(0.0, 0.0, out_w, out_h));
        let surface = surface.map(|(texture, turn)| {
            let (image, bottom_up) = texture.rgb();
            (image, texture.sampling(surface_src, turn, bottom_up))
        });
        let params = shaders::liquid_glass::Params {
            u_output_size: [out_w, out_h],
            u_sample_box: [sample.x, sample.y, sample.right(), sample.bottom()],
            u_sharp_uv: sharp.win.uv_map(),
            u_frost_uv: frost.win.uv_map(),
            u_surface_rect: [origin.x, origin.y, origin.w, origin.h],
            u_surface_src_uv: surface.map_or([0.0; 4], |(_, src)| src.uv),
            u_has_surface_tex: i32::from(surface.is_some()),
            u_surface_swapped: surface.map_or(0, |(_, src)| src.swapped),
            u_shape_count: count as i32,
            u_shape_rects: rects,
            u_shape_radii: radii,
            u_shape_feathers: feathers,
            u_plain_blur: plain_blur(material, surface.is_some()),
            u_has_frost: i32::from(has_frost),
            u_frost_reach: want.min(1.0),
            u_surface_kind: match material.surface {
                GlassSurfaceKind::ConvexSquircle => 0,
                GlassSurfaceKind::Droplet => 1,
            },
            u_bezel: material.bezel * scale,
            u_thickness: material.thickness * scale,
            u_contact_angle: material.contact_angle,
            u_tail: material.tail,
            u_tail_length: material.tail_length,
            u_refraction: material.refraction,
            u_samples: taps as i32,
            u_spectrum: spectrum,
            u_reflection: material.reflection,
            u_reflect_blur: material.reflect_blur,
            u_lensing: material.lensing,
            u_frost: material.frost,
            u_absorb: material.absorb,
            u_photochromic: material.photochromic,
            u_specular: material.specular,
            u_shine: material.shine,
            u_mask_threshold: material.mask_threshold,
            u_fill_color: fill,
            u_fill_alpha: material.fill_alpha,
            u_has_fill_color: i32::from(has_fill_color),
            u_effective_alpha: effective_alpha,
        };
        self.draw(
            rec,
            Program::LiquidGlass,
            &quad_params(
                &Mat4::translation(bounds.x, bounds.y, 0.0),
                (bounds.w, bounds.h),
                [out_w, out_h],
            ),
            &params,
            &[
                &effects.sharp,
                &effects.frost,
                wide_target,
                // Every sampler of the shader needs an image, also one it does not read.
                surface.map_or(&effects.sharp, |(image, _)| image),
            ],
            Vertices::Quad,
        )
    }
}

/// Where a blur's taps of `src` stay, in its texture coordinates. Under a clip (`sample_box`) every
/// tap is a whole source texel inside it, so the blur never reads what the clip hides. Nor is one
/// beyond the texels of `region`, all that was drawn into `src`.
fn tap_box(
    src: &View<'_>,
    out: (i32, i32),
    region: Rect,
    sample_box: Option<Rect>,
) -> ([f32; 2], [f32; 2]) {
    let ordered = |lo: f32, hi: f32| {
        if lo <= hi {
            (lo, hi)
        } else {
            ((lo + hi) * 0.5, (lo + hi) * 0.5)
        }
    };
    let (ow, oh) = (out.0 as f32, out.1 as f32);
    let (u, v) = sample_box.map_or(((0.0, 1.0), (0.0, 1.0)), |b| {
        let (tu, tv) = (1.0 / src.win.full.0 as f32, 1.0 / src.win.full.1 as f32);
        (
            ordered(b.x / ow + tu, b.right() / ow - tu),
            ordered(1.0 - b.bottom() / oh + tv, 1.0 - b.y / oh - tv),
        )
    });
    let [su, sv, ou, ov] = src.win.uv_map();
    let (aw, ah) = (src.win.alloc.0 as f32, src.win.alloc.1 as f32);
    let (x0, y0, x1, y1) = src.win.texels(out, region);
    let (u0, u1) = ordered(
        (u.0 * su + ou).max((x0 as f32 + 0.5) / aw),
        (u.1 * su + ou).min((x1 as f32 - 0.5) / aw),
    );
    let (v0, v1) = ordered(
        (v.0 * sv + ov).max((y0 as f32 + 0.5) / ah),
        (v.1 * sv + ov).min((y1 as f32 - 0.5) / ah),
    );
    ([u0, v0], [u1, v1])
}
