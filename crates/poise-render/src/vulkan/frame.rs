//! Draws one compiled `RenderGraph`: the same steps as `gles/mod.rs`, on Vulkan.

mod copies;
mod glass;
mod hidden;
mod surfaces;
mod text;

use std::collections::HashMap;
use std::time::Instant;

use poise_math::{
    ColorPrimaries, LinearRgba, Mat3, Mat4, Rect, RenderingIntent, Squircle, Srgba,
    TransferFunction, gamut_conversion_matrix,
};
use poise_scene::{HeavySides, SurfaceId};

use super::Texture;
use super::device::{Device, Image, ImageState};
use super::geometry::scale_clip;
use super::pipelines::{Pipelines, Program};
use super::pool::{EffectTargets, FramePlan, OutputPool, Slice, View};
use super::recorder::{Load, Recorder, Vertices};
use super::shaders::{self, Block, NoParams};
use crate::backend::{FrameStats, RenderError};
use crate::copies::Picture;
use crate::damage::band_strips;
use crate::geometry::{
    Outline, QuadShape, Scissor, clipped_scissor, compute_scene_peak_ref, op_physical_bounds,
    quad_local_units, quad_transform, rect_to_gl_scissor, shown_size, snap_to_pixels,
    texture_quad_transform, whole_shown,
};
use crate::graph::{CursorPlanePlan, DrawOp, PassId, PassKind, RenderGraph, SceneSpace};
use hidden::Below;
use surfaces::SurfaceDraw;

pub(super) use copies::{copy_rgb, decode_texture, fill_from};
pub(super) use text::{TextRuns, lay_out_text};

/// Halved copies of a window's buffer, for thumbnails.
pub(super) struct Pyramid {
    pub levels: Vec<Image>,
    /// What it is a copy of. The window can show a newer picture already.
    pub picture: Picture,
    /// What the levels' colours are relative to.
    pub primaries: ColorPrimaries,
    pub last_used: Instant,
    pub last_used_frame: u64,
}

impl Pyramid {
    pub fn bytes(&self) -> u64 {
        self.levels.iter().map(Image::bytes).sum()
    }

    /// The coarsest level still at least as large as the target.
    fn select(&self, (w, h): (f32, f32)) -> Option<&Image> {
        let mut best = self.levels.first()?;
        for level in &self.levels {
            if level.width as f32 >= w.max(1.0) * 0.9 && level.height as f32 >= h.max(1.0) * 0.9 {
                best = level;
            } else {
                break;
            }
        }
        Some(best)
    }
}

/// Everything a frame draws with.
pub(super) struct FrameContext<'a> {
    pub dev: &'a Device,
    pub pipelines: &'a Pipelines,
    pub textures: &'a HashMap<u64, Texture>,
    pub wallpaper: Option<&'a Texture>,
    pub cursor: Option<&'a Texture>,
    pub pool: &'a OutputPool,
    pub pyramids: &'a HashMap<SurfaceId, Pyramid>,
    pub edge_colors: &'a HashMap<u64, LinearRgba>,
    pub atlas: &'a Image,
    /// The graph's gamma-control ramp.
    pub ramp: Option<&'a Image>,
    pub text: &'a TextRuns,
    /// Draws also what windows hide. For tests, to compare with.
    pub draws_hidden: bool,
    /// Blurs all of the output for glass, and takes all its colours everywhere. For tests, to compare with.
    pub blurs_all: bool,
}

/// The target ops are drawn into: the output's scene, or an offscreen group.
#[derive(Clone, Copy)]
struct Canvas {
    size: (u32, u32),
    origin: (f32, f32),
    scale: f32,
}

impl Canvas {
    fn size_f32(&self) -> [f32; 2] {
        [self.size.0 as f32, self.size.1 as f32]
    }

    fn to_phys(self, r: Rect) -> Rect {
        Rect::new(
            (r.x - self.origin.0) * self.scale,
            (r.y - self.origin.1) * self.scale,
            r.w * self.scale,
            r.h * self.scale,
        )
    }
}

struct Colors {
    space: SceneSpace,
    srgb_to_working: Mat3,
}

impl Colors {
    fn ui(&self, c: LinearRgba) -> LinearRgba {
        let m = self.srgb_to_working.mul_vec3([c.r, c.g, c.b]);
        LinearRgba::new(m[0].max(0.0), m[1].max(0.0), m[2].max(0.0), c.a)
    }
}

/// Which pixels of the canvas a draw may change, in its pixels from the top left.
#[derive(Clone, Copy, Default)]
struct Limits {
    /// The slice of a partial frame.
    slice: Option<Rect>,
    /// A scene clip.
    clip: Option<Rect>,
}

impl Limits {
    fn scissor(&self, (w, h): (u32, u32)) -> Option<Scissor> {
        clipped_scissor(self.slice, self.clip, w as i32, h as i32)
    }

    /// `region` without what is too far from the limits for a blur of `reach` to bring in.
    fn reached(&self, region: Rect, reach: f32, size: (u32, u32)) -> Rect {
        let Some((x, y, w, h)) = self.scissor(size) else {
            return region;
        };
        let top = size.1 as i32 - (y + h);
        Rect::new(x as f32, top as f32, w as f32, h as f32)
            .expand(reach)
            .intersection(region)
            .unwrap_or(region)
    }
}

/// What the last pass writes to.
pub(super) struct Output<'a> {
    pub image: &'a Image,
    /// Steps of a channel for dithering, 0 for none.
    pub quant_steps: f32,
    /// A screen shows the first row at the top. The other targets hold the bottom row first.
    pub top_first: bool,
}

/// Physical size of the output `graph` was compiled for.
pub(super) fn output_size(graph: &RenderGraph) -> (u32, u32, f32) {
    let scale = graph.kms_plan.scale.clamp(0.25, 8.0);
    (
        (graph.output_rect.w * scale).round().max(1.0) as u32,
        (graph.output_rect.h * scale).round().max(1.0) as u32,
        scale,
    )
}

/// Where an offscreen group lands: its origin and scale, and its size in pixels. Its pixel (0, 0)
/// is a whole output pixel, so its contents snap as they would straight on the output.
fn group_canvas(bounds: Rect, output: Rect, scale: f32) -> Canvas {
    let (gx, gw) = crate::graph::snap_span(bounds.x - output.x, bounds.w, scale);
    let (gy, gh) = crate::graph::snap_span(bounds.y - output.y, bounds.h, scale);
    Canvas {
        size: (gw.max(1.0) as u32, gh.max(1.0) as u32),
        origin: (output.x + gx / scale, output.y + gy / scale),
        scale,
    }
}

/// Size of the target that the group in `bounds` needs.
pub(super) fn group_size(bounds: Rect, output: Rect, scale: f32) -> (u32, u32) {
    group_canvas(bounds, output, scale).size
}

fn mat4(m: &Mat4) -> [f32; 16] {
    let mut out = [0.0; 16];
    out.copy_from_slice(m.cols.as_flattened());
    out
}

fn quad_params(transform: &Mat4, size: (f32, f32), out: [f32; 2]) -> shaders::quad_vert::Params {
    shaders::quad_vert::Params {
        u_transform: mat4(transform),
        u_quad_size: [size.0, size.1],
        u_output_size: out,
    }
}

fn clip_params(clip: Option<Squircle>) -> (f32, f32) {
    clip.map_or((0.0, 2.0), |c| (c.radius, c.exponent))
}

const fn rgba(c: LinearRgba) -> [f32; 4] {
    [c.r, c.g, c.b, c.a]
}

/// A client texture as one draw samples it.
#[derive(Clone, Copy)]
struct Sampled<'a> {
    texture: &'a Texture,
    opaque: bool,
    src: Option<Rect>,
    /// Size on the output, for a crossfade.
    size: (f32, f32),
}

/// Whether a rect of `size` drawn with `transform` covers every pixel. At a fractional scale its
/// edge may round to just inside the last one.
fn covers(transform: Mat4, size: (f32, f32), canvas: Canvas) -> bool {
    let at = transform.cols[3];
    let r = Rect::new(at[0], at[1], size.0, size.1).expand(1e-3);
    let [w, h] = canvas.size_f32();
    transform.is_pure_2d_translation()
        && r.x <= 0.0
        && r.y <= 0.0
        && r.right() >= w
        && r.bottom() >= h
}

/// Whether the first thing drawn is one opaque colour on every pixel, as the desktop's own
/// background is. Asked of each frame's own graph and never remembered: whatever opens or closes
/// above the background, only the lowest op counts. A window as the lowest op is no background, so
/// the scene is cleared under it, translucent or not.
fn starts_with_a_background(graph: &RenderGraph, canvas: Canvas) -> bool {
    let first = graph.passes.iter().find_map(|pass| match &pass.kind {
        PassKind::MainComposite { ops } => Some(ops.first()),
        PassKind::DirectScanout { .. } => Some(None),
        _ => None,
    });
    let Some(Some(DrawOp::SolidRect {
        rect,
        world_transform,
        color,
        opacity,
        clip: None,
        ..
    })) = first
    else {
        return false;
    };
    let r = canvas.to_phys(*rect);
    world_transform.is_pure_2d_translation()
        && *opacity >= 1.0
        && color.a >= 1.0
        && covers(Mat4::translation(r.x, r.y, 0.0), (r.w, r.h), canvas)
}

impl FrameContext<'_> {
    /// Draws what `plan` says of `graph` into the scene and presents it to `output`.
    pub fn render(
        &self,
        rec: &mut Recorder,
        graph: &RenderGraph,
        clear_color: LinearRgba,
        output: &Output<'_>,
        plan: &FramePlan,
        stats: &mut FrameStats,
    ) -> Result<(), RenderError> {
        let space = graph.scene_space();
        let colors = Colors {
            srgb_to_working: gamut_conversion_matrix(&ColorPrimaries::SRGB, &space.primaries, true),
            space,
        };
        let scale = output_size(graph).2;

        for pass in &graph.passes {
            let PassKind::OffscreenGroup { bounds, ops, .. } = &pass.kind else {
                continue;
            };
            stats.offscreen_group_passes += 1;
            let Some(target) = self.group(pass.id) else {
                continue;
            };
            let canvas = group_canvas(*bounds, graph.output_rect, scale);
            rec.open(self.dev, target, Load::Clear([0.0; 4]), None);
            for op in ops {
                let limits = Limits::default();
                self.draw_op(rec, op, canvas, &colors, graph.output_rect, limits, stats)?;
            }
            rec.close(self.dev);
            rec.use_image(self.dev, target, ImageState::Sampled);
        }

        let clear = colors
            .srgb_to_working
            .mul_vec3([clear_color.r, clear_color.g, clear_color.b]);
        let clear = [
            clear[0].max(0.0),
            clear[1].max(0.0),
            clear[2].max(0.0),
            clear_color.a,
        ];
        stats.partial_damage_active = plan.partial;
        let mut xray = plan.draws_xray();
        for (i, slice) in plan.slices.iter().enumerate() {
            // Passes and ops count once a frame, however many slices draw them.
            let mut repeated = FrameStats::default();
            let once = if i == 0 { &mut *stats } else { &mut repeated };
            self.draw_slice(rec, graph, clear, &colors, slice, xray.take(), once)?;
            stats.text_draw_calls += repeated.text_draw_calls;
            stats.blur_band_slices += repeated.blur_band_slices;
        }
        for pass in &graph.passes {
            if let PassKind::MipmapDownscale { .. } = pass.kind {
                stats.mipmap_passes += 1;
            }
        }
        self.present(rec, graph, output, plan.present.as_deref())
    }

    fn group(&self, pass: PassId) -> Option<&Image> {
        self.pool
            .groups
            .iter()
            .find(|g| g.pass == Some(pass))
            .map(|g| &g.image)
    }

    /// Draws one slice of the scene. `xray` says whether the x-ray blur is made again in it.
    #[allow(clippy::too_many_arguments)]
    fn draw_slice(
        &self,
        rec: &mut Recorder,
        graph: &RenderGraph,
        clear: [f32; 4],
        colors: &Colors,
        slice: &Slice,
        xray: Option<bool>,
        stats: &mut FrameStats,
    ) -> Result<(), RenderError> {
        let scene = &self.pool.scene;
        let canvas = Canvas {
            size: (scene.width, scene.height),
            origin: (graph.output_rect.x, graph.output_rect.y),
            scale: output_size(graph).2,
        };
        let limits = Limits {
            slice: slice.area,
            clip: None,
        };
        // The pixels that are drawn only for a blur to read, and put back after.
        let band = slice.inner.zip(slice.area).and_then(|(inner, grown)| {
            let saved = self.pool.band_view(grown)?;
            Some(((inner, grown), saved.image, saved.win.origin))
        });
        let (w, h) = (scene.width as i32, scene.height as i32);
        if let Some(((_, grown), saved, (x, y))) = band {
            let area = rect_to_gl_scissor(grown, w, h, false);
            rec.copy(self.dev, scene, saved, area.into_iter(), (-x, -y));
            stats.blur_band_slices += 1;
        }
        // Under a background that covers every pixel, the clear is only for a scene that was never
        // drawn: on Intel's Xe2 it doubles the cost of the draw that follows.
        let covered = self.wallpaper.is_some() || starts_with_a_background(graph, canvas);
        let load = if covered && scene.state.get() != ImageState::Undefined {
            Load::Keep
        } else {
            Load::Clear(clear)
        };
        rec.open(self.dev, scene, load, limits.scissor(canvas.size));
        let below = (xray == Some(false) && !self.draws_hidden)
            .then(|| {
                graph.passes.iter().find_map(|pass| match &pass.kind {
                    PassKind::MainComposite { ops } => Some(hidden::below_windows(ops, canvas)),
                    _ => None,
                })
            })
            .flatten()
            .flatten();
        if let Some(below) = &below {
            stats.hidden_pixels += below.hidden(limits, canvas);
        }
        if let Some(wallpaper) = self.wallpaper {
            if let Some(below) = &below {
                for piece in below.within(limits) {
                    rec.scissor(self.dev, piece.scissor(canvas.size));
                    self.draw_wallpaper(rec, canvas, colors, wallpaper, 1.0)?;
                }
                rec.scissor(self.dev, limits.scissor(canvas.size));
            } else {
                self.draw_wallpaper(rec, canvas, colors, wallpaper, 1.0)?;
            }
        }
        for pass in &graph.passes {
            match &pass.kind {
                PassKind::DirectScanout { buffer, .. } => {
                    stats.direct_scanout = true;
                    if let Some(tex) = self.textures.get(&buffer.id) {
                        let [w, h] = canvas.size_f32();
                        let color = colors
                            .space
                            .surface_transform(&graph.output_color, RenderingIntent::Perceptual);
                        let draw = SurfaceDraw::plain(
                            Mat4::IDENTITY,
                            (w, h),
                            tex.opaque || buffer.opaque,
                            color,
                        );
                        self.draw_surface(rec, canvas, tex, &draw)?;
                    }
                }
                PassKind::MainComposite { ops } => {
                    stats.draw_op_count += ops.len();
                    let xray = xray == Some(true);
                    self.composite(
                        rec,
                        ops,
                        canvas,
                        colors,
                        graph.output_rect,
                        limits,
                        xray,
                        below.as_ref(),
                        stats,
                    )?;
                }
                PassKind::LiquidGlass { .. } => stats.liquid_glass_passes += 1,
                PassKind::MipmapDownscale { .. }
                | PassKind::OffscreenGroup { .. }
                | PassKind::BackdropBlur { .. } => {}
            }
        }
        self.draw_cursor(rec, graph, canvas, colors)?;
        rec.close(self.dev);
        if let Some(((inner, grown), saved, (x, y))) = band {
            let strips = band_strips(inner, grown)
                .filter_map(|r| rect_to_gl_scissor(r, w, h, false))
                .map(|(sx, sy, sw, sh)| (sx - x, sy - y, sw, sh));
            rec.copy(self.dev, saved, scene, strips, (x, y));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn composite(
        &self,
        rec: &mut Recorder,
        ops: &[DrawOp],
        canvas: Canvas,
        colors: &Colors,
        output_rect: Rect,
        mut limits: Limits,
        mut draw_xray: bool,
        below: Option<&Below>,
        stats: &mut FrameStats,
    ) -> Result<(), RenderError> {
        for (i, op) in ops.iter().enumerate() {
            if let DrawOp::Clip { rect } = op {
                limits.clip = rect.map(|r| snap_to_pixels(canvas.to_phys(r)));
                rec.scissor(self.dev, limits.scissor(canvas.size));
                continue;
            }
            let bounds = op_physical_bounds(op, canvas.origin.0, canvas.origin.1, canvas.scale)
                .map(|b| b.expand(2.0));
            let outside = |limit: Option<Rect>| {
                limit
                    .zip(bounds)
                    .is_some_and(|(limit, bounds)| !bounds.intersects(limit))
            };
            if outside(limits.clip) {
                continue;
            }
            match op {
                DrawOp::XrayBlur { blur } => {
                    if std::mem::take(&mut draw_xray) {
                        let xray = self.pool.xray.as_ref().ok_or_else(missing_target)?;
                        let [fw, fh] = canvas.size_f32();
                        let all = Rect::new(0.0, 0.0, fw, fh);
                        rec.close(self.dev);
                        self.encode_backdrop(rec, all)?;
                        let xray = View::whole(xray);
                        self.kawase_blur(rec, blur.passes as usize, blur.radius, &xray, all, None)?;
                        self.reopen_scene(rec, limits);
                        stats.blur_passes += 1;
                    }
                    continue;
                }
                DrawOp::BackdropBlurOverlay { xray: false, .. } => stats.blur_passes += 1,
                DrawOp::Surface {
                    buffer,
                    world_bounds,
                    opacity,
                    ..
                } if !world_bounds.is_empty()
                    && *opacity > 0.001
                    && !self.textures.contains_key(&buffer.id) =>
                {
                    stats.missing_textures += 1;
                }
                _ => {}
            }
            if outside(limits.slice) {
                continue;
            }
            if let Some(below) = below.filter(|below| i < below.ops) {
                for piece in below.within(limits) {
                    rec.scissor(self.dev, piece.scissor(canvas.size));
                    self.draw_op(rec, op, canvas, colors, output_rect, piece, stats)?;
                }
                rec.scissor(self.dev, limits.scissor(canvas.size));
                continue;
            }
            self.draw_op(rec, op, canvas, colors, output_rect, limits, stats)?;
        }
        if limits.clip.is_some() {
            rec.scissor(self.dev, None);
        }
        Ok(())
    }

    fn effects(&self) -> Result<&EffectTargets, RenderError> {
        self.pool.effects.as_ref().ok_or_else(missing_target)
    }

    /// Goes on drawing the scene after a pass that read it.
    fn reopen_scene(&self, rec: &mut Recorder, limits: Limits) {
        let scene = &self.pool.scene;
        let size = (scene.width, scene.height);
        let slice = Limits {
            clip: None,
            ..limits
        };
        rec.open(self.dev, scene, Load::Keep, slice.scissor(size));
        if limits.clip.is_some() {
            rec.scissor(self.dev, limits.scissor(size));
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_op(
        &self,
        rec: &mut Recorder,
        op: &DrawOp,
        canvas: Canvas,
        colors: &Colors,
        output_rect: Rect,
        limits: Limits,
        stats: &mut FrameStats,
    ) -> Result<(), RenderError> {
        let Canvas {
            origin: (ox, oy),
            scale,
            ..
        } = canvas;
        // Clip radii are world-scaled by the scene. A quad under a general transform evaluates its
        // shape in local units, which the transform scales again, so the scene's factor is undone.
        let quad_clip = |clip: Option<Squircle>, world: &Mat4| {
            scale_clip(clip, scale * quad_local_units(world))
        };
        match op {
            DrawOp::Wallpaper { rect, opacity } => {
                if *opacity <= 0.001 {
                    return Ok(());
                }
                if let Some(wallpaper) = self.wallpaper {
                    return self.draw_wallpaper(rec, canvas, colors, wallpaper, *opacity);
                }
                let r = canvas.to_phys(*rect);
                self.draw_solid(
                    rec,
                    canvas,
                    Mat4::translation(r.x, r.y, 0.0),
                    (r.w, r.h),
                    LinearRgba::BLACK,
                    *opacity,
                    None,
                    0.0,
                    Outline::default(),
                )
            }
            DrawOp::SolidRect {
                rect,
                local_rect,
                world_transform,
                color,
                opacity,
                clip,
            } => {
                if rect.w <= 0.0 || rect.h <= 0.0 || *opacity <= 0.001 {
                    return Ok(());
                }
                // The desktop's own background gives way to a wallpaper.
                if self.wallpaper.is_some()
                    && clip.is_none()
                    && world_transform.is_pure_2d_translation()
                    && *opacity >= 0.99
                    && color.a >= 0.99
                    && rect.approx_eq(output_rect, 1.0)
                {
                    return Ok(());
                }
                let (m, size) = quad_transform(*local_rect, *rect, *world_transform, ox, oy, scale);
                let clip = quad_clip(*clip, world_transform);
                let rim = if clip.is_some_and(|c| !c.is_sharp()) {
                    0.06
                } else {
                    0.0
                };
                self.draw_solid(
                    rec,
                    canvas,
                    m,
                    size,
                    colors.ui(*color),
                    *opacity,
                    clip,
                    rim,
                    Outline::default(),
                )
            }
            DrawOp::HaloOutline {
                rect,
                local_rect,
                world_transform,
                color,
                thickness,
                heavy,
                opacity,
                clip,
                rim_highlight,
            } => {
                if rect.w <= 0.0 || rect.h <= 0.0 || *opacity <= 0.001 || *thickness <= 0.001 {
                    return Ok(());
                }
                let (m, size) = quad_transform(*local_rect, *rect, *world_transform, ox, oy, scale);
                let heavy = heavy.map(|heavy| HeavySides {
                    color: colors.ui(heavy.color),
                    ..heavy
                });
                self.draw_solid(
                    rec,
                    canvas,
                    m,
                    size,
                    colors.ui(*color),
                    *opacity,
                    quad_clip(*clip, world_transform),
                    *rim_highlight,
                    Outline::of(*thickness, heavy, scale, world_transform),
                )
            }
            DrawOp::Text {
                rect,
                local_rect,
                world_transform,
                color,
                opacity,
                ..
            } => {
                let Some(vertices) = self.text.get(&(&raw const *op)) else {
                    return Ok(());
                };
                let (m, _) = quad_transform(*local_rect, *rect, *world_transform, ox, oy, scale);
                stats.text_draw_calls += 1;
                self.draw(
                    rec,
                    Program::Text,
                    &shaders::text_vert::Params {
                        u_transform: mat4(&m),
                        u_output_size: canvas.size_f32(),
                    },
                    &shaders::text::Params {
                        u_color: rgba(colors.ui(*color)),
                        u_opacity: *opacity,
                    },
                    &[self.atlas],
                    *vertices,
                )
            }
            DrawOp::OffscreenGroup {
                pass_id,
                bounds,
                local_rect,
                world_transform,
                clip,
                opacity,
            } => {
                if bounds.is_empty() || *opacity <= 0.001 {
                    return Ok(());
                }
                let Some(group) = self.group(*pass_id) else {
                    return Ok(());
                };
                let (m, size) =
                    texture_quad_transform(*local_rect, *bounds, *world_transform, ox, oy, scale);
                self.draw_linear(
                    rec,
                    canvas,
                    m,
                    size,
                    group,
                    [0.0, 0.0, 1.0, 1.0],
                    *opacity,
                    QuadShape::whole(size, quad_clip(Some(*clip), world_transform)),
                )
            }
            DrawOp::Surface {
                surface,
                buffer,
                src_rect,
                local_rect,
                world_transform,
                world_bounds,
                opacity,
                clip,
                rounded,
                fill_key,
                srgb_blend,
                mipmapped,
                color_description,
                rendering_intent,
                ..
            } => {
                if world_bounds.w <= 0.0 || world_bounds.h <= 0.0 || *opacity <= 0.001 {
                    return Ok(());
                }
                let (m, size) = texture_quad_transform(
                    *local_rect,
                    *world_bounds,
                    *world_transform,
                    ox,
                    oy,
                    scale,
                );
                let clip = quad_clip(*clip, world_transform);
                let Some(tex) = self.textures.get(&buffer.id) else {
                    return self.draw_missing(rec, canvas, m, size, colors, *opacity, clip);
                };
                let (tw, th) = (tex.image.width as f32, tex.image.height as f32);
                let shape = rounded.map_or_else(
                    || QuadShape::whole(size, clip),
                    |rounded| QuadShape::cut(rounded, *local_rect, size),
                );
                let shown = whole_shown(shown_size(size, world_transform), *src_rect, (tw, th));
                if *mipmapped
                    && fill_key.is_none()
                    && SceneSpace::is_sdr_light(color_description)
                    && (shown.0 < tw * 0.85 || shown.1 < th * 0.85)
                    && let Some(level) = self.pyramids.get(surface).and_then(|p| p.select(shown))
                {
                    let uv = tex.source_uv(*src_rect);
                    return self.draw_linear(rec, canvas, m, size, level, uv, *opacity, shape);
                }
                let src = if world_transform.is_pure_2d_translation() {
                    Some(crate::graph::snapped_src(
                        src_rect.unwrap_or(Rect::new(0.0, 0.0, tw, th)),
                        *world_bounds,
                        scale,
                        size,
                    ))
                } else {
                    *src_rect
                };
                self.draw_surface(
                    rec,
                    canvas,
                    tex,
                    &SurfaceDraw {
                        transform: m,
                        size,
                        opaque: tex.opaque || buffer.opaque,
                        src,
                        opacity: *opacity,
                        shape,
                        fill_key: *fill_key,
                        srgb_blend: *srgb_blend,
                        color: colors
                            .space
                            .surface_transform(color_description, *rendering_intent),
                    },
                )
            }
            DrawOp::CrossfadeSurface { .. } => self.draw_crossfade(rec, op, canvas, colors),
            DrawOp::BackdropBlurOverlay {
                rect,
                local_rect,
                world_transform,
                blur,
                xray,
                opacity,
                clip,
                ..
            } => {
                if rect.is_empty() || *opacity <= 0.001 {
                    return Ok(());
                }
                let (m, size) = quad_transform(*local_rect, *rect, *world_transform, ox, oy, scale);
                self.draw_backdrop_blur(
                    rec,
                    canvas,
                    canvas.to_phys(*rect),
                    m,
                    size,
                    blur,
                    *xray,
                    *opacity,
                    quad_clip(*clip, world_transform),
                    limits,
                )
            }
            DrawOp::WindowShadow {
                window,
                clip,
                color,
                blur_radius,
                offset,
                opacity,
            } => {
                if window.is_empty() || *opacity <= 0.001 {
                    return Ok(());
                }
                self.draw_shadow(
                    rec,
                    canvas,
                    canvas.to_phys(*window),
                    scale_clip(*clip, scale),
                    *color,
                    *blur_radius * scale,
                    offset.map(|o| o * scale),
                    *opacity,
                )
            }
            DrawOp::LiquidGlassOverlay {
                origin,
                shapes,
                material,
                effective_alpha,
                surface_buffer,
                surface_src_rect,
                ..
            } => {
                if shapes.is_empty()
                    || *effective_alpha <= 0.001
                    || (material.liquid_glass
                        && (material.bezel <= 0.0 || material.thickness <= 0.0))
                {
                    return Ok(());
                }
                self.draw_liquid_glass(
                    rec,
                    canvas,
                    canvas.to_phys(*origin),
                    shapes,
                    material,
                    *effective_alpha,
                    surface_buffer.and_then(|b| self.textures.get(&b.id)),
                    *surface_src_rect,
                    limits,
                )
            }
            // Handled by `composite`.
            DrawOp::Clip { .. } | DrawOp::XrayBlur { .. } => Ok(()),
        }
    }

    fn draw<V: Block, F: Block>(
        &self,
        rec: &mut Recorder,
        program: Program,
        vert: &V,
        frag: &F,
        textures: &[&Image],
        vertices: Vertices,
    ) -> Result<(), RenderError> {
        rec.draw(
            self.dev,
            self.pipelines,
            program,
            vert,
            frag,
            textures,
            vertices,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_solid(
        &self,
        rec: &mut Recorder,
        canvas: Canvas,
        transform: Mat4,
        size: (f32, f32),
        color: LinearRgba,
        opacity: f32,
        clip: Option<Squircle>,
        rim_highlight: f32,
        outline: Outline,
    ) -> Result<(), RenderError> {
        let (radius, exponent) = clip_params(clip);
        // A sharp rect that stays axis-aligned gets exact coverage; the quad grows by a pixel on
        // each side so that half-covered edge pixels are shaded.
        let sharp = clip.is_none_or(Squircle::is_sharp) && transform.is_axis_aligned_2d();
        let (quad, quad_size, offset) = if sharp {
            let pad_x = 1.0 / transform.cols[0][0].abs().max(1e-4);
            let pad_y = 1.0 / transform.cols[1][1].abs().max(1e-4);
            (
                transform * Mat4::translation(-pad_x, -pad_y, 0.0),
                (size.0 + 2.0 * pad_x, size.1 + 2.0 * pad_y),
                [pad_x, pad_y],
            )
        } else {
            (transform, size, [0.0; 2])
        };
        // An outline fades as the client content inside it does.
        let thickness = outline.thickness;
        let fades = thickness > 0.0 && opacity < 0.999;
        let program = if fades {
            Program::SolidFetch
        } else if sharp
            && thickness <= 0.0
            && opacity >= 1.0
            && color.a >= 1.0
            && covers(transform, size, canvas)
        {
            Program::SolidOver
        } else {
            Program::Solid
        };
        let quad = quad_params(&quad, quad_size, canvas.size_f32());
        let params = shaders::solid::Params {
            u_color: rgba(color),
            u_rect_size: [size.0, size.1],
            u_corner_radius: radius,
            u_squircle_exp: exponent,
            u_opacity: opacity,
            u_rim_highlight: rim_highlight,
            u_border_thickness: thickness,
            u_rect_offset: offset,
            u_sharp: i32::from(sharp),
        };
        let Some(heavy) = outline.heavy else {
            return self.draw(rec, program, &quad, &params, &[], Vertices::Quad);
        };
        self.draw(
            rec,
            if fades {
                Program::SolidHeavyFetch
            } else {
                Program::SolidHeavy
            },
            &quad,
            &shaders::solid_heavy::Params {
                u_color: params.u_color,
                u_rect_size: params.u_rect_size,
                u_corner_radius: params.u_corner_radius,
                u_squircle_exp: params.u_squircle_exp,
                u_opacity: params.u_opacity,
                u_rim_highlight: params.u_rim_highlight,
                u_border_thickness: params.u_border_thickness,
                u_rect_offset: params.u_rect_offset,
                u_sharp: params.u_sharp,
                u_heavy: heavy.by,
                u_heavy_color: rgba(heavy.color),
            },
            &[],
            Vertices::Quad,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_shadow(
        &self,
        rec: &mut Recorder,
        canvas: Canvas,
        window: Rect,
        clip: Option<Squircle>,
        color: Srgba,
        blur_radius: f32,
        offset: [f32; 2],
        opacity: f32,
    ) -> Result<(), RenderError> {
        let (radius, exponent) = clip_params(clip);
        let quad = window.expand(blur_radius);
        let at = Mat4::translation(quad.x + offset[0], quad.y + offset[1], 0.0);
        self.draw(
            rec,
            Program::WindowShadow,
            &quad_params(&at, (quad.w, quad.h), canvas.size_f32()),
            &shaders::window_shadow::Params {
                u_color: [color.r, color.g, color.b, color.a * opacity],
                u_window_size: [window.w, window.h],
                u_offset: offset,
                u_blur_radius: blur_radius,
                u_corner_radius: radius,
                u_squircle_exp: exponent,
            },
            &[],
            Vertices::Quad,
        )
    }

    /// Tone maps and encodes the scene into the output's colours: `parts` of it, or everything.
    fn present(
        &self,
        rec: &mut Recorder,
        graph: &RenderGraph,
        output: &Output<'_>,
        parts: Option<&[Rect]>,
    ) -> Result<(), RenderError> {
        let scene = &self.pool.scene;
        let (w, h) = (scene.width as i32, scene.height as i32);
        let x = graph.output_transform(compute_scene_peak_ref(graph));
        let quant_steps = if matches!(x.dst_transfer, TransferFunction::ExtendedLinear) {
            0.0
        } else {
            output.quant_steps
        };
        let params = shaders::present::Params {
            u_flip_y: i32::from(output.top_first),
            u_dst_tf: x.dst_transfer.shader_code() as i32,
            u_power_exp: x.dst_transfer.power_exponent(),
            u_is_sdr: i32::from(x.is_sdr),
            u_src_peak_ref: x.src_peak_ref,
            u_dst_peak_ref: x.dst_peak_ref,
            u_encode_scale: x.encode_scale,
            u_gamut_mat: x.gamut_matrix.to_cols_array(),
            u_display_curve: i32::from(x.display_curve),
            u_ramp_size: self.ramp.map_or(0, |r| r.width as i32),
            u_quant_steps: quant_steps,
        };
        // Every sampler needs an image; without a ramp the second is not read.
        let textures = [scene, self.ramp.unwrap_or(scene)];
        let draw = |rec: &mut Recorder| {
            self.draw(
                rec,
                Program::Present,
                &NoParams,
                &params,
                &textures,
                Vertices::Quad,
            )
        };
        let Some(parts) = parts else {
            rec.use_image(self.dev, scene, ImageState::Sampled);
            rec.open(self.dev, output.image, Load::Discard, None);
            draw(rec)?;
            rec.close(self.dev);
            return Ok(());
        };
        let Some(all) = parts.iter().copied().reduce(|a, b| a.union(b)) else {
            return Ok(());
        };
        let Some(area) = rect_to_gl_scissor(all, w, h, output.top_first) else {
            return Ok(());
        };
        rec.use_image(self.dev, scene, ImageState::Sampled);
        rec.open(self.dev, output.image, Load::Keep, Some(area));
        for part in parts {
            if let Some(scissor) = rect_to_gl_scissor(*part, w, h, output.top_first) {
                rec.scissor(self.dev, Some(scissor));
                draw(rec)?;
            }
        }
        rec.close(self.dev);
        Ok(())
    }
}

fn missing_target() -> RenderError {
    RenderError::Backend("a blur or glass op without its pass".to_string())
}

/// Calls `f` for every buffer `graph` samples, with whether a shader reads it that cannot read YUV.
pub(super) fn for_each_buffer(graph: &RenderGraph, mut f: impl FnMut(u64, bool)) {
    for pass in &graph.passes {
        match &pass.kind {
            PassKind::MipmapDownscale { buffer, .. } | PassKind::DirectScanout { buffer, .. } => {
                f(buffer.id, false);
            }
            PassKind::MainComposite { ops } | PassKind::OffscreenGroup { ops, .. } => {
                for op in ops {
                    match op {
                        DrawOp::Surface { buffer, .. } => f(buffer.id, false),
                        DrawOp::CrossfadeSurface {
                            old_buffer,
                            new_buffer,
                            ..
                        } => {
                            f(old_buffer.id, true);
                            f(new_buffer.id, true);
                        }
                        DrawOp::LiquidGlassOverlay {
                            surface_buffer: Some(b),
                            ..
                        } => f(b.id, true),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    if let CursorPlanePlan::SoftwareComposite {
        buffer: Some(b), ..
    } = &graph.kms_plan.cursor
    {
        f(b.id, false);
    }
}
