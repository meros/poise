//! A column of the strip, and how wide it is.

use serde::{Deserialize, Serialize};

use crate::id::WindowId;

/// No column gets narrower than this many pixels.
pub(super) const MIN_WIDTH: f32 = 100.0;

/// The widths that `column_width cycle` goes through, as parts of the output's width.
const PRESETS: [f32; 3] = [1.0 / 3.0, 0.5, 2.0 / 3.0];

/// How wide a column is.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColumnWidth {
    /// A part of the width of the workspace's usable area.
    Proportion(f32),
    /// Logical pixels, whatever the output.
    Fixed(f32),
}

impl Default for ColumnWidth {
    fn default() -> Self {
        Self::Proportion(0.5)
    }
}

impl ColumnWidth {
    /// The width in pixels in an area `area_w` wide. Never wider than the area.
    #[must_use]
    pub fn resolve(self, area_w: f32) -> f32 {
        let px = match self {
            Self::Proportion(p) => area_w * p,
            Self::Fixed(px) => px,
        };
        px.max(MIN_WIDTH).min(area_w.max(MIN_WIDTH))
    }

    /// Wider by `px` (narrower when negative).
    #[must_use]
    pub(super) fn grow(self, px: f32, area_w: f32) -> Self {
        let max = 1.0;
        let min = if area_w > 0.0 {
            MIN_WIDTH / area_w
        } else {
            0.1
        };
        match self {
            Self::Proportion(p) => {
                Self::Proportion((p + px / area_w.max(1.0)).clamp(min.min(max), max))
            }
            Self::Fixed(width) => Self::Fixed((width + px).max(MIN_WIDTH)),
        }
    }

    /// The next preset after the current width.
    #[must_use]
    pub(super) fn cycle(self, area_w: f32) -> Self {
        let now = if area_w > 0.0 {
            self.resolve(area_w) / area_w
        } else {
            0.5
        };
        let next = PRESETS
            .iter()
            .copied()
            .find(|p| *p > now + 0.01)
            .unwrap_or(PRESETS[0]);
        Self::Proportion(next)
    }
}

/// Windows stacked in one column, all of its width and equal heights.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Column {
    pub windows: Vec<WindowId>,
    /// The width beside other columns. An only column fills the area instead, unless this was set
    /// by hand.
    pub width: ColumnWidth,
    /// `width` came from a command, not from the default for new columns.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub by_hand: bool,
}

impl Column {
    pub(super) fn new(window: WindowId, width: ColumnWidth) -> Self {
        Self {
            windows: vec![window],
            width,
            by_hand: false,
        }
    }
}
