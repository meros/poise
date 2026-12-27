//! Master-stack: the first windows in one column on the left, the rest stacked on the right
//! (dwm, xmonad). Its state is how many windows the master column holds, how wide it is, and how far
//! the stack is zoomed out.

use std::collections::BTreeMap;

use poise_math::Rect;
use serde::{Deserialize, Serialize};

use super::{
    EngineCommand, EngineOutcome, EngineView, FocusStep, LayoutEngine, MoveStep, ResizeStep,
    Spacing, Zoom, ZoomChange, collect_leaves,
};
use crate::command::{Direction, ResizeEdge};
use crate::id::NodeId;
use crate::seams::Seam;
use crate::tree::{Container, Workspace};

const MIN_RATIO: f32 = 0.2;
const MAX_RATIO: f32 = 0.8;
/// Below this, text cannot be read and clients are told huge sizes.
const MIN_ZOOM: f32 = 0.25;

/// Master column on the left, stack column on the right.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MasterStackLayout {
    /// The part of the width that the master column gets.
    pub master_ratio: f32,
    /// How many windows the master column holds, at least one.
    pub master_count: u32,
    /// Whether the stack is shown zoomed out.
    pub stack_zoomed: bool,
    /// How large the stack's windows are shown while it is, below 1. Kept while it is not.
    pub stack_zoom: f32,
}

impl Default for MasterStackLayout {
    fn default() -> Self {
        Self {
            master_ratio: 0.55,
            master_count: 1,
            stack_zoomed: false,
            stack_zoom: 0.5,
        }
    }
}

impl MasterStackLayout {
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    fn set_ratio(&mut self, ratio: f32) {
        self.master_ratio = ratio.clamp(MIN_RATIO, MAX_RATIO);
    }

    fn masters(&self) -> usize {
        self.master_count.max(1) as usize
    }

    fn change_zoom(&mut self, change: ZoomChange) {
        match change {
            ZoomChange::Toggle => self.stack_zoomed = !self.stack_zoomed,
            ZoomChange::On => self.stack_zoomed = true,
            ZoomChange::Off => self.stack_zoomed = false,
            ZoomChange::To(adjust) => {
                let shown = self.zoom().map_or(1.0, |z| z.scale);
                let zoom = adjust.apply(shown * 100.0) / 100.0;
                self.stack_zoomed = zoom < 0.995;
                if self.stack_zoomed {
                    self.stack_zoom = zoom.max(MIN_ZOOM);
                }
            }
        }
    }
}

/// `n` cells of equal height in `x, w` and the rows of `area`, top to bottom.
fn column(area: Rect, x: f32, w: f32, n: usize, gap: f32) -> Vec<Rect> {
    let usable = (area.h - gap * n.saturating_sub(1) as f32).max(0.0);
    let mut y = area.y;
    (0..n)
        .map(|i| {
            let h = if i + 1 == n {
                (area.bottom() - y).max(0.0)
            } else {
                usable / n as f32
            };
            let rect = Rect::new(x, y, w, h);
            y += h + gap;
            rect
        })
        .collect()
}

impl LayoutEngine for MasterStackLayout {
    fn name(&self) -> &'static str {
        "master-stack"
    }

    fn arrange(
        &mut self,
        workspace: &Workspace,
        area: Rect,
        spacing: Spacing,
        containers: &mut BTreeMap<NodeId, Container>,
    ) {
        let gap = spacing.inner_gap;
        if let Some(root) = containers.get_mut(&workspace.root) {
            root.rect = area;
        }
        let mut leaves = Vec::new();
        collect_leaves(workspace.root, containers, &mut leaves);
        let masters = self.masters().min(leaves.len());
        let stack = leaves.len() - masters;
        // One master keeps the exact height of the area, as before there could be more.
        let master_column = |w: f32| {
            if masters == 1 {
                vec![Rect::new(area.x, area.y, w, area.h)]
            } else {
                column(area, area.x, w, masters, gap)
            }
        };
        let rects = if stack == 0 {
            master_column(area.w)
        } else {
            let usable_w = (area.w - gap).max(0.0);
            let master_w = usable_w * self.master_ratio.clamp(MIN_RATIO, MAX_RATIO);
            let stack_x = area.x + master_w + gap;
            let stack_w = (usable_w - master_w).max(0.0);
            let mut rects = master_column(master_w);
            rects.extend(column(area, stack_x, stack_w, stack, gap));
            rects
        };
        for (leaf, rect) in leaves.iter().zip(rects) {
            if let Some(c) = containers.get_mut(leaf) {
                c.rect = rect;
            }
        }
    }

    fn focus(&self, view: &EngineView<'_>, from: NodeId, dir: Direction) -> FocusStep {
        view.flat_neighbour(from, dir.is_forward())
            .map_or(FocusStep::Edge, FocusStep::To)
    }

    fn move_window(&mut self, view: &EngineView<'_>, id: NodeId, dir: Direction) -> MoveStep {
        view.flat_neighbour(id, dir.is_forward())
            .map_or(MoveStep::Edge, MoveStep::Swap)
    }

    /// The width of a master window is the master column's; that of a stack window is the rest.
    fn resize(
        &mut self,
        view: &EngineView<'_>,
        id: NodeId,
        edge: ResizeEdge,
        ppt: f32,
    ) -> ResizeStep {
        let Some(at) = view.windows.iter().position(|n| *n == id) else {
            return ResizeStep::Refused("The window is not tiled here");
        };
        let masters = self.masters().min(view.windows.len());
        if view.windows.len() <= masters {
            return ResizeStep::Refused("All windows are in the master column");
        }
        match edge {
            ResizeEdge::Width | ResizeEdge::Left | ResizeEdge::Right => {
                let sign = if at < masters { 1.0 } else { -1.0 };
                let before = self.master_ratio;
                self.set_ratio(before + sign * ppt / 100.0);
                if (self.master_ratio - before).abs() < f32::EPSILON {
                    ResizeStep::Refused("Cannot resize any further")
                } else {
                    ResizeStep::Done
                }
            }
            ResizeEdge::Height | ResizeEdge::Up | ResizeEdge::Down => {
                ResizeStep::Refused("The master-stack layout sets the heights of its windows")
            }
        }
    }

    /// The one between the columns; the heights are the layout's.
    fn seams(&self, view: &EngineView<'_>) -> Vec<Seam> {
        let masters = self.masters();
        let rect_of = |at: usize| {
            let id = *view.windows.get(at)?;
            Some((id, view.containers.get(&id)?.rect))
        };
        let area = view.containers.get(&view.workspace.root).map(|c| c.rect);
        let (Some((before, master)), Some((_, stack)), Some(area)) =
            (rect_of(0), rect_of(masters), area)
        else {
            return Vec::new();
        };
        let ratio = self.master_ratio.clamp(MIN_RATIO, MAX_RATIO);
        vec![Seam {
            before,
            upright: true,
            rect: Rect::new(master.right(), area.y, stack.x - master.right(), area.h),
            shares: [ratio, 1.0 - ratio],
        }]
    }

    fn even_seam(&mut self, _view: &EngineView<'_>, _before: NodeId, _upright: bool) {
        self.set_ratio(0.5);
    }

    fn command(
        &mut self,
        view: &EngineView<'_>,
        cmd: &EngineCommand,
    ) -> Result<EngineOutcome, String> {
        match *cmd {
            EngineCommand::MasterCount(adjust) => {
                let now = self.master_count.max(1) as f32;
                self.master_count = adjust.apply(now).round().clamp(1.0, 64.0) as u32;
            }
            EngineCommand::MasterRatio(adjust) => {
                self.set_ratio(adjust.apply(self.master_ratio * 100.0) / 100.0);
            }
            EngineCommand::StackZoom(change) => self.change_zoom(change),
            EngineCommand::Promote => {
                let focused = view.focused.ok_or("The focused window is not tiled here")?;
                let master = view.windows[0];
                return Ok(EngineOutcome {
                    swap: (focused != master).then_some((focused, master)),
                    ..EngineOutcome::default()
                });
            }
            _ => return Err(format!("The {} layout has no such command", self.name())),
        }
        Ok(EngineOutcome::relayout())
    }

    fn zoom(&self) -> Option<Zoom> {
        self.stack_zoomed.then(|| Zoom {
            from: self.masters(),
            scale: self.stack_zoom.clamp(MIN_ZOOM, 1.0),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Adjust;

    #[test]
    fn cells_fill_their_column() {
        let cells = column(Rect::new(0.0, 0.0, 100.0, 310.0), 0.0, 100.0, 3, 5.0);
        assert_eq!(cells[0], Rect::new(0.0, 0.0, 100.0, 100.0));
        assert_eq!(cells[1], Rect::new(0.0, 105.0, 100.0, 100.0));
        assert_eq!(cells[2], Rect::new(0.0, 210.0, 100.0, 100.0));
    }

    #[test]
    fn the_ratio_stays_in_bounds() {
        let mut m = MasterStackLayout::default();
        m.set_ratio(0.95);
        assert_eq!(m.master_ratio, MAX_RATIO);
        m.set_ratio(-1.0);
        assert_eq!(m.master_ratio, MIN_RATIO);
    }

    #[test]
    fn a_zoom_is_kept_while_it_is_off() {
        let mut m = MasterStackLayout::default();
        assert_eq!(m.zoom(), None);
        let mut shown = |change| {
            m.change_zoom(change);
            m.zoom().map(|z| (z.scale * 100.0).round())
        };
        assert_eq!(shown(ZoomChange::Toggle), Some(50.0));
        assert_eq!(shown(ZoomChange::To(Adjust::By(10.0))), Some(60.0));
        assert_eq!(shown(ZoomChange::Toggle), None);
        assert_eq!(shown(ZoomChange::On), Some(60.0));
        assert_eq!(shown(ZoomChange::To(Adjust::By(40.0))), None);
        assert_eq!(shown(ZoomChange::To(Adjust::By(-10.0))), Some(90.0));
        assert_eq!(shown(ZoomChange::To(Adjust::Set(1.0))), Some(25.0));
        assert_eq!(shown(ZoomChange::Off), None);
    }
}
