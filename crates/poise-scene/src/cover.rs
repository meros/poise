//! The scene as a shared picture of the screen shows it: private windows are plain areas
//! (docs/PRIVATE_WINDOWS.md).

use std::collections::HashSet;

use poise_math::{ColorDescription, LinearRgba, RenderingIntent, Squircle, Srgba};
use poise_types::{SurfaceId, WindowId};

use crate::SurfaceSet;
use crate::graph::{About, ResolvedNode, SceneGraph, SceneNodeKind};

/// What a picture of the screen does not show.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Covers {
    /// The main surfaces of windows and menus: a plain area takes their place.
    pub plain: SurfaceSet,
    /// Surfaces that are left out, so that what is behind them shows. The parts of a covered window
    /// are among them, as the area covers all of it.
    pub left_out: SurfaceSet,
    /// Windows whose titles are left out, and what else tells about them ([`About::Window`]).
    pub titles: HashSet<WindowId>,
    /// What the user types is left out ([`About::Typed`]).
    pub typed: bool,
}

impl Covers {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.plain.is_empty() && self.left_out.is_empty() && self.titles.is_empty() && !self.typed
    }

    fn hides(&self, surface: SurfaceId) -> bool {
        self.plain.contains(&surface) || self.left_out.contains(&surface)
    }

    /// The colour of the plain areas: a grey that is seen on black and on white.
    #[must_use]
    pub fn color() -> LinearRgba {
        Srgba::new(0.23, 0.23, 0.25, 1.0).to_linear()
    }
}

impl SceneGraph {
    /// [`Self::collect_paint_order`] without what `covers` hides. Nothing that is made from it can
    /// show it: neither a blur above nor a copy for a small picture reads the surface.
    #[must_use]
    pub fn covered_paint_order(&self, covers: &Covers) -> Vec<ResolvedNode> {
        self.collect_paint_order()
            .iter()
            .filter(|node| match self.about(node.id) {
                Some(About::Window(window)) => !covers.titles.contains(&window),
                Some(About::Typed) => !covers.typed,
                None => true,
            })
            .filter_map(|node| covered(node, covers))
            .collect()
    }
}

fn covered(node: &ResolvedNode, covers: &Covers) -> Option<ResolvedNode> {
    match &node.kind {
        SceneNodeKind::BackdropBlur { surface, .. } if covers.hides(*surface) => return None,
        SceneNodeKind::TextLabel {
            names: Some(window),
            ..
        } if covers.titles.contains(window) => return None,
        _ => {}
    }
    let Some(surface) = node.surface_id().filter(|s| covers.hides(*s)) else {
        return Some(node.clone());
    };
    // Without a buffer nothing of it is on the screen either.
    let drawn =
        node.buffer.is_some() || matches!(node.kind, SceneNodeKind::CrossfadeSurface { .. });
    if covers.left_out.contains(&surface) || !drawn {
        return None;
    }
    let mut node = node.clone();
    // A solid area has one radius: the largest, as the picture is not there to be shown.
    if let SceneNodeKind::CloneNode { cut: Some(cut), .. } = &node.kind
        && let Some(rounded) = cut.rounded
    {
        let (sx, sy) = node.world_transform.approx_2d_scale();
        let radius = rounded.radii.into_iter().fold(0.0, f32::max);
        node.local_clip = Some(Squircle::new(radius, 2.0));
        node.clip = Some(Squircle::new(radius * sx.min(sy), 2.0));
    }
    node.kind = SceneNodeKind::SolidRect {
        color: Covers::color(),
    };
    node.buffer = None;
    node.src_rect = None;
    node.glass = None;
    node.fill_key = None;
    node.needs_offscreen_clip = false;
    node.surface_bounds = node.world_bounds;
    node.draw_rect = node.local_rect;
    node.color_description = ColorDescription::default();
    node.rendering_intent = RenderingIntent::default();
    Some(node)
}
