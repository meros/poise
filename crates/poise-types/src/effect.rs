//! Where an app wants an effect behind its surface, and the steps that a region is made of.

use poise_math::Rect;
use serde::{Deserialize, Serialize};

/// As many as `wlrfx_background_effect_shape_v1` lets an app say, and as the shaders take.
pub const MAX_EFFECT_SHAPES: usize = 16;

/// A round rect with an effect behind it, in the coordinates of its surface.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct EffectShape {
    pub rect: Rect,
    /// Of the corners, clockwise from the top left.
    pub radii: [f32; 4],
    /// How wide its soft edge is. 0: it is hard.
    pub feather: f32,
}

/// A step of a `wl_region`: the last one that has a point in it says whether the region has it.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum InputRegionOp {
    Add(Rect),
    Subtract(Rect),
}
