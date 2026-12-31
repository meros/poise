//! Snap-to-edge for floating windows, as in GNOME and Windows: drag a window with the pointer to
//! an edge or a corner of an output, see where it will go, and let go to give it half or a quarter
//! of the output (all of it at the top edge). Dragged away again, it gets back the size it had.
//!
//! On by default in the config (`floating_snap off`, TOML `layout.floating_snap = false`); a bare
//! `WmState` starts with it off.
//! The preview is `Desktop.previews`: the look draws it, not the WM.

use std::collections::BTreeMap;

use poise_math::{Point, Rect, Size};
use serde::{Deserialize, Serialize};

use crate::exec::floating::Grab;
use crate::id::{NodeId, OutputId};
use crate::state::WmState;

/// How close to an edge, in logical pixels, the pointer has to be.
pub const SNAP_EDGE: f32 = 8.0;
/// How far along an edge from a corner a quarter is chosen instead of a half, as a part of the
/// output's length.
const CORNER_PART: f32 = 0.15;

/// Where on an output a window snaps to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapZone {
    Left,
    Right,
    /// All of the output.
    Top,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl SnapZone {
    /// The zone that the pointer at `p` is in on an output of `bounds`, if any. An edge that
    /// another output lies beyond (`shared`: left, right, top, bottom) has no zone: the pointer
    /// goes on to that output.
    #[must_use]
    pub fn at(p: Point, bounds: Rect, shared: [bool; 4]) -> Option<Self> {
        if !bounds.contains(p) {
            return None;
        }
        let left = !shared[0] && p.x - bounds.x <= SNAP_EDGE;
        let right = !shared[1] && bounds.right() - p.x <= SNAP_EDGE;
        let top = !shared[2] && p.y - bounds.y <= SNAP_EDGE;
        let bottom = !shared[3] && bounds.bottom() - p.y <= SNAP_EDGE;
        let near_top = p.y - bounds.y <= bounds.h * CORNER_PART;
        let near_bottom = bounds.bottom() - p.y <= bounds.h * CORNER_PART;
        let near_left = p.x - bounds.x <= bounds.w * CORNER_PART;
        let near_right = bounds.right() - p.x <= bounds.w * CORNER_PART;
        Some(match () {
            () if (left && near_top) || (top && near_left) => Self::TopLeft,
            () if (right && near_top) || (top && near_right) => Self::TopRight,
            () if (left && near_bottom) || (bottom && near_left) => Self::BottomLeft,
            () if (right && near_bottom) || (bottom && near_right) => Self::BottomRight,
            () if left => Self::Left,
            () if right => Self::Right,
            () if top => Self::Top,
            () => return None,
        })
    }

    /// The part of `area` that the zone gives, with `gap` between the parts.
    #[must_use]
    pub fn rect(self, area: Rect, gap: f32) -> Rect {
        let half_w = ((area.w - gap) / 2.0).max(0.0);
        let half_h = ((area.h - gap) / 2.0).max(0.0);
        let right_x = area.right() - half_w;
        let bottom_y = area.bottom() - half_h;
        match self {
            Self::Left => Rect::new(area.x, area.y, half_w, area.h),
            Self::Right => Rect::new(right_x, area.y, half_w, area.h),
            Self::Top => area,
            Self::TopLeft => Rect::new(area.x, area.y, half_w, half_h),
            Self::TopRight => Rect::new(right_x, area.y, half_w, half_h),
            Self::BottomLeft => Rect::new(area.x, bottom_y, half_w, half_h),
            Self::BottomRight => Rect::new(right_x, bottom_y, half_w, half_h),
        }
    }
}

/// Where a dragged window will go when it is let go now.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SnapPreview {
    pub output: OutputId,
    pub zone: SnapZone,
    pub rect: Rect,
}

/// The size a snapped window had before, and where the pointer holds it.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Unsnap {
    size: Size,
    /// Where the pointer is on the window, as parts of its width and height.
    grab: (f32, f32),
}

/// Snapping state of the WM.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snap {
    /// `floating_snap`. The shell sets it from the config, where it is on by default.
    pub enabled: bool,
    /// What the drag in progress would snap to.
    pub preview: Option<SnapPreview>,
    /// The floating container that the last drag snapped, or that was given back, until the next
    /// drag starts. The look lets it settle into place instead of jumping.
    pub snapped: Option<NodeId>,
    /// The rect of the drag in progress when it began.
    start: Option<Rect>,
    /// The sizes that snapped windows had before they were snapped, and the size they snapped to.
    before: BTreeMap<NodeId, (Size, Size)>,
    /// The drag in progress took a snapped window away: it has its old size again.
    unsnap: Option<Unsnap>,
}

impl Snap {
    /// `floating_snap`.
    pub fn enable(&mut self, on: bool) {
        self.enabled = on;
        if !on {
            self.preview = None;
        }
    }
}

impl WmState {
    pub(crate) fn snap_begin(&mut self, rect: Rect) {
        let containers = &self.containers;
        self.snap.before.retain(|id, _| containers.contains_key(id));
        self.snap.start = Some(rect);
        self.snap.preview = None;
        self.snap.snapped = None;
        self.snap.unsnap = None;
    }

    /// Whether the floating container `top` still fills the place it was snapped to.
    pub(crate) fn is_snapped(&self, top: NodeId) -> bool {
        let now = self.floating_outer(top);
        let snapped = self.snap.before.get(&top).map(|(_, snapped)| snapped);
        snapped.is_some_and(|s| (s.w - now.w).abs() < 0.5 && (s.h - now.h).abs() < 0.5)
    }

    /// Adjust the rect of a dragged floating container `top` and update the preview. Only moves
    /// snap; a drag that changes the size is a resize.
    pub(crate) fn snap_update(&mut self, top: NodeId, rect: Rect) -> Rect {
        let is_move = self
            .snap
            .start
            .is_some_and(|s| (s.w - rect.w).abs() < 0.5 && (s.h - rect.h).abs() < 0.5);
        let Some(pointer) = self.pointer.filter(|_| is_move) else {
            self.snap.preview = None;
            return rect;
        };
        // A snapped window that is dragged away gets its old size back, under the pointer.
        // Only while it still has the snapped size: resized or floated anew since, it keeps that.
        if self.snap.unsnap.is_none()
            && let Some((size, snapped)) = self.snap.before.remove(&top)
            && (snapped.w - rect.w).abs() < 0.5
            && (snapped.h - rect.h).abs() < 0.5
            && rect.w > 0.0
            && rect.h > 0.0
        {
            self.snap_out(size, rect);
        }
        let rect = match self.snap.unsnap {
            Some(Unsnap { size, grab }) => {
                let grab = Grab {
                    offset: Point::new(-grab.0 * size.w, -grab.1 * size.h),
                    scale: None,
                };
                Rect::from_origin_size(self.held_at(pointer, grab), size)
            }
            None => rect,
        };
        if !self.snap.enabled {
            self.snap.preview = None;
            return rect;
        }
        self.snap.preview = self.output_at(pointer).and_then(|output| {
            let o = self.outputs.get(&output)?;
            let b = o.rect;
            let beyond = |x: f32, y: f32| {
                self.output_at(Point::new(x, y))
                    .is_some_and(|n| n != output)
            };
            let shared = [
                beyond(b.x - 1.0, pointer.y),
                beyond(b.right() + 1.0, pointer.y),
                beyond(pointer.x, b.y - 1.0),
                beyond(pointer.x, b.bottom() + 1.0),
            ];
            let zone = SnapZone::at(pointer, b, shared)?;
            let area = self.workspace_area(o.active_workspace);
            let gap = self.effective_workspace_gaps(o.active_workspace).inner;
            Some(SnapPreview {
                output,
                zone,
                rect: zone.rect(area, gap),
            })
        });
        rect
    }

    /// The drag in progress takes a window from `rect`, where it filled a place: it has `size`
    /// again, with the same part of it under the pointer.
    pub(crate) fn snap_out(&mut self, size: Size, rect: Rect) {
        let Some(pointer) = self.pointer.filter(|_| !rect.is_empty()) else {
            return;
        };
        self.snap.unsnap = Some(Unsnap {
            size,
            grab: (
                ((pointer.x - rect.x) / rect.w).clamp(0.0, 1.0),
                ((pointer.y - rect.y) / rect.h).clamp(0.0, 1.0),
            ),
        });
    }

    /// The drag of `top` is given up: it settles back into `rect`, where it was with its frame.
    pub(crate) fn snap_cancel(&mut self, top: NodeId, rect: Rect) {
        self.snap.start = None;
        self.snap.preview = None;
        if let Some(Unsnap { size, .. }) = self.snap.unsnap.take() {
            // It was snapped there.
            let snapped = Size::new(rect.w, rect.h);
            self.snap.before.insert(top, (size, snapped));
        }
        self.snap.snapped = Some(top);
    }

    /// The drag of `top` ends at `rect`: where it goes.
    pub(crate) fn snap_end(&mut self, top: NodeId, rect: Rect) -> Rect {
        self.snap.start = None;
        let unsnapped = self.snap.unsnap.take();
        match self.snap.preview.take() {
            Some(preview) => {
                // Dragged from one snapped place to another: keep the size from before the first.
                let before = unsnapped.map_or(Size::new(rect.w, rect.h), |u| u.size);
                self.snap
                    .before
                    .insert(top, (before, Size::new(preview.rect.w, preview.rect.h)));
                self.snap.snapped = Some(top);
                preview.rect
            }
            None => rect,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUT: Rect = Rect {
        x: 0.0,
        y: 0.0,
        w: 1000.0,
        h: 600.0,
    };

    #[test]
    fn edges_and_corners_have_zones() {
        let at = |x, y| SnapZone::at(Point::new(x, y), OUT, [false; 4]);
        assert_eq!(at(2.0, 300.0), Some(SnapZone::Left));
        assert_eq!(at(998.0, 300.0), Some(SnapZone::Right));
        assert_eq!(at(500.0, 1.0), Some(SnapZone::Top));
        assert_eq!(at(1.0, 30.0), Some(SnapZone::TopLeft));
        assert_eq!(at(50.0, 0.0), Some(SnapZone::TopLeft));
        assert_eq!(at(999.0, 590.0), Some(SnapZone::BottomRight));
        assert_eq!(at(100.0, 599.0), Some(SnapZone::BottomLeft));
        assert_eq!(at(500.0, 599.0), None);
        assert_eq!(at(500.0, 300.0), None);
        assert_eq!(at(-5.0, 300.0), None);
        // Another output to the right: that edge leads there.
        let shared = [false, true, false, false];
        assert_eq!(SnapZone::at(Point::new(998.0, 300.0), OUT, shared), None);
        assert_eq!(
            SnapZone::at(Point::new(2.0, 300.0), OUT, shared),
            Some(SnapZone::Left)
        );
    }

    #[test]
    fn zones_split_the_area_with_a_gap() {
        let area = Rect::new(10.0, 10.0, 980.0, 580.0);
        assert_eq!(
            SnapZone::Left.rect(area, 20.0),
            Rect::new(10.0, 10.0, 480.0, 580.0)
        );
        assert_eq!(
            SnapZone::Right.rect(area, 20.0),
            Rect::new(510.0, 10.0, 480.0, 580.0)
        );
        assert_eq!(
            SnapZone::BottomRight.rect(area, 20.0),
            Rect::new(510.0, 310.0, 480.0, 280.0)
        );
        assert_eq!(SnapZone::Top.rect(area, 20.0), area);
    }
}
