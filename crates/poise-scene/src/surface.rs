//! What the scene knows of a client's surface: its buffer, its regions and its last good picture.

use std::collections::{BTreeMap, HashMap};

use poise_math::{ColorDescription, LinearRgba, Point, Rect, RenderingIntent, Srgba};
use serde::{Deserialize, Serialize};

/// Stable compositor-internal identifier for a Wayland `wl_surface` (or virtual source).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SurfaceId(pub u64);

/// Backend-agnostic handle to an uploaded GPU texture or shm buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BufferHandle {
    pub id: u64,
    pub width: u32,
    pub height: u32,
    pub opaque: bool,
    pub generation: u64,
}

/// Protocol limit from `wlrfx-background-effect-shape-v1`.
pub const MAX_EFFECT_SHAPES: usize = 16;

/// One rounded rectangle in surface-local logical coordinates (`wlrfx-background-effect-shape-v1` v1/v2).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct EffectShape {
    pub rect: Rect,
    /// Corner radii clockwise from top-left: `[tl, tr, br, bl]`.
    pub radii: [f32; 4],
    /// Soft edge distance in surface-local logical pixels (`0.0` = hard edge; v2 feathered shapes).
    pub feather: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectShapeDecodeError {
    InvalidShapes,
    TooManyShapes,
}

/// Decode a `wl_array` of `wl_fixed_t` (24.8 signed i32, host endianness) from
/// `wlrfx_background_effect_shape_v1::{set_shapes, set_feathered_shapes}`.
pub fn decode_wl_fixed_shapes(
    bytes: &[u8],
    feathered: bool,
) -> Result<Vec<EffectShape>, EffectShapeDecodeError> {
    let words_per_shape = if feathered { 9 } else { 8 };
    let stride = words_per_shape * 4;
    if bytes.len() % stride != 0 {
        return Err(EffectShapeDecodeError::InvalidShapes);
    }
    let count = bytes.len() / stride;
    if count > MAX_EFFECT_SHAPES {
        return Err(EffectShapeDecodeError::TooManyShapes);
    }

    let mut out = Vec::with_capacity(count);
    for chunk in bytes.chunks_exact(stride) {
        let word = |idx: usize| -> f32 {
            let off = idx * 4;
            let raw =
                i32::from_ne_bytes([chunk[off], chunk[off + 1], chunk[off + 2], chunk[off + 3]]);
            (raw as f32) / 256.0
        };
        let x = word(0);
        let y = word(1);
        let w = word(2);
        let h = word(3);
        let r_tl = word(4);
        let r_tr = word(5);
        let r_br = word(6);
        let r_bl = word(7);
        let feather = if feathered { word(8) } else { 0.0 };

        if w <= 0.0
            || h <= 0.0
            || r_tl < 0.0
            || r_tr < 0.0
            || r_br < 0.0
            || r_bl < 0.0
            || feather < 0.0
        {
            return Err(EffectShapeDecodeError::InvalidShapes);
        }
        let max_r = w.min(h) * 0.5;
        out.push(EffectShape {
            rect: Rect::new(x, y, w, h),
            radii: [
                r_tl.min(max_r),
                r_tr.min(max_r),
                r_br.min(max_r),
                r_bl.min(max_r),
            ],
            feather,
        });
    }
    Ok(out)
}

/// Encode `EffectShape`s into a `wl_array` of host-endian `wl_fixed_t` values.
#[must_use]
pub fn encode_wl_fixed_shapes(shapes: &[EffectShape], feathered: bool) -> Vec<u8> {
    let words = if feathered { 9 } else { 8 };
    let mut out = Vec::with_capacity(shapes.len() * words * 4);
    let to_fixed = |v: f32| ((v * 256.0).round() as i32).to_ne_bytes();
    for s in shapes {
        for v in [
            s.rect.x, s.rect.y, s.rect.w, s.rect.h, s.radii[0], s.radii[1], s.radii[2], s.radii[3],
        ] {
            out.extend_from_slice(&to_fixed(v));
        }
        if feathered {
            out.extend_from_slice(&to_fixed(s.feather));
        }
    }
    out
}

/// Double-buffered background-effect shape state attached to a `wl_surface`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub enum SurfaceEffectShapeState {
    /// No `wlrfx_background_effect_shape_v1` active: compositor uses surface bounds/alpha.
    #[default]
    Unset,
    /// Client supplied explicit shapes (an empty `Vec` explicitly disables background effects).
    Explicit(Vec<EffectShape>),
}

/// Single boolean add/subtract operation inside a Wayland `wl_region`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum InputRegionOp {
    Add(Rect),
    Subtract(Rect),
}

/// Double-buffered input region (`wl_surface.set_input_region`) in surface-local logical coordinates.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub enum InputRegion {
    /// No custom input region set (default Wayland semantics: entire surface accepts input).
    #[default]
    Infinite,
    /// Explicit sequence of Add/Subtract rectangles (an empty list passes all input through).
    Ops(Vec<InputRegionOp>),
}

impl InputRegion {
    #[must_use]
    pub fn from_rects(rects: Vec<Rect>) -> Self {
        Self::Ops(rects.into_iter().map(InputRegionOp::Add).collect())
    }

    #[must_use]
    pub fn contains(&self, p: Point) -> bool {
        match self {
            Self::Infinite => true,
            Self::Ops(ops) => {
                let mut inside = false;
                for op in ops {
                    match *op {
                        InputRegionOp::Add(r) if r.contains(p) => inside = true,
                        InputRegionOp::Subtract(r) if r.contains(p) => inside = false,
                        _ => {}
                    }
                }
                inside
            }
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        matches!(self, Self::Ops(ops) if !ops.iter().any(|o| matches!(o, InputRegionOp::Add(_))))
    }
}

/// Pre-resize snapshot captured when a window begins a resize crossfade animation
/// (SwayFX PR #48 / PR #54).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ResizeSnapshot {
    pub buffer: BufferHandle,
    /// Full content crop of `buffer` in buffer pixels (`window_geometry` / `wp_viewporter`).
    pub src_rect: Option<Rect>,
    /// Logical `(width, height)` of the captured content at native 1:1 pixels.
    pub logical_size: (f32, f32),
    /// Dominant linear-light color sampled from a thin strip inside the right & bottom edges of
    /// the pre-resize frame, used to fill newly exposed unpainted overhang during grow animations.
    pub edge_color: Option<LinearRgba>,
    /// Surface commit count when this snapshot was captured (tracks post-resize frame commits).
    pub commit_count: u64,
}

/// The most common colour in a thin strip just inside the right and bottom edges of a frame, so
/// that text and icons at the border are outvoted (SwayFX PR #54, `swayfx-resize-fill.patch`).
///
/// `pixel(x, y)` gives a pixel as clients send it: sRGB-encoded RGBA, premultiplied. The result is
/// linear with straight alpha. A clear edge gives a clear colour. `None` for a frame too small to
/// have a strip.
#[must_use]
pub fn dominant_edge_color(
    width: u32,
    height: u32,
    pixel: impl Fn(usize, usize) -> [u8; 4],
) -> Option<LinearRgba> {
    let (w, h) = (width as usize, height as usize);
    if w < 4 || h < 4 {
        return None;
    }
    // Inset by up to 2 px so that borders and their anti-aliasing have no vote.
    let inset = 2usize.min(w / 4).min(h / 4);
    let strip = 6usize;
    // At most about 1200 samples, bucketed by 5 bits a channel: one sort of a flat list, not a
    // tree node per colour (a BTreeMap was 2.6 % of an open frame at 40 windows).
    let mut samples: Vec<(u32, [u8; 4])> = Vec::with_capacity(1280);
    let mut sample = |x: usize, y: usize| {
        let px = pixel(x, y);
        let key = px.iter().fold(0, |k, &c| (k << 5) | u32::from(c >> 3));
        samples.push((key, px));
    };
    let y_step = (h / 48).max(1);
    let x_step = (w / 48).max(1);
    let rx_end = w - inset;
    let rx_start = rx_end.saturating_sub(strip).max(inset);
    for y in (inset..h - inset).step_by(y_step) {
        for x in rx_start..rx_end {
            sample(x, y);
        }
    }
    let by_end = h - inset;
    let by_start = by_end.saturating_sub(strip).max(inset);
    for y in by_start..by_end {
        for x in (inset..w - inset).step_by(x_step) {
            sample(x, y);
        }
    }

    // The fullest bucket; of equally full ones the one with the highest key.
    samples.sort_unstable_by_key(|&(key, _)| key);
    let best = samples
        .chunk_by(|a, b| a.0 == b.0)
        .max_by_key(|run| run.len())?;
    let sum = best.iter().fold([0u32; 4], |mut sum, (_, px)| {
        for (s, &c) in sum.iter_mut().zip(px) {
            *s += u32::from(c);
        }
        sum
    });
    if sum[3] == 0 {
        return Some(LinearRgba::new(0.0, 0.0, 0.0, 0.0));
    }
    let straight = |c: u32| (c as f32 / sum[3] as f32).min(1.0);
    let alpha = sum[3] as f32 / (best.len() as f32 * 255.0);
    Some(Srgba::new(straight(sum[0]), straight(sum[1]), straight(sum[2]), alpha).to_linear())
}

/// [`dominant_edge_color`] of a tightly packed RGBA8 buffer.
#[must_use]
pub fn sample_dominant_edge_color(rgba: &[u8], width: u32, height: u32) -> Option<LinearRgba> {
    let w = width as usize;
    if rgba.len() < w * height as usize * 4 {
        return None;
    }
    dominant_edge_color(width, height, |x, y| {
        let i = (y * w + x) * 4;
        [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
    })
}

/// How a commit places its buffer on its surface: without it a buffer says nothing about the size
/// its client drew it for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BufferPlacement {
    /// Optional `wp_viewporter` source crop rectangle in surface/buffer coordinates.
    pub viewport_src: Option<Rect>,
    /// Optional `wp_viewporter` destination logical size `(width, height)`.
    pub viewport_dst: Option<(f32, f32)>,
    /// Integer `wl_surface.set_buffer_scale` (default `1`).
    pub buffer_scale: i32,
    /// `xdg_surface.set_window_geometry`, in surface-local logical coordinates.
    pub window_geometry: Option<Rect>,
}

impl BufferPlacement {
    /// Surface-local position shown at the top-left corner of the surface's scene node.
    #[must_use]
    pub fn content_offset(&self) -> Point {
        self.window_geometry.map_or(Point::ZERO, |g| g.origin())
    }

    /// Logical surface size in surface-local coordinates (after `buffer_scale` and `wp_viewporter`).
    #[must_use]
    pub fn logical_size(&self, buffer: BufferHandle) -> (f32, f32) {
        let scale = self.buffer_scale.max(1) as f32;
        if let Some((w, h)) = self.viewport_dst {
            (w.max(0.0), h.max(0.0))
        } else if let Some(src) = self.viewport_src {
            (src.w.max(0.0), src.h.max(0.0))
        } else {
            (buffer.width as f32 / scale, buffer.height as f32 / scale)
        }
    }

    /// Visible window region in surface-local logical coordinates (`window_geometry` clamped to
    /// the logical surface, or the whole surface when unset).
    #[must_use]
    pub fn content_bounds(&self, buffer: BufferHandle) -> Rect {
        let (w, h) = self.logical_size(buffer);
        let Some(geo) = self.window_geometry else {
            return Rect::new(0.0, 0.0, w, h);
        };
        let x0 = geo.x.clamp(0.0, w);
        let y0 = geo.y.clamp(0.0, h);
        let x1 = geo.right().clamp(0.0, w);
        let y1 = geo.bottom().clamp(0.0, h);
        if x1 <= x0 || y1 <= y0 {
            return Rect::new(0.0, 0.0, w, h);
        }
        Rect::new(x0, y0, x1 - x0, y1 - y0)
    }

    /// Part of `buffer` to sample, in buffer pixels: the viewport source cropped to the window
    /// geometry. `None` means the whole buffer.
    #[must_use]
    pub fn sample_rect(&self, buffer: BufferHandle) -> Option<Rect> {
        let scale = self.buffer_scale.max(1) as f32;
        let viewport = self
            .viewport_src
            .map(|v| Rect::new(v.x * scale, v.y * scale, v.w * scale, v.h * scale));
        let Some(geo) = self.window_geometry else {
            return viewport;
        };
        let full = viewport
            .unwrap_or_else(|| Rect::new(0.0, 0.0, buffer.width as f32, buffer.height as f32));
        // Logical surface size, which the geometry is relative to.
        let (w, h) = self
            .viewport_dst
            .unwrap_or((full.w / scale, full.h / scale));
        let x0 = geo.x.clamp(0.0, w);
        let y0 = geo.y.clamp(0.0, h);
        let x1 = geo.right().clamp(0.0, w);
        let y1 = geo.bottom().clamp(0.0, h);
        if x1 <= x0 || y1 <= y0 {
            return viewport;
        }
        let (sx, sy) = (full.w / w, full.h / h);
        Some(Rect::new(
            full.x + x0 * sx,
            full.y + y0 * sy,
            (x1 - x0) * sx,
            (y1 - y0) * sy,
        ))
    }

    /// Buffer crop and drawn logical size for a surface presented at 1:1 logical pixels inside
    /// `max_size`. Oversized surfaces (e.g. a client enforcing a `min_size` larger than its tile)
    /// are cropped instead of squashed; undersized surfaces keep their natural size instead of
    /// stretching.
    #[must_use]
    pub fn clipped_sample(
        &self,
        buffer: BufferHandle,
        max_size: (f32, f32),
    ) -> (Option<Rect>, (f32, f32)) {
        let scale = self.buffer_scale.max(1) as f32;
        let viewport = self
            .viewport_src
            .map(|v| Rect::new(v.x * scale, v.y * scale, v.w * scale, v.h * scale));
        let full = viewport
            .unwrap_or_else(|| Rect::new(0.0, 0.0, buffer.width as f32, buffer.height as f32));
        let (surf_w, surf_h) = self
            .viewport_dst
            .unwrap_or((full.w / scale, full.h / scale));
        if surf_w <= 0.0 || surf_h <= 0.0 {
            return (viewport, (0.0, 0.0));
        }
        let content = self.content_bounds(buffer);
        let draw_w = content.w.min(max_size.0.max(0.0));
        let draw_h = content.h.min(max_size.1.max(0.0));
        if draw_w <= 0.0 || draw_h <= 0.0 {
            return (viewport, (0.0, 0.0));
        }
        let covers_whole_surface = content.x <= 0.0
            && content.y <= 0.0
            && (draw_w - surf_w).abs() < 0.01
            && (draw_h - surf_h).abs() < 0.01;
        if covers_whole_surface {
            return (viewport, (draw_w, draw_h));
        }
        let (sx, sy) = (full.w / surf_w, full.h / surf_h);
        let crop = Rect::new(
            full.x + content.x * sx,
            full.y + content.y * sy,
            draw_w * sx,
            draw_h * sy,
        );
        (Some(crop), (draw_w, draw_h))
    }
}

/// Central entry representing a Wayland surface's live buffer plus frozen last-good-frame,
/// `wp_alpha_modifier_v1` multiplier, `wlrfx_background_effect_shape_v1` shapes,
/// `wp_viewporter` crop/destination, and `wl_surface.set_input_region`.
#[derive(Debug, Clone, PartialEq)]
pub struct SurfaceSource {
    pub id: SurfaceId,
    pub live_buffer: Option<BufferHandle>,
    /// Retained last valid frame so resizing, minimized, or off-workspace clones never render blank.
    pub frozen_snapshot: Option<BufferHandle>,
    /// `frozen_snapshot` is held on purpose (a window waiting for a configure, a closing ghost)
    /// instead of following each commit. Unpinned, it follows: a snapshot left on an old frame
    /// keeps that client buffer from ever being released.
    pub snapshot_pinned: bool,
    /// The placement `frozen_snapshot` was committed with, while it is an older frame than the
    /// latest commit may be. `None` while the snapshot follows each commit.
    pub frozen_placement: Option<BufferPlacement>,
    /// Pre-resize snapshot retained across an active resize crossfade animation.
    pub resize_snapshot: Option<ResizeSnapshot>,
    /// Dominant edge color of the latest committed frame (when sampled from CPU pixels).
    pub edge_color: Option<LinearRgba>,
    /// Monotonic counter incremented on every non-empty buffer commit.
    pub commit_count: u64,
    pub subsurfaces: Vec<SurfaceId>,
    pub pending_damage: Vec<Rect>,
    /// Surface-wide alpha multiplier from `wp_alpha_modifier_v1` in `[0.0, 1.0]`.
    pub alpha_multiplier: f32,
    /// Exact rounded/feathered background-effect shapes from `wlrfx_background_effect_shape_v1`.
    pub effect_shape: SurfaceEffectShapeState,
    /// Optional `wlr-layer-shell` namespace (used to look up `layer_effects` glass materials).
    pub layer_namespace: Option<String>,
    /// Input hit-test region in surface-local logical coordinates (`wl_surface.set_input_region`).
    pub input_region: InputRegion,
    /// Where the client promises opaque pixels (`wl_surface.set_opaque_region`), surface-local.
    pub opaque_region: Vec<InputRegionOp>,
    /// Optional `wp_viewporter` source crop rectangle in surface/buffer coordinates.
    pub viewport_src: Option<Rect>,
    /// Optional `wp_viewporter` destination logical size `(width, height)`.
    pub viewport_dst: Option<(f32, f32)>,
    /// Integer `wl_surface.set_buffer_scale` (default `1`).
    pub buffer_scale: i32,
    /// `xdg_surface.set_window_geometry` of a toplevel in surface-local logical coordinates: the
    /// window without the shadow margins a client draws around itself. Only this part is shown.
    pub window_geometry: Option<Rect>,
    /// Committed `wp-color-management-v1` image description (`None` = default sRGB).
    pub color_description: Option<ColorDescription>,
    /// Committed `wp-color-management-v1` rendering intent (default `Perceptual`).
    pub rendering_intent: RenderingIntent,
}

impl SurfaceSource {
    #[must_use]
    pub fn new(id: SurfaceId) -> Self {
        Self {
            id,
            live_buffer: None,
            frozen_snapshot: None,
            snapshot_pinned: false,
            frozen_placement: None,
            resize_snapshot: None,
            edge_color: None,
            commit_count: 0,
            subsurfaces: Vec::new(),
            pending_damage: Vec::new(),
            alpha_multiplier: 1.0,
            effect_shape: SurfaceEffectShapeState::Unset,
            layer_namespace: None,
            input_region: InputRegion::Infinite,
            opaque_region: Vec::new(),
            viewport_src: None,
            viewport_dst: None,
            buffer_scale: 1,
            window_geometry: None,
            color_description: None,
            rendering_intent: RenderingIntent::Perceptual,
        }
    }

    /// Effective `ColorDescription` for rendering (defaults to standard SDR sRGB when unset).
    #[must_use]
    pub fn effective_color_description(&self) -> ColorDescription {
        self.color_description
            .clone()
            .unwrap_or_else(ColorDescription::srgb)
    }

    /// How the latest commit places its buffer.
    #[must_use]
    pub const fn placement(&self) -> BufferPlacement {
        BufferPlacement {
            viewport_src: self.viewport_src,
            viewport_dst: self.viewport_dst,
            buffer_scale: self.buffer_scale,
            window_geometry: self.window_geometry,
        }
    }

    /// The buffer to sample ([`Self::effective_buffer`]) with the placement it was committed
    /// with. What is drawn takes its size from here: a held frame drawn with the placement of a
    /// newer commit would be stretched.
    #[must_use]
    pub fn shown(&self, use_frozen_snapshot: bool) -> Option<(BufferHandle, BufferPlacement)> {
        let frozen = || {
            self.frozen_snapshot
                .map(|b| (b, self.frozen_placement.unwrap_or_else(|| self.placement())))
        };
        let live = || self.live_buffer.map(|b| (b, self.placement()));
        if use_frozen_snapshot {
            frozen().or_else(live)
        } else {
            live().or_else(frozen)
        }
    }

    /// [`BufferPlacement::content_offset`] of the latest commit.
    #[must_use]
    pub fn content_offset(&self) -> Point {
        self.placement().content_offset()
    }

    /// [`BufferPlacement::content_bounds`] of the latest commit.
    #[must_use]
    pub fn content_bounds(&self, buffer: BufferHandle) -> Rect {
        self.placement().content_bounds(buffer)
    }

    /// Whether something behind the window can show through it: it has content, and neither the
    /// buffer's format nor the client's opaque region covers the part on screen.
    #[must_use]
    pub fn is_translucent(&self) -> bool {
        let Some(buffer) = self.effective_buffer(false) else {
            return false;
        };
        if self.alpha_multiplier < 0.999 {
            return true;
        }
        if buffer.opaque {
            return false;
        }
        let scale = self.buffer_scale.max(1) as f32;
        let shown = self.window_geometry.unwrap_or_else(|| {
            let (w, h) = self
                .viewport_dst
                .or(self.viewport_src.map(|v| (v.w, v.h)))
                .unwrap_or((buffer.width as f32 / scale, buffer.height as f32 / scale));
            Rect::new(0.0, 0.0, w, h)
        });
        let mut uncovered = vec![shown];
        for op in &self.opaque_region {
            match *op {
                InputRegionOp::Add(r) => {
                    uncovered = uncovered.iter().flat_map(|u| cut(*u, r)).collect();
                }
                InputRegionOp::Subtract(r) => uncovered.extend(shown.intersection(r)),
            }
        }
        !uncovered.is_empty()
    }

    /// Resolve which buffer should be sampled.
    ///
    /// - When `use_frozen_snapshot` is true (e.g. async configure transition), prefers `frozen_snapshot`
    ///   and falls back to `live_buffer`.
    /// - Otherwise prefers `live_buffer`, falling back to `frozen_snapshot` (last-good-frame retention)
    ///   so temporarily detached/unmapped surfaces never flash blank.
    #[must_use]
    pub fn effective_buffer(&self, use_frozen_snapshot: bool) -> Option<BufferHandle> {
        if use_frozen_snapshot {
            self.frozen_snapshot.or(self.live_buffer)
        } else {
            self.live_buffer.or(self.frozen_snapshot)
        }
    }

    #[must_use]
    pub fn has_subsurfaces(&self) -> bool {
        !self.subsurfaces.is_empty()
    }
}

/// `rect` without `hole`, in up to four pieces.
fn cut(rect: Rect, hole: Rect) -> Vec<Rect> {
    let Some(h) = rect.intersection(hole) else {
        return vec![rect];
    };
    [
        Rect::new(rect.x, rect.y, rect.w, h.y - rect.y),
        Rect::new(rect.x, h.bottom(), rect.w, rect.bottom() - h.bottom()),
        Rect::new(rect.x, h.y, h.x - rect.x, h.h),
        Rect::new(h.right(), h.y, rect.right() - h.right(), h.h),
    ]
    .into_iter()
    .filter(|r| !r.is_empty())
    .collect()
}

/// Central registry of all `SurfaceSource`s for zero-copy multi-instancing (`CloneNode`).
#[derive(Debug, Default, Clone)]
pub struct SurfaceStore {
    next_id: u64,
    generation: u64,
    sources: BTreeMap<SurfaceId, SurfaceSource>,
    /// The generation at which each surface last changed: the scene reuses what it resolved of a
    /// node while its surface stays the same.
    revs: HashMap<SurfaceId, u64, std::hash::BuildHasherDefault<crate::fingerprint::Fingerprint>>,
}

impl SurfaceStore {
    #[must_use]
    pub fn new() -> Self {
        Self {
            next_id: 1,
            generation: 0,
            sources: BTreeMap::new(),
            revs: HashMap::default(),
        }
    }

    /// Monotonic generation counter incremented whenever any surface source mutates.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    #[inline]
    fn bump(&mut self, id: SurfaceId) {
        self.generation = self.generation.wrapping_add(1);
        self.revs.insert(id, self.generation);
    }

    /// The generation at which surface `id` last changed, `0` when it never did.
    #[must_use]
    pub fn rev(&self, id: SurfaceId) -> u64 {
        self.revs.get(&id).copied().unwrap_or(0)
    }

    pub fn create_surface(&mut self) -> SurfaceId {
        let id = SurfaceId(self.next_id);
        self.next_id += 1;
        self.sources.insert(id, SurfaceSource::new(id));
        self.bump(id);
        id
    }

    pub fn insert_with_id(&mut self, id: SurfaceId) {
        self.next_id = self.next_id.max(id.0.saturating_add(1));
        if let std::collections::btree_map::Entry::Vacant(slot) = self.sources.entry(id) {
            slot.insert(SurfaceSource::new(id));
            self.bump(id);
        }
    }

    /// A copy of what surface `id` shows, under an id of its own that no client can change.
    /// `None` when it shows nothing.
    pub fn copy_picture(&mut self, id: SurfaceId) -> Option<SurfaceId> {
        let mut picture = self.sources.get(&id)?.clone();
        picture.effective_buffer(false)?;
        let copy = SurfaceId(self.next_id);
        self.next_id += 1;
        picture.id = copy;
        self.sources.insert(copy, picture);
        self.bump(copy);
        Some(copy)
    }

    pub fn remove(&mut self, id: SurfaceId) -> Option<SurfaceSource> {
        let removed = self.sources.remove(&id);
        if removed.is_some() {
            self.bump(id);
        }
        removed
    }

    #[must_use]
    pub fn get(&self, id: SurfaceId) -> Option<&SurfaceSource> {
        self.sources.get(&id)
    }

    /// Surfaces their client made fully transparent with `wp_alpha_modifier_v1`.
    pub fn transparent_ids(&self) -> impl Iterator<Item = SurfaceId> + '_ {
        self.sources
            .values()
            .filter(|s| s.alpha_multiplier <= 0.001)
            .map(|s| s.id)
    }

    pub fn get_mut(&mut self, id: SurfaceId) -> Option<&mut SurfaceSource> {
        self.bump(id);
        self.sources.get_mut(&id)
    }

    /// Commit a new buffer for `id`.
    ///
    /// Moves `frozen_snapshot` to `buffer` unless a freeze pinned an older frame, or keeps the
    /// previous live buffer as the snapshot when `buffer` is `None`.
    pub fn commit_buffer(
        &mut self,
        id: SurfaceId,
        buffer: Option<BufferHandle>,
        damage: Vec<Rect>,
    ) {
        let entry = self
            .sources
            .entry(id)
            .or_insert_with(|| SurfaceSource::new(id));
        if let Some(buf) = buffer {
            if !entry.snapshot_pinned || entry.frozen_snapshot.is_none() {
                entry.frozen_snapshot = Some(buf);
                entry.frozen_placement = None;
            }
            entry.live_buffer = Some(buf);
            entry.commit_count = entry.commit_count.saturating_add(1);
        } else if entry.live_buffer.is_some() {
            // Surface temporarily unmapped: keep last-good-frame in frozen_snapshot.
            entry.frozen_snapshot = entry.live_buffer;
            entry.frozen_placement = Some(entry.placement());
            entry.live_buffer = None;
        }
        entry.pending_damage.extend(damage);
        self.bump(id);
    }

    /// Explicitly freeze the current live frame as the transition snapshot (before async resize).
    pub fn freeze_current_frame(&mut self, id: SurfaceId) {
        if let Some(entry) = self.sources.get_mut(&id)
            && entry.live_buffer.is_some()
        {
            entry.snapshot_pinned = true;
            let placement = Some(entry.placement());
            if entry.frozen_snapshot != entry.live_buffer || entry.frozen_placement != placement {
                entry.frozen_snapshot = entry.live_buffer;
                entry.frozen_placement = placement;
                self.bump(id);
            }
        }
    }

    /// Refresh `frozen_snapshot` to match `live_buffer` once an async configure commits.
    pub fn sync_snapshot_to_live(&mut self, id: SurfaceId) {
        if let Some(entry) = self.sources.get_mut(&id)
            && entry.live_buffer.is_some()
        {
            entry.snapshot_pinned = false;
            let held = entry.frozen_placement.take();
            if entry.frozen_snapshot != entry.live_buffer
                || held.is_some_and(|p| p != entry.placement())
            {
                entry.frozen_snapshot = entry.live_buffer;
                self.bump(id);
            }
        }
    }

    /// Record the dominant edge color of the latest committed frame (for grow overhang fill).
    pub fn set_edge_color(&mut self, id: SurfaceId, color: Option<LinearRgba>) {
        let entry = self
            .sources
            .entry(id)
            .or_insert_with(|| SurfaceSource::new(id));
        if entry.edge_color != color {
            entry.edge_color = color;
            self.bump(id);
        }
    }

    /// Capture the surface's current live (or frozen) buffer as its pre-resize crossfade snapshot.
    pub fn capture_resize_snapshot(&mut self, id: SurfaceId) -> Option<ResizeSnapshot> {
        let entry = self.sources.get_mut(&id)?;
        // A frame pinned for a configure (step 7c: until its transaction applies) is what was
        // shown: the cross-fade starts from it, and the newer buffer has already arrived.
        let (live, held) = (entry.shown(false)?, entry.shown(true)?);
        let ((buf, placement), commit_count) = if entry.snapshot_pinned && held.0 != live.0 {
            (held, entry.commit_count.saturating_sub(1))
        } else if entry.snapshot_pinned {
            (held, entry.commit_count)
        } else {
            (live, entry.commit_count)
        };
        let content = placement.content_bounds(buf);
        let src_rect = placement.sample_rect(buf);
        let snap = ResizeSnapshot {
            buffer: buf,
            src_rect,
            logical_size: (content.w.max(1.0), content.h.max(1.0)),
            // Voted over the whole buffer. Where the window is only a part of it (a client with its
            // own shadow), the renderer samples that part instead.
            edge_color: entry.edge_color.filter(|_| {
                src_rect.is_none_or(|r| {
                    let whole = Rect::new(0.0, 0.0, buf.width as f32, buf.height as f32);
                    r.approx_eq(whole, 0.5)
                })
            }),
            commit_count,
        };
        entry.resize_snapshot = Some(snap);
        self.bump(id);
        Some(snap)
    }

    /// Release any pre-resize crossfade snapshot held for `id`.
    pub fn clear_resize_snapshot(&mut self, id: SurfaceId) {
        if let Some(entry) = self.sources.get_mut(&id)
            && entry.resize_snapshot.take().is_some()
        {
            self.bump(id);
        }
    }

    pub fn attach_subsurface(&mut self, parent: SurfaceId, child: SurfaceId) {
        self.insert_with_id(child);
        let entry = self
            .sources
            .entry(parent)
            .or_insert_with(|| SurfaceSource::new(parent));
        if !entry.subsurfaces.contains(&child) {
            entry.subsurfaces.push(child);
            self.bump(parent);
        }
    }

    pub fn set_alpha_multiplier(&mut self, id: SurfaceId, alpha: f32) {
        let clamped = alpha.clamp(0.0, 1.0);
        let entry = self
            .sources
            .entry(id)
            .or_insert_with(|| SurfaceSource::new(id));
        if (entry.alpha_multiplier - clamped).abs() > 1e-6 {
            entry.alpha_multiplier = clamped;
            self.bump(id);
        }
    }

    pub fn set_effect_shape(&mut self, id: SurfaceId, state: SurfaceEffectShapeState) {
        let entry = self
            .sources
            .entry(id)
            .or_insert_with(|| SurfaceSource::new(id));
        if entry.effect_shape != state {
            entry.effect_shape = state;
            self.bump(id);
        }
    }

    pub fn set_layer_namespace(&mut self, id: SurfaceId, namespace: Option<String>) {
        let entry = self
            .sources
            .entry(id)
            .or_insert_with(|| SurfaceSource::new(id));
        if entry.layer_namespace != namespace {
            entry.layer_namespace = namespace;
            self.bump(id);
        }
    }

    pub fn set_input_region(&mut self, id: SurfaceId, region: InputRegion) {
        let entry = self
            .sources
            .entry(id)
            .or_insert_with(|| SurfaceSource::new(id));
        if entry.input_region != region {
            entry.input_region = region;
            self.bump(id);
        }
    }

    pub fn set_opaque_region(&mut self, id: SurfaceId, region: Vec<InputRegionOp>) {
        let entry = self
            .sources
            .entry(id)
            .or_insert_with(|| SurfaceSource::new(id));
        if entry.opaque_region != region {
            entry.opaque_region = region;
            self.bump(id);
        }
    }

    pub fn set_viewport(&mut self, id: SurfaceId, src: Option<Rect>, dst: Option<(f32, f32)>) {
        let entry = self
            .sources
            .entry(id)
            .or_insert_with(|| SurfaceSource::new(id));
        if entry.viewport_src != src || entry.viewport_dst != dst {
            entry.viewport_src = src;
            entry.viewport_dst = dst;
            self.bump(id);
        }
    }

    pub fn set_window_geometry(&mut self, id: SurfaceId, geometry: Option<Rect>) {
        let entry = self
            .sources
            .entry(id)
            .or_insert_with(|| SurfaceSource::new(id));
        if entry.window_geometry != geometry {
            entry.window_geometry = geometry;
            self.bump(id);
        }
    }

    /// Update a surface's committed `wp-color-management-v1` color description and intent.
    pub fn set_color_description(
        &mut self,
        id: SurfaceId,
        description: Option<ColorDescription>,
        intent: RenderingIntent,
    ) {
        let entry = self
            .sources
            .entry(id)
            .or_insert_with(|| SurfaceSource::new(id));
        if entry.color_description != description || entry.rendering_intent != intent {
            entry.color_description = description;
            entry.rendering_intent = intent;
            self.bump(id);
        }
    }

    pub fn set_buffer_scale(&mut self, id: SurfaceId, scale: i32) {
        let clamped = scale.max(1);
        let entry = self
            .sources
            .entry(id)
            .or_insert_with(|| SurfaceSource::new(id));
        if entry.buffer_scale != clamped {
            entry.buffer_scale = clamped;
            self.bump(id);
        }
    }

    pub fn set_subsurfaces(&mut self, parent: SurfaceId, children: Vec<SurfaceId>) {
        for &child in &children {
            self.insert_with_id(child);
        }
        let entry = self
            .sources
            .entry(parent)
            .or_insert_with(|| SurfaceSource::new(parent));
        if entry.subsurfaces != children {
            entry.subsurfaces = children;
            self.bump(parent);
        }
    }

    /// Clear both live buffer and frozen snapshot (e.g. when a layer surface unmaps its buffer).
    pub fn clear_buffers(&mut self, id: SurfaceId) {
        if let Some(entry) = self.sources.get_mut(&id)
            && (entry.live_buffer.is_some()
                || entry.frozen_snapshot.is_some()
                || entry.resize_snapshot.is_some())
        {
            entry.live_buffer = None;
            entry.frozen_snapshot = None;
            entry.frozen_placement = None;
            entry.snapshot_pinned = false;
            entry.resize_snapshot = None;
            self.bump(id);
        }
    }

    pub fn take_damage(&mut self, id: SurfaceId) -> Vec<Rect> {
        self.sources
            .get_mut(&id)
            .map(|s| std::mem::take(&mut s.pending_damage))
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_geometry_crops_the_sampled_buffer() {
        // Chrome on a scale-1 output: 1050x980 surface, shadow margins 16/10/16/32.
        let buffer = |width, height| BufferHandle {
            id: 1,
            width,
            height,
            opaque: false,
            generation: 1,
        };
        let mut s = SurfaceSource::new(SurfaceId(1));
        assert_eq!(s.placement().sample_rect(buffer(1050, 980)), None);

        let geo = Rect::new(16.0, 10.0, 1018.0, 938.0);
        s.window_geometry = Some(geo);
        assert_eq!(s.placement().sample_rect(buffer(1050, 980)), Some(geo));
        assert_eq!(s.content_offset(), Point::new(16.0, 10.0));

        // Integer buffer scale.
        s.buffer_scale = 2;
        assert_eq!(
            s.placement().sample_rect(buffer(2100, 1960)),
            Some(Rect::new(32.0, 20.0, 2036.0, 1876.0))
        );

        // Fractional scale: the viewport destination is the logical size.
        s.buffer_scale = 1;
        s.viewport_dst = Some((1050.0, 980.0));
        assert_eq!(
            s.placement().sample_rect(buffer(1575, 1470)),
            Some(Rect::new(24.0, 15.0, 1527.0, 1407.0))
        );

        // Geometry reaching past the surface is clamped to it.
        s.viewport_dst = None;
        s.window_geometry = Some(Rect::new(-5.0, 0.0, 500.0, 100.0));
        assert_eq!(
            s.placement().sample_rect(buffer(200, 100)),
            Some(Rect::new(0.0, 0.0, 200.0, 100.0))
        );
    }

    #[test]
    fn clipped_sample_crops_oversized_and_preserves_undersized_at_one_to_one() {
        let buffer = |width, height| BufferHandle {
            id: 1,
            width,
            height,
            opaque: true,
            generation: 1,
        };

        // Spotify enforcing an 800x600 minimum size inside a 716x850 half-screen tile:
        // crop width to 716 and keep height at 600 (never squash X or stretch Y).
        let mut s = SurfaceSource::new(SurfaceId(1));
        assert_eq!(
            s.placement()
                .clipped_sample(buffer(800, 600), (716.0, 850.0)),
            (Some(Rect::new(0.0, 0.0, 716.0, 600.0)), (716.0, 600.0))
        );

        // Oversized in both axes (800x600 in 475x440).
        assert_eq!(
            s.placement()
                .clipped_sample(buffer(800, 600), (475.0, 440.0)),
            (Some(Rect::new(0.0, 0.0, 475.0, 440.0)), (475.0, 440.0))
        );

        // Integer HiDPI buffer_scale = 2: 1600x1200 buffer -> 800x600 logical, cropped to 716x600.
        s.buffer_scale = 2;
        assert_eq!(
            s.placement()
                .clipped_sample(buffer(1600, 1200), (716.0, 600.0)),
            (Some(Rect::new(0.0, 0.0, 1432.0, 1200.0)), (716.0, 600.0))
        );

        // Fractional scale via wp_viewporter: 1200x900 buffer with viewport_dst = 800x600.
        s.buffer_scale = 1;
        s.viewport_dst = Some((800.0, 600.0));
        assert_eq!(
            s.placement()
                .clipped_sample(buffer(1200, 900), (716.0, 600.0)),
            (Some(Rect::new(0.0, 0.0, 1074.0, 900.0)), (716.0, 600.0))
        );

        // Oversized surface with CSD shadow margins: skip margin AND crop right overflow.
        s.viewport_dst = None;
        s.window_geometry = Some(Rect::new(16.0, 10.0, 800.0, 600.0));
        assert_eq!(
            s.placement()
                .clipped_sample(buffer(832, 642), (716.0, 600.0)),
            (Some(Rect::new(16.0, 10.0, 716.0, 600.0)), (716.0, 600.0))
        );

        // Undersized surface (400x300 in 716x600 tile) stays 400x300 instead of stretching.
        s.window_geometry = None;
        assert_eq!(
            s.placement()
                .clipped_sample(buffer(400, 300), (716.0, 600.0)),
            (None, (400.0, 300.0))
        );
    }

    #[test]
    fn frozen_last_good_frame_prevents_blank_clones() {
        let mut store = SurfaceStore::new();
        let surf = store.create_surface();
        let frame1 = BufferHandle {
            id: 10,
            width: 800,
            height: 600,
            opaque: true,
            generation: 1,
        };
        store.commit_buffer(surf, Some(frame1), vec![]);
        assert_eq!(
            store.get(surf).unwrap().effective_buffer(false),
            Some(frame1)
        );

        // Unmapping live buffer retains frame1 in frozen_snapshot.
        store.commit_buffer(surf, None, vec![]);
        assert_eq!(store.get(surf).unwrap().live_buffer, None);
        assert_eq!(
            store.get(surf).unwrap().effective_buffer(false),
            Some(frame1)
        );

        // Freezing frame1 before frame2 arrives lets transition hold frame1 until synced.
        store.commit_buffer(surf, Some(frame1), vec![]);
        store.freeze_current_frame(surf);
        let frame2 = BufferHandle {
            id: 11,
            width: 640,
            height: 600,
            opaque: true,
            generation: 2,
        };
        store.commit_buffer(surf, Some(frame2), vec![]);
        assert_eq!(
            store.get(surf).unwrap().effective_buffer(true),
            Some(frame1)
        );
        assert_eq!(
            store.get(surf).unwrap().effective_buffer(false),
            Some(frame2)
        );
        store.sync_snapshot_to_live(surf);
        assert_eq!(
            store.get(surf).unwrap().effective_buffer(true),
            Some(frame2)
        );
    }

    #[test]
    fn a_held_frame_keeps_the_size_it_was_drawn_for() {
        // A client at 1.5 answers a configure (800x600 to 400x600) while its layout change still
        // waits for another window: the old frame stays on screen, and stays 1:1.
        let mut store = SurfaceStore::new();
        let surf = store.create_surface();
        let frame = |id, width| BufferHandle {
            id,
            width,
            height: 900,
            opaque: true,
            generation: id,
        };
        store.set_viewport(surf, None, Some((800.0, 600.0)));
        store.commit_buffer(surf, Some(frame(1, 1200)), vec![]);
        store.freeze_current_frame(surf);
        store.set_viewport(surf, None, Some((400.0, 600.0)));
        store.commit_buffer(surf, Some(frame(2, 600)), vec![]);

        let (held, placement) = store.get(surf).unwrap().shown(true).unwrap();
        assert_eq!(held, frame(1, 1200));
        assert_eq!(
            placement.clipped_sample(held, (800.0, 600.0)),
            (None, (800.0, 600.0))
        );
        let (live, placement) = store.get(surf).unwrap().shown(false).unwrap();
        assert_eq!(placement.logical_size(live), (400.0, 600.0));

        // The cross-fade starts from the held frame at its own size.
        let snap = store.capture_resize_snapshot(surf).unwrap();
        assert_eq!(snap.buffer, frame(1, 1200));
        assert_eq!(snap.logical_size, (800.0, 600.0));

        // Let go, the snapshot is the live frame at the live size again.
        store.sync_snapshot_to_live(surf);
        let (shown, placement) = store.get(surf).unwrap().shown(true).unwrap();
        assert_eq!(placement.logical_size(shown), (400.0, 600.0));
    }

    #[test]
    fn unpinned_snapshot_follows_each_commit_so_old_buffers_can_be_released() {
        // A popup or subsurface: nothing freezes it, so no older frame may stay referenced (the
        // client would never get that buffer back).
        let mut store = SurfaceStore::new();
        let surf = store.create_surface();
        let frame = |id| BufferHandle {
            id,
            width: 438,
            height: 824,
            opaque: false,
            generation: id,
        };
        store.commit_buffer(surf, Some(frame(1)), vec![]);
        store.commit_buffer(surf, Some(frame(2)), vec![]);
        assert_eq!(store.get(surf).unwrap().frozen_snapshot, Some(frame(2)));

        // A freeze pins the frame until the window answers; later commits do not move it.
        store.freeze_current_frame(surf);
        store.commit_buffer(surf, Some(frame(3)), vec![]);
        assert_eq!(store.get(surf).unwrap().frozen_snapshot, Some(frame(2)));
        store.sync_snapshot_to_live(surf);
        assert_eq!(store.get(surf).unwrap().frozen_snapshot, Some(frame(3)));

        // Unpinned again: the snapshot follows commits.
        store.commit_buffer(surf, Some(frame(4)), vec![]);
        assert_eq!(store.get(surf).unwrap().frozen_snapshot, Some(frame(4)));
    }

    #[test]
    fn decodes_and_validates_wlrfx_feathered_effect_shapes() {
        let shapes = vec![EffectShape {
            rect: Rect::new(10.5, 20.0, 200.0, 40.0),
            radii: [18.0, 18.0, 18.0, 18.0],
            feather: 6.25,
        }];
        let wire = encode_wl_fixed_shapes(&shapes, true);
        assert_eq!(wire.len(), 9 * 4);
        let decoded = decode_wl_fixed_shapes(&wire, true).expect("valid v2 wire");
        assert_eq!(decoded.len(), 1);
        assert!((decoded[0].rect.x - 10.5).abs() < 0.01);
        assert!((decoded[0].feather - 6.25).abs() < 0.01);

        // Radii larger than half the shorter side clamp cleanly.
        let oversized = vec![EffectShape {
            rect: Rect::new(0.0, 0.0, 100.0, 30.0),
            radii: [99.0; 4],
            feather: 0.0,
        }];
        let clamped = decode_wl_fixed_shapes(&encode_wl_fixed_shapes(&oversized, false), false)
            .expect("clamps radius");
        assert_eq!(clamped[0].radii, [15.0; 4]);

        // More than 16 shapes -> TooManyShapes.
        let many: Vec<EffectShape> = (0..17)
            .map(|i| EffectShape {
                rect: Rect::new(i as f32 * 20.0, 0.0, 10.0, 10.0),
                radii: [2.0; 4],
                feather: 0.0,
            })
            .collect();
        assert_eq!(
            decode_wl_fixed_shapes(&encode_wl_fixed_shapes(&many, false), false),
            Err(EffectShapeDecodeError::TooManyShapes)
        );
    }

    #[test]
    fn opaque_region_decides_what_shows_through() {
        let mut src = SurfaceSource::new(SurfaceId(1));
        assert!(!src.is_translucent(), "nothing to see through yet");
        src.live_buffer = Some(BufferHandle {
            id: 1,
            width: 220,
            height: 120,
            opaque: false,
            generation: 1,
        });
        src.window_geometry = Some(Rect::new(10.0, 10.0, 200.0, 100.0));
        assert!(src.is_translucent());

        // GTK leaves the rounded corners out: the cross alone does not cover them.
        src.opaque_region = vec![
            InputRegionOp::Add(Rect::new(20.0, 10.0, 180.0, 100.0)),
            InputRegionOp::Add(Rect::new(10.0, 20.0, 200.0, 80.0)),
        ];
        assert!(src.is_translucent());
        src.opaque_region = vec![
            InputRegionOp::Add(Rect::new(0.0, 0.0, 120.0, 120.0)),
            InputRegionOp::Add(Rect::new(120.0, 0.0, 100.0, 120.0)),
        ];
        assert!(!src.is_translucent(), "two halves cover the window");
        src.opaque_region
            .push(InputRegionOp::Subtract(Rect::new(50.0, 50.0, 10.0, 10.0)));
        assert!(src.is_translucent());

        src.opaque_region.pop();
        src.alpha_multiplier = 0.9;
        assert!(src.is_translucent());
    }

    #[test]
    fn dominant_edge_color_outvotes_text_and_icons_near_border() {
        let (w, h) = (120u32, 80u32);
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        // Fill with Spotify-like dark background #14181e.
        for px in rgba.chunks_exact_mut(4) {
            px.copy_from_slice(&[0x14, 0x18, 0x1e, 0xff]);
        }
        // Scatter bright white "scrollbar / icon" pixels along a small portion of the right & bottom edges.
        for y in 10..20 {
            for x in (w - 6)..(w - 2) {
                let idx = ((y * w + x) * 4) as usize;
                rgba[idx..idx + 4].copy_from_slice(&[250, 250, 250, 255]);
            }
        }
        let sampled = sample_dominant_edge_color(&rgba, w, h).expect("sampled color");
        let srgb = sampled.to_srgba();
        assert!((srgb.r * 255.0 - 20.0).abs() < 4.0, "r={}", srgb.r * 255.0);
        assert!((srgb.g * 255.0 - 24.0).abs() < 4.0, "g={}", srgb.g * 255.0);
        assert!((srgb.b * 255.0 - 30.0).abs() < 4.0, "b={}", srgb.b * 255.0);
    }

    #[test]
    fn the_edge_color_of_a_premultiplied_buffer_has_straight_alpha() {
        let edge = |px: [u8; 4]| {
            let c = sample_dominant_edge_color(&px.repeat(40 * 30), 40, 30).expect("sampled");
            let c = c.to_srgba();
            [c.r, c.g, c.b, c.a].map(|v| (v * 255.0).round() as u8)
        };
        assert_eq!(edge([0, 0, 0, 204]), [0, 0, 0, 204]);
        // Half of a full blue is a full blue at half alpha.
        assert_eq!(edge([0, 64, 128, 128]), [0, 128, 255, 128]);
        assert_eq!(edge([0, 0, 0, 0]), [0, 0, 0, 0]);
    }

    #[test]
    fn a_window_that_is_part_of_its_buffer_leaves_the_edge_color_to_the_renderer() {
        let mut store = SurfaceStore::new();
        let id = store.create_surface();
        let buffer = BufferHandle {
            id: 1,
            width: 100,
            height: 80,
            opaque: false,
            generation: 1,
        };
        store.commit_buffer(id, Some(buffer), vec![]);
        let shadow = Some(LinearRgba::new(0.0, 0.0, 0.0, 0.1));
        store.set_edge_color(id, shadow);
        let edge = |s: &mut SurfaceStore| s.capture_resize_snapshot(id).unwrap().edge_color;
        assert_eq!(edge(&mut store), shadow);
        store.set_window_geometry(id, Some(Rect::new(0.0, 0.0, 100.0, 80.0)));
        assert_eq!(edge(&mut store), shadow);
        store.set_window_geometry(id, Some(Rect::new(10.0, 10.0, 80.0, 60.0)));
        assert_eq!(edge(&mut store), None);
    }
}
