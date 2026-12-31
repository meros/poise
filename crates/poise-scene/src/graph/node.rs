//! A node: what it draws, where, and what it is called when the pointer hits it.

use std::hash::Hash;

use poise_math::{LinearRgba, Mat4, Rect, Squircle, Srgba};
use poise_types::{LayerEffects, TextFont, WindowBlur, WindowId};
use serde::{Deserialize, Serialize};

use crate::surface::{BufferHandle, SurfaceId};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SceneNodeId(pub u64);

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
    /// "Never stretch" in docs/internals/ENGINE_AND_SHELL.md). The overlap blends linearly without
    /// double-darkening, and where a frame does not reach, its last pixels repeat, alpha and all.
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

/// The surface a node of `kind` draws or reads, if any.
pub(super) fn kind_surface(kind: &SceneNodeKind) -> Option<SurfaceId> {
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

/// Parameters for a single-pass overlap-only resize crossfade (`SceneNodeKind::CrossfadeSurface`),
/// boxed to keep `SceneNodeKind` and `SceneOverride` compact on the stack.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CrossfadeParams {
    pub old_buffer: BufferHandle,
    pub old_src_rect: Option<Rect>,
    pub old_logical_size: (f32, f32),
    pub blend: f32,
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
    pub(super) fn sample(&self, shown: Rect, whole: Option<Rect>, buffer: BufferHandle) -> Rect {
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
    /// Equal to `local_rect`, it stays so while a spring moves that (`SceneGraph::animate_rect_to`),
    /// or the window that the node follows (`SceneGraph::set_part`).
    pub clip_rect: Option<Rect>,
    pub z_index: i32,
    /// It lies below its parent, with everything in it, and not above it as other children do: a
    /// part of a window that its app puts below the window.
    pub below_parent: bool,
    pub visible: bool,
    /// When `Some`, this node is only drawn on the output covering this rectangle (used so a
    /// workspace moved past its output's edge does not bleed onto a neighbour).
    pub only_output: Option<Rect>,
    /// Who a pointer hit on this node belongs to (contract 1). Not drawn, so it damages nothing.
    pub hit: HitTag,
    /// What it and everything under it tells about, for shared pictures ([`crate::Covers`]). Not
    /// drawn either.
    pub about: Option<About>,
}

/// What a part that Poise draws tells whoever sees it, beyond its own words.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum About {
    /// This window: where it may not be seen, the part is left out.
    Window(WindowId),
    /// What the user types, and what that finds: it is in no share.
    Typed,
}

impl SceneNode {
    /// Whether it and what is under it can draw anything.
    pub(super) fn shows(&self) -> bool {
        self.visible && self.opacity > 0.001
    }
}

/// Who a pointer hit on a scene node belongs to (contract 1, `docs/internals/ENGINE_AND_SHELL.md`).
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
