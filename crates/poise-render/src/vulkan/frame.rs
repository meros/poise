//! Draws one compiled `RenderGraph`: the same steps as `gles/mod.rs`, on Vulkan.

use crate::copies::{COPY_BELOW, CopyOf, Picture};
use std::collections::HashMap;
use std::time::Instant;

use poise_math::{
    ColorDescription, ColorPrimaries, LinearRgba, Mat3, Mat4, Rect, RenderingIntent, Squircle,
    Srgba, SurfaceColorTransform, TransferFunction, gamut_conversion_matrix,
};
use poise_scene::{EffectShape, HeavySides, MAX_EFFECT_SHAPES};
use poise_types::{FillKey, FontFamily, GlassSurfaceKind, LayerEffects, WindowBlur};

use super::device::{Device, Image, ImageState};
use super::geometry::{parse_hex_linear_rgb, scale_clip};
use super::pipelines::{Pipelines, Program};
use super::pool::{EffectTargets, FramePlan, OutputPool, Slice, View};
use super::recorder::{Load, Recorder, Vertices};
use super::shaders::{self, Block, NoParams};
use super::{TEXT_VERTEX_FLOATS, Texture};
use crate::backend::{FrameStats, RenderError};
use crate::damage::band_strips;
use crate::edge_fill::edge_fill_texel;
use crate::font::GlyphAtlas;
use crate::geometry::{
    Outline, Scissor, clipped_scissor, compute_scene_peak_ref, op_physical_bounds,
    quad_local_units, quad_transform, rect_to_gl_scissor, shown_size, snap_to_pixels,
    texture_quad_transform,
};
use crate::graph::{CursorPlanePlan, DrawOp, PassId, PassKind, RenderGraph, SceneSpace};
use crate::targets::MAX_KAWASE_LEVELS;

/// Drawn where a surface's buffer has no texture.
const MISSING: LinearRgba = LinearRgba::new(0.012, 0.016, 0.025, 1.0);

/// Halved copies of a window's buffer, for thumbnails.
pub(super) struct Pyramid {
    pub levels: Vec<Image>,
    /// What it is a copy of. The window can show a newer picture already.
    pub picture: Picture,
    pub made_in_frame: u64,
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

/// The text runs of a frame, laid out before any of it is recorded so that the glyph atlas is
/// uploaded once.
pub(super) type TextRuns = HashMap<*const DrawOp, Vertices>;

/// Everything a frame draws with.
pub(super) struct FrameContext<'a> {
    pub dev: &'a Device,
    pub pipelines: &'a Pipelines,
    pub textures: &'a HashMap<u64, Texture>,
    pub wallpaper: Option<&'a Texture>,
    pub cursor: Option<&'a Texture>,
    pub pool: &'a OutputPool,
    pub pyramids: &'a HashMap<CopyOf, Pyramid>,
    pub edge_colors: &'a HashMap<u64, LinearRgba>,
    pub atlas: &'a Image,
    /// The graph's gamma-control ramp.
    pub ramp: Option<&'a Image>,
    pub text: &'a TextRuns,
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

/// Lays out every text run of `graph` and writes its vertices.
pub(super) fn lay_out_text(
    dev: &Device,
    rec: &mut Recorder,
    atlas: &mut GlyphAtlas,
    graph: &RenderGraph,
) -> Result<TextRuns, RenderError> {
    let (_, _, scale) = output_size(graph);
    // A full atlas starts over, which moves the glyphs of runs laid out before. Then lay the frame
    // out again; if it does not fit at all, the last runs win, as they do in GLES.
    for last in [false, true] {
        let generation = atlas.generation();
        let mut runs = Vec::new();
        for pass in &graph.passes {
            let (ops, canvas) = match &pass.kind {
                PassKind::MainComposite { ops } => (
                    ops,
                    Canvas {
                        size: (0, 0),
                        origin: (graph.output_rect.x, graph.output_rect.y),
                        scale,
                    },
                ),
                PassKind::OffscreenGroup { bounds, ops, .. } => {
                    (ops, group_canvas(*bounds, graph.output_rect, scale))
                }
                _ => continue,
            };
            for op in ops {
                if let Some(vertices) = text_vertices(atlas, op, canvas) {
                    runs.push((&raw const *op, vertices));
                }
            }
        }
        if last || atlas.generation() == generation {
            return runs
                .into_iter()
                .map(|(op, v)| Ok((op, rec.vertices(dev, &v, TEXT_VERTEX_FLOATS)?)))
                .collect();
        }
    }
    unreachable!("the second round returns")
}

fn text_vertices(atlas: &mut GlyphAtlas, op: &DrawOp, canvas: Canvas) -> Option<Vec<f32>> {
    let DrawOp::Text {
        rect,
        local_rect,
        world_transform,
        text,
        font_size,
        font,
        opacity,
        ..
    } = op
    else {
        return None;
    };
    if rect.w <= 0.0 || rect.h <= 0.0 || *opacity <= 0.001 || text.is_empty() {
        return None;
    }
    let (_, (width, height)) = quad_transform(
        *local_rect,
        *rect,
        *world_transform,
        canvas.origin.0,
        canvas.origin.1,
        canvas.scale,
    );
    // Sway's `font … <size>` wins over the size of a label in the configured font.
    let configured = if font.family == FontFamily::Configured {
        atlas.configured_size_px()
    } else {
        None
    };
    let size = (configured.unwrap_or(*font_size) * canvas.scale).clamp(6.0, height.max(6.0));
    let (glyphs, _, line_h) = atlas.layout_text_line(text, font, width, size);
    if glyphs.is_empty() {
        return None;
    }
    let base_y = ((height - line_h) * 0.5).round();
    let mut out = Vec::with_capacity(glyphs.len() * 6 * TEXT_VERTEX_FLOATS);
    for g in &glyphs {
        let (x0, y0) = (g.x, base_y + g.y);
        let (x1, y1) = (x0 + g.w, y0 + g.h);
        let (u0, v0) = (g.uv[0], g.uv[1]);
        let (u1, v1) = (u0 + g.uv[2], v0 + g.uv[3]);
        let c = if g.color { 1.0 } else { 0.0 };
        out.extend_from_slice(&[
            x0, y0, u0, v0, c, x1, y0, u1, v0, c, x0, y1, u0, v1, c, x1, y0, u1, v0, c, x1, y1, u1,
            v1, c, x0, y1, u0, v1, c,
        ]);
    }
    Some(out)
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

/// How a client surface is put on the target.
#[derive(Clone, Copy)]
struct SurfaceDraw {
    transform: Mat4,
    size: (f32, f32),
    opaque: bool,
    src: Option<Rect>,
    opacity: f32,
    clip: Option<Squircle>,
    fill_key: Option<FillKey>,
    srgb_blend: bool,
    color: SurfaceColorTransform,
}

impl SurfaceDraw {
    fn plain(
        transform: Mat4,
        size: (f32, f32),
        opaque: bool,
        color: SurfaceColorTransform,
    ) -> Self {
        Self {
            transform,
            size,
            opaque,
            src: None,
            opacity: 1.0,
            clip: None,
            fill_key: None,
            srgb_blend: false,
            color,
        }
    }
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
            if let PassKind::MipmapDownscale { .. } | PassKind::WallpaperCopy { .. } = pass.kind {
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
        if let Some(wallpaper) = self.wallpaper {
            let [w, h] = canvas.size_f32();
            let whole = Rect::new(0.0, 0.0, w, h);
            self.draw_wallpaper(rec, canvas, colors, wallpaper, whole, 1.0)?;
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
                        stats,
                    )?;
                }
                PassKind::LiquidGlass { .. } => stats.liquid_glass_passes += 1,
                PassKind::MipmapDownscale { .. }
                | PassKind::WallpaperCopy { .. }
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
        stats: &mut FrameStats,
    ) -> Result<(), RenderError> {
        for op in ops {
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
            DrawOp::Wallpaper {
                rect,
                opacity,
                plain,
            } => {
                if *opacity <= 0.001 {
                    return Ok(());
                }
                let r = canvas.to_phys(*rect);
                if let Some(wallpaper) = self.wallpaper {
                    return self.draw_wallpaper(rec, canvas, colors, wallpaper, r, *opacity);
                }
                self.draw_solid(
                    rec,
                    canvas,
                    Mat4::translation(r.x, r.y, 0.0),
                    (r.w, r.h),
                    colors.ui(*plain),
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
                    quad_clip(Some(*clip), world_transform),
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
                let shown = shown_size(size, world_transform);
                if *mipmapped
                    && fill_key.is_none()
                    && SceneSpace::is_sdr_light(color_description)
                    && (shown.0 < tw * 0.85 || shown.1 < th * 0.85)
                    && let Some(level) = self
                        .pyramids
                        .get(&CopyOf::Surface(*surface))
                        .and_then(|p| p.select(shown))
                {
                    let uv = tex.source_uv(*src_rect);
                    return self.draw_linear(rec, canvas, m, size, level, uv, *opacity, clip);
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
                        clip,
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
    fn draw_missing(
        &self,
        rec: &mut Recorder,
        canvas: Canvas,
        transform: Mat4,
        size: (f32, f32),
        colors: &Colors,
        opacity: f32,
        clip: Option<Squircle>,
    ) -> Result<(), RenderError> {
        self.draw_solid(
            rec,
            canvas,
            transform,
            size,
            colors.ui(MISSING),
            opacity,
            clip,
            0.0,
            Outline::default(),
        )
    }

    /// Draws a linear premultiplied target (a group, a thumbnail) through a clip. Its rows run
    /// bottom first, hence `u_y_inverted`.
    #[allow(clippy::too_many_arguments)]
    fn draw_linear(
        &self,
        rec: &mut Recorder,
        canvas: Canvas,
        transform: Mat4,
        size: (f32, f32),
        image: &Image,
        src_uv: [f32; 4],
        opacity: f32,
        clip: Option<Squircle>,
    ) -> Result<(), RenderError> {
        let (radius, exponent) = clip_params(clip);
        self.draw(
            rec,
            Program::Surface,
            &quad_params(&transform, size, canvas.size_f32()),
            &shaders::surface::Params {
                u_src_uv: src_uv,
                u_y_inverted: 1,
                u_opaque: 0,
                u_srgb_blend: 0,
                u_rect_size: [size.0, size.1],
                u_corner_radius: radius,
                u_squircle_exp: exponent,
                u_opacity: opacity,
                u_src_tf: TransferFunction::ExtendedLinear.shader_code() as i32,
                u_power_exp: 2.2,
                u_decode_scale: 1.0,
                u_undo_display_curve: 0,
                u_gamut_mat: Mat3::IDENTITY.to_cols_array(),
                u_fill_key: [0.0; 4],
                u_fill_key_tolerance: 0.0,
                u_fill_key_ramp: 0.0,
            },
            &[image],
            Vertices::Quad,
        )
    }

    fn draw_surface(
        &self,
        rec: &mut Recorder,
        canvas: Canvas,
        texture: &Texture,
        d: &SurfaceDraw,
    ) -> Result<(), RenderError> {
        // Only a translucent sRGB client blends differently.
        let program = if d.srgb_blend && (!d.opaque || d.opacity < 0.999) {
            Program::SurfaceFetch
        } else if d.opaque
            && d.opacity >= 1.0
            && d.clip.is_none()
            && d.fill_key.is_none()
            && covers(d.transform, d.size, canvas)
        {
            Program::SurfaceOver
        } else {
            Program::Surface
        };
        let (radius, exponent) = clip_params(d.clip);
        let (key, tolerance, ramp) = d.fill_key.map_or(([0.0; 4], 0.0, 0.0), |k| {
            let [r, g, b] = k.color;
            ([r, g, b, k.alpha], k.tolerance, k.ramp)
        });
        self.draw(
            rec,
            program,
            &quad_params(&d.transform, d.size, canvas.size_f32()),
            &shaders::surface::Params {
                u_src_uv: texture.source_uv(d.src),
                u_y_inverted: i32::from(texture.y_inverted),
                u_opaque: i32::from(d.opaque),
                u_srgb_blend: i32::from(d.srgb_blend),
                u_rect_size: [d.size.0, d.size.1],
                u_corner_radius: radius,
                u_squircle_exp: exponent,
                u_opacity: d.opacity,
                u_src_tf: d.color.src_transfer.shader_code() as i32,
                u_power_exp: d.color.src_transfer.power_exponent(),
                u_decode_scale: d.color.decode_scale,
                u_undo_display_curve: i32::from(d.color.undo_display_curve),
                u_gamut_mat: d.color.gamut_matrix.to_cols_array(),
                u_fill_key: key,
                u_fill_key_tolerance: tolerance,
                u_fill_key_ramp: ramp,
            },
            &[&texture.image],
            Vertices::Quad,
        )
    }

    fn draw_crossfade(
        &self,
        rec: &mut Recorder,
        op: &DrawOp,
        canvas: Canvas,
        colors: &Colors,
    ) -> Result<(), RenderError> {
        let DrawOp::CrossfadeSurface {
            old_buffer,
            old_src_rect,
            old_logical_size,
            new_buffer,
            new_src_rect,
            new_logical_size,
            local_rect,
            world_transform,
            world_bounds,
            blend,
            edge_fill_color,
            edge_fill_alpha,
            opacity,
            clip,
            srgb_blend,
            color_description,
            rendering_intent,
            ..
        } = op
        else {
            return Ok(());
        };
        if world_bounds.w <= 0.0 || world_bounds.h <= 0.0 || *opacity <= 0.001 {
            return Ok(());
        }
        let scale = canvas.scale;
        let (m, size) = texture_quad_transform(
            *local_rect,
            *world_bounds,
            *world_transform,
            canvas.origin.0,
            canvas.origin.1,
            scale,
        );
        let clip = scale_clip(*clip, scale * quad_local_units(world_transform));
        let side = |buffer: &poise_scene::BufferHandle, src: Option<Rect>, size: (f32, f32)| {
            self.textures.get(&buffer.id).map(|texture| Sampled {
                texture,
                opaque: texture.opaque || buffer.opaque,
                src,
                size: (size.0 * scale, size.1 * scale),
            })
        };
        let old = side(old_buffer, *old_src_rect, *old_logical_size);
        let new = side(new_buffer, *new_src_rect, *new_logical_size);
        // A frame whose texture is gone stands in for itself on both sides: still 1:1, never
        // stretched over the clip.
        let (old, new, blend) = match (old, new) {
            (Some(o), Some(n)) => (o, n, *blend),
            (Some(o), None) => (o, o, 0.0),
            (None, Some(n)) => (n, n, 1.0),
            (None, None) => {
                return self.draw_missing(rec, canvas, m, size, colors, *opacity, clip);
            }
        };
        let edge = edge_fill_color
            .or_else(|| self.edge_colors.get(&old_buffer.id).copied())
            .unwrap_or(MISSING);
        let color = colors
            .space
            .surface_transform(color_description, *rendering_intent);
        let (radius, exponent) = clip_params(clip);
        let (old_image, old_inverted) = old.texture.rgb();
        let (new_image, new_inverted) = new.texture.rgb();
        let program = if *srgb_blend
            && (!old.opaque || !new.opaque || *opacity < 0.999 || *edge_fill_alpha > 0.001)
        {
            Program::CrossfadeFetch
        } else {
            Program::Crossfade
        };
        self.draw(
            rec,
            program,
            &quad_params(&m, size, canvas.size_f32()),
            &shaders::crossfade::Params {
                u_old_src_uv: old.texture.source_uv(old.src),
                u_old_y_inverted: old_inverted,
                u_old_opaque: i32::from(old.opaque),
                u_old_size_px: [old.size.0.max(1.0), old.size.1.max(1.0)],
                u_new_src_uv: new.texture.source_uv(new.src),
                u_new_y_inverted: new_inverted,
                u_new_opaque: i32::from(new.opaque),
                u_new_size_px: [new.size.0.max(1.0), new.size.1.max(1.0)],
                u_blend: blend.clamp(0.0, 1.0),
                u_edge_fill_color: edge_fill_texel(edge),
                u_edge_fill_alpha: edge_fill_alpha.clamp(0.0, 1.0),
                u_srgb_blend: i32::from(*srgb_blend),
                u_rect_size: [size.0, size.1],
                u_corner_radius: radius,
                u_squircle_exp: exponent,
                u_opacity: *opacity,
                u_src_tf: color.src_transfer.shader_code() as i32,
                u_power_exp: color.src_transfer.power_exponent(),
                u_decode_scale: color.decode_scale,
                u_undo_display_curve: i32::from(color.undo_display_curve),
                u_gamut_mat: color.gamut_matrix.to_cols_array(),
            },
            &[old_image, new_image],
            Vertices::Quad,
        )
    }

    /// The wallpaper, cropped to fill `dst` (physical pixels of the canvas).
    fn draw_wallpaper(
        &self,
        rec: &mut Recorder,
        canvas: Canvas,
        colors: &Colors,
        wallpaper: &Texture,
        dst: Rect,
        opacity: f32,
    ) -> Result<(), RenderError> {
        let (w, h) = (wallpaper.image.width as f32, wallpaper.image.height as f32);
        let (dw, dh) = (dst.w, dst.h);
        let aspect = dw / dh;
        let crop = if w / h > aspect {
            let cw = h * aspect;
            Rect::new((w - cw) * 0.5, 0.0, cw, h)
        } else {
            let ch = w / aspect;
            Rect::new(0.0, (h - ch) * 0.5, w, ch)
        };
        let at = Mat4::translation(dst.x, dst.y, 0.0);
        if dw < crop.w * COPY_BELOW
            && let Some(level) = self
                .pyramids
                .get(&CopyOf::Wallpaper)
                .and_then(|p| p.select((dw * w / crop.w, dh * h / crop.h)))
        {
            let uv = wallpaper.source_uv(Some(crop));
            return self.draw_linear(rec, canvas, at, (dw, dh), level, uv, opacity, None);
        }
        let mut draw = SurfaceDraw::plain(at, (dw, dh), true, srgb_to(colors));
        draw.src = Some(crop);
        draw.opacity = opacity;
        self.draw_surface(rec, canvas, wallpaper, &draw)
    }

    fn draw_cursor(
        &self,
        rec: &mut Recorder,
        graph: &RenderGraph,
        canvas: Canvas,
        colors: &Colors,
    ) -> Result<(), RenderError> {
        let CursorPlanePlan::SoftwareComposite {
            buffer,
            logical_x,
            logical_y,
            width,
            height,
            ..
        } = &graph.kms_plan.cursor
        else {
            return Ok(());
        };
        let at = Mat4::translation(
            (logical_x - canvas.origin.0) * canvas.scale,
            (logical_y - canvas.origin.1) * canvas.scale,
            0.0,
        );
        let texture = buffer.and_then(|b| self.textures.get(&b.id));
        if let Some(tex) = texture.or(self.cursor) {
            let size = ((*width).max(1) as f32, (*height).max(1) as f32);
            let draw = SurfaceDraw::plain(at, size, false, srgb_to(colors));
            return self.draw_surface(rec, canvas, tex, &draw);
        }
        self.draw_solid(
            rec,
            canvas,
            at,
            (
                (14.0 * canvas.scale).max(6.0),
                (20.0 * canvas.scale).max(8.0),
            ),
            LinearRgba::new(0.95, 0.96, 1.0, 0.92),
            1.0,
            None,
            0.0,
            Outline::default(),
        )
    }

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
    fn encode_backdrop(&self, rec: &mut Recorder, region: Rect) -> Result<(), RenderError> {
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
    fn kawase_blur(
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
    fn draw_backdrop_blur(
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
        let (radius, exponent) = clip_params(clip);
        self.draw(
            rec,
            Program::BackdropBlur,
            &quad_params(&transform, size, canvas.size_f32()),
            &shaders::backdrop_blur::Params {
                u_opacity: opacity,
                u_rect_size: [size.0, size.1],
                u_corner_radius: radius,
                u_squircle_exp: exponent,
                u_effects: [blur.brightness, blur.contrast, blur.saturation, blur.noise],
                u_blur_uv: blurred.win.uv_map(),
            },
            &[blurred.image],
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

    #[allow(clippy::too_many_arguments)]
    fn draw_liquid_glass(
        &self,
        rec: &mut Recorder,
        canvas: Canvas,
        origin: Rect,
        shapes: &[EffectShape],
        material: &LayerEffects,
        effective_alpha: f32,
        surface: Option<&Texture>,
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
        let region = limits.reached(bounds.expand(reach), reach, canvas.size);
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
        let sample = limits.clip.unwrap_or(Rect::new(0.0, 0.0, out_w, out_h));
        let params = shaders::liquid_glass::Params {
            u_output_size: [out_w, out_h],
            u_sample_box: [sample.x, sample.y, sample.right(), sample.bottom()],
            u_sharp_uv: sharp.win.uv_map(),
            u_frost_uv: frost.win.uv_map(),
            u_surface_rect: [origin.x, origin.y, origin.w, origin.h],
            u_surface_src_uv: surface.map_or([0.0; 4], |t| t.source_uv(surface_src)),
            u_has_surface_tex: i32::from(surface.is_some()),
            u_surface_y_inverted: surface.map_or(0, |t| t.rgb().1),
            u_shape_count: count as i32,
            u_shape_rects: rects,
            u_shape_radii: radii,
            u_shape_feathers: feathers,
            u_plain_blur: i32::from(!material.liquid_glass),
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
            u_dispersion: material.dispersion,
            u_samples: material.samples as i32,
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
                surface.map_or(&effects.sharp, |t| t.rgb().0),
            ],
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

fn missing_target() -> RenderError {
    RenderError::Backend("a blur or glass op without its pass".to_string())
}

fn srgb_to(colors: &Colors) -> SurfaceColorTransform {
    SurfaceColorTransform::new(
        &ColorDescription::srgb(),
        &colors.space.primaries,
        RenderingIntent::Perceptual,
    )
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

/// Copies a YUV `texture` to `dst` as RGB, still in the client's encoding.
pub(super) fn copy_rgb(
    dev: &Device,
    pipelines: &Pipelines,
    rec: &mut Recorder,
    texture: &Texture,
    dst: &Image,
) -> Result<(), RenderError> {
    let same = SurfaceColorTransform {
        src_transfer: TransferFunction::ExtendedLinear,
        gamut_matrix: Mat3::IDENTITY,
        decode_scale: 1.0,
        src_peak_ref: 1.0,
        undo_display_curve: false,
    };
    fill_with_texture(dev, pipelines, rec, texture, true, None, &same, dst)
}

/// Decodes `texture` into the linear target `dst`, which it fills.
#[allow(clippy::too_many_arguments)]
pub(super) fn decode_texture(
    dev: &Device,
    pipelines: &Pipelines,
    rec: &mut Recorder,
    texture: &Texture,
    opaque: bool,
    src: Option<Rect>,
    working: &ColorPrimaries,
    dst: &Image,
) -> Result<(), RenderError> {
    let color = SurfaceColorTransform::new(
        &ColorDescription::srgb(),
        working,
        RenderingIntent::Perceptual,
    );
    let foreign = texture.image.state.get() == ImageState::Foreign;
    if foreign {
        rec.use_image(dev, &texture.image, ImageState::Sampled);
    }
    let done = fill_with_texture(dev, pipelines, rec, texture, opaque, src, &color, dst);
    if foreign && done.is_ok() {
        rec.use_image(dev, &texture.image, ImageState::Foreign);
    } else if foreign {
        // None of this recording will run.
        texture.image.state.set(ImageState::Foreign);
    }
    done
}

#[allow(clippy::too_many_arguments)]
fn fill_with_texture(
    dev: &Device,
    pipelines: &Pipelines,
    rec: &mut Recorder,
    texture: &Texture,
    opaque: bool,
    src: Option<Rect>,
    color: &SurfaceColorTransform,
    dst: &Image,
) -> Result<(), RenderError> {
    let size = [dst.width as f32, dst.height as f32];
    rec.open(dev, dst, Load::Clear([0.0; 4]), None);
    rec.draw(
        dev,
        pipelines,
        Program::Surface,
        &quad_params(&Mat4::IDENTITY, (size[0], size[1]), size),
        &shaders::surface::Params {
            u_src_uv: texture.source_uv(src),
            u_y_inverted: i32::from(texture.y_inverted),
            u_opaque: i32::from(opaque),
            u_srgb_blend: 0,
            u_rect_size: size,
            u_corner_radius: 0.0,
            u_squircle_exp: 2.0,
            u_opacity: 1.0,
            u_src_tf: color.src_transfer.shader_code() as i32,
            u_power_exp: color.src_transfer.power_exponent(),
            u_decode_scale: color.decode_scale,
            u_undo_display_curve: 0,
            u_gamut_mat: color.gamut_matrix.to_cols_array(),
            u_fill_key: [0.0; 4],
            u_fill_key_tolerance: 0.0,
            u_fill_key_ramp: 0.0,
        },
        &[&texture.image],
        Vertices::Quad,
    )?;
    rec.close(dev);
    rec.use_image(dev, dst, ImageState::Sampled);
    Ok(())
}

/// Runs `program` over all of `dst`.
pub(super) fn fill_from<F: Block>(
    dev: &Device,
    pipelines: &Pipelines,
    rec: &mut Recorder,
    program: Program,
    frag: &F,
    src: &Image,
    dst: &Image,
) -> Result<(), RenderError> {
    rec.use_image(dev, src, ImageState::Sampled);
    rec.open(dev, dst, Load::Clear([0.0; 4]), None);
    rec.draw(
        dev,
        pipelines,
        program,
        &NoParams,
        frag,
        &[src],
        Vertices::Quad,
    )?;
    rec.close(dev);
    rec.use_image(dev, dst, ImageState::Sampled);
    Ok(())
}
