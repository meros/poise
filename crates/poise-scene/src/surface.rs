use std::collections::BTreeMap;

use poise_math::{Point, Rect};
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

/// Central entry representing a Wayland surface's live buffer plus frozen last-good-frame,
/// `wp_alpha_modifier_v1` multiplier, `wlrfx_background_effect_shape_v1` shapes,
/// `wp_viewporter` crop/destination, and `wl_surface.set_input_region`.
#[derive(Debug, Clone, PartialEq)]
pub struct SurfaceSource {
    pub id: SurfaceId,
    pub live_buffer: Option<BufferHandle>,
    /// Retained last valid frame so resizing, minimized, or off-workspace clones never render blank.
    pub frozen_snapshot: Option<BufferHandle>,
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
    /// Optional `wp_viewporter` source crop rectangle in surface/buffer coordinates.
    pub viewport_src: Option<Rect>,
    /// Optional `wp_viewporter` destination logical size `(width, height)`.
    pub viewport_dst: Option<(f32, f32)>,
    /// Integer `wl_surface.set_buffer_scale` (default `1`).
    pub buffer_scale: i32,
}

impl SurfaceSource {
    #[must_use]
    pub fn new(id: SurfaceId) -> Self {
        Self {
            id,
            live_buffer: None,
            frozen_snapshot: None,
            subsurfaces: Vec::new(),
            pending_damage: Vec::new(),
            alpha_multiplier: 1.0,
            effect_shape: SurfaceEffectShapeState::Unset,
            layer_namespace: None,
            input_region: InputRegion::Infinite,
            viewport_src: None,
            viewport_dst: None,
            buffer_scale: 1,
        }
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

/// Central registry of all `SurfaceSource`s for zero-copy multi-instancing (`CloneNode`).
#[derive(Debug, Default, Clone)]
pub struct SurfaceStore {
    next_id: u64,
    sources: BTreeMap<SurfaceId, SurfaceSource>,
}

impl SurfaceStore {
    #[must_use]
    pub fn new() -> Self {
        Self {
            next_id: 1,
            sources: BTreeMap::new(),
        }
    }

    pub fn create_surface(&mut self) -> SurfaceId {
        let id = SurfaceId(self.next_id);
        self.next_id += 1;
        self.sources.insert(id, SurfaceSource::new(id));
        id
    }

    pub fn insert_with_id(&mut self, id: SurfaceId) {
        self.next_id = self.next_id.max(id.0.saturating_add(1));
        self.sources
            .entry(id)
            .or_insert_with(|| SurfaceSource::new(id));
    }

    pub fn remove(&mut self, id: SurfaceId) -> Option<SurfaceSource> {
        self.sources.remove(&id)
    }

    #[must_use]
    pub fn get(&self, id: SurfaceId) -> Option<&SurfaceSource> {
        self.sources.get(&id)
    }

    pub fn get_mut(&mut self, id: SurfaceId) -> Option<&mut SurfaceSource> {
        self.sources.get_mut(&id)
    }

    /// Commit a new buffer for `id`.
    ///
    /// Automatically updates `frozen_snapshot` to hold the last known good frame whenever
    /// `buffer` is `Some` and the caller has not pinned an older snapshot, or preserves the
    /// previous live buffer when `buffer` is `None`.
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
            if entry.frozen_snapshot.is_none() {
                entry.frozen_snapshot = Some(buf);
            }
            entry.live_buffer = Some(buf);
        } else if entry.live_buffer.is_some() {
            // Surface temporarily unmapped: keep last-good-frame in frozen_snapshot.
            entry.frozen_snapshot = entry.live_buffer;
            entry.live_buffer = None;
        }
        entry.pending_damage.extend(damage);
    }

    /// Explicitly freeze the current live frame as the transition snapshot (before async resize).
    pub fn freeze_current_frame(&mut self, id: SurfaceId) {
        if let Some(entry) = self.sources.get_mut(&id)
            && entry.live_buffer.is_some()
        {
            entry.frozen_snapshot = entry.live_buffer;
        }
    }

    /// Refresh `frozen_snapshot` to match `live_buffer` once an async configure commits.
    pub fn sync_snapshot_to_live(&mut self, id: SurfaceId) {
        if let Some(entry) = self.sources.get_mut(&id)
            && entry.live_buffer.is_some()
        {
            entry.frozen_snapshot = entry.live_buffer;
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
        }
    }

    pub fn set_alpha_multiplier(&mut self, id: SurfaceId, alpha: f32) {
        let entry = self
            .sources
            .entry(id)
            .or_insert_with(|| SurfaceSource::new(id));
        entry.alpha_multiplier = alpha.clamp(0.0, 1.0);
    }

    pub fn set_effect_shape(&mut self, id: SurfaceId, state: SurfaceEffectShapeState) {
        let entry = self
            .sources
            .entry(id)
            .or_insert_with(|| SurfaceSource::new(id));
        entry.effect_shape = state;
    }

    pub fn set_layer_namespace(&mut self, id: SurfaceId, namespace: Option<String>) {
        let entry = self
            .sources
            .entry(id)
            .or_insert_with(|| SurfaceSource::new(id));
        entry.layer_namespace = namespace;
    }

    pub fn set_input_region(&mut self, id: SurfaceId, region: InputRegion) {
        let entry = self
            .sources
            .entry(id)
            .or_insert_with(|| SurfaceSource::new(id));
        entry.input_region = region;
    }

    pub fn set_viewport(&mut self, id: SurfaceId, src: Option<Rect>, dst: Option<(f32, f32)>) {
        let entry = self
            .sources
            .entry(id)
            .or_insert_with(|| SurfaceSource::new(id));
        entry.viewport_src = src;
        entry.viewport_dst = dst;
    }

    pub fn set_buffer_scale(&mut self, id: SurfaceId, scale: i32) {
        let entry = self
            .sources
            .entry(id)
            .or_insert_with(|| SurfaceSource::new(id));
        entry.buffer_scale = scale.max(1);
    }

    pub fn set_subsurfaces(&mut self, parent: SurfaceId, children: Vec<SurfaceId>) {
        for &child in &children {
            self.insert_with_id(child);
        }
        let entry = self
            .sources
            .entry(parent)
            .or_insert_with(|| SurfaceSource::new(parent));
        entry.subsurfaces = children;
    }

    /// Clear both live buffer and frozen snapshot (e.g. when a layer surface unmaps its buffer).
    pub fn clear_buffers(&mut self, id: SurfaceId) {
        if let Some(entry) = self.sources.get_mut(&id) {
            entry.live_buffer = None;
            entry.frozen_snapshot = None;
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
}
