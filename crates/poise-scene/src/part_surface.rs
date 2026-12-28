//! The surface of a part that Poise draws beside the windows, from its
//! [`PartStyle`]: the same for a look and for a shell.

use poise_math::{LinearRgba, Rect, Squircle, Srgba, fill_over};
use poise_types::{LayerEffects, PartStyle};

use crate::SceneNodeKind;

/// What a node of its own draws of a part.
#[derive(Debug, Clone, PartialEq)]
pub struct PartNode {
    pub kind: SceneNodeKind,
    pub opacity: f32,
    pub clip: Option<Squircle>,
}

/// The radius that a corner of `rect` has room for.
fn radius_in(style: &PartStyle, rect: Rect) -> f32 {
    style.radius.min(rect.w * 0.5).min(rect.h * 0.5).max(0.0)
}

fn round(radius: f32) -> Option<Squircle> {
    (radius > 0.0).then(|| Squircle::new(radius, 2.0))
}

/// What `rect` is filled with: `glass`, or the fill of `style`.
#[must_use]
pub fn part_surface(style: &PartStyle, glass: Option<LayerEffects>, rect: Rect) -> PartNode {
    let radius = radius_in(style, rect);
    match glass {
        Some(material) => PartNode {
            kind: SceneNodeKind::LiquidGlassRect {
                material: Box::new(material),
                radii: [radius; 4],
                feather: 0.75,
            },
            opacity: 1.0,
            clip: None,
        },
        None => PartNode {
            kind: SceneNodeKind::SolidRect {
                color: opaque(style.fill),
            },
            opacity: style.fill.a,
            clip: round(radius),
        },
    }
}

/// What a part that stands on another one is filled with. An app would blend it in sRGB, and so
/// does this, over `below`.
#[must_use]
pub fn part_fill_on(style: &PartStyle, below: Srgba, rect: Rect) -> PartNode {
    let color = fill_over(style.fill, style.fill.a, below);
    PartNode {
        kind: SceneNodeKind::SolidRect {
            color: LinearRgba { a: 1.0, ..color },
        },
        opacity: color.a,
        clip: round(radius_in(style, rect)),
    }
}

/// The line on the inside of its edge. Not to be seen without a width.
#[must_use]
pub fn part_line(style: &PartStyle, rect: Rect) -> PartNode {
    PartNode {
        kind: SceneNodeKind::HaloOutline {
            color: opaque(style.line),
            thickness: style.line_width,
            rim_highlight: 0.0,
            heavy: None,
        },
        // As the opacity, it is blended in sRGB, as apps do.
        opacity: if style.line_width > 0.0 {
            style.line.a
        } else {
            0.0
        },
        clip: round(radius_in(style, rect)),
    }
}

fn opaque(color: Srgba) -> LinearRgba {
    Srgba { a: 1.0, ..color }.to_linear()
}
