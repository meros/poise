use crate::fingerprint::Fingerprint;
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap};
use std::hash::{BuildHasherDefault, Hash, Hasher};
use std::sync::{Arc, Mutex};

use poise_math::{
    ColorDescription, LinearRgba, Mat4, Rect, RenderingIntent, Spring, SpringConfig, SpringRect,
    Squircle, Srgba,
};
use poise_types::{FillKey, LayerEffects, TextFont, WindowBlur, WindowId};
use serde::{Deserialize, Serialize};

use crate::damage::{DamageTracker, NodeDamageState};
use crate::surface::{
    BufferHandle, EffectShape, InputRegion, SurfaceEffectShapeState, SurfaceId, SurfaceStore,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SceneNodeId(pub u64);

/// Parameters for a single-pass overlap-only resize crossfade (`SceneNodeKind::CrossfadeSurface`),
/// boxed to keep `SceneNodeKind` and `SceneOverride` compact on the stack.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CrossfadeParams {
    pub old_buffer: BufferHandle,
    pub old_src_rect: Option<Rect>,
    pub old_logical_size: (f32, f32),
    pub blend: f32,
    pub edge_fill_color: Option<LinearRgba>,
    pub edge_fill_alpha: f32,
}

/// Where an outline is wider than on its other sides: its inner edge is pulled in there, and round
/// the corners it grows from one width to the other.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct HeavySides {
    /// How much wider it is at the left, top, right and bottom.
    pub by: [f32; 4],
    /// The colour of what is wider.
    pub color: LinearRgba,
}

/// A rectangle with circular corners.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RoundedRect {
    pub rect: Rect,
    /// Top left, top right, bottom right, bottom left.
    pub radii: [f32; 4],
}

/// The part of a surface a [`SceneNodeKind::CloneNode`] shows, in the coordinates of the node's
/// `local_rect`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ViewCut {
    /// Where the whole content of the surface would be; `local_rect` is the part of it that shows.
    pub full: Rect,
    /// The rounded shape all parts of the view are cut by.
    pub rounded: Option<RoundedRect>,
}

impl ViewCut {
    /// The part of `buffer` that `shown` shows, when `whole` (all of it for `None`) is what fills
    /// [`Self::full`].
    fn sample(&self, shown: Rect, whole: Option<Rect>, buffer: BufferHandle) -> Rect {
        let whole =
            whole.unwrap_or_else(|| Rect::new(0.0, 0.0, buffer.width as f32, buffer.height as f32));
        let sx = whole.w / self.full.w.max(1e-4);
        let sy = whole.h / self.full.h.max(1e-4);
        Rect::new(
            whole.x + (shown.x - self.full.x) * sx,
            whole.y + (shown.y - self.full.y) * sy,
            shown.w * sx,
            shown.h * sy,
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SceneNodeKind {
    Root,
    /// Grouping node; `offscreen_required` automatically triggers when a rounded clip
    /// wraps multi-subsurface content to eliminate subsurface bleed.
    Group {
        offscreen_required: bool,
    },
    SurfaceInstance {
        surface: SurfaceId,
        window: Option<WindowId>,
        use_frozen_snapshot: bool,
    },
    /// Single-pass overlap-only resize crossfade between a retained pre-resize snapshot and the
    /// live surface (SwayFX PR #48 + PR #54). Both frames render at 1:1 logical pixels, each at
    /// its own size, clipped to `local_rect` as it moves; neither is ever scaled (the look rule
    /// "Never stretch" in docs/ENGINE_AND_SHELL.md). The overlap blends linearly without
    /// double-darkening, and `edge_fill_color` covers what neither frame covers.
    CrossfadeSurface {
        surface: SurfaceId,
        window: Option<WindowId>,
        params: Box<CrossfadeParams>,
    },
    /// `wlr-layer-shell` surface (bar, panel, OSD, lock, greeter) carrying namespace glass effects.
    LayerSurface {
        surface: SurfaceId,
        namespace: String,
    },
    /// Zero-copy secondary instance referencing an existing `SurfaceSource`.
    CloneNode {
        source: SurfaceId,
        window: Option<WindowId>,
        /// Draw it from the small copy of its window. With a `cut` only where it is small enough
        /// on the output for that.
        prefer_mipmapped: bool,
        /// Show only a part of the surface; `None` fits all of it to the node.
        cut: Option<Box<ViewCut>>,
    },
    SolidRect {
        color: LinearRgba,
    },
    /// The compositor's own wallpaper of the output this node covers (black without one), drawn
    /// once more at this place in the paint order. The one beneath the paint order stays.
    Wallpaper,
    /// Hollow $C^2$ squircle outline ring with optional specular rim highlight
    /// (used for Oklch agent presence rims, and provenance pulses).
    HaloOutline {
        color: LinearRgba,
        thickness: f32,
        rim_highlight: f32,
        /// Sides on which it is wider than `thickness`.
        heavy: Option<Box<HeavySides>>,
    },
    /// What lies behind the window of `surface`, blurred. Not painted while the surface is opaque.
    BackdropBlur {
        surface: SurfaceId,
        blur: WindowBlur,
        /// Show only what lies below every window. Nodes that do share one blur of the output.
        /// Unless `blur.xray` asks for that always, it lasts only while no other window's content
        /// lies under this one (tiles that move across each other), see
        /// [`ResolvedNode::content_below`].
        xray: bool,
    },
    /// Shadow of a window, outside the window only. The node is the window, moved by `offset` and
    /// grown by `blur_radius` on each side.
    WindowShadow {
        color: Srgba,
        blur_radius: f32,
        offset: [f32; 2],
    },
    /// Self-contained frosted Liquid Glass card/pill rendered via Dual-Kawase blur +
    /// `liquid_glass` refraction/bezel/specular shaders without requiring a Wayland layer surface.
    LiquidGlassRect {
        material: Box<LayerEffects>,
        radii: [f32; 4],
        feather: f32,
    },
    /// Interactive tab/stack header slot carrying its logical container/child target so Plane 3
    /// (`poise-input`) hit-tests tabs in paint order alongside windows, floating layers, and overlays.
    /// `container` and `child` are opaque to the scene: whoever built the node knows what they name.
    TabSlot {
        container: u64,
        child: u64,
        window: Option<WindowId>,
        is_leaf: bool,
        active: bool,
        focused: bool,
        color: LinearRgba,
    },
    /// Crisp compositor-rendered single-line text label (used for tab titles and chrome).
    TextLabel {
        text: String,
        color: LinearRgba,
        font_size: f32,
        /// Family, weight and rasterization; the default is the configured font.
        font: TextFont,
        /// The window whose title it is.
        names: Option<WindowId>,
    },
}

impl SceneNodeKind {
    /// This label is the title of `window`: it is left out where the window may not be seen.
    #[must_use]
    pub fn naming(mut self, window: Option<WindowId>) -> Self {
        if let Self::TextLabel { names, .. } = &mut self {
            *names = window;
        }
        self
    }

    /// The surface it draws.
    #[must_use]
    pub fn surface_id(&self) -> Option<SurfaceId> {
        match *self {
            Self::SurfaceInstance { surface, .. }
            | Self::CrossfadeSurface { surface, .. }
            | Self::LayerSurface { surface, .. }
            | Self::CloneNode {
                source: surface, ..
            } => Some(surface),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SceneNode {
    pub id: SceneNodeId,
    pub parent: Option<SceneNodeId>,
    pub children: Vec<SceneNodeId>,
    pub kind: SceneNodeKind,
    pub local_rect: Rect,
    pub transform: Mat4,
    pub opacity: f32,
    pub desaturation: f32,
    pub clip: Option<Squircle>,
    /// A sharp rectangle in the same coordinates as `local_rect`: nothing of this node or of
    /// anything under it is drawn or hit outside it. Nested clip rects intersect. Unlike `clip`
    /// on a `Group`, which only bounds hit-testing and the subsurface offscreen pass, this one
    /// cuts everything: solids, text, surfaces with their subsurfaces, materials. Popups are not
    /// under their window's group, so it never cuts them. The renderer snaps its edges to whole
    /// pixels; under a transform that is not axis-aligned it clips to its screen bounding box.
    /// Equal to `local_rect`, it stays so while a spring moves that ([`SceneGraph::animate_rect_to`]).
    pub clip_rect: Option<Rect>,
    pub z_index: i32,
    pub visible: bool,
    /// When `Some`, this node is only drawn on the output covering this rectangle (used so a
    /// `workspace_transform` pushed past its output's edge does not bleed onto a neighbour).
    pub only_output: Option<Rect>,
    pub anim_rect: Option<SpringRect>,
    pub anim_opacity: Option<Spring>,
    /// Who a pointer hit on this node belongs to (contract 1). Not drawn, so it damages nothing.
    pub hit: HitTag,
}

/// Who a pointer hit on a scene node belongs to (contract 1, `docs/ENGINE_AND_SHELL.md`).
/// The engine hit-tests the scene as last drawn and gives the shell the tag; a client gets the
/// event only for client content.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum HitTag {
    /// By kind: surface, cross-fade, clone and layer nodes are client content, every other node
    /// takes no hit.
    #[default]
    Auto,
    /// Client content, whatever the kind.
    Client,
    /// The shell's: the hit goes to the shell with this number, never to a client (a title bar,
    /// a window drawn in an overview).
    Shell(u64),
    /// Takes no hit; what is below gets it (a ghost of a closed window).
    Inert,
}

/// Non-destructive presentation override produced by the Composition Mode Stack
/// (e.g. `OverviewMode` / `ExposeMode`) without mutating `poise-wm` or base scene nodes.
#[derive(Debug, Clone, PartialEq)]
pub enum SceneOverride {
    /// Dim or hide base layer nodes while an overlay composition mode is active.
    HideBaseLayer { backdrop_color: LinearRgba },
    /// Inject a transient clone or decoration node for the current frame.
    InjectNode {
        id: SceneNodeId,
        kind: SceneNodeKind,
        local_rect: Rect,
        transform: Mat4,
        opacity: f32,
        clip: Option<Squircle>,
        z_index: i32,
    },
}

/// Resolved liquid-glass / backdrop effect attached to a rendered surface node.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedGlass {
    /// Exact rounded/feathered shapes from the corner of what is drawn, in logical pixels of the
    /// output: as large as the views above the node show them.
    pub shapes: Vec<EffectShape>,
    /// Active per-namespace material parameters.
    pub material: LayerEffects,
    /// Alpha multiplier (`wp_alpha_modifier_v1` × node opacity) scaling glass frost & tint together.
    pub effective_alpha: f32,
}

impl ResolvedGlass {
    /// As a view that scales by `sx` and `sy` shows it.
    fn scaled(mut self, sx: f32, sy: f32) -> Self {
        if (sx - 1.0).abs() > 1e-4 || (sy - 1.0).abs() > 1e-4 {
            let s = sx.min(sy);
            for shape in &mut self.shapes {
                let r = shape.rect;
                shape.rect = Rect::new(r.x * sx, r.y * sy, r.w * sx, r.h * sy);
                shape.radii = shape.radii.map(|r| r * s);
                shape.feather *= s;
            }
        }
        self
    }
}

/// Resolved ancestor `WindowGroup` clip mask carried down to descendants for exact hit-testing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedClip {
    pub world_transform: Mat4,
    pub local_rect: Rect,
    pub clip: Squircle,
}

/// Flattened, transform-resolved draw/hit-test item in back-to-front paint order.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedNode {
    pub id: SceneNodeId,
    pub kind: SceneNodeKind,
    pub local_rect: Rect,
    pub world_transform: Mat4,
    pub world_bounds: Rect,
    /// World-space bounds actually covered by the surface buffer when rendered 1:1 (equals
    /// `world_bounds` for clones, non-surface nodes, and surfaces that fill their node).
    pub surface_bounds: Rect,
    /// Local-space rect `src_rect` of `buffer` is drawn into (`local_rect` unless the surface is
    /// smaller than its node); `surface_bounds` is its world-space bound.
    pub draw_rect: Rect,
    pub opacity: f32,
    pub desaturation: f32,
    /// Effective world-scaled $C^2$ squircle clip (for renderers drawing `world_bounds`).
    pub clip: Option<Squircle>,
    /// Unscaled local-space $C^2$ squircle clip matching `local_rect` (for exact hit-testing).
    pub local_clip: Option<Squircle>,
    /// Ancestor `Group` squircle clips that also bound hit-testing on this node. Shared by every
    /// node under the same groups.
    pub ancestor_clips: Arc<[ResolvedClip]>,
    /// World-space intersection of this node's and its ancestors' `clip_rect`s: nothing of the
    /// node is drawn or hit outside it.
    pub clip_rect: Option<Rect>,
    pub buffer: Option<BufferHandle>,
    /// Optional `wp_viewporter` source crop rectangle in buffer pixels.
    pub src_rect: Option<Rect>,
    /// Surface-local logical input region (`wl_surface.set_input_region`).
    pub input_region: InputRegion,
    pub needs_offscreen_clip: bool,
    /// The node's [`HitTag`]; `Auto` for nodes a composition mode injected.
    pub hit: HitTag,
    /// For an x-ray `BackdropBlur`: how much of its backdrop is what really lies under it, not the
    /// x-ray blur. 0 while no other window's content does, 1 once enough of it does.
    pub content_below: f32,
    /// Present when this surface has an active backdrop glass/blur effect.
    pub glass: Option<ResolvedGlass>,
    /// Marker paint to take out of `buffer` because glass stands in for it.
    pub fill_key: Option<FillKey>,
    /// When `Some`, restrict rendering of this node to the output matching this rect.
    pub only_output: Option<Rect>,
    /// Effective colorimetry of this surface (default sRGB when unset or non-surface).
    pub color_description: ColorDescription,
    /// Preferred rendering intent for mapping this surface's colorimetry to an output.
    pub rendering_intent: RenderingIntent,
}

impl ResolvedNode {
    /// World-space rect where `damage`, a rect of `buffer` in buffer pixels, is drawn: the part
    /// of it inside `src_rect` (the crop that `xdg_surface.set_window_geometry` and
    /// `wp_viewporter` make) mapped onto `draw_rect`, clipped to what of the node is drawn.
    /// `None` when none of it is on screen.
    #[must_use]
    pub fn buffer_damage_to_world(&self, damage: Rect) -> Option<Rect> {
        let buf = self.buffer?;
        let src = self
            .src_rect
            .unwrap_or_else(|| Rect::new(0.0, 0.0, buf.width as f32, buf.height as f32));
        if src.w <= 0.0 || src.h <= 0.0 {
            return None;
        }
        let hit = damage.intersection(src)?;
        let dst = self.draw_rect;
        let (sx, sy) = (dst.w / src.w, dst.h / src.h);
        let local = Rect::new(
            dst.x + (hit.x - src.x) * sx,
            dst.y + (hit.y - src.y) * sy,
            hit.w * sx,
            hit.h * sy,
        );
        let world = self.world_transform.transform_rect_aabb(local);
        let visible = self.clip_rect.map_or(Some(self.world_bounds), |c| {
            c.intersection(self.world_bounds)
        })?;
        world.intersection(visible)
    }

    #[must_use]
    pub fn window_id(&self) -> Option<WindowId> {
        match self.kind {
            SceneNodeKind::SurfaceInstance { window, .. }
            | SceneNodeKind::CrossfadeSurface { window, .. }
            | SceneNodeKind::CloneNode { window, .. } => window,
            _ => None,
        }
    }

    #[must_use]
    pub fn surface_id(&self) -> Option<SurfaceId> {
        self.kind.surface_id()
    }

    #[must_use]
    pub fn is_clone(&self) -> bool {
        matches!(self.kind, SceneNodeKind::CloneNode { .. })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PaintCacheKey {
    graph_gen: u64,
    surface_gen: u64,
    layer_effects_hash: u64,
    overrides_hash: u64,
}

type FastMap<K, V> = HashMap<K, V, BuildHasherDefault<Fingerprint>>;

/// A paint order, and for each of its nodes its world AABB and visual fingerprint.
type PaintAndDamage = (Arc<[ResolvedNode]>, Arc<[(Rect, u64)]>);

#[derive(Debug)]
struct PaintOrderCache {
    key: Option<PaintCacheKey>,
    nodes: Arc<[ResolvedNode]>,
    /// For each entry of `nodes`: what the damage diff compares (world AABB and fingerprint).
    damage: Arc<[(Rect, u64)]>,
    rebuilds: u64,
    /// What each node resolved to last time, reused while nothing it depends on changed.
    resolved: FastMap<SceneNodeId, ResolvedCache>,
    /// The layer effects and overrides `resolved` was made with: a change clears it.
    resolved_global: Option<(u64, u64)>,
    /// Counts the builds, to drop the entries of nodes that are no longer drawn.
    build_seq: u64,
    /// Whether `nodes` may be patched where nodes changed ([`SceneGraph::patch_paint_order`]):
    /// no override hides the walk.
    patchable: bool,
    /// Whether `nodes` has x-ray backdrops, whose content below follows the other windows: a
    /// patch redoes it for all of them.
    tiles: bool,
    /// Room for the shares of a patch, kept between frames.
    shares: Vec<(usize, f32)>,
    /// The key at the last damage diff, while only patches changed `nodes` since: `patched`
    /// then names every entry that may differ from that diff's snapshot.
    since: Option<PaintCacheKey>,
    patched: Vec<usize>,
    /// Times `nodes` was patched rather than built (for telemetry and tests).
    patches: u64,
    /// `rebuilds` when `nodes` was last built by the whole walk, and for each entry when it was
    /// last written: what changed since a revision ([`SceneGraph::paint_order_changes_since`]).
    built: u64,
    entry_revs: Vec<u64>,
}

impl Default for PaintOrderCache {
    fn default() -> Self {
        Self {
            key: None,
            nodes: Arc::from([]),
            damage: Arc::from([]),
            rebuilds: 0,
            resolved: FastMap::default(),
            resolved_global: None,
            build_seq: 0,
            patchable: false,
            tiles: false,
            shares: Vec::new(),
            since: None,
            patched: Vec::new(),
            patches: 0,
            built: 0,
            entry_revs: Vec::new(),
        }
    }
}

/// A node changed since the paint order was made, and what decided its place in that order then.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Touched {
    id: SceneNodeId,
    /// The generation of its first change since.
    generation: u64,
    parent: Option<SceneNodeId>,
    z_index: i32,
    shows: bool,
    children: u64,
}

/// At most this many changed nodes are patched into a paint order; more build it anew.
const JOURNAL_LIMIT: usize = 64;

/// What identifies the list of `children` (their ids, in order).
fn children_key(children: &[SceneNodeId]) -> u64 {
    let mut h = Fingerprint::default();
    children.hash(&mut h);
    h.finish()
}

/// What a node resolved to in the last paint-order build, and everything that went into it
/// besides the node itself and its surface (which `node_rev` and `surface_rev` stand for).
#[derive(Debug, Clone)]
struct ResolvedCache {
    node_rev: u64,
    surface_rev: u64,
    world_transform: Mat4,
    opacity: f32,
    desaturation: f32,
    only_output: Option<Rect>,
    offscreen_clip: bool,
    clip_rect: Option<Rect>,
    ancestor_clips: Arc<[ResolvedClip]>,
    drawn: Drawn,
    seen: u64,
}

impl SceneNode {
    /// Whether it and what is under it can draw anything.
    fn shows(&self) -> bool {
        self.visible && self.opacity > 0.001
    }
}

/// What a walk over the nodes reads and writes.
struct Walk<'a, 'w> {
    cache: Option<(&'w mut FastMap<SceneNodeId, ResolvedCache>, u64)>,
    out: &'w mut Vec<ResolvedNode>,
    /// What the damage diff compares, for each node of `out`.
    damage: &'w mut Vec<(Rect, u64)>,
    /// The children still to walk with their heights, those of the deepest group last.
    level: Vec<(i32, &'a SceneNode)>,
}

/// What a node came to when it was last resolved.
#[derive(Debug, Clone)]
enum Drawn {
    /// Nothing: it is faded out completely.
    Nothing,
    /// Something, but it had just changed. A node that moves changes in every frame, and a copy
    /// of it would never be used: it is kept once two frames in a row want the same.
    Changed,
    /// The node, and what the damage diff compares.
    Kept(Box<(ResolvedNode, Rect, u64)>),
}

/// The surface a node of `kind` draws or reads, if any.
fn kind_surface(kind: &SceneNodeKind) -> Option<SurfaceId> {
    match kind {
        SceneNodeKind::SurfaceInstance { surface, .. }
        | SceneNodeKind::CrossfadeSurface { surface, .. }
        | SceneNodeKind::LayerSurface { surface, .. }
        | SceneNodeKind::BackdropBlur { surface, .. }
        | SceneNodeKind::CloneNode {
            source: surface, ..
        } => Some(*surface),
        _ => None,
    }
}

/// Retained, transformable, multi-instanced scene graph.
#[derive(Debug)]
pub struct SceneGraph {
    next_id: u64,
    generation: u64,
    pub root: SceneNodeId,
    pub nodes: BTreeMap<SceneNodeId, SceneNode>,
    pub surfaces: SurfaceStore,
    pub damage: DamageTracker,
    pub overrides: Vec<SceneOverride>,
    /// Per-layer-shell-namespace glass/blur effects synced from `poise-wm`.
    pub layer_effects: BTreeMap<String, LayerEffects>,
    paint_cache: Mutex<PaintOrderCache>,
    /// The generation at which each node last changed (itself, or the list of its children).
    node_revs: FastMap<SceneNodeId, u64>,
    /// The nodes changed since the paint order was made, which a frame that moved a window
    /// patches into it ([`Self::patch_paint_order`]).
    journal: Vec<Touched>,
    /// The generation of the last change the journal does not describe (nodes added, removed or
    /// moved to another parent, overrides, layer effects): a paint order older than it is built anew.
    structure_gen: u64,
    last_damage_snapshot: Option<Vec<NodeDamageState>>,
    last_damage_key: Option<PaintCacheKey>,
    pub(crate) motion: crate::motion::Motions,
    /// Where nodes take hits that are drawn elsewhere ([`Self::set_hit_place`]).
    hit_places: BTreeMap<SceneNodeId, Rect>,
    /// Calls of `tick_f64`: a spring that settles without moving a node changes no generation.
    ticks: u64,
    /// `(generation, ticks, any node spring running)` from the last full look
    /// (`has_active_animations`); the loop asks several times per dispatch, also for a pointer
    /// motion that changes nothing (step 7b part 2, item D).
    springs_running: Mutex<Option<(u64, u64, bool)>>,
    /// The largest scale of the outputs ([`Self::set_rest_scale`]): a node's place and size come
    /// to rest within a share of a physical pixel of it.
    pub(crate) rest_scale: f64,
}

/// How near its target, in physical pixels, a node's place and size come to rest.
pub const REST_PHYSICAL_PX: f64 = 0.25;
/// How slow, in physical pixels per second, they must be to rest there. A critically damped
/// spring at [`REST_PHYSICAL_PX`] from its target moves about 5 px/s.
pub const REST_PHYSICAL_PX_PER_S: f64 = 6.0;

impl Clone for SceneGraph {
    fn clone(&self) -> Self {
        let paint_cache = self.paint_cache.lock().ok().map_or_else(
            || Mutex::new(PaintOrderCache::default()),
            |c| {
                Mutex::new(PaintOrderCache {
                    key: c.key,
                    nodes: Arc::clone(&c.nodes),
                    damage: Arc::clone(&c.damage),
                    rebuilds: c.rebuilds,
                    resolved: c.resolved.clone(),
                    resolved_global: c.resolved_global,
                    build_seq: c.build_seq,
                    patchable: c.patchable,
                    tiles: c.tiles,
                    shares: Vec::new(),
                    since: c.since,
                    patched: c.patched.clone(),
                    patches: c.patches,
                    built: c.built,
                    entry_revs: c.entry_revs.clone(),
                })
            },
        );
        Self {
            next_id: self.next_id,
            generation: self.generation,
            root: self.root,
            nodes: self.nodes.clone(),
            surfaces: self.surfaces.clone(),
            damage: self.damage.clone(),
            overrides: self.overrides.clone(),
            layer_effects: self.layer_effects.clone(),
            paint_cache,
            node_revs: self.node_revs.clone(),
            journal: self.journal.clone(),
            structure_gen: self.structure_gen,
            last_damage_snapshot: self.last_damage_snapshot.clone(),
            last_damage_key: self.last_damage_key,
            motion: self.motion.clone(),
            hit_places: self.hit_places.clone(),
            ticks: self.ticks,
            springs_running: Mutex::new(None),
            rest_scale: self.rest_scale,
        }
    }
}

impl Default for SceneGraph {
    fn default() -> Self {
        Self::new()
    }
}

impl SceneGraph {
    /// Monotonic generation counter bumped on every structural, transform, clip, opacity,
    /// surface, or override mutation.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    #[inline]
    fn bump_generation(&mut self) {
        self.generation = self.generation.wrapping_add(1);
    }

    /// Node `id` changed: bump the generation and record it as the node's revision.
    #[inline]
    fn touch(&mut self, id: SceneNodeId) {
        self.bump_generation();
        self.node_revs.insert(id, self.generation);
        self.record_touch(id);
    }

    /// Note in the journal that node `id` changes now, with its place in the paint order as it
    /// is before the change (the caller changes it after this).
    fn record_touch(&mut self, id: SceneNodeId) {
        let made = (self.paint_cache.get_mut())
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .key
            .map_or(0, |k| k.graph_gen);
        // What the paint order already has needs no patch.
        if self.journal.first().is_some_and(|t| t.generation <= made) {
            self.journal.retain(|t| t.generation > made);
        }
        if self.journal.iter().any(|t| t.id == id) {
            return;
        }
        let Some(node) = self.nodes.get(&id) else {
            self.structure_changed();
            return;
        };
        if self.journal.len() >= JOURNAL_LIMIT {
            self.structure_changed();
            return;
        }
        self.journal.push(Touched {
            id,
            generation: self.generation,
            parent: node.parent,
            z_index: node.z_index,
            shows: node.shows(),
            children: children_key(&node.children),
        });
    }

    /// A change the journal does not describe: the next paint order is built anew.
    fn structure_changed(&mut self) {
        self.structure_gen = self.generation;
        self.journal.clear();
    }

    fn node_rev(&self, id: SceneNodeId) -> u64 {
        self.node_revs.get(&id).copied().unwrap_or(0)
    }

    /// Number of times the flattened paint-order cache has been rebuilt (for telemetry and tests).
    #[must_use]
    pub fn paint_order_cache_rebuilds(&self) -> u64 {
        self.paint_cache.lock().map_or(0, |c| c.rebuilds)
    }

    /// The paint order as it is now, its revision (the count of builds and patches), and whether
    /// `changed` holds the entries written after revision `rev`: a renderer that kept what it made
    /// of the paint order at `rev` makes those again (`poise_render::KeptGraph`). `false` when the
    /// whole list was built anew after `rev`.
    pub fn paint_order_changes_since(
        &self,
        rev: u64,
        changed: &mut Vec<usize>,
    ) -> (Arc<[ResolvedNode]>, u64, bool) {
        let nodes = self.collect_paint_order();
        let cache = (self.paint_cache.lock()).unwrap_or_else(std::sync::PoisonError::into_inner);
        changed.clear();
        if cache.built > rev || cache.entry_revs.len() != nodes.len() {
            return (nodes, cache.rebuilds, false);
        }
        changed.extend(
            (cache.entry_revs.iter().enumerate())
                .filter(|&(_, &r)| r > rev)
                .map(|(i, _)| i),
        );
        (nodes, cache.rebuilds, true)
    }

    /// Make the next paint order by the walk over the whole scene, not by a patch: for tests that
    /// compare the two.
    #[doc(hidden)]
    pub fn walk_paint_order_in_full(&mut self) {
        self.structure_changed();
    }

    /// How many of those were patches of the list where nodes changed, not walks of the whole
    /// scene (for telemetry and tests).
    #[must_use]
    pub fn paint_order_patches(&self) -> u64 {
        self.paint_cache.lock().map_or(0, |c| c.patches)
    }

    /// Walk up the ancestor chain of `id` to compute its accumulated world transform `Mat4`.
    #[must_use]
    pub fn world_transform(&self, id: SceneNodeId) -> Option<Mat4> {
        let mut chain = Vec::with_capacity(8);
        let mut cur = Some(id);
        while let Some(nid) = cur {
            let node = self.nodes.get(&nid)?;
            chain.push(node.transform);
            cur = node.parent;
            if chain.len() > 64 {
                break;
            }
        }
        let mut acc = Mat4::IDENTITY;
        for m in chain.into_iter().rev() {
            acc = acc * m;
        }
        Some(acc)
    }

    /// Compute the world-space axis-aligned bounding box of `id` through its ancestor transforms.
    #[must_use]
    pub fn world_bounds(&self, id: SceneNodeId) -> Option<Rect> {
        let node = self.nodes.get(&id)?;
        let wt = self.world_transform(id)?;
        Some(wt.transform_rect_aabb(node.local_rect))
    }

    /// Compute the effective accumulated opacity of `id` through its ancestor chain.
    #[must_use]
    pub fn world_opacity(&self, id: SceneNodeId) -> Option<f32> {
        let mut opacity = 1.0_f32;
        let mut cur = Some(id);
        let mut depth = 0;
        while let Some(nid) = cur {
            let node = self.nodes.get(&nid)?;
            opacity = (opacity * node.opacity).clamp(0.0, 1.0);
            cur = node.parent;
            depth += 1;
            if depth > 64 {
                break;
            }
        }
        Some(opacity)
    }

    /// Compute the effective `only_output` constraint of `id` (nearest ancestor or self).
    #[must_use]
    pub fn effective_only_output(&self, id: SceneNodeId) -> Option<Rect> {
        let mut cur = Some(id);
        let mut depth = 0;
        while let Some(nid) = cur {
            let node = self.nodes.get(&nid)?;
            if node.only_output.is_some() {
                return node.only_output;
            }
            cur = node.parent;
            depth += 1;
            if depth > 64 {
                break;
            }
        }
        None
    }

    /// Surfaces that are left out of the paint order only because their own client set their
    /// alpha to zero (`wp_alpha_modifier_v1`), with their world bounds and `only_output`.
    ///
    /// They still take frame callbacks. A client that fades a surface in from zero, or out to
    /// zero, draws each step on a `wl_surface.frame` callback (GTK's frame clock does), so
    /// without one the fade never moves: a surface that maps at alpha 0 would stay invisible,
    /// and with `keyboard_interactivity` it would keep the keyboard from every window.
    #[must_use]
    pub fn surfaces_hidden_by_own_alpha(&self) -> Vec<(SurfaceId, Rect, Option<Rect>)> {
        let transparent: std::collections::HashSet<SurfaceId> =
            self.surfaces.transparent_ids().collect();
        if transparent.is_empty()
            || self
                .overrides
                .iter()
                .any(|ov| matches!(ov, SceneOverride::HideBaseLayer { .. }))
        {
            return Vec::new();
        }
        self.nodes
            .values()
            .filter_map(|node| match node.kind {
                SceneNodeKind::SurfaceInstance { surface, .. }
                | SceneNodeKind::CrossfadeSurface { surface, .. }
                | SceneNodeKind::LayerSurface { surface, .. }
                | SceneNodeKind::CloneNode {
                    source: surface, ..
                } if transparent.contains(&surface) => Some((node.id, surface)),
                _ => None,
            })
            .filter(|&(id, _)| self.is_drawn_but_for_alpha(id))
            .filter_map(|(id, surface)| {
                Some((
                    surface,
                    self.world_bounds(id)?,
                    self.effective_only_output(id),
                ))
            })
            .collect()
    }

    /// `id` and every ancestor up to the root are visible and not faded out by Poise.
    fn is_drawn_but_for_alpha(&self, id: SceneNodeId) -> bool {
        let mut cur = id;
        for _ in 0..64 {
            let Some(node) = self.nodes.get(&cur) else {
                return false;
            };
            if !node.visible || node.opacity <= 0.001 {
                return false;
            }
            match node.parent {
                Some(parent) => cur = parent,
                None => return cur == self.root,
            }
        }
        false
    }

    /// True if `id` and all of its ancestors are visible.
    #[must_use]
    pub fn is_effectively_visible(&self, id: SceneNodeId) -> bool {
        let mut cur = Some(id);
        let mut depth = 0;
        while let Some(nid) = cur {
            let Some(node) = self.nodes.get(&nid) else {
                return false;
            };
            if !node.visible || node.opacity <= 0.001 {
                return false;
            }
            cur = node.parent;
            depth += 1;
            if depth > 64 {
                break;
            }
        }
        true
    }

    #[must_use]
    pub fn new() -> Self {
        let root = SceneNodeId(1);
        let mut nodes = BTreeMap::new();
        nodes.insert(
            root,
            SceneNode {
                id: root,
                parent: None,
                children: Vec::new(),
                kind: SceneNodeKind::Root,
                local_rect: Rect::ZERO,
                transform: Mat4::IDENTITY,
                opacity: 1.0,
                desaturation: 0.0,
                clip: None,
                clip_rect: None,
                z_index: 0,
                visible: true,
                only_output: None,
                anim_rect: None,
                anim_opacity: None,
                hit: HitTag::Auto,
            },
        );
        Self {
            next_id: 2,
            generation: 1,
            root,
            nodes,
            surfaces: SurfaceStore::new(),
            damage: DamageTracker::new(),
            overrides: Vec::new(),
            layer_effects: BTreeMap::new(),
            paint_cache: Mutex::new(PaintOrderCache::default()),
            node_revs: FastMap::default(),
            journal: Vec::new(),
            structure_gen: 0,
            last_damage_snapshot: None,
            last_damage_key: None,
            motion: crate::motion::Motions::default(),
            hit_places: BTreeMap::new(),
            ticks: 0,
            springs_running: Mutex::new(None),
            rest_scale: 1.0,
        }
    }

    pub fn add_node(
        &mut self,
        parent: SceneNodeId,
        kind: SceneNodeKind,
        local_rect: Rect,
    ) -> SceneNodeId {
        let id = SceneNodeId(self.next_id);
        self.next_id += 1;
        let parent_wt = self.world_transform(parent).unwrap_or(Mat4::IDENTITY);
        let node = SceneNode {
            id,
            parent: Some(parent),
            children: Vec::new(),
            kind,
            local_rect,
            transform: Mat4::IDENTITY,
            opacity: 1.0,
            desaturation: 0.0,
            clip: None,
            clip_rect: None,
            z_index: 0,
            visible: true,
            only_output: None,
            anim_rect: None,
            anim_opacity: None,
            hit: HitTag::Auto,
        };
        self.nodes.insert(id, node);
        if let Some(p) = self.nodes.get_mut(&parent) {
            p.children.push(id);
        }
        self.touch(parent);
        self.touch(id);
        self.structure_changed();
        self.damage
            .add_rect(parent_wt.transform_rect_aabb(local_rect));
        id
    }

    /// Move node `id`, with everything below it, under `parent`, as its last child. Rects stay
    /// as they are; only the transforms, opacity and output of the ancestors change. Nothing
    /// happens when `id` is the root, either node is missing, or `parent` lies below `id`.
    pub fn reparent(&mut self, id: SceneNodeId, parent: SceneNodeId) {
        if id == self.root || !self.nodes.contains_key(&parent) {
            return;
        }
        let Some(old) = self.nodes.get(&id).map(|n| n.parent) else {
            return;
        };
        if old == Some(parent) {
            return;
        }
        let mut up = Some(parent);
        while let Some(at) = up {
            if at == id {
                return;
            }
            up = self.nodes.get(&at).and_then(|n| n.parent);
        }
        let before = self.world_bounds(id);
        if let Some(old) = old.and_then(|o| self.nodes.get_mut(&o)) {
            old.children.retain(|c| *c != id);
        }
        if let Some(p) = self.nodes.get_mut(&parent) {
            p.children.push(id);
        }
        if let Some(n) = self.nodes.get_mut(&id) {
            n.parent = Some(parent);
        }
        if let Some(old) = old {
            self.touch(old);
        }
        self.touch(parent);
        self.touch(id);
        self.structure_changed();
        for rect in [before, self.world_bounds(id)].into_iter().flatten() {
            self.damage.add_rect(rect);
        }
    }

    /// Create a zero-copy `CloneNode` pointing to an existing `SurfaceSource`.
    pub fn add_clone(
        &mut self,
        parent: SceneNodeId,
        source: SurfaceId,
        window: Option<WindowId>,
        local_rect: Rect,
        prefer_mipmapped: bool,
    ) -> SceneNodeId {
        self.add_node(
            parent,
            SceneNodeKind::CloneNode {
                source,
                window,
                prefer_mipmapped,
                cut: None,
            },
            local_rect,
        )
    }

    pub fn remove_node(&mut self, id: SceneNodeId) {
        if id == self.root {
            return;
        }
        let removed_world_aabb = self.world_bounds(id);
        self.motion.forget(id);
        self.hit_places.remove(&id);
        if let Some(node) = self.nodes.remove(&id) {
            self.bump_generation();
            self.structure_changed();
            self.node_revs.remove(&id);
            if let Some(aabb) = removed_world_aabb {
                self.damage.add_rect(aabb);
            }
            if let Some(parent_id) = node.parent
                && let Some(parent) = self.nodes.get_mut(&parent_id)
            {
                parent.children.retain(|&c| c != id);
                self.touch(parent_id);
                self.structure_changed();
            }
            for child in node.children {
                self.remove_node(child);
            }
        }
    }

    /// Let every node that draws or blurs behind surface `from` do that for `to`, of no window.
    /// Returns the nodes that draw it.
    pub fn redirect_surface(&mut self, from: SurfaceId, to: SurfaceId) -> Vec<SceneNodeId> {
        let uses = |n: &SceneNode| {
            n.kind.surface_id() == Some(from)
                || matches!(n.kind, SceneNodeKind::BackdropBlur { surface, .. } if surface == from)
        };
        let users = self.nodes.values().filter(|n| uses(n)).map(|n| n.id);
        let mut users: Vec<SceneNodeId> = users.collect();
        for &id in &users {
            let Some(node) = self.get_mut(id) else {
                continue;
            };
            match &mut node.kind {
                SceneNodeKind::SurfaceInstance {
                    surface, window, ..
                }
                | SceneNodeKind::CrossfadeSurface {
                    surface, window, ..
                }
                | SceneNodeKind::CloneNode {
                    source: surface,
                    window,
                    ..
                } => {
                    *surface = to;
                    *window = None;
                }
                SceneNodeKind::LayerSurface { surface, .. }
                | SceneNodeKind::BackdropBlur { surface, .. } => *surface = to,
                _ => {}
            }
        }
        users.retain(|id| self.get(*id).is_some_and(|n| n.kind.surface_id().is_some()));
        users
    }

    /// Let node `id` and what is below it take hits as if the node were at `place` (in the
    /// coordinates of its rect), wherever it is drawn: a window on its way to its place has its
    /// input there at once. An empty `place` takes no hits, `None` those where it is drawn.
    pub fn set_hit_place(&mut self, id: SceneNodeId, place: Option<Rect>) {
        if self.hit_places.get(&id).copied() == place {
            return;
        }
        match place {
            Some(place) if self.nodes.contains_key(&id) => {
                self.hit_places.insert(id, place);
            }
            _ => {
                self.hit_places.remove(&id);
            }
        }
        self.bump_generation();
    }

    /// The place set for `id` or the nearest node above it that has one, with that node.
    #[must_use]
    pub fn hit_place(&self, id: SceneNodeId) -> Option<(SceneNodeId, Rect)> {
        if self.hit_places.is_empty() {
            return None;
        }
        let up = |id: &SceneNodeId| self.nodes.get(id).and_then(|n| n.parent);
        std::iter::successors(Some(id), up)
            .take(64)
            .find_map(|id| Some((id, *self.hit_places.get(&id)?)))
    }

    #[must_use]
    pub fn get(&self, id: SceneNodeId) -> Option<&SceneNode> {
        self.nodes.get(&id)
    }

    pub fn get_mut(&mut self, id: SceneNodeId) -> Option<&mut SceneNode> {
        if self.nodes.contains_key(&id) {
            self.touch(id);
            self.nodes.get_mut(&id)
        } else {
            None
        }
    }

    /// Replace `layer_effects` if changed, bumping the graph generation without forcing a coarse
    /// full-screen damage mark (world-space diffing damages only affected glass nodes).
    pub fn set_layer_effects(&mut self, effects: BTreeMap<String, LayerEffects>) -> bool {
        if self.layer_effects != effects {
            self.layer_effects = effects;
            self.bump_generation();
            self.structure_changed();
            true
        } else {
            false
        }
    }

    /// The largest scale of the outputs: places and sizes rest within a quarter of a pixel of that
    /// output, which is less in logical units where pixels are smaller.
    pub fn set_rest_scale(&mut self, scale: f64) {
        if scale.is_finite() && scale > 0.0 {
            self.rest_scale = scale;
        }
    }

    /// Set a spring-animated target rect for `id`, preserving any in-flight velocity.
    pub fn animate_rect_to(&mut self, id: SceneNodeId, target: Rect, config: SpringConfig) {
        if let Some(node) = self.nodes.get_mut(&id) {
            match &mut node.anim_rect {
                Some(spring) => {
                    spring.set_config(config);
                    spring.set_target(target);
                }
                None => {
                    let mut spring = SpringRect::new(node.local_rect, config);
                    spring.set_target(target);
                    node.anim_rect = Some(spring);
                }
            }
            self.touch(id);
        }
    }

    /// Set non-destructive composition overrides (e.g. active OverviewMode) without coarse
    /// full-screen invalidation: `commit_damage_diff` diffs exact world-space AABBs.
    pub fn set_overrides(&mut self, overrides: Vec<SceneOverride>) {
        if self.overrides != overrides {
            self.overrides = overrides;
            self.bump_generation();
            self.structure_changed();
        }
    }

    /// Temporarily swap composition overrides (e.g. for screencopy capture), bumping generation.
    pub fn replace_overrides(&mut self, overrides: Vec<SceneOverride>) -> Vec<SceneOverride> {
        let prev = std::mem::replace(&mut self.overrides, overrides);
        if prev != self.overrides {
            self.bump_generation();
            self.structure_changed();
        }
        prev
    }

    /// Returns `true` if any node in the graph currently has an unsettled spring animation.
    #[must_use]
    pub fn has_active_animations(&self) -> bool {
        self.motion.is_animating() || self.node_springs_running()
    }

    /// Whether a node's rect or opacity spring still runs. Springs change only through a mutation
    /// (which bumps the generation) or `tick_f64` (which counts), so the answer is kept until one
    /// of those happens.
    fn node_springs_running(&self) -> bool {
        let scan = || {
            self.nodes.values().any(|n| {
                n.anim_rect.as_ref().is_some_and(|s| !s.is_settled())
                    || n.anim_opacity.as_ref().is_some_and(|s| !s.is_settled())
            })
        };
        let mut kept = self
            .springs_running
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((generation, ticks, running)) = *kept
            && generation == self.generation
            && ticks == self.ticks
        {
            debug_assert_eq!(
                running,
                scan(),
                "a spring changed without a generation bump or a tick"
            );
            return running;
        }
        let running = scan();
        *kept = Some((self.generation, self.ticks, running));
        running
    }

    /// Advance all analytical `f64` spring animations by `dt_secs`.
    /// Returns `true` if any animation is still running.
    pub fn tick(&mut self, dt_secs: f32) -> bool {
        self.tick_f64(f64::from(dt_secs))
    }

    /// Advance all analytical `f64` spring animations by `dt_secs` (`f64`).
    /// Returns `true` if any animation is still running.
    pub fn tick_f64(&mut self, dt_secs: f64) -> bool {
        // Kept from the last mutation or tick: with no node spring running, a step moves none of
        // them, and the walk over every node is left out (a frame of a look fade at 40 windows
        // spent most of its tick there).
        let springs = self.node_springs_running();
        self.ticks = self.ticks.wrapping_add(1);
        let views = self.step_views(dt_secs);
        if !springs {
            #[cfg(debug_assertions)]
            for node in self.nodes.values() {
                if let Some(spring) = &node.anim_rect {
                    debug_assert!(
                        node.local_rect.approx_eq(spring.current(), 0.01),
                        "a resting rect spring of node {:?} is not where the node is",
                        node.id
                    );
                }
                if let Some(spring) = &node.anim_opacity {
                    debug_assert!(
                        (node.opacity - spring.value_f32().clamp(0.0, 1.0)).abs() <= 1e-4,
                        "a resting opacity spring of node {:?} is not the node's opacity",
                        node.id
                    );
                }
            }
            *self
                .springs_running
                .get_mut()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                Some((self.generation, self.ticks, false));
            return views;
        }
        let mut animating = false;
        let mut cuts_moved = false;
        let mut changed_nodes: Vec<(SceneNodeId, Rect, Rect)> = Vec::new();
        let rest_scale = self.rest_scale;
        for node in self.nodes.values_mut() {
            if let Some(spring) = &mut node.anim_rect {
                let prev = node.local_rect;
                let still = spring.step_to_rest(
                    dt_secs,
                    REST_PHYSICAL_PX / rest_scale,
                    REST_PHYSICAL_PX_PER_S / rest_scale,
                );
                let next = spring.current();
                if !prev.approx_eq(next, 0.01) {
                    changed_nodes.push((node.id, prev, next));
                    if node.clip_rect == Some(prev) {
                        node.clip_rect = Some(next);
                        cuts_moved = true;
                    }
                    node.local_rect = next;
                }
                animating |= still;
            }
            if let Some(op_spring) = &mut node.anim_opacity {
                let prev = node.opacity;
                let still = op_spring.step(dt_secs);
                let next_op = op_spring.value_f32().clamp(0.0, 1.0);
                if (prev - next_op).abs() > 1e-4 {
                    changed_nodes.push((node.id, node.local_rect, node.local_rect));
                    node.opacity = next_op;
                }
                animating |= still;
            }
        }
        if !changed_nodes.is_empty() {
            self.bump_generation();
            for &(id, _, _) in &changed_nodes {
                self.node_revs.insert(id, self.generation);
                // Rects and opacity only: no node changes its place in the paint order.
                self.record_touch(id);
            }
            if cuts_moved {
                // What they cut comes into sight or goes.
                self.structure_changed();
            }
            // The parts of a window move together, under one parent.
            let mut above: Option<(SceneNodeId, Mat4)> = None;
            for (id, prev_local, next_local) in changed_nodes {
                let Some((transform, parent)) = self.get(id).map(|n| (n.transform, n.parent))
                else {
                    continue;
                };
                let wt = match (parent, above) {
                    (None, _) => transform,
                    (Some(parent), Some((of, wt))) if of == parent => wt * transform,
                    (Some(parent), _) => {
                        let wt = self.world_transform(parent).unwrap_or(Mat4::IDENTITY);
                        above = Some((parent, wt));
                        wt * transform
                    }
                };
                let prev_world = wt.transform_rect_aabb(prev_local);
                let next_world = wt.transform_rect_aabb(next_local);
                self.damage.add_moved_rect(prev_world, next_world);
            }
        }
        *self
            .springs_running
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some((self.generation, self.ticks, animating));
        views || animating
    }

    fn cache_key(&self) -> PaintCacheKey {
        PaintCacheKey {
            graph_gen: self.generation,
            surface_gen: self.surfaces.generation(),
            layer_effects_hash: hash_layer_effects(&self.layer_effects),
            overrides_hash: hash_overrides(&self.overrides),
        }
    }

    /// Diff the current resolved paint order against the previous committed frame snapshot in
    /// world space, automatically emitting exact `old_world_aabb ∪ new_world_aabb` damage rects
    /// for added, removed, moved/resized, animated, visually modified, or reordered nodes.
    ///
    /// Returns the world-space damage rects emitted by this diff (empty when unchanged).
    pub fn commit_damage_diff(&mut self) -> Vec<Rect> {
        let key = self.cache_key();
        if self.last_damage_key == Some(key) && self.last_damage_snapshot.is_some() {
            return Vec::new();
        }

        let (paint_list, damage) = self.paint_order_and_damage();
        if let Some(emitted) = self.diff_patched(key, &paint_list, &damage) {
            return emitted;
        }
        let curr: Vec<NodeDamageState> = paint_list
            .iter()
            .zip(damage.iter())
            .enumerate()
            .map(
                |(idx, (node, &(world_aabb, visual_fingerprint)))| NodeDamageState {
                    id: node.id,
                    world_aabb,
                    visual_fingerprint,
                    buffer: node.buffer,
                    paint_order: idx as u32,
                },
            )
            .collect();

        let emitted = if let Some(prev) = &self.last_damage_snapshot {
            let mut consumed_surfaces = Vec::new();
            let rects = self.damage.diff_snapshots(prev, &curr, |_, next| {
                let node = &paint_list[next.paint_order as usize];
                let sid = node.surface_id()?;
                let src = self.surfaces.get(sid)?;
                if src.pending_damage.is_empty() {
                    return None;
                }
                let buf = node.buffer?;
                if buf.width == 0 || buf.height == 0 {
                    return None;
                }
                let world_rects: Vec<Rect> = src
                    .pending_damage
                    .iter()
                    .filter_map(|&d| node.buffer_damage_to_world(d))
                    .collect();
                consumed_surfaces.push(sid);
                // Empty when the client damaged only what is not seen: nothing to redraw.
                Some(world_rects)
            });
            for sid in consumed_surfaces {
                let _ = self.surfaces.take_damage(sid);
            }
            rects
        } else {
            let mut initial = Vec::with_capacity(curr.len());
            for state in &curr {
                if !state.world_aabb.is_empty() {
                    self.damage.add_rect(state.world_aabb);
                    initial.push(state.world_aabb);
                }
            }
            initial
        };

        self.last_damage_snapshot = Some(curr);
        self.last_damage_key = Some(self.cache_key());
        self.diffed_at(key);
        emitted
    }

    /// The paint order of `key` was diffed: what is patched from now on differs from that.
    fn diffed_at(&mut self, key: PaintCacheKey) {
        let cache = (self.paint_cache.get_mut()).unwrap_or_else(std::sync::PoisonError::into_inner);
        if cache.key == Some(key) {
            cache.since = Some(key);
            cache.patched.clear();
        }
    }

    /// The damage diff of a paint order that was only patched since the last diff: only the
    /// patched entries are compared, and written into the snapshot. `None` when that cannot be
    /// (the list was built anew, or the snapshot is of another list).
    fn diff_patched(
        &mut self,
        key: PaintCacheKey,
        paint_list: &[ResolvedNode],
        damage: &[(Rect, u64)],
    ) -> Option<Vec<Rect>> {
        let cache = (self.paint_cache.get_mut()).unwrap_or_else(std::sync::PoisonError::into_inner);
        let since = cache.since?;
        if cache.key != Some(key) || self.last_damage_key != Some(since) {
            return None;
        }
        let prev = self.last_damage_snapshot.as_mut()?;
        if prev.len() != paint_list.len() {
            return None;
        }
        let mut patched = std::mem::take(&mut cache.patched);
        patched.sort_unstable();
        patched.dedup();
        if patched
            .iter()
            .any(|&i| prev.get(i).is_none_or(|p| p.id != paint_list[i].id))
        {
            cache.patched = patched;
            return None;
        }
        let mut emitted = Vec::new();
        let mut consumed_surfaces = Vec::new();
        for &idx in &patched {
            let node = &paint_list[idx];
            let (world_aabb, visual_fingerprint) = damage[idx];
            let next = NodeDamageState {
                id: node.id,
                world_aabb,
                visual_fingerprint,
                buffer: node.buffer,
                paint_order: idx as u32,
            };
            let surfaces = &self.surfaces;
            // A patched entry keeps its index: it is never reordered.
            self.damage.diff_node(
                Some(&prev[idx]),
                &next,
                false,
                &mut |_, _| {
                    let sid = node.surface_id()?;
                    let src = surfaces.get(sid)?;
                    if src.pending_damage.is_empty() {
                        return None;
                    }
                    let buf = node.buffer?;
                    if buf.width == 0 || buf.height == 0 {
                        return None;
                    }
                    let world_rects: Vec<Rect> = (src.pending_damage.iter())
                        .filter_map(|&d| node.buffer_damage_to_world(d))
                        .collect();
                    consumed_surfaces.push(sid);
                    Some(world_rects)
                },
                &mut emitted,
            );
            prev[idx] = next;
        }
        for sid in consumed_surfaces {
            let _ = self.surfaces.take_damage(sid);
        }
        patched.clear();
        cache.patched = patched;
        self.last_damage_key = Some(key);
        cache.since = Some(key);
        Some(emitted)
    }

    /// Compute or return the generation-cached flattened back-to-front paint list
    /// (shared across `poise-render`, `poise-input`, and `poise-backend` with zero redundant
    /// tree traversals or `Vec` allocations when the graph hasn't changed).
    #[must_use]
    pub fn collect_paint_order(&self) -> Arc<[ResolvedNode]> {
        self.paint_order_and_damage().0
    }

    /// The paint order, and for each of its nodes what the damage diff compares. Built again
    /// only when the graph changed, and then each node's resolved entry is reused while the node,
    /// its surface and what it inherits stay the same (docs/history/efficiency.md): a
    /// frame that moves one window resolves that window's nodes, not the desktop's.
    fn paint_order_and_damage(&self) -> PaintAndDamage {
        let key = self.cache_key();
        let mut cache = self
            .paint_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if cache.key == Some(key) {
            return (Arc::clone(&cache.nodes), Arc::clone(&cache.damage));
        }
        if let Some(made) = cache.key
            && made.surface_gen == key.surface_gen
            && made.layer_effects_hash == key.layer_effects_hash
            && made.overrides_hash == key.overrides_hash
            && self.structure_gen <= made.graph_gen
            && cache.patchable
            && self.patch_paint_order(&mut cache, made.graph_gen)
        {
            #[cfg(debug_assertions)]
            {
                let (full, full_damage) = self.build_paint_order(None);
                assert!(
                    *full == *cache.nodes && *full_damage == *cache.damage,
                    "a patched paint order differs from the full walk"
                );
            }
            cache.key = Some(key);
            cache.rebuilds = cache.rebuilds.wrapping_add(1);
            cache.patches = cache.patches.wrapping_add(1);
            return (Arc::clone(&cache.nodes), Arc::clone(&cache.damage));
        }
        let global = (key.layer_effects_hash, key.overrides_hash);
        if cache.resolved_global != Some(global) {
            cache.resolved.clear();
            cache.resolved_global = Some(global);
        }
        cache.build_seq = cache.build_seq.wrapping_add(1);
        let seq = cache.build_seq;
        let mut resolved = std::mem::take(&mut cache.resolved);
        let (nodes, damage) = self.build_paint_order(Some((&mut resolved, seq)));
        resolved.retain(|_, c| c.seen == seq);
        #[cfg(debug_assertions)]
        {
            let (full, full_damage) = self.build_paint_order(None);
            assert!(
                full == nodes && full_damage == damage,
                "the paint order reused a node that changed: a mutation did not touch its node"
            );
        }
        cache.resolved = resolved;
        cache.key = Some(key);
        cache.patchable =
            !(self.overrides.iter()).any(|ov| matches!(ov, SceneOverride::HideBaseLayer { .. }));
        cache.tiles = nodes.iter().any(|n| follows_content(&n.kind));
        cache.since = None;
        cache.patched.clear();
        cache.nodes = nodes.into();
        cache.damage = damage.into();
        cache.rebuilds = cache.rebuilds.wrapping_add(1);
        cache.built = cache.rebuilds;
        let (built, len) = (cache.built, cache.nodes.len());
        cache.entry_revs.clear();
        cache.entry_revs.resize(len, built);
        (Arc::clone(&cache.nodes), Arc::clone(&cache.damage))
    }

    /// Patch the paint order of `cache`, made at generation `made`, with the nodes changed since,
    /// which the journal lists: each changed subtree is resolved again and written over its entries,
    /// when it is drawn as as many entries as before, in the same order. A window that moves
    /// changes its own nodes alone, and a frame of it costs those, not the desktop (the drag
    /// shortcut, docs/history/efficiency.md). `false` when the paint order must be built anew:
    /// a node changed its height, its children or whether it shows, or more changed than the
    /// journal holds.
    fn patch_paint_order(&self, cache: &mut PaintOrderCache, made: u64) -> bool {
        let touched = self.journal.iter().filter(|t| t.generation > made);
        let mut roots: Vec<SceneNodeId> = Vec::new();
        for t in touched.clone() {
            let Some(node) = self.nodes.get(&t.id) else {
                return false;
            };
            if node.parent != t.parent
                || node.z_index != t.z_index
                || node.shows() != t.shows
                || children_key(&node.children) != t.children
                || t.id == self.root
            {
                return false;
            }
            // Under another changed node: that one's walk resolves it.
            let up = |id: &SceneNodeId| self.nodes.get(id).and_then(|n| n.parent);
            let under_changed = std::iter::successors(node.parent, up)
                .take(64)
                .any(|a| touched.clone().any(|o| o.id == a));
            if !under_changed {
                roots.push(t.id);
            }
        }
        let ancestor_none: Arc<[ResolvedClip]> = Arc::from([]);
        let mut chain: Vec<&SceneNode> = Vec::new();
        let mut out = Vec::new();
        let mut damage = Vec::new();
        let mut members: Vec<SceneNodeId> = Vec::new();
        for root in roots {
            // What the root inherits, from the scene's root down, as the walk gives it.
            chain.clear();
            let mut at = self.nodes.get(&root).and_then(|n| n.parent);
            while let Some(id) = at {
                let Some(node) = self.nodes.get(&id) else {
                    return false;
                };
                chain.push(node);
                at = node.parent;
                if chain.len() > 64 {
                    return false;
                }
            }
            if chain.last().is_none_or(|n| n.id != self.root) {
                return false;
            }
            let mut inherited = Some((
                Inherited {
                    transform: Mat4::IDENTITY,
                    opacity: 1.0,
                    desaturation: 0.0,
                    only_output: None,
                    offscreen_clip: false,
                    clip_rect: None,
                },
                Arc::clone(&ancestor_none),
            ));
            for node in chain.iter().rev() {
                inherited = inherited.and_then(|(parent, clips)| {
                    if !node.shows() {
                        return None;
                    }
                    let (next, own) = self.inherit(node, parent, &clips)?;
                    Some((next, own.unwrap_or(clips)))
                });
            }
            out.clear();
            damage.clear();
            let node = self
                .nodes
                .get(&root)
                .expect("a root of the patch is in the scene");
            if let Some((parent, clips)) = inherited
                && node.shows()
            {
                let mut walk = Walk {
                    cache: None,
                    out: &mut out,
                    damage: &mut damage,
                    level: Vec::new(),
                };
                self.walk_node(node, parent, &clips, &mut walk);
            }
            // Its entries before: they follow each other, as the walk goes depth first.
            members.clear();
            let mut stack = vec![root];
            while let Some(id) = stack.pop() {
                if members.len() >= JOURNAL_LIMIT {
                    return false;
                }
                members.push(id);
                if let Some(n) = self.nodes.get(&id) {
                    stack.extend(n.children.iter().copied());
                }
            }
            let mut first = None;
            let mut count = 0;
            for (i, entry) in cache.nodes.iter().enumerate() {
                if members.contains(&entry.id) {
                    if first.is_some_and(|f| f + count != i) {
                        return false;
                    }
                    first.get_or_insert(i);
                    count += 1;
                }
            }
            if count != out.len() {
                return false;
            }
            let Some(first) = first else {
                continue;
            };
            let same_order = (cache.nodes[first..first + count].iter())
                .zip(&out)
                .all(|(a, b)| a.id == b.id);
            if !same_order {
                return false;
            }
            // Written in place when nothing else holds the list, as is usual between frames.
            if Arc::get_mut(&mut cache.nodes).is_none() {
                cache.nodes = Arc::from(&cache.nodes[..]);
            }
            if Arc::get_mut(&mut cache.damage).is_none() {
                cache.damage = Arc::from(&cache.damage[..]);
            }
            let nodes = Arc::get_mut(&mut cache.nodes).expect("the list is not shared");
            let keys = Arc::get_mut(&mut cache.damage).expect("the list is not shared");
            let rev = cache.rebuilds.wrapping_add(1);
            for (k, (node, key)) in out.drain(..).zip(damage.drain(..)).enumerate() {
                nodes[first + k] = node;
                keys[first + k] = key;
                cache.patched.push(first + k);
                cache.entry_revs[first + k] = rev;
            }
        }
        if cache.tiles {
            self.patch_content_below(cache);
        }
        true
    }

    /// After a patch, the x-ray backdrops whose content below changed (another window moved
    /// over or away from them, or they moved) are written with it, as the full walk would.
    /// Re-walked entries come out of the walk without it.
    fn patch_content_below(&self, cache: &mut PaintOrderCache) {
        let rev = cache.rebuilds.wrapping_add(1);
        let mut shares = std::mem::take(&mut cache.shares);
        content_below_shares(&cache.nodes, &mut shares);
        for &(i, share) in &shares {
            let rewalked = cache.entry_revs[i] == rev;
            if !rewalked && cache.nodes[i].content_below.to_bits() == share.to_bits() {
                continue;
            }
            if rewalked && share <= 0.0 {
                continue;
            }
            if Arc::get_mut(&mut cache.nodes).is_none() {
                cache.nodes = Arc::from(&cache.nodes[..]);
            }
            if Arc::get_mut(&mut cache.damage).is_none() {
                cache.damage = Arc::from(&cache.damage[..]);
            }
            let nodes = Arc::get_mut(&mut cache.nodes).expect("the list is not shared");
            let keys = Arc::get_mut(&mut cache.damage).expect("the list is not shared");
            let own = if rewalked {
                keys[i].1
            } else {
                damage_key(&nodes[i]).1
            };
            nodes[i].content_below = share;
            keys[i].1 = keyed_with_share(own, share);
            if !rewalked {
                cache.patched.push(i);
                cache.entry_revs[i] = rev;
            }
        }
        cache.shares = shares;
    }

    /// Resolve the paint order, reusing what `cache` holds (with the build's number) when given.
    fn build_paint_order(
        &self,
        cache: Option<(&mut FastMap<SceneNodeId, ResolvedCache>, u64)>,
    ) -> (Vec<ResolvedNode>, Vec<(Rect, u64)>) {
        // As many as last time, and some more: a node is most of a kilobyte, so a list that grows
        // step by step copies the desktop several times over.
        let expected = cache.as_ref().map_or(0, |(c, _)| c.len());
        let mut out = Vec::with_capacity(expected + 8);
        // What the damage diff compares, for each node of `out`.
        let mut damage: Vec<(Rect, u64)> = Vec::with_capacity(expected + 8);
        let hide_base = self.overrides.iter().find_map(|ov| match ov {
            SceneOverride::HideBaseLayer { backdrop_color } => Some(*backdrop_color),
            SceneOverride::InjectNode { .. } => None,
        });

        if let Some(backdrop_color) = hide_base {
            let root_rect = self
                .nodes
                .get(&self.root)
                .map_or(Rect::new(0.0, 0.0, 1280.0, 720.0), |n| n.local_rect);
            out.push(ResolvedNode {
                id: SceneNodeId(u64::MAX - 1),
                kind: SceneNodeKind::SolidRect {
                    color: backdrop_color,
                },
                local_rect: root_rect,
                world_transform: Mat4::IDENTITY,
                world_bounds: root_rect,
                surface_bounds: root_rect,
                draw_rect: root_rect,
                opacity: 1.0,
                desaturation: 0.0,
                clip: None,
                local_clip: None,
                ancestor_clips: Arc::from([]),
                clip_rect: None,
                buffer: None,
                src_rect: None,
                input_region: InputRegion::Infinite,
                needs_offscreen_clip: false,
                hit: HitTag::Auto,
                content_below: 0.0,
                glass: None,
                fill_key: None,
                only_output: None,
                color_description: ColorDescription::srgb(),
                rendering_intent: RenderingIntent::Perceptual,
            });
            damage.push(damage_key(&out[0]));
        } else {
            let ancestor_clips: Arc<[ResolvedClip]> = Arc::from([]);
            let mut walk = Walk {
                cache,
                out: &mut out,
                damage: &mut damage,
                level: Vec::with_capacity(64),
            };
            if let Some(root) = self.nodes.get(&self.root).filter(|n| n.shows()) {
                let inherited = Inherited {
                    transform: Mat4::IDENTITY,
                    opacity: 1.0,
                    desaturation: 0.0,
                    only_output: None,
                    offscreen_clip: false,
                    clip_rect: None,
                };
                self.walk_node(root, inherited, &ancestor_clips, &mut walk);
            }
        }

        // Append non-destructive injected override nodes sorted by z_index.
        let mut injected: Vec<&SceneOverride> = self
            .overrides
            .iter()
            .filter(|ov| matches!(ov, SceneOverride::InjectNode { .. }))
            .collect();
        injected.sort_by_key(|ov| match ov {
            SceneOverride::InjectNode { z_index, .. } => *z_index,
            SceneOverride::HideBaseLayer { .. } => i32::MIN,
        });

        for ov in injected {
            if let SceneOverride::InjectNode {
                id,
                kind,
                local_rect,
                transform,
                opacity,
                clip,
                ..
            } = ov
            {
                let resolved = self.resolve_kind_media(kind, *clip, *local_rect, *opacity);
                let world_bounds = transform.transform_rect_aabb(*local_rect);
                let surface_bounds = transform.transform_rect_aabb(resolved.draw_rect);
                let (sx, sy) = transform.approx_2d_scale();
                let world_scale = sx.min(sy).max(1e-4);
                let world_clip = scale_squircle(*clip, world_scale);
                let world_kind = scale_kind_geometry(kind, sx, sy);
                out.push(ResolvedNode {
                    id: *id,
                    kind: world_kind,
                    local_rect: *local_rect,
                    world_transform: *transform,
                    world_bounds,
                    surface_bounds,
                    draw_rect: resolved.draw_rect,
                    opacity: (*opacity * resolved.surf_alpha).clamp(0.0, 1.0),
                    desaturation: 0.0,
                    clip: world_clip,
                    local_clip: *clip,
                    ancestor_clips: Arc::from([]),
                    clip_rect: None,
                    buffer: resolved.buffer,
                    src_rect: resolved.src_rect,
                    input_region: resolved.input_region,
                    needs_offscreen_clip: resolved.needs_offscreen,
                    hit: HitTag::Auto,
                    content_below: 0.0,
                    glass: resolved.glass.map(|g| g.scaled(sx, sy)),
                    fill_key: self.fill_key_for(kind),
                    only_output: None,
                    color_description: resolved.color_description,
                    rendering_intent: resolved.rendering_intent,
                });
                damage.push(damage_key(out.last().expect("pushed")));
            }
        }

        mark_content_below(&mut out, &mut damage);
        (out, damage)
    }

    /// What `node` passes to what is under it, given what it inherits, and the clip stack of its
    /// own when it is a group with a clip. `None` when neither it nor anything under it is drawn
    /// (a blur behind an opaque surface, or a clip that leaves nothing).
    fn inherit(
        &self,
        node: &SceneNode,
        parent: Inherited,
        parent_clips: &Arc<[ResolvedClip]>,
    ) -> Option<(Inherited, Option<Arc<[ResolvedClip]>>)> {
        if let SceneNodeKind::BackdropBlur { surface, .. } = node.kind
            && !self
                .surfaces
                .get(surface)
                .is_some_and(crate::surface::SurfaceSource::is_translucent)
        {
            return None;
        }
        let world_transform = parent.transform * node.transform;
        let opacity = (parent.opacity * node.opacity).clamp(0.0, 1.0);
        let desaturation = (parent.desaturation + node.desaturation).clamp(0.0, 1.0);
        let only_output = node.only_output.or(parent.only_output);
        let clip_rect = match node.clip_rect {
            None => parent.clip_rect,
            Some(local) => {
                let world = world_transform.transform_rect_aabb(local);
                match parent.clip_rect {
                    None => Some(world),
                    Some(parent) => Some(parent.intersection(world).unwrap_or(Rect::ZERO)),
                }
            }
        };
        // Clipped away entirely: neither this node nor anything under it shows or is hit.
        if clip_rect.is_some_and(|c| c.w <= 0.0 || c.h <= 0.0) {
            return None;
        }

        // A group's clip bounds what is under it: one shared stack for all of its nodes.
        let group_clips: Option<Arc<[ResolvedClip]>> = if let SceneNodeKind::Group { .. } =
            node.kind
            && let Some(clip) = node.clip
        {
            let mut clips = parent_clips.to_vec();
            clips.push(ResolvedClip {
                world_transform,
                local_rect: node.local_rect,
                clip,
            });
            Some(clips.into())
        } else {
            None
        };
        let child_offscreen_clip = match node.kind {
            SceneNodeKind::Group { offscreen_required } => {
                parent.offscreen_clip || offscreen_required
            }
            _ => parent.offscreen_clip,
        };
        let inherited = Inherited {
            transform: world_transform,
            opacity,
            desaturation,
            only_output,
            offscreen_clip: child_offscreen_clip,
            clip_rect,
        };
        Some((inherited, group_clips))
    }

    fn walk_node<'a>(
        &'a self,
        node: &'a SceneNode,
        parent: Inherited,
        parent_clips: &Arc<[ResolvedClip]>,
        walk: &mut Walk<'a, '_>,
    ) {
        let id = node.id;
        let Some((inherited, group_clips)) = self.inherit(node, parent, parent_clips) else {
            return;
        };
        let Inherited {
            transform: world_transform,
            opacity,
            desaturation,
            only_output,
            offscreen_clip: child_offscreen_clip,
            clip_rect,
        } = inherited;
        let ancestor_clips = group_clips.as_ref().unwrap_or(parent_clips);

        if !matches!(node.kind, SceneNodeKind::Root | SceneNodeKind::Group { .. }) {
            let node_rev = self.node_rev(id);
            let surface_rev = kind_surface(&node.kind).map_or(0, |s| self.surfaces.rev(s));
            let resolve = || {
                self.resolve_node(
                    node,
                    world_transform,
                    opacity,
                    desaturation,
                    only_output,
                    child_offscreen_clip,
                    clip_rect,
                    ancestor_clips,
                )
            };
            let mut push = |node: ResolvedNode, key: (Rect, u64)| {
                walk.out.push(node);
                walk.damage.push(key);
            };
            let entry = (walk.cache.as_mut()).map(|(c, seq)| (c.entry(id), *seq));
            match entry {
                None => {
                    if let Some(drawn) = resolve() {
                        let key = damage_key(&drawn);
                        push(drawn, key);
                    }
                }
                Some((Entry::Occupied(entry), seq))
                    if {
                        let entry = entry.get();
                        entry.node_rev == node_rev
                            && entry.surface_rev == surface_rev
                            && entry.world_transform == world_transform
                            && entry.opacity == opacity
                            && entry.desaturation == desaturation
                            && entry.only_output == only_output
                            && entry.offscreen_clip == child_offscreen_clip
                            && entry.clip_rect == clip_rect
                            && entry.ancestor_clips == *ancestor_clips
                    } =>
                {
                    let entry = entry.into_mut();
                    entry.seen = seq;
                    match &entry.drawn {
                        Drawn::Nothing => {}
                        Drawn::Kept(kept) => push(kept.0.clone(), (kept.1, kept.2)),
                        Drawn::Changed => {
                            if let Some(drawn) = resolve() {
                                let key = damage_key(&drawn);
                                entry.drawn = Drawn::Kept(Box::new((drawn.clone(), key.0, key.1)));
                                push(drawn, key);
                            }
                        }
                    }
                }
                Some((entry, seq)) => {
                    let drawn = resolve();
                    let now = ResolvedCache {
                        node_rev,
                        surface_rev,
                        world_transform,
                        opacity,
                        desaturation,
                        only_output,
                        offscreen_clip: child_offscreen_clip,
                        clip_rect,
                        ancestor_clips: Arc::clone(ancestor_clips),
                        drawn: if drawn.is_some() {
                            Drawn::Changed
                        } else {
                            Drawn::Nothing
                        },
                        seen: seq,
                    };
                    match entry {
                        Entry::Occupied(mut entry) => *entry.get_mut() = now,
                        Entry::Vacant(entry) => {
                            entry.insert(now);
                        }
                    }
                    if let Some(drawn) = drawn {
                        let key = damage_key(&drawn);
                        push(drawn, key);
                    }
                }
            }
        }

        // Children paint by height, in the order they were added within one height.
        let first = walk.level.len();
        let children = node.children.iter().filter_map(|c| self.nodes.get(c));
        let shown = children.filter(|c| c.shows());
        walk.level.extend(shown.map(|c| (c.z_index, c)));
        let level = &mut walk.level[first..];
        if !level.is_sorted_by_key(|(z, _)| *z) {
            level.sort_by_key(|(z, _)| *z);
        }
        for at in first..walk.level.len() {
            let (_, child) = walk.level[at];
            self.walk_node(child, inherited, ancestor_clips, walk);
        }
        walk.level.truncate(first);
    }

    /// What `node` draws, given what it inherits; `None` when it is faded out completely.
    #[allow(clippy::too_many_arguments)]
    fn resolve_node(
        &self,
        node: &SceneNode,
        world_transform: Mat4,
        opacity: f32,
        desaturation: f32,
        only_output: Option<Rect>,
        child_offscreen_clip: bool,
        clip_rect: Option<Rect>,
        ancestor_clips: &Arc<[ResolvedClip]>,
    ) -> Option<ResolvedNode> {
        let resolved = self.resolve_kind_media(&node.kind, node.clip, node.local_rect, opacity);
        let final_opacity = (opacity * resolved.surf_alpha).clamp(0.0, 1.0);
        if final_opacity <= 0.001 {
            return None;
        }
        let world_bounds = world_transform.transform_rect_aabb(node.local_rect);
        let surface_bounds = world_transform.transform_rect_aabb(resolved.draw_rect);
        let (sx, sy) = world_transform.approx_2d_scale();
        let world_scale = sx.min(sy).max(1e-4);
        let world_clip = scale_squircle(node.clip, world_scale);
        let world_kind = scale_kind_geometry(&node.kind, sx, sy);
        Some(ResolvedNode {
            id: node.id,
            kind: world_kind,
            local_rect: node.local_rect,
            world_transform,
            world_bounds,
            surface_bounds,
            draw_rect: resolved.draw_rect,
            opacity: final_opacity,
            desaturation,
            clip: world_clip,
            local_clip: node.clip,
            ancestor_clips: Arc::clone(ancestor_clips),
            clip_rect,
            buffer: resolved.buffer,
            src_rect: resolved.src_rect,
            input_region: resolved.input_region,
            needs_offscreen_clip: resolved.needs_offscreen
                || (child_offscreen_clip
                    && matches!(
                        node.kind,
                        SceneNodeKind::SurfaceInstance { .. }
                            | SceneNodeKind::CrossfadeSurface { .. }
                    )),
            hit: node.hit,
            content_below: 0.0,
            glass: resolved.glass.map(|g| g.scaled(sx, sy)),
            fill_key: self.fill_key_for(&node.kind),
            only_output,
            color_description: resolved.color_description,
            rendering_intent: resolved.rendering_intent,
        })
    }

    fn resolve_kind_media(
        &self,
        kind: &SceneNodeKind,
        clip: Option<Squircle>,
        local_rect: Rect,
        node_opacity: f32,
    ) -> ResolvedMedia {
        let rounded = clip.is_some_and(|c| !c.is_sharp());
        match kind {
            SceneNodeKind::SurfaceInstance {
                surface,
                use_frozen_snapshot,
                ..
            } => {
                let src = self.surfaces.get(*surface);
                let buffer = src.and_then(|s| s.effective_buffer(*use_frozen_snapshot));
                let multi_sub = src.is_some_and(crate::surface::SurfaceSource::has_subsurfaces);
                let surf_alpha = src.map_or(1.0, |s| s.alpha_multiplier);
                let (src_rect, draw_rect) = match src.and_then(|s| s.shown(*use_frozen_snapshot)) {
                    Some((b, placement)) => {
                        let (crop, (w, h)) =
                            placement.clipped_sample(b, (local_rect.w, local_rect.h));
                        (crop, Rect::new(local_rect.x, local_rect.y, w, h))
                    }
                    _ => (None, local_rect),
                };
                let input_region = src.map_or(InputRegion::Infinite, |s| s.input_region.clone());
                // No buffer, nothing on screen: see `resolve_surface_glass`.
                let glass = buffer.and(src).and_then(|s| {
                    self.resolve_surface_glass(s, None, local_rect, node_opacity * surf_alpha)
                });
                let color_description = src.map_or_else(
                    ColorDescription::srgb,
                    crate::surface::SurfaceSource::effective_color_description,
                );
                let rendering_intent =
                    src.map_or(RenderingIntent::Perceptual, |s| s.rendering_intent);
                ResolvedMedia {
                    buffer,
                    src_rect,
                    draw_rect,
                    input_region,
                    needs_offscreen: rounded && multi_sub,
                    surf_alpha,
                    glass,
                    color_description,
                    rendering_intent,
                }
            }
            SceneNodeKind::CrossfadeSurface {
                surface, params, ..
            } => {
                let src = self.surfaces.get(*surface);
                let buffer = src
                    .and_then(|s| s.effective_buffer(false))
                    .or(Some(params.old_buffer));
                let multi_sub = src.is_some_and(crate::surface::SurfaceSource::has_subsurfaces);
                let surf_alpha = src.map_or(1.0, |s| s.alpha_multiplier);
                let (src_rect, draw_rect) = match src.and_then(|s| s.shown(false)) {
                    Some((b, placement)) => {
                        let content = placement.content_bounds(b);
                        (
                            placement.sample_rect(b),
                            Rect::new(
                                local_rect.x,
                                local_rect.y,
                                content.w.max(1.0),
                                content.h.max(1.0),
                            ),
                        )
                    }
                    _ => (None, local_rect),
                };
                let input_region = src.map_or(InputRegion::Infinite, |s| s.input_region.clone());
                let glass = src.and_then(|s| {
                    self.resolve_surface_glass(s, None, local_rect, node_opacity * surf_alpha)
                });
                let color_description = src.map_or_else(
                    ColorDescription::srgb,
                    crate::surface::SurfaceSource::effective_color_description,
                );
                let rendering_intent =
                    src.map_or(RenderingIntent::Perceptual, |s| s.rendering_intent);
                ResolvedMedia {
                    buffer,
                    src_rect,
                    draw_rect,
                    input_region,
                    needs_offscreen: rounded && multi_sub,
                    surf_alpha,
                    glass,
                    color_description,
                    rendering_intent,
                }
            }
            SceneNodeKind::LayerSurface { surface, namespace } => {
                let src = self.surfaces.get(*surface);
                let buffer = src.and_then(|s| s.effective_buffer(false));
                let multi_sub = src.is_some_and(crate::surface::SurfaceSource::has_subsurfaces);
                let surf_alpha = src.map_or(1.0, |s| s.alpha_multiplier);
                let (src_rect, draw_rect) = match src.and_then(|s| s.shown(false)) {
                    Some((b, placement)) => {
                        let (crop, (w, h)) =
                            placement.clipped_sample(b, (local_rect.w, local_rect.h));
                        (crop, Rect::new(local_rect.x, local_rect.y, w, h))
                    }
                    _ => (None, local_rect),
                };
                let input_region = src.map_or(InputRegion::Infinite, |s| s.input_region.clone());
                let glass = buffer.and(src).and_then(|s| {
                    self.resolve_surface_glass(
                        s,
                        Some(namespace.as_str()),
                        local_rect,
                        node_opacity * surf_alpha,
                    )
                });
                let color_description = src.map_or_else(
                    ColorDescription::srgb,
                    crate::surface::SurfaceSource::effective_color_description,
                );
                let rendering_intent =
                    src.map_or(RenderingIntent::Perceptual, |s| s.rendering_intent);
                ResolvedMedia {
                    buffer,
                    src_rect,
                    draw_rect,
                    input_region,
                    needs_offscreen: rounded && multi_sub,
                    surf_alpha,
                    glass,
                    color_description,
                    rendering_intent,
                }
            }
            SceneNodeKind::CloneNode { source, cut, .. } => {
                let src = self.surfaces.get(*source);
                let buffer = src.and_then(|s| s.effective_buffer(false));
                let multi_sub = src.is_some_and(crate::surface::SurfaceSource::has_subsurfaces);
                let surf_alpha = src.map_or(1.0, |s| s.alpha_multiplier);
                let src_rect =
                    src.and_then(|s| s.shown(false))
                        .and_then(|(b, placement)| match cut {
                            Some(cut) => Some(cut.sample(local_rect, placement.sample_rect(b), b)),
                            None => placement.sample_rect(b),
                        });
                let color_description = src.map_or_else(
                    ColorDescription::srgb,
                    crate::surface::SurfaceSource::effective_color_description,
                );
                let rendering_intent =
                    src.map_or(RenderingIntent::Perceptual, |s| s.rendering_intent);
                ResolvedMedia {
                    buffer,
                    src_rect,
                    draw_rect: local_rect,
                    input_region: InputRegion::Infinite,
                    needs_offscreen: rounded && multi_sub,
                    surf_alpha,
                    glass: None,
                    color_description,
                    rendering_intent,
                }
            }
            SceneNodeKind::Group { offscreen_required } => ResolvedMedia {
                buffer: None,
                src_rect: None,
                draw_rect: local_rect,
                input_region: InputRegion::Infinite,
                needs_offscreen: *offscreen_required || rounded,
                surf_alpha: 1.0,
                glass: None,
                color_description: ColorDescription::srgb(),
                rendering_intent: RenderingIntent::Perceptual,
            },
            SceneNodeKind::LiquidGlassRect {
                material,
                radii,
                feather,
            } => {
                let glass = if node_opacity > 0.001
                    && !local_rect.is_empty()
                    && material.has_backdrop_effect()
                {
                    Some(ResolvedGlass {
                        shapes: vec![EffectShape {
                            rect: Rect::new(0.0, 0.0, local_rect.w, local_rect.h),
                            radii: *radii,
                            feather: *feather,
                        }],
                        material: (**material).clone(),
                        effective_alpha: node_opacity,
                    })
                } else {
                    None
                };
                ResolvedMedia {
                    buffer: None,
                    src_rect: None,
                    draw_rect: local_rect,
                    input_region: InputRegion::Infinite,
                    needs_offscreen: false,
                    surf_alpha: 1.0,
                    glass,
                    color_description: ColorDescription::srgb(),
                    rendering_intent: RenderingIntent::Perceptual,
                }
            }
            _ => ResolvedMedia {
                buffer: None,
                src_rect: None,
                draw_rect: local_rect,
                input_region: InputRegion::Infinite,
                needs_offscreen: false,
                surf_alpha: 1.0,
                glass: None,
                color_description: ColorDescription::srgb(),
                rendering_intent: RenderingIntent::Perceptual,
            },
        }
    }

    fn fill_key_for(&self, kind: &SceneNodeKind) -> Option<FillKey> {
        let ns = match kind {
            SceneNodeKind::LayerSurface { namespace, .. } => namespace.as_str(),
            SceneNodeKind::SurfaceInstance { surface, .. }
            | SceneNodeKind::CrossfadeSurface { surface, .. }
            | SceneNodeKind::CloneNode {
                source: surface, ..
            } => self.surfaces.get(*surface)?.layer_namespace.as_deref()?,
            _ => return None,
        };
        self.layer_effects.get(ns)?.active_fill_key()
    }

    /// The glass of a client's surface that has something to show.
    ///
    /// Only for a surface with a buffer. A client that hides a layer surface and opens it again
    /// keeps the `wl_surface`, and with it the shapes of the last time: glass drawn before the
    /// first new buffer stood where the card was then, which may be on a larger output, and jumped
    /// when the buffer came. The shapes stay, because a client that opens at the same place does
    /// not send them again.
    fn resolve_surface_glass(
        &self,
        src: &crate::surface::SurfaceSource,
        explicit_ns: Option<&str>,
        local_rect: Rect,
        effective_alpha: f32,
    ) -> Option<ResolvedGlass> {
        if effective_alpha <= 0.001 {
            return None;
        }
        let ns = explicit_ns.or(src.layer_namespace.as_deref())?;
        let material = self.layer_effects.get(ns)?;
        if !material.has_backdrop_effect() {
            return None;
        }
        let shapes = match &src.effect_shape {
            SurfaceEffectShapeState::Explicit(list) => {
                if list.is_empty() {
                    // Explicit empty shape list means zero background effect this commit.
                    return None;
                }
                list.clone()
            }
            SurfaceEffectShapeState::Unset => {
                // As in SwayFX, glass needs the client to say where its cards are: filling the
                // whole surface would turn a transparent apron into glass.
                if material.liquid_glass || local_rect.is_empty() {
                    return None;
                }
                vec![EffectShape {
                    rect: Rect::new(0.0, 0.0, local_rect.w, local_rect.h),
                    radii: [material.corner_radius; 4],
                    feather: 0.0,
                }]
            }
        };
        Some(ResolvedGlass {
            shapes,
            material: material.clone(),
            effective_alpha,
        })
    }
}

#[derive(Debug, Clone)]
struct ResolvedMedia {
    buffer: Option<BufferHandle>,
    src_rect: Option<Rect>,
    draw_rect: Rect,
    input_region: InputRegion,
    needs_offscreen: bool,
    surf_alpha: f32,
    glass: Option<ResolvedGlass>,
    color_description: ColorDescription,
    rendering_intent: RenderingIntent,
}

fn scale_squircle(clip: Option<Squircle>, scale: f32) -> Option<Squircle> {
    if (scale - 1.0).abs() <= 1e-4 {
        return clip;
    }
    clip.map(|c| Squircle::new(c.radius * scale, c.exponent))
}

fn scale_kind_geometry(kind: &SceneNodeKind, sx: f32, sy: f32) -> SceneNodeKind {
    if (sx - 1.0).abs() <= 1e-4 && (sy - 1.0).abs() <= 1e-4 {
        return kind.clone();
    }
    let s = sx.min(sy).max(1e-4);
    match kind {
        SceneNodeKind::HaloOutline {
            color,
            thickness,
            rim_highlight,
            heavy,
        } => SceneNodeKind::HaloOutline {
            color: *color,
            thickness: (*thickness) * s,
            rim_highlight: *rim_highlight,
            heavy: heavy.as_deref().map(|heavy| {
                Box::new(HeavySides {
                    by: heavy.by.map(|by| by * s),
                    ..*heavy
                })
            }),
        },
        SceneNodeKind::WindowShadow {
            color,
            blur_radius,
            offset,
        } => SceneNodeKind::WindowShadow {
            color: *color,
            blur_radius: (*blur_radius) * s,
            offset: [offset[0] * sx, offset[1] * sy],
        },
        SceneNodeKind::LiquidGlassRect {
            material,
            radii,
            feather,
        } => SceneNodeKind::LiquidGlassRect {
            material: material.clone(),
            radii: radii.map(|r| r * s),
            feather: (*feather) * s,
        },
        _ => kind.clone(),
    }
}

#[inline]
fn hash_f32(h: &mut Fingerprint, v: f32) {
    // Normalize -0.0 and 0.0 so they hash identically.
    let bits = if v == 0.0 {
        0.0_f32.to_bits()
    } else {
        v.to_bits()
    };
    bits.hash(h);
}

fn hash_rect(h: &mut Fingerprint, r: Rect) {
    hash_f32(h, r.x);
    hash_f32(h, r.y);
    hash_f32(h, r.w);
    hash_f32(h, r.h);
}

fn hash_mat4(h: &mut Fingerprint, m: Mat4) {
    for col in m.cols {
        for v in col {
            hash_f32(h, v);
        }
    }
}

fn hash_linear_rgba(h: &mut Fingerprint, c: LinearRgba) {
    hash_f32(h, c.r);
    hash_f32(h, c.g);
    hash_f32(h, c.b);
    hash_f32(h, c.a);
}

fn hash_squircle(h: &mut Fingerprint, c: Option<Squircle>) {
    match c {
        Some(sq) => {
            1u8.hash(h);
            hash_f32(h, sq.radius);
            hash_f32(h, sq.exponent);
        }
        None => 0u8.hash(h),
    }
}

fn hash_layer_effect(h: &mut Fingerprint, fx: &LayerEffects) {
    fx.blur.hash(h);
    fx.blur_ignore_transparent.hash(h);
    hash_f32(h, fx.corner_radius);
    fx.liquid_glass.hash(h);
    fx.surface.as_str().hash(h);
    hash_f32(h, fx.refraction);
    hash_f32(h, fx.dispersion);
    hash_f32(h, fx.samples);
    hash_f32(h, fx.reflection);
    hash_f32(h, fx.lensing);
    hash_f32(h, fx.frost_radius);
    hash_f32(h, fx.absorb);
    hash_f32(h, fx.photochromic);
    hash_f32(h, fx.specular);
    hash_f32(h, fx.frost);
    hash_f32(h, fx.shine);
    hash_f32(h, fx.reflect_blur);
    hash_f32(h, fx.contact_angle);
    hash_f32(h, fx.tail);
    hash_f32(h, fx.tail_length);
    hash_f32(h, fx.bezel);
    hash_f32(h, fx.thickness);
    hash_f32(h, fx.mask_threshold);
    fx.fill_color.hash(h);
    hash_f32(h, fx.fill_alpha);
    fx.fill_key.hash(h);
    hash_f32(h, fx.fill_key_alpha);
    hash_f32(h, fx.fill_key_tolerance);
    hash_f32(h, fx.fill_key_ramp);
}

fn hash_layer_effects(effects: &BTreeMap<String, LayerEffects>) -> u64 {
    let mut h = Fingerprint::default();
    effects.len().hash(&mut h);
    for (ns, fx) in effects {
        ns.hash(&mut h);
        hash_layer_effect(&mut h, fx);
    }
    h.finish()
}

fn hash_kind(h: &mut Fingerprint, kind: &SceneNodeKind) {
    std::mem::discriminant(kind).hash(h);
    match kind {
        SceneNodeKind::Root | SceneNodeKind::Wallpaper => {}
        SceneNodeKind::Group { offscreen_required } => offscreen_required.hash(h),
        SceneNodeKind::SurfaceInstance {
            surface,
            window,
            use_frozen_snapshot,
        } => {
            surface.hash(h);
            window.hash(h);
            use_frozen_snapshot.hash(h);
        }
        SceneNodeKind::CrossfadeSurface {
            surface,
            window,
            params,
        } => {
            surface.hash(h);
            window.hash(h);
            params.old_buffer.id.hash(h);
            params.old_buffer.generation.hash(h);
            if let Some(r) = params.old_src_rect {
                1u8.hash(h);
                hash_rect(h, r);
            } else {
                0u8.hash(h);
            }
            hash_f32(h, params.old_logical_size.0);
            hash_f32(h, params.old_logical_size.1);
            hash_f32(h, params.blend);
            if let Some(c) = params.edge_fill_color {
                1u8.hash(h);
                hash_linear_rgba(h, c);
            } else {
                0u8.hash(h);
            }
            hash_f32(h, params.edge_fill_alpha);
        }
        SceneNodeKind::LayerSurface { surface, namespace } => {
            surface.hash(h);
            namespace.hash(h);
        }
        SceneNodeKind::CloneNode {
            source,
            window,
            prefer_mipmapped,
            cut,
        } => {
            source.hash(h);
            window.hash(h);
            prefer_mipmapped.hash(h);
            cut.is_some().hash(h);
            if let Some(cut) = cut {
                hash_rect(h, cut.full);
                cut.rounded.is_some().hash(h);
                if let Some(rounded) = cut.rounded {
                    hash_rect(h, rounded.rect);
                    for radius in rounded.radii {
                        hash_f32(h, radius);
                    }
                }
            }
        }
        SceneNodeKind::SolidRect { color } => hash_linear_rgba(h, *color),
        SceneNodeKind::HaloOutline {
            color,
            thickness,
            rim_highlight,
            heavy,
        } => {
            hash_linear_rgba(h, *color);
            hash_f32(h, *thickness);
            hash_f32(h, *rim_highlight);
            if let Some(heavy) = heavy {
                hash_linear_rgba(h, heavy.color);
                for by in heavy.by {
                    hash_f32(h, by);
                }
            }
        }
        SceneNodeKind::BackdropBlur {
            surface,
            blur,
            xray,
        } => {
            surface.hash(h);
            blur.enabled.hash(h);
            blur.passes.hash(h);
            hash_f32(h, blur.radius);
            hash_f32(h, blur.noise);
            hash_f32(h, blur.brightness);
            hash_f32(h, blur.contrast);
            hash_f32(h, blur.saturation);
            xray.hash(h);
        }
        SceneNodeKind::WindowShadow {
            color,
            blur_radius,
            offset,
        } => {
            hash_f32(h, color.r);
            hash_f32(h, color.g);
            hash_f32(h, color.b);
            hash_f32(h, color.a);
            hash_f32(h, *blur_radius);
            hash_f32(h, offset[0]);
            hash_f32(h, offset[1]);
        }
        SceneNodeKind::LiquidGlassRect {
            material,
            radii,
            feather,
        } => {
            hash_layer_effect(h, material);
            for r in radii {
                hash_f32(h, *r);
            }
            hash_f32(h, *feather);
        }
        SceneNodeKind::TabSlot {
            container,
            child,
            window,
            is_leaf,
            active,
            focused,
            color,
        } => {
            container.hash(h);
            child.hash(h);
            window.hash(h);
            is_leaf.hash(h);
            active.hash(h);
            focused.hash(h);
            hash_linear_rgba(h, *color);
        }
        SceneNodeKind::TextLabel {
            text,
            color,
            font_size,
            font,
            names: _,
        } => {
            text.hash(h);
            hash_linear_rgba(h, *color);
            hash_f32(h, *font_size);
            font.hash(h);
        }
    }
}

fn hash_overrides(overrides: &[SceneOverride]) -> u64 {
    let mut h = Fingerprint::default();
    overrides.len().hash(&mut h);
    for ov in overrides {
        match ov {
            SceneOverride::HideBaseLayer { backdrop_color } => {
                0u8.hash(&mut h);
                hash_linear_rgba(&mut h, *backdrop_color);
            }
            SceneOverride::InjectNode {
                id,
                kind,
                local_rect,
                transform,
                opacity,
                clip,
                z_index,
            } => {
                1u8.hash(&mut h);
                id.hash(&mut h);
                hash_kind(&mut h, kind);
                hash_rect(&mut h, *local_rect);
                hash_mat4(&mut h, *transform);
                hash_f32(&mut h, *opacity);
                hash_squircle(&mut h, *clip);
                z_index.hash(&mut h);
            }
        }
    }
    h.finish()
}

/// What a node inherits from its ancestors in the paint-order walk.
#[derive(Clone, Copy)]
struct Inherited {
    transform: Mat4,
    opacity: f32,
    desaturation: f32,
    only_output: Option<Rect>,
    offscreen_clip: bool,
    clip_rect: Option<Rect>,
}

/// What the damage diff compares of `node`: its world AABB and visual fingerprint.
/// How far another window's content reaches under an x-ray tile, in logical pixels, before the
/// tile's backdrop is all real. Over that way it goes from one to the other, so that nothing
/// jumps when windows start or stop to overlap: the real blur also shows the neighbour's colours
/// beyond the neighbour's edge.
const CONTENT_BELOW_FADE: f32 = 48.0;

/// Whether `kind` shows the x-ray blur only while no other window's content lies under it.
fn follows_content(kind: &SceneNodeKind) -> bool {
    matches!(kind, SceneNodeKind::BackdropBlur { blur, xray: true, .. } if !blur.xray)
}

/// Set [`ResolvedNode::content_below`] on the x-ray backdrops of a paint order, and make the
/// damage diff see it: the whole backdrop changes with it, also when only the other window moved.
fn mark_content_below(nodes: &mut [ResolvedNode], damage: &mut [(Rect, u64)]) {
    let mut shares = Vec::new();
    content_below_shares(nodes, &mut shares);
    for (i, share) in shares {
        if share > 0.0 {
            nodes[i].content_below = share;
            damage[i].1 = keyed_with_share(damage[i].1, share);
        }
    }
}

/// The damage key of an x-ray backdrop whose own key is `own` and whose content below is
/// `share`: the key itself when there is none.
fn keyed_with_share(own: u64, share: f32) -> u64 {
    if share <= 0.0 {
        return own;
    }
    let mut h = Fingerprint::default();
    own.hash(&mut h);
    hash_f32(&mut h, share);
    h.finish()
}

/// For each x-ray backdrop of `nodes`, its index and the share of other windows' content below
/// it (0 for none), into `shares`.
fn content_below_shares(nodes: &[ResolvedNode], shares: &mut Vec<(usize, f32)>) {
    shares.clear();
    let tiles = nodes.iter().filter(|n| follows_content(&n.kind)).count();
    if tiles == 0 {
        return;
    }
    // The windows' content met so far, back to front.
    let mut below: Vec<(SurfaceId, Rect, f32, Option<Rect>)> = Vec::with_capacity(tiles);
    for (i, node) in nodes.iter().enumerate() {
        let tile = follows_content(&node.kind);
        let visible = match node.clip_rect {
            Some(clip) => node.world_bounds.intersection(clip),
            None => Some(node.world_bounds),
        };
        let Some(rect) = visible else {
            if tile {
                shares.push((i, 0.0));
            }
            continue;
        };
        match node.kind {
            SceneNodeKind::SurfaceInstance { surface, .. }
            | SceneNodeKind::CrossfadeSurface { surface, .. }
            | SceneNodeKind::CloneNode {
                source: surface, ..
            } => below.push((surface, rect, node.opacity, node.only_output)),
            SceneNodeKind::BackdropBlur { surface, .. } if tile => {
                let share = below
                    .iter()
                    .filter(|(s, _, _, output)| {
                        let same_output = output.is_none()
                            || node.only_output.is_none()
                            || *output == node.only_output;
                        *s != surface && same_output
                    })
                    .filter_map(|(_, r, opacity, _)| {
                        let hit = r.intersection(rect)?;
                        // Edges that touch at rest may overlap by a rounding error.
                        let depth = hit.w.min(hit.h) - 1.0;
                        let smallest = r.w.min(r.h).min(rect.w).min(rect.h);
                        let fade = CONTENT_BELOW_FADE.min(smallest * 0.5).max(1.0);
                        let t = (depth / fade).clamp(0.0, 1.0);
                        Some(t * t * (3.0 - 2.0 * t) * opacity)
                    })
                    .fold(0.0, f32::max);
                // Less than a step of 8 bits is nothing, and nearly all is all: one blur, not two.
                let share = match share {
                    s if s < 1.0 / 255.0 => 0.0,
                    s if s > 254.0 / 255.0 => 1.0,
                    s => s,
                };
                shares.push((i, share));
            }
            _ => {}
        }
    }
}

fn damage_key(node: &ResolvedNode) -> (Rect, u64) {
    let state = build_node_damage_state(node, 0);
    (state.world_aabb, state.visual_fingerprint)
}

fn build_node_damage_state(node: &ResolvedNode, paint_order: u32) -> NodeDamageState {
    let mut world_aabb = node.world_bounds.union(node.surface_bounds);
    if let Some(clip) = node.clip_rect {
        world_aabb = world_aabb.intersection(clip).unwrap_or(Rect::ZERO);
    }
    if let SceneNodeKind::BackdropBlur { blur, .. } = node.kind {
        let reach = blur.reach();
        if reach > 0.0 && !world_aabb.is_empty() {
            world_aabb = world_aabb.expand(reach);
        }
    }
    if let Some(glass) = &node.glass {
        let reach = glass.material.backdrop_reach();
        if reach > 0.0 && !world_aabb.is_empty() {
            world_aabb = world_aabb.expand(reach);
        }
    }

    let mut h = Fingerprint::default();
    hash_kind(&mut h, &node.kind);
    hash_mat4(&mut h, node.world_transform);
    hash_f32(&mut h, node.opacity);
    hash_f32(&mut h, node.desaturation);
    hash_squircle(&mut h, node.clip);
    hash_squircle(&mut h, node.local_clip);
    if let Some(c) = node.clip_rect {
        1u8.hash(&mut h);
        hash_rect(&mut h, c);
    } else {
        0u8.hash(&mut h);
    }
    if let Some(sr) = node.src_rect {
        1u8.hash(&mut h);
        hash_rect(&mut h, sr);
    } else {
        0u8.hash(&mut h);
    }
    node.needs_offscreen_clip.hash(&mut h);
    if let Some(g) = &node.glass {
        1u8.hash(&mut h);
        hash_f32(&mut h, g.effective_alpha);
        hash_layer_effect(&mut h, &g.material);
        g.shapes.len().hash(&mut h);
        for s in &g.shapes {
            hash_rect(&mut h, s.rect);
            for r in s.radii {
                hash_f32(&mut h, r);
            }
            hash_f32(&mut h, s.feather);
        }
    } else {
        0u8.hash(&mut h);
    }
    if let Some(fk) = node.fill_key {
        1u8.hash(&mut h);
        for c in fk.color {
            hash_f32(&mut h, c);
        }
        hash_f32(&mut h, fk.alpha);
        hash_f32(&mut h, fk.tolerance);
        hash_f32(&mut h, fk.ramp);
    } else {
        0u8.hash(&mut h);
    }
    if let Some(oo) = node.only_output {
        1u8.hash(&mut h);
        hash_rect(&mut h, oo);
    } else {
        0u8.hash(&mut h);
    }
    std::mem::discriminant(&node.rendering_intent).hash(&mut h);
    node.color_description.is_hdr().hash(&mut h);

    NodeDamageState {
        id: node.id,
        world_aabb,
        visual_fingerprint: h.finish(),
        buffer: node.buffer,
        paint_order,
    }
}

#[must_use]
pub fn transform_rect_aabb(m: Mat4, r: Rect) -> Rect {
    m.transform_rect_aabb(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A node's place rests within a quarter of a physical pixel: 0.2 logical px is that at scale
    /// 1, but almost half a pixel at scale 2, where it goes on. Its opacity is not touched.
    #[test]
    fn places_rest_within_a_quarter_of_a_physical_pixel() {
        for (scale, rests) in [(1.0, true), (2.0, false)] {
            let mut graph = SceneGraph::new();
            graph.set_rest_scale(scale);
            let id = graph.add_node(
                graph.root,
                SceneNodeKind::Group {
                    offscreen_required: false,
                },
                Rect::new(0.0, 0.0, 100.0, 100.0),
            );
            graph.animate_rect_to(
                id,
                Rect::new(0.0, 0.0, 100.0, 100.0),
                SpringConfig::snappy(),
            );
            let spring = graph
                .nodes
                .get_mut(&id)
                .and_then(|n| n.anim_rect.as_mut())
                .unwrap();
            spring.x.value = 0.2;
            spring.x.velocity = -2.0;
            let still = graph.tick_f64(1.0 / 600.0);
            let node = &graph.nodes[&id];
            assert_eq!(!still, rests, "scale {scale}");
            assert_eq!(
                node.local_rect.x == 0.0,
                rests,
                "scale {scale}: {}",
                node.local_rect.x
            );
        }
    }

    #[test]
    fn clone_node_shares_surface_source_without_duplicating_buffers() {
        let mut graph = SceneGraph::new();
        let surf = graph.surfaces.create_surface();
        let buf = BufferHandle {
            id: 42,
            width: 640,
            height: 480,
            opaque: true,
            generation: 1,
        };
        graph.surfaces.commit_buffer(surf, Some(buf), vec![]);

        let primary = graph.add_node(
            graph.root,
            SceneNodeKind::SurfaceInstance {
                surface: surf,
                window: Some(WindowId(1)),
                use_frozen_snapshot: false,
            },
            Rect::new(0.0, 0.0, 640.0, 480.0),
        );
        let clone = graph.add_clone(
            graph.root,
            surf,
            Some(WindowId(1)),
            Rect::new(700.0, 50.0, 320.0, 240.0),
            true,
        );
        assert_ne!(primary, clone);

        let list = graph.collect_paint_order();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].buffer, Some(buf));
        assert_eq!(list[1].buffer, Some(buf));
        assert!(!list[0].is_clone());
        assert!(list[1].is_clone());
    }

    #[test]
    fn rounded_multi_subsurface_flags_offscreen_group_clip() {
        let mut graph = SceneGraph::new();
        let parent_surf = graph.surfaces.create_surface();
        let child_surf = graph.surfaces.create_surface();
        graph.surfaces.attach_subsurface(parent_surf, child_surf);

        let node_id = graph.add_node(
            graph.root,
            SceneNodeKind::SurfaceInstance {
                surface: parent_surf,
                window: Some(WindowId(7)),
                use_frozen_snapshot: false,
            },
            Rect::new(0.0, 0.0, 400.0, 300.0),
        );
        graph.get_mut(node_id).unwrap().clip = Some(Squircle::smooth(12.0));

        let list = graph.collect_paint_order();
        assert!(list[0].needs_offscreen_clip);
    }

    #[test]
    fn surface_instance_clips_one_to_one_and_scales_cleanly_through_window_group_mat4() {
        let mut graph = SceneGraph::new();
        let surf = graph.surfaces.create_surface();
        let buf = BufferHandle {
            id: 7,
            width: 800,
            height: 600,
            opaque: true,
            generation: 1,
        };
        graph.surfaces.commit_buffer(surf, Some(buf), vec![]);

        graph.add_node(
            graph.root,
            SceneNodeKind::SurfaceInstance {
                surface: surf,
                window: Some(WindowId(1)),
                use_frozen_snapshot: false,
            },
            Rect::new(10.0, 20.0, 640.0, 720.0),
        );
        graph.add_clone(
            graph.root,
            surf,
            Some(WindowId(1)),
            Rect::new(700.0, 50.0, 320.0, 240.0),
            true,
        );

        let list = graph.collect_paint_order();
        assert_eq!(list.len(), 2);
        // Live SurfaceInstance: cropped to 640 wide, natural 600 tall (not squashed or stretched).
        assert_eq!(list[0].world_bounds, Rect::new(10.0, 20.0, 640.0, 720.0));
        assert_eq!(list[0].surface_bounds, Rect::new(10.0, 20.0, 640.0, 600.0));
        assert_eq!(list[0].src_rect, Some(Rect::new(0.0, 0.0, 640.0, 600.0)));
        // CloneNode thumbnail: scales the entire buffer into its 320x240 card.
        assert_eq!(list[1].surface_bounds, Rect::new(700.0, 50.0, 320.0, 240.0));
        assert_eq!(list[1].src_rect, None);

        // WindowGroup at 0.5x Mat4 scale scales the clipped surface without any `surface_scale` hack.
        let group = graph.add_node(
            graph.root,
            SceneNodeKind::Group {
                offscreen_required: false,
            },
            Rect::new(100.0, 100.0, 640.0, 720.0),
        );
        graph.get_mut(group).unwrap().transform =
            Mat4::scale_around(0.5, 0.5, poise_math::Point::new(100.0, 100.0));
        graph.add_node(
            group,
            SceneNodeKind::SurfaceInstance {
                surface: surf,
                window: Some(WindowId(2)),
                use_frozen_snapshot: false,
            },
            Rect::new(100.0, 100.0, 640.0, 720.0),
        );
        let list = graph.collect_paint_order();
        assert_eq!(list[2].world_bounds, Rect::new(100.0, 100.0, 320.0, 360.0));
        assert_eq!(
            list[2].surface_bounds,
            Rect::new(100.0, 100.0, 320.0, 300.0)
        );
        assert_eq!(list[2].src_rect, Some(Rect::new(0.0, 0.0, 640.0, 600.0)));
    }

    #[test]
    fn collect_paint_order_caches_per_generation_and_invalidates_on_mutations() {
        let mut graph = SceneGraph::new();
        let surf = graph.surfaces.create_surface();
        let group = graph.add_node(
            graph.root,
            SceneNodeKind::Group {
                offscreen_required: false,
            },
            Rect::new(0.0, 0.0, 400.0, 300.0),
        );
        let node = graph.add_node(
            group,
            SceneNodeKind::SurfaceInstance {
                surface: surf,
                window: Some(WindowId(1)),
                use_frozen_snapshot: false,
            },
            Rect::new(0.0, 0.0, 400.0, 300.0),
        );

        let a = graph.collect_paint_order();
        assert_eq!(graph.paint_order_cache_rebuilds(), 1);
        let b = graph.collect_paint_order();
        assert_eq!(graph.paint_order_cache_rebuilds(), 1);
        assert!(
            Arc::ptr_eq(&a, &b),
            "cache hit must reuse the exact Arc allocation"
        );

        // Mutating group transform invalidates the cache.
        graph.get_mut(group).unwrap().transform = Mat4::translation(50.0, 25.0, 0.0);
        let c = graph.collect_paint_order();
        assert_eq!(graph.paint_order_cache_rebuilds(), 2);
        assert!(!Arc::ptr_eq(&b, &c));
        assert_eq!(c[0].world_bounds, Rect::new(50.0, 25.0, 400.0, 300.0));

        // Mutating surface store invalidates the cache.
        let buf = BufferHandle {
            id: 99,
            width: 400,
            height: 300,
            opaque: true,
            generation: 1,
        };
        graph.surfaces.commit_buffer(surf, Some(buf), vec![]);
        let d = graph.collect_paint_order();
        assert_eq!(graph.paint_order_cache_rebuilds(), 3);
        assert_eq!(d[0].buffer, Some(buf));

        // Mutating clip invalidates the cache.
        graph.get_mut(node).unwrap().clip = Some(Squircle::smooth(10.0));
        let e = graph.collect_paint_order();
        assert_eq!(graph.paint_order_cache_rebuilds(), 4);
        assert_eq!(e[0].local_clip, Some(Squircle::smooth(10.0)));

        // Repeated calls with identical overrides reuse the cache.
        graph.set_overrides(vec![]);
        let f = graph.collect_paint_order();
        assert_eq!(graph.paint_order_cache_rebuilds(), 4);
        assert!(Arc::ptr_eq(&e, &f));
    }

    /// `clip_rect` resolves to the world-space intersection of a node's and its ancestors'
    /// clip rects, follows transforms, drops what it hides completely, and bounds the damage of
    /// what moves under it, also a client's buffer damage.
    #[test]
    fn clip_rect_resolves_nested_drops_hidden_and_bounds_damage() {
        let mut graph = SceneGraph::new();
        let space = graph.add_node(
            graph.root,
            SceneNodeKind::Group {
                offscreen_required: false,
            },
            Rect::new(0.0, 0.0, 400.0, 200.0),
        );
        graph.get_mut(space).unwrap().clip_rect = Some(Rect::new(0.0, 0.0, 300.0, 200.0));
        let window = graph.add_node(
            space,
            SceneNodeKind::Group {
                offscreen_required: false,
            },
            Rect::new(200.0, 0.0, 200.0, 100.0),
        );
        graph.get_mut(window).unwrap().clip_rect = Some(Rect::new(200.0, 10.0, 200.0, 100.0));
        let surf = graph.surfaces.create_surface();
        graph.surfaces.commit_buffer(
            surf,
            Some(BufferHandle {
                id: 1,
                width: 200,
                height: 100,
                opaque: true,
                generation: 1,
            }),
            vec![],
        );
        let content = graph.add_node(
            window,
            SceneNodeKind::SurfaceInstance {
                surface: surf,
                window: Some(WindowId(1)),
                use_frozen_snapshot: false,
            },
            Rect::new(200.0, 0.0, 200.0, 100.0),
        );
        let hidden = graph.add_node(
            space,
            SceneNodeKind::SolidRect {
                color: LinearRgba::new(1.0, 0.0, 0.0, 1.0),
            },
            Rect::new(350.0, 0.0, 10.0, 10.0),
        );
        let hidden_child = graph.add_node(
            hidden,
            SceneNodeKind::SolidRect {
                color: LinearRgba::new(1.0, 0.0, 0.0, 1.0),
            },
            Rect::new(0.0, 0.0, 10.0, 10.0),
        );
        // `hidden` is drawn although it lies outside the clip: what decides is its clip rect.
        graph.get_mut(hidden).unwrap().clip_rect = Some(Rect::new(320.0, 0.0, 10.0, 10.0));

        let resolved = |g: &SceneGraph, id| {
            g.collect_paint_order()
                .iter()
                .find(|n| n.id == id)
                .map(|n| n.clip_rect)
        };
        assert_eq!(
            resolved(&graph, content),
            Some(Some(Rect::new(200.0, 10.0, 100.0, 100.0)))
        );
        assert_eq!(resolved(&graph, hidden), None, "clipped away entirely");
        assert_eq!(
            resolved(&graph, hidden_child),
            None,
            "and its children with it"
        );

        // The clip moves with its node's transform.
        graph.get_mut(space).unwrap().transform = Mat4::translation(-50.0, 0.0, 0.0);
        assert_eq!(
            resolved(&graph, content),
            Some(Some(Rect::new(150.0, 10.0, 100.0, 100.0)))
        );
        graph.get_mut(space).unwrap().transform = Mat4::IDENTITY;

        let _ = graph.commit_damage_diff();
        graph.damage.clear();
        // The window scrolls right, mostly out of the space: only the visible part is damaged.
        graph.get_mut(window).unwrap().transform = Mat4::translation(60.0, 0.0, 0.0);
        let rects = graph.commit_damage_diff();
        assert!(!rects.is_empty());
        for r in &rects {
            assert!(
                r.x >= 200.0 - 0.1 && r.right() <= 300.0 + 0.1 && r.y >= 10.0 - 0.1,
                "damage {r:?} leaves the clip"
            );
        }
        // A client's buffer damage outside the clip damages nothing.
        graph.damage.clear();
        graph.surfaces.commit_buffer(
            surf,
            Some(BufferHandle {
                id: 1,
                width: 200,
                height: 100,
                opaque: true,
                generation: 2,
            }),
            vec![Rect::new(150.0, 50.0, 20.0, 20.0)],
        );
        let rects = graph.commit_damage_diff();
        assert!(rects.is_empty(), "buffer damage past the clip: {rects:?}");
    }

    #[test]
    fn commit_damage_diff_emits_world_space_old_union_new_and_subrect_buffer_damage() {
        let mut graph = SceneGraph::new();
        let surf = graph.surfaces.create_surface();
        let buf1 = BufferHandle {
            id: 1,
            width: 200,
            height: 100,
            opaque: true,
            generation: 1,
        };
        graph.surfaces.commit_buffer(surf, Some(buf1), vec![]);

        let group = graph.add_node(
            graph.root,
            SceneNodeKind::Group {
                offscreen_required: false,
            },
            Rect::new(0.0, 0.0, 200.0, 100.0),
        );
        let _child = graph.add_node(
            group,
            SceneNodeKind::SurfaceInstance {
                surface: surf,
                window: Some(WindowId(1)),
                use_frozen_snapshot: false,
            },
            Rect::new(0.0, 0.0, 200.0, 100.0),
        );

        // Baseline snapshot + clear initial full damage.
        let _ = graph.commit_damage_diff();
        graph.damage.clear();
        assert!(!graph.damage.is_dirty());

        // Move group by (+40, +20) via Mat4 transform -> diff emits old ∪ new in world space!
        graph.get_mut(group).unwrap().transform = Mat4::translation(40.0, 20.0, 0.0);
        let rects = graph.commit_damage_diff();
        assert_eq!(rects.len(), 1);
        assert!(rects[0].approx_eq(Rect::new(0.0, 0.0, 240.0, 120.0), 0.1));
        assert!(!graph.damage.is_full());

        // Second commit with no changes -> zero damage.
        graph.damage.clear();
        assert!(graph.commit_damage_diff().is_empty());
        assert!(!graph.damage.is_dirty());

        // Same-size buffer commit with tight 10x10 sub-rect damage at (10, 10) -> transformed to
        // world space (50, 30, 10, 10) without damaging the entire 200x100 window!
        let buf2 = BufferHandle {
            generation: 2,
            ..buf1
        };
        graph
            .surfaces
            .commit_buffer(surf, Some(buf2), vec![Rect::new(10.0, 10.0, 10.0, 10.0)]);
        let sub = graph.commit_damage_diff();
        assert_eq!(sub.len(), 1);
        assert!(sub[0].approx_eq(Rect::new(50.0, 30.0, 10.0, 10.0), 0.1));
    }

    /// A window with a 10 px shadow margin cropped by `set_window_geometry`, drawn at scale 2:
    /// damage lands where the changed pixels are drawn, not where they would be if the node
    /// showed the whole buffer.
    #[test]
    fn commit_damage_diff_maps_buffer_damage_through_the_window_geometry_crop() {
        let mut graph = SceneGraph::new();
        let surf = graph.surfaces.create_surface();
        let buf1 = BufferHandle {
            id: 1,
            width: 440,
            height: 240,
            opaque: false,
            generation: 1,
        };
        graph.surfaces.set_buffer_scale(surf, 2);
        graph
            .surfaces
            .set_window_geometry(surf, Some(Rect::new(10.0, 10.0, 200.0, 100.0)));
        graph.surfaces.commit_buffer(surf, Some(buf1), vec![]);
        let _node = graph.add_node(
            graph.root,
            SceneNodeKind::SurfaceInstance {
                surface: surf,
                window: Some(WindowId(1)),
                use_frozen_snapshot: false,
            },
            Rect::new(100.0, 50.0, 200.0, 100.0),
        );
        let _ = graph.commit_damage_diff();
        graph.damage.clear();

        // 40x20 logical at (30, 30) in the window: buffer pixels ((30 + 10) * 2, ...).
        let buf2 = BufferHandle {
            generation: 2,
            ..buf1
        };
        graph
            .surfaces
            .commit_buffer(surf, Some(buf2), vec![Rect::new(80.0, 80.0, 80.0, 40.0)]);
        let rects = graph.commit_damage_diff();
        assert_eq!(rects.len(), 1, "{rects:?}");
        assert!(
            rects[0].approx_eq(Rect::new(130.0, 80.0, 40.0, 20.0), 0.1),
            "{rects:?}"
        );

        // Damage only in the shadow margin is not on screen.
        let buf3 = BufferHandle {
            generation: 3,
            ..buf1
        };
        graph
            .surfaces
            .commit_buffer(surf, Some(buf3), vec![Rect::new(0.0, 0.0, 440.0, 10.0)]);
        assert!(graph.commit_damage_diff().is_empty());
    }

    /// A layer or window surface with liquid glass at `shape`, and no buffer yet.
    fn glass_surface(layer: bool, shape: Rect) -> (SceneGraph, SurfaceId) {
        let mut graph = SceneGraph::new();
        let mut fx = LayerEffects::default();
        fx.apply_directives("liquid_glass enable").unwrap();
        graph.set_layer_effects(BTreeMap::from([("panel".to_string(), fx)]));
        let surface = graph.surfaces.create_surface();
        graph
            .surfaces
            .set_layer_namespace(surface, Some("panel".to_string()));
        set_shape(&mut graph, surface, shape);
        let kind = if layer {
            SceneNodeKind::LayerSurface {
                surface,
                namespace: "panel".to_string(),
            }
        } else {
            SceneNodeKind::SurfaceInstance {
                surface,
                window: None,
                use_frozen_snapshot: false,
            }
        };
        graph.add_node(graph.root, kind, Rect::new(0.0, 0.0, 1440.0, 900.0));
        (graph, surface)
    }

    fn set_shape(graph: &mut SceneGraph, surface: SurfaceId, rect: Rect) {
        graph.surfaces.set_effect_shape(
            surface,
            SurfaceEffectShapeState::Explicit(vec![EffectShape {
                rect,
                radii: [16.0; 4],
                feather: 0.0,
            }]),
        );
    }

    /// Where the glass of the scene is drawn, one rect per shape.
    fn glass_rects(graph: &SceneGraph) -> Vec<Rect> {
        graph
            .collect_paint_order()
            .iter()
            .filter_map(|n| n.glass.as_ref())
            .flat_map(|g| g.shapes.iter().map(|s| s.rect))
            .collect()
    }

    #[test]
    fn glass_is_as_large_as_its_view_shows_it() {
        let shape = Rect::new(40.0, 20.0, 400.0, 100.0);
        let (mut graph, surface) = glass_surface(false, shape);
        let buffer = BufferHandle {
            id: 7,
            width: 1440,
            height: 900,
            opaque: false,
            generation: 1,
        };
        graph.surfaces.commit_buffer(surface, Some(buffer), vec![]);
        let node = graph.get(graph.root).expect("root").children[0];
        let small = crate::NodeView {
            scale: 0.25,
            ..crate::NodeView::REST
        };
        graph.move_view(
            node,
            small,
            Rect::new(0.0, 0.0, 0.0, 0.0).center(),
            crate::Transition::Jump,
            0,
        );
        assert_eq!(glass_rects(&graph), vec![Rect::new(10.0, 5.0, 100.0, 25.0)]);
        let order = graph.collect_paint_order();
        let glass = order.iter().find_map(|n| n.glass.as_ref()).expect("glass");
        assert_eq!(glass.shapes[0].radii, [4.0; 4]);
    }

    #[test]
    fn a_surface_has_glass_only_while_it_has_a_buffer() {
        let old = Rect::new(940.0, 300.0, 680.0, 66.0);
        let new = Rect::new(380.0, 216.0, 680.0, 66.0);
        let buffer = BufferHandle {
            id: 7,
            width: 1440,
            height: 900,
            opaque: false,
            generation: 1,
        };
        for layer in [true, false] {
            let (mut graph, surface) = glass_surface(layer, old);
            graph.surfaces.set_alpha_multiplier(surface, 0.8);
            assert!(glass_rects(&graph).is_empty(), "layer: {layer}");

            set_shape(&mut graph, surface, new);
            graph.surfaces.commit_buffer(surface, Some(buffer), vec![]);
            assert_eq!(glass_rects(&graph), vec![new], "layer: {layer}");

            graph.surfaces.clear_buffers(surface);
            assert!(glass_rects(&graph).is_empty(), "layer: {layer}");

            // Shown again without new shapes: the ones it had.
            graph.surfaces.commit_buffer(surface, Some(buffer), vec![]);
            assert_eq!(glass_rects(&graph), vec![new], "layer: {layer}");
        }
    }
}
