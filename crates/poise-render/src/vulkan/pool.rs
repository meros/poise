//! What an output keeps between frames: its scene, the targets of its effects and what the last
//! frame drew. The rules are the GLES renderer's (`gles/pool.rs`).

use std::cell::Cell;
use std::time::{Duration, Instant};

use ash::vk;
use poise_math::{ColorPrimaries, LinearRgba, Rect};
use poise_scene::SurfaceId;
use poise_types::WindowBlur;

use super::device::{Device, Image, ImageKind, ImageState};
use super::frame;
use super::pipelines::EFFECT_FORMAT;
use super::recorder::Recorder;
use crate::backend::RenderError;
use crate::damage::{
    DamageHistory, backdrop_need, blur_band, damage_covers_full_output, partial_backdrop_reads,
    physical_damage_rects,
};
use crate::geometry::rect_to_gl_scissor;
use crate::graph::{CursorPlanePlan, DrawOp, PassId, PassKind, RenderGraph};
use crate::memory::GpuMemory;
use crate::targets::{
    GridWindow, MAX_KAWASE_LEVELS, OutputPoolKey, RegionSize, TargetFormat, fit_region, frost_full,
    idle_since, kawase_full, region_alloc,
};

pub(super) const fn vk_format(format: TargetFormat) -> vk::Format {
    match format {
        TargetFormat::Rgba16F => vk::Format::R16G16B16A16_SFLOAT,
        TargetFormat::Rgb10A2 => vk::Format::A2B10G10R10_UNORM_PACK32,
        TargetFormat::Srgb8A8 => vk::Format::R8G8B8A8_SRGB,
        TargetFormat::Rgba8 => vk::Format::R8G8B8A8_UNORM,
    }
}

/// A target as the part of its grid over the whole output that a region needs.
#[derive(Clone, Copy)]
pub(super) struct View<'a> {
    pub image: &'a Image,
    pub win: GridWindow,
}

impl<'a> View<'a> {
    /// All of `image`, whose grid it is.
    pub fn whole(image: &'a Image) -> Self {
        let win = GridWindow::whole(size_of(image));
        Self { image, win }
    }

    /// `image` as the part of grid `full` that holds `region` of an output of `out` pixels.
    fn at(image: &'a Image, full: (i32, i32), out: (i32, i32), region: Rect) -> Self {
        let win = GridWindow::at(size_of(image), full, out, region);
        Self { image, win }
    }
}

fn size_of(image: &Image) -> (i32, i32) {
    (image.width as i32, image.height as i32)
}

/// Encoded copies of the scene and the blur pyramid, each large enough for a region ([`View`]).
pub(super) struct EffectTargets {
    pub sharp: Image,
    pub frost: Image,
    /// Only for liquid glass.
    pub frost_wide: Option<Image>,
    pub down: Vec<Image>,
    pub up: Vec<Image>,
    /// The grid of both frost copies.
    frost_full: (i32, i32),
    /// The region size, in output pixels, these were made for.
    size: (i32, i32),
}

impl EffectTargets {
    fn images(&self) -> impl Iterator<Item = &Image> {
        [&self.sharp, &self.frost]
            .into_iter()
            .chain(&self.frost_wide)
            .chain(&self.down)
            .chain(&self.up)
    }

    fn into_images(self) -> impl Iterator<Item = Image> {
        [self.sharp, self.frost]
            .into_iter()
            .chain(self.frost_wide)
            .chain(self.down)
            .chain(self.up)
    }
}

impl EffectTargets {
    pub fn sharp_view(&self, out: (i32, i32), region: Rect) -> View<'_> {
        View::at(&self.sharp, out, out, region)
    }

    /// `frost`, one of the two copies, for `region`.
    pub fn frost_view<'a>(&self, frost: &'a Image, out: (i32, i32), region: Rect) -> View<'a> {
        View::at(frost, self.frost_full, out, region)
    }

    /// Level `k` of `down` or `up`.
    pub fn level<'a>(chain: &'a [Image], k: usize, out: (i32, i32), region: Rect) -> View<'a> {
        View::at(&chain[k], kawase_full(out, k), out, region)
    }
}

/// The target of one `PassKind::OffscreenGroup`. A slot is used again by the group with the same
/// place in the next frame.
pub(super) struct GroupTarget {
    pub image: Image,
    /// The pass that draws into it in this frame.
    pub pass: Option<PassId>,
    used: Instant,
}

/// Everything an x-ray blur is made from. Buffer ids are never reused, so equal operations draw
/// equal pixels.
#[derive(Clone, Copy)]
pub(super) struct XraySource<'a> {
    pub blur: WindowBlur,
    pub below: &'a [DrawOp],
    pub output_rect: Rect,
    pub scale: f32,
    pub clear_color: LinearRgba,
    pub wallpaper: Option<u64>,
}

struct XrayKey {
    blur: WindowBlur,
    below: Vec<DrawOp>,
    output_rect: Rect,
    scale: f32,
    clear_color: LinearRgba,
    wallpaper: Option<u64>,
}

impl XrayKey {
    fn of(s: XraySource<'_>) -> Self {
        Self {
            blur: s.blur,
            below: s.below.to_vec(),
            output_rect: s.output_rect,
            scale: s.scale,
            clear_color: s.clear_color,
            wallpaper: s.wallpaper,
        }
    }

    fn is(&self, s: XraySource<'_>) -> bool {
        self.blur == s.blur
            && self.output_rect == s.output_rect
            && self.scale == s.scale
            && self.clear_color == s.clear_color
            && self.wallpaper == s.wallpaper
            && self.below == s.below
    }
}

/// The first x-ray blur of `graph`.
fn xray_source<'a>(
    graph: &'a RenderGraph,
    env: &Environment,
    scale: f32,
) -> Option<XraySource<'a>> {
    graph.passes.iter().find_map(|pass| {
        let PassKind::MainComposite { ops } = &pass.kind else {
            return None;
        };
        ops.iter().enumerate().find_map(|(i, op)| match op {
            DrawOp::XrayBlur { blur } => Some(XraySource {
                blur: *blur,
                below: &ops[..i],
                output_rect: graph.output_rect,
                scale,
                clear_color: env.clear_color,
                wallpaper: env.wallpaper,
            }),
            _ => None,
        })
    })
}

/// What a whole scene depends on beyond its damage.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Environment {
    pub clear_color: LinearRgba,
    /// Which wallpaper upload is drawn.
    pub wallpaper: Option<u64>,
    /// The working primaries, and whether the scene holds HDR content made for the display curve.
    pub space: (ColorPrimaries, bool),
    pub direct_scanout: bool,
}

/// What the last frame left in the scene.
struct Drawn {
    env: Environment,
    cursor: Option<Rect>,
}

/// The targets a frame needs.
#[derive(Default)]
struct Needs {
    blur: bool,
    wide: bool,
    xray: bool,
}

/// Which targets a frame draws with. A capture has its own: it draws other things than the screen's
/// frames of the same output, which build on what they drew before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PoolKey {
    pub output: OutputPoolKey,
    pub capture: bool,
}

pub(super) struct OutputPool {
    pub key: PoolKey,
    pub scene: Image,
    pub effects: Option<EffectTargets>,
    pub xray: Option<Image>,
    /// The scene's pixels around a damage slice, kept while a partial frame draws the slice grown
    /// by the reach of a blur, and put back outside the slice afterwards.
    pub band: Option<Image>,
    /// The region size `band` was made for.
    band_size: (i32, i32),
    /// The sizes the blur targets and the band need.
    blur_region: RegionSize,
    band_region: RegionSize,
    /// A region larger than the blur targets, seen by a draw: the next frame makes them large
    /// enough.
    missed: Cell<(i32, i32)>,
    pub groups: Vec<GroupTarget>,
    xray_key: Option<XrayKey>,
    /// `None`: the scene holds nothing a partial frame could build on.
    drawn: Option<Drawn>,
    history: DamageHistory,
    /// The windows that the last frame drew from their small copies.
    pub copies_shown: Vec<SurfaceId>,
    /// Those for whose copies it made the images.
    pub copies_next: Vec<SurfaceId>,
    /// Whether copies waited for uploads (`copies::hold_back`).
    pub copies_held: bool,
    pub last_used: Instant,
    pub last_used_frame: u64,
    blur_used: Option<Instant>,
    wide_used: Option<Instant>,
    xray_used: Option<Instant>,
    band_used: Option<Instant>,
}

impl OutputPool {
    pub fn new(dev: &Device, key: PoolKey, now: Instant, frame: u64) -> Result<Self, RenderError> {
        let scene = dev.create_image(
            key.output.width as u32,
            key.output.height as u32,
            vk_format(key.output.format),
            ImageKind::Scene,
        )?;
        Ok(Self {
            key,
            scene,
            effects: None,
            xray: None,
            band: None,
            band_size: (0, 0),
            blur_region: RegionSize::default(),
            band_region: RegionSize::default(),
            missed: Cell::new((0, 0)),
            groups: Vec::new(),
            xray_key: None,
            drawn: None,
            history: DamageHistory::default(),
            copies_shown: Vec::new(),
            copies_next: Vec::new(),
            copies_held: false,
            last_used: now,
            last_used_frame: frame,
            blur_used: None,
            wide_used: None,
            xray_used: None,
            band_used: None,
        })
    }

    /// Makes the targets `graph` needs and does not have. Images that another size replaces go to
    /// `stale`.
    pub fn ensure(
        &mut self,
        dev: &Device,
        graph: &RenderGraph,
        half_frost: bool,
        now: Instant,
        stale: &mut Vec<Image>,
    ) -> Result<(), RenderError> {
        let mut needs = Needs::default();
        for group in &mut self.groups {
            group.pass = None;
        }
        let mut slot = 0;
        for pass in &graph.passes {
            match &pass.kind {
                PassKind::BackdropBlur { xray, .. } => {
                    needs.blur = true;
                    needs.xray |= *xray;
                }
                PassKind::LiquidGlass { .. } => {
                    needs.blur = true;
                    needs.wide = true;
                }
                PassKind::OffscreenGroup { bounds, .. } if !bounds.is_empty() => {
                    let (_, _, scale) = frame::output_size(graph);
                    let size = frame::group_size(*bounds, graph.output_rect, scale);
                    self.ensure_group(dev, slot, pass.id, size, now, stale)?;
                    slot += 1;
                }
                _ => {}
            }
        }
        if needs.blur {
            self.blur_used = Some(now);
            let (_, _, scale) = frame::output_size(graph);
            let (ox, oy) = (graph.output_rect.x, graph.output_rect.y);
            let out = self.out();
            // The x-ray blur is made from the whole output.
            let need = backdrop_need(graph, ox, oy, scale, out)
                .filter(|_| !needs.xray)
                .unwrap_or(out);
            let missed = self.missed.take();
            let need = (need.0.max(missed.0), need.1.max(missed.1));
            let size = self.blur_region.size_for(need, out, now);
            self.ensure_effects(dev, half_frost, size, stale)?;
        }
        if needs.wide {
            self.wide_used = Some(now);
            let effects = self.effects.as_mut().expect("made for the blur");
            if effects.frost_wide.is_none() {
                let (w, h) = (effects.frost.width, effects.frost.height);
                effects.frost_wide =
                    Some(dev.create_image(w, h, EFFECT_FORMAT, ImageKind::Target)?);
            }
        }
        if needs.xray {
            self.xray_used = Some(now);
            if self.xray.is_none() {
                self.xray_key = None;
                self.xray = Some(dev.create_image(
                    self.scene.width,
                    self.scene.height,
                    EFFECT_FORMAT,
                    ImageKind::Target,
                )?);
            }
        }
        Ok(())
    }

    fn ensure_group(
        &mut self,
        dev: &Device,
        slot: usize,
        pass: PassId,
        (w, h): (u32, u32),
        now: Instant,
        stale: &mut Vec<Image>,
    ) -> Result<(), RenderError> {
        let make = || dev.create_image(w, h, self.scene.format, ImageKind::Scene);
        if let Some(group) = self.groups.get_mut(slot) {
            if (group.image.width, group.image.height) != (w, h) {
                stale.push(std::mem::replace(&mut group.image, make()?));
            }
            group.pass = Some(pass);
            group.used = now;
        } else {
            let image = make()?;
            self.groups.push(GroupTarget {
                image,
                pass: Some(pass),
                used: now,
            });
        }
        Ok(())
    }

    /// The targets for blurs of regions up to `size`. With `half_frost` the blurred copies have half
    /// the width and height: they hold nothing finer than the blur, and the shaders sample them by
    /// their place on the screen.
    fn ensure_effects(
        &mut self,
        dev: &Device,
        half_frost: bool,
        size: (i32, i32),
        stale: &mut Vec<Image>,
    ) -> Result<(), RenderError> {
        let out = self.out();
        let frost_full = frost_full(out, half_frost);
        if let Some(e) = &self.effects {
            if e.frost_full == frost_full && e.size == size {
                return Ok(());
            }
            stale.extend(
                self.effects
                    .take()
                    .map(EffectTargets::into_images)
                    .into_iter()
                    .flatten(),
            );
        }
        // Kept here until all are made, so an error half way frees them.
        let mut made: Vec<Image> = Vec::with_capacity(2 + 2 * MAX_KAWASE_LEVELS);
        let levels = (0..MAX_KAWASE_LEVELS).map(|i| kawase_full(out, i));
        let wanted = [(out, EFFECT_FORMAT), (frost_full, EFFECT_FORMAT)]
            .into_iter()
            .chain(
                levels
                    .clone()
                    .chain(levels)
                    .map(|full| (full, self.scene.format)),
            );
        for (full, format) in wanted {
            let (w, h) = region_alloc(size, full, out);
            match dev.create_image(w as u32, h as u32, format, ImageKind::Target) {
                Ok(image) => made.push(image),
                Err(e) => {
                    stale.append(&mut made);
                    return Err(e);
                }
            }
        }
        let up = made.split_off(2 + MAX_KAWASE_LEVELS);
        let down = made.split_off(2);
        let frost = made.pop().expect("two copies");
        let sharp = made.pop().expect("two copies");
        self.effects = Some(EffectTargets {
            sharp,
            frost,
            frost_wide: None,
            down,
            up,
            frost_full,
            size,
        });
        Ok(())
    }

    /// The band for grown slices of up to `need` output pixels.
    fn ensure_band(
        &mut self,
        dev: &Device,
        need: (i32, i32),
        now: Instant,
    ) -> Result<(), RenderError> {
        self.band_used = Some(now);
        let out = self.out();
        let size = self.band_region.size_for(need, out, now);
        if self.band_size != size
            && let Some(old) = self.band.take()
        {
            dev.retire_image(old);
        }
        if self.band.is_none() {
            let (w, h) = region_alloc(size, out, out);
            let format = self.scene.format;
            self.band = Some(dev.create_image(w as u32, h as u32, format, ImageKind::Target)?);
            self.band_size = size;
        }
        Ok(())
    }

    /// The output's size in pixels.
    pub fn out(&self) -> (i32, i32) {
        size_of(&self.scene)
    }

    /// `region` (output pixels from the top left) cut to what the blur targets hold. A frame makes
    /// them large enough for all it draws; a region that is larger keeps the part around its
    /// middle, and the next frame makes them larger.
    pub fn fit(&self, region: Rect) -> Rect {
        let size = self.effects.as_ref().map_or((0, 0), |e| e.size);
        let (fitted, whole) = fit_region(region, size, self.out());
        if !whole {
            let missed = self.missed.get();
            self.missed.set((
                missed.0.max(region.w.ceil() as i32),
                missed.1.max(region.h.ceil() as i32),
            ));
            tracing::debug!(?region, ?size, "a blur region is larger than its targets");
        }
        fitted
    }

    /// The band as the part of the scene that holds `grown`.
    pub fn band_view(&self, grown: Rect) -> Option<View<'_>> {
        let out = self.out();
        self.band
            .as_ref()
            .map(|band| View::at(band, out, out, grown))
    }

    /// A blur writes only the region it needs and may sample a little beyond it, so new targets
    /// start cleared.
    pub fn clear_new(&self, dev: &Device, rec: &mut Recorder) {
        let effects = self.effects.iter().flat_map(EffectTargets::images);
        for image in effects.chain(&self.xray) {
            if image.state.get() == ImageState::Undefined {
                rec.clear(dev, image);
            }
        }
    }

    /// Decides what a frame draws again, and makes the band's target when it needs one.
    pub fn plan(
        &mut self,
        dev: &Device,
        graph: &RenderGraph,
        env: Environment,
        redraw: Redraw,
        has_texture: impl Fn(u64) -> bool,
        now: Instant,
    ) -> Result<FramePlan, RenderError> {
        let (_, _, scale) = frame::output_size(graph);
        let (w, h) = (self.key.output.width, self.key.output.height);
        let all = Rect::new(0.0, 0.0, w as f32, h as f32);
        let origin = (graph.output_rect.x, graph.output_rect.y);
        let mut damage =
            physical_damage_rects(&graph.expanded_damage, graph.output_rect, scale, w, h);
        let cursor = cursor_rect(graph, scale);
        let last = self.drawn.as_ref();
        for rect in [last.and_then(|d| d.cursor), cursor].into_iter().flatten() {
            damage.extend(rect.expand(2.0).intersection(all));
        }

        let source = self
            .xray
            .is_some()
            .then(|| xray_source(graph, &env, scale))
            .flatten();
        let draw_xray =
            source.is_some_and(|s| !self.xray_key.as_ref().is_some_and(|key| key.is(s)));
        // An x-ray blur is made from everything below the windows, not from a slice of it.
        let full = redraw == Redraw::All
            || draw_xray
            || last.is_none_or(|d| d.env != env)
            || damage_covers_full_output(&damage, w, h);
        let xray = source.map(|s| XrayPlan {
            draw: draw_xray,
            // Without one of the pictures below, the next frame draws it again.
            key: (draw_xray && s.below.iter().all(|op| complete(op, &has_texture)))
                .then(|| XrayKey::of(s)),
        });

        let mut slices = Vec::new();
        if full {
            slices.push(Slice {
                area: None,
                inner: None,
            });
        } else {
            let reads = partial_backdrop_reads(graph, origin.0, origin.1, scale);
            for rect in &damage {
                let slice = match blur_band(*rect, &reads, w, h) {
                    Some((inner, grown)) => Slice {
                        area: Some(grown),
                        inner: Some(inner),
                    },
                    None => Slice {
                        area: Some(*rect),
                        inner: None,
                    },
                };
                if slice
                    .area
                    .is_some_and(|r| rect_to_gl_scissor(r, w, h, false).is_some())
                {
                    slices.push(slice);
                }
            }
        }
        let grown = slices.iter().filter(|s| s.inner.is_some());
        let need = grown.filter_map(|s| s.area).fold((0, 0), |n, r| {
            (n.0.max(r.w.ceil() as i32), n.1.max(r.h.ceil() as i32))
        });
        if need != (0, 0) {
            self.ensure_band(dev, need, now)?;
        }

        let age = match redraw {
            Redraw::All => 0,
            Redraw::Damage { buffer_age } => buffer_age,
        };
        let present = self
            .history
            .present_damage(&damage, age, full)
            .filter(|rects| !damage_covers_full_output(rects, w, h));
        Ok(FramePlan {
            partial: !full && !damage.is_empty(),
            slices,
            present,
            xray,
            damage: if full { vec![all] } else { damage },
            drawn: Drawn { env, cursor },
        })
    }

    /// The frame of `plan` is in the scene.
    pub fn finish(&mut self, plan: FramePlan) {
        self.drawn = Some(plan.drawn);
        self.history.push(plan.damage);
        if let Some(xray) = plan.xray
            && xray.draw
        {
            self.xray_key = xray.key;
        }
    }

    /// Frees what no frame has needed for `after`.
    pub fn release_idle(&mut self, now: Instant, after: Duration, freed: &mut Vec<Image>) {
        if idle_since(self.blur_used, now, after) {
            self.blur_region.reset();
            freed.extend(
                self.effects
                    .take()
                    .map(EffectTargets::into_images)
                    .into_iter()
                    .flatten(),
            );
        } else if idle_since(self.wide_used, now, after) {
            freed.extend(self.effects.as_mut().and_then(|e| e.frost_wide.take()));
        }
        if idle_since(self.xray_used, now, after) {
            freed.extend(self.xray.take());
            self.xray_key = None;
        }
        if idle_since(self.band_used, now, after) {
            freed.extend(self.band.take());
            self.band_region.reset();
        }
        while self
            .groups
            .last()
            .is_some_and(|g| idle_since(Some(g.used), now, after))
        {
            freed.extend(self.groups.pop().map(|g| g.image));
        }
    }

    pub fn add_to(&self, memory: &mut GpuMemory) {
        let one = |image: &Option<Image>| image.as_ref().map_or(0, Image::bytes);
        let all = |images: &[Image]| images.iter().map(Image::bytes).sum::<u64>();
        memory.scene += self.scene.bytes();
        if let Some(e) = &self.effects {
            memory.glass += e.sharp.bytes() + e.frost.bytes() + one(&e.frost_wide);
            memory.blur_pyramid += all(&e.down) + all(&e.up);
        }
        memory.xray += one(&self.xray);
        memory.band_save += one(&self.band);
        memory.group += self.groups.iter().map(|g| g.image.bytes()).sum::<u64>();
    }

    pub fn into_images(self) -> impl Iterator<Item = Image> {
        [self.scene]
            .into_iter()
            .chain(
                self.effects
                    .into_iter()
                    .flat_map(EffectTargets::into_images),
            )
            .chain(self.xray)
            .chain(self.band)
            .chain(self.groups.into_iter().map(|g| g.image))
    }
}

/// How much of the output a frame draws again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Redraw {
    All,
    /// The graph's damage. The target holds the frame drawn `buffer_age` frames ago, or nothing
    /// usable for 0.
    Damage {
        buffer_age: u8,
    },
}

/// One piece of the scene to draw, in output pixels from the top left.
pub(super) struct Slice {
    /// `None`: the whole output.
    pub area: Option<Rect>,
    /// The part of `area` that changes; the rest is drawn only for a blur to read, and put back.
    pub inner: Option<Rect>,
}

struct XrayPlan {
    draw: bool,
    key: Option<XrayKey>,
}

pub(super) struct FramePlan {
    pub partial: bool,
    pub slices: Vec<Slice>,
    /// What the last pass writes to the target; `None`: everything.
    pub present: Option<Vec<Rect>>,
    xray: Option<XrayPlan>,
    damage: Vec<Rect>,
    drawn: Drawn,
}

impl FramePlan {
    /// Whether the x-ray blur is made again; `None` when the frame has none.
    pub fn draws_xray(&self) -> Option<bool> {
        self.xray.as_ref().map(|x| x.draw)
    }
}

/// Whether every picture `op` shows is there.
fn complete(op: &DrawOp, has_texture: &impl Fn(u64) -> bool) -> bool {
    match op {
        DrawOp::Surface { buffer, .. } => has_texture(buffer.id),
        DrawOp::CrossfadeSurface {
            old_buffer,
            new_buffer,
            ..
        } => has_texture(old_buffer.id) && has_texture(new_buffer.id),
        _ => true,
    }
}

/// Where a cursor that no plane shows is, in output pixels.
fn cursor_rect(graph: &RenderGraph, scale: f32) -> Option<Rect> {
    let CursorPlanePlan::SoftwareComposite {
        logical_x,
        logical_y,
        width,
        height,
        ..
    } = graph.kms_plan.cursor
    else {
        return None;
    };
    Some(Rect::new(
        (logical_x - graph.output_rect.x) * scale,
        (logical_y - graph.output_rect.y) * scale,
        width.max(1) as f32,
        height.max(1) as f32,
    ))
}
