//! Layer surfaces: where a bar or a panel goes on its output, and what it leaves for windows.

use poise_math::Rect;
use serde::{Deserialize, Serialize};

/// Anchor bitmask matching `zwlr_layer_surface_v1::Anchor`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LayerAnchor(pub u32);

impl LayerAnchor {
    pub const NONE: Self = Self(0);
    pub const TOP: Self = Self(1);
    pub const BOTTOM: Self = Self(2);
    pub const LEFT: Self = Self(4);
    pub const RIGHT: Self = Self(8);

    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    #[must_use]
    pub const fn anchored_horizontally(self) -> bool {
        self.contains(Self::LEFT) && self.contains(Self::RIGHT)
    }

    #[must_use]
    pub const fn anchored_vertically(self) -> bool {
        self.contains(Self::TOP) && self.contains(Self::BOTTOM)
    }
}

/// Margins from anchored output edges in logical pixels.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct LayerMargins {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

/// Exclusive zone request matching `zwlr_layer_surface_v1::set_exclusive_zone`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub enum LayerExclusiveZone {
    /// Reserve `distance` logical pixels from the single anchored edge (plus its margin).
    Exclusive(f32),
    /// Do not reserve space, but respect other surfaces' exclusive zones.
    #[default]
    Neutral,
    /// Ignore other surfaces' exclusive zones (`-1` on the wire).
    DontCare,
}

/// Z-ordering layer matching `zwlr_layer_shell_v1::Layer`.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub enum LayerPlane {
    Background = 0,
    Bottom = 1,
    #[default]
    Top = 2,
    Overlay = 3,
}

impl LayerPlane {
    /// Base `SceneNode::z_index` for this layer plane.
    #[must_use]
    pub const fn base_z_index(self) -> i32 {
        match self {
            Self::Background => -500,
            Self::Bottom => -100,
            Self::Top => 600,
            Self::Overlay => 800,
        }
    }
}

/// Keyboard focus behavior matching `zwlr_layer_surface_v1::KeyboardInteractivity`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LayerKeyboardInteractivity {
    #[default]
    None,
    Exclusive,
    OnDemand,
}

/// Pure layout specification for one `zwlr_layer_surface_v1`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LayerSpec {
    pub id: u64,
    pub layer: LayerPlane,
    pub anchor: LayerAnchor,
    pub margins: LayerMargins,
    /// Desired logical size `(width, height)`. Zero along a stretched axis fills available space.
    pub desired_size: (f32, f32),
    pub exclusive_zone: LayerExclusiveZone,
    pub keyboard_interactivity: LayerKeyboardInteractivity,
}

/// Output of arranging all layer surfaces on an output.
#[derive(Debug, Clone, PartialEq)]
pub struct LayerArrangement {
    /// Arranged logical `(x, y, w, h)` per layer surface id (same ids as input).
    pub rects: Vec<(u64, Rect)>,
    /// Remaining output usable area after subtracting all valid exclusive zones.
    pub usable_area: Rect,
}

/// Arrange `zwlr-layer-shell-v1` surfaces on `output_rect` and compute the remaining `usable_area`.
///
/// Follows the `wlr-layer-shell-unstable-v1` specification:
/// - Exclusive zones are applied in two passes: surfaces with `Exclusive(_)` reserve space first
///   (ordered top-down across `Overlay -> Top -> Bottom -> Background` preserving creation order),
///   then `Neutral` surfaces lay out against the resulting `usable_area`, and `DontCare` surfaces
///   lay out against the full `output_rect`.
#[must_use]
pub fn arrange_layers(output_rect: Rect, specs: &[LayerSpec]) -> LayerArrangement {
    let mut usable = output_rect;
    let mut rects = vec![(0u64, Rect::ZERO); specs.len()];

    // Collect indices sorted by layer descending (Overlay -> Top -> Bottom -> Background),
    // keeping stable insertion order within each layer.
    let mut order: Vec<usize> = (0..specs.len()).collect();
    order.sort_by(|&a, &b| specs[b].layer.cmp(&specs[a].layer).then_with(|| a.cmp(&b)));

    // Pass 1: arrange exclusive-zone surfaces and shrink `usable`.
    for &idx in &order {
        let spec = &specs[idx];
        if let LayerExclusiveZone::Exclusive(zone) = spec.exclusive_zone {
            let rect = compute_surface_rect(usable, spec);
            rects[idx] = (spec.id, rect);
            if zone > 0.0 {
                apply_exclusive_zone(&mut usable, spec.anchor, spec.margins, zone);
            }
        }
    }

    // Pass 2: arrange Neutral (against final `usable`) and DontCare (against full `output_rect`).
    for &idx in &order {
        let spec = &specs[idx];
        match spec.exclusive_zone {
            LayerExclusiveZone::Exclusive(_) => {}
            LayerExclusiveZone::Neutral => {
                let rect = compute_surface_rect(usable, spec);
                rects[idx] = (spec.id, rect);
            }
            LayerExclusiveZone::DontCare => {
                let rect = compute_surface_rect(output_rect, spec);
                rects[idx] = (spec.id, rect);
            }
        }
    }

    LayerArrangement {
        rects,
        usable_area: usable,
    }
}

fn compute_surface_rect(bounds: Rect, spec: &LayerSpec) -> Rect {
    let a = spec.anchor;
    let m = spec.margins;
    let (des_w, des_h) = spec.desired_size;

    let (x, w) = if a.anchored_horizontally() {
        let avail_w = (bounds.w - m.left - m.right).max(1.0);
        if des_w <= 0.0 {
            (bounds.x + m.left, avail_w)
        } else {
            let w = des_w.min(avail_w).max(1.0);
            (bounds.x + m.left + (avail_w - w) * 0.5, w)
        }
    } else if a.contains(LayerAnchor::LEFT) {
        let w = if des_w > 0.0 {
            des_w
        } else {
            bounds.w.max(1.0)
        };
        (bounds.x + m.left, w)
    } else if a.contains(LayerAnchor::RIGHT) {
        let w = if des_w > 0.0 {
            des_w
        } else {
            bounds.w.max(1.0)
        };
        (bounds.right() - m.right - w, w)
    } else {
        let w = if des_w > 0.0 {
            des_w
        } else {
            bounds.w.max(1.0)
        };
        (bounds.x + (bounds.w - w) * 0.5, w)
    };

    let (y, h) = if a.anchored_vertically() {
        let avail_h = (bounds.h - m.top - m.bottom).max(1.0);
        if des_h <= 0.0 {
            (bounds.y + m.top, avail_h)
        } else {
            let h = des_h.min(avail_h).max(1.0);
            (bounds.y + m.top + (avail_h - h) * 0.5, h)
        }
    } else if a.contains(LayerAnchor::TOP) {
        let h = if des_h > 0.0 {
            des_h
        } else {
            bounds.h.max(1.0)
        };
        (bounds.y + m.top, h)
    } else if a.contains(LayerAnchor::BOTTOM) {
        let h = if des_h > 0.0 {
            des_h
        } else {
            bounds.h.max(1.0)
        };
        (bounds.bottom() - m.bottom - h, h)
    } else {
        let h = if des_h > 0.0 {
            des_h
        } else {
            bounds.h.max(1.0)
        };
        (bounds.y + (bounds.h - h) * 0.5, h)
    };

    Rect::new(x, y, w.max(1.0), h.max(1.0))
}

fn apply_exclusive_zone(usable: &mut Rect, anchor: LayerAnchor, margins: LayerMargins, zone: f32) {
    let top = anchor.contains(LayerAnchor::TOP);
    let bottom = anchor.contains(LayerAnchor::BOTTOM);
    let left = anchor.contains(LayerAnchor::LEFT);
    let right = anchor.contains(LayerAnchor::RIGHT);

    // Per zwlr-layer-shell-v1 spec, an exclusive zone is only meaningful if anchored
    // to a single edge, or to one edge plus both perpendicular edges.
    let horiz_sym = left == right;
    let vert_sym = top == bottom;

    if top && !bottom && horiz_sym {
        let delta = (zone + margins.top).max(0.0).min(usable.h - 1.0);
        usable.y += delta;
        usable.h = (usable.h - delta).max(1.0);
    } else if bottom && !top && horiz_sym {
        let delta = (zone + margins.bottom).max(0.0).min(usable.h - 1.0);
        usable.h = (usable.h - delta).max(1.0);
    } else if left && !right && vert_sym {
        let delta = (zone + margins.left).max(0.0).min(usable.w - 1.0);
        usable.x += delta;
        usable.w = (usable.w - delta).max(1.0);
    } else if right && !left && vert_sym {
        let delta = (zone + margins.right).max(0.0).min(usable.w - 1.0);
        usable.w = (usable.w - delta).max(1.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arranges_top_bar_exclusive_zone_and_centered_overlay_and_osd() {
        let output = Rect::new(0.0, 0.0, 1280.0, 720.0);
        let specs = vec![
            // Posture top pill bar anchored TOP|LEFT|RIGHT with margin=6, height=40, exclusive=40
            LayerSpec {
                id: 1,
                layer: LayerPlane::Top,
                anchor: LayerAnchor::TOP
                    .union(LayerAnchor::LEFT)
                    .union(LayerAnchor::RIGHT),
                margins: LayerMargins {
                    top: 6.0,
                    right: 12.0,
                    bottom: 0.0,
                    left: 12.0,
                },
                desired_size: (0.0, 40.0),
                exclusive_zone: LayerExclusiveZone::Exclusive(40.0),
                keyboard_interactivity: LayerKeyboardInteractivity::None,
            },
            // Fullscreen DontCare overlay (e.g. posture Helm / launcher) ignores exclusive zone
            LayerSpec {
                id: 2,
                layer: LayerPlane::Overlay,
                anchor: LayerAnchor::TOP
                    .union(LayerAnchor::BOTTOM)
                    .union(LayerAnchor::LEFT)
                    .union(LayerAnchor::RIGHT),
                margins: LayerMargins::default(),
                desired_size: (0.0, 0.0),
                exclusive_zone: LayerExclusiveZone::DontCare,
                keyboard_interactivity: LayerKeyboardInteractivity::Exclusive,
            },
            // Bottom-right OSD pill (corner anchored -> does NOT shrink usable_area)
            LayerSpec {
                id: 3,
                layer: LayerPlane::Overlay,
                anchor: LayerAnchor::BOTTOM.union(LayerAnchor::RIGHT),
                margins: LayerMargins {
                    top: 0.0,
                    right: 24.0,
                    bottom: 24.0,
                    left: 0.0,
                },
                desired_size: (240.0, 64.0),
                exclusive_zone: LayerExclusiveZone::Exclusive(64.0),
                keyboard_interactivity: LayerKeyboardInteractivity::None,
            },
        ];

        let arranged = arrange_layers(output, &specs);
        // Usable area shrinks by top bar exclusive_zone (40) + top margin (6) = 46px.
        assert!(
            arranged
                .usable_area
                .approx_eq(Rect::new(0.0, 46.0, 1280.0, 674.0), 0.1),
            "unexpected usable_area: {:?}",
            arranged.usable_area
        );

        // Bar: x=12, y=6, w=1256, h=40
        assert!(
            arranged.rects[0]
                .1
                .approx_eq(Rect::new(12.0, 6.0, 1256.0, 40.0), 0.1)
        );
        // DontCare overlay: full 1280x720
        assert!(arranged.rects[1].1.approx_eq(output, 0.1));
        // Bottom-right OSD: x=1280-24-240=1016, y=720-24-64=632
        assert!(
            arranged.rects[2]
                .1
                .approx_eq(Rect::new(1016.0, 632.0, 240.0, 64.0), 0.1)
        );
    }

    #[test]
    fn stacks_multiple_edge_exclusive_zones() {
        let output = Rect::new(0.0, 0.0, 1920.0, 1080.0);
        let specs = vec![
            LayerSpec {
                id: 1,
                layer: LayerPlane::Top,
                anchor: LayerAnchor::TOP
                    .union(LayerAnchor::LEFT)
                    .union(LayerAnchor::RIGHT),
                margins: LayerMargins::default(),
                desired_size: (0.0, 32.0),
                exclusive_zone: LayerExclusiveZone::Exclusive(32.0),
                keyboard_interactivity: LayerKeyboardInteractivity::None,
            },
            LayerSpec {
                id: 2,
                layer: LayerPlane::Top,
                anchor: LayerAnchor::LEFT
                    .union(LayerAnchor::TOP)
                    .union(LayerAnchor::BOTTOM),
                margins: LayerMargins::default(),
                desired_size: (64.0, 0.0),
                exclusive_zone: LayerExclusiveZone::Exclusive(64.0),
                keyboard_interactivity: LayerKeyboardInteractivity::None,
            },
        ];

        let arranged = arrange_layers(output, &specs);
        assert!(
            arranged
                .usable_area
                .approx_eq(Rect::new(64.0, 32.0, 1856.0, 1048.0), 0.1)
        );
        // Left dock starts BELOW top bar at y=32, h=1048
        assert!(
            arranged.rects[1]
                .1
                .approx_eq(Rect::new(0.0, 32.0, 64.0, 1048.0), 0.1)
        );
    }
}
