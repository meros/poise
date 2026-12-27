//! A switch of workspace by a key, a command or a click: the workspaces go sideways as one sheet,
//! as when fingers move them ([`crate::swipe`]).
//!
//! The new workspace comes in from the side where it is in sway's order, right beside the one that
//! was shown, however many are between them. The WM has switched already when this begins, so
//! keys, clicks, IPC and clients are on the new workspace from the first moment. This says only
//! where the spaces go; the look moves them on the spring of `animation move`.
//!
//! A switch on the way keeps the sheet and its speed: back to a workspace that is still on it goes
//! back there, and another one is put at the end that it lies towards. So nothing ever jumps or
//! lies over something else.

use poise_desktop::{Desktop, Motion, Slide, SpaceId, View};
use poise_math::{Point, Rect};
use poise_types::OutputId;
use poise_wm::{WmState, WorkspaceId};

use crate::stage::Place;

/// The part of the output that a workspace has to cover to count as seen: its outermost gap has
/// nothing in it.
const SEEN: f32 = 0.01;

/// Where a workspace is shown that is `shift` to the right of its place, next to others of its
/// output `area`. `scroll`: how far this space of it is scrolled.
pub(crate) fn beside(
    area: Rect,
    shift: f32,
    scroll: f32,
    motion: Motion,
    hits: Option<Rect>,
) -> Place {
    let view = View {
        offset: Point::new(shift - scroll, 0.0),
        scale: 1.0,
        opacity: 1.0,
        motion,
    };
    Place {
        view,
        clip: area,
        enter_from: None,
        slide: Some(Slide {
            cut: Rect::new(area.x + scroll, area.y, area.w, area.h),
            hits,
        }),
    }
}

/// Let what is sticky on the spaces of `desktop` that slide stand still: it does not go with a
/// workspace, it stays with the user.
pub(crate) fn keep_sticky(desktop: &mut Desktop) {
    use poise_desktop::Item;
    let sliding = |spaces: &[poise_desktop::Space], id: Option<SpaceId>| {
        id.is_some_and(|id| spaces.iter().any(|s| s.id == id && s.slide.is_some()))
    };
    let mut groups = Vec::new();
    for item in &mut desktop.items {
        if let Item::Window(p) = item
            && p.sticky
            && sliding(&desktop.spaces, p.space)
        {
            p.space = None;
            groups.extend(p.group);
        }
    }
    for item in &mut desktop.items {
        if let Item::Group(g) = item
            && groups.contains(&g.id)
        {
            g.space = None;
        }
    }
}

/// The workspaces of one output on their way.
#[derive(Debug, Clone)]
pub(crate) struct WorkspaceSlide {
    pub(crate) output: OutputId,
    area: Rect,
    /// Every workspace on the sheet and its place there, counted in outputs to the right.
    sheet: Vec<(WorkspaceId, i32)>,
    to: WorkspaceId,
    /// Where the one that comes in starts, when nothing of the sheet is drawn to say it.
    enter: Option<(WorkspaceId, i32)>,
    /// A frame has been drawn with it: from then on the look can say when it is at rest.
    drawn: bool,
}

impl WorkspaceSlide {
    /// A sheet at rest with `sheet` on it, that shows `to`.
    pub(crate) const fn new(
        output: OutputId,
        area: Rect,
        sheet: Vec<(WorkspaceId, i32)>,
        to: WorkspaceId,
    ) -> Self {
        Self {
            output,
            area,
            sheet,
            to,
            enter: None,
            drawn: false,
        }
    }

    fn at(&self, ws: WorkspaceId) -> Option<i32> {
        let place = self.sheet.iter().find(|(id, _)| *id == ws);
        place.map(|(_, at)| *at)
    }

    /// How far to the right of the output the workspace at `at` goes.
    fn shift(&self, at: i32) -> f32 {
        let to = self.at(self.to).unwrap_or(0);
        (at - to) as f32 * self.area.w
    }

    /// Go to `ws` instead, which is to the right of the last goal or not. The sheet is drawn
    /// `behind` to the right of where it was going.
    pub(crate) fn go(&mut self, ws: WorkspaceId, right: bool, behind: f32) {
        self.drawn = false;
        self.enter = None;
        if self.at(ws).is_none() {
            // What is not to be seen any more needs not be passed again.
            let seen = self.area.w * (1.0 - SEEN);
            let sheet = self.sheet.iter().copied();
            let sheet =
                sheet.filter(|&(id, at)| id == self.to || (self.shift(at) + behind).abs() < seen);
            self.sheet = sheet.collect();
            let places = self.sheet.iter().map(|(_, at)| *at);
            let at = if right {
                places.max().map_or(0, |at| at + 1)
            } else {
                places.min().map_or(0, |at| at - 1)
            };
            let last = self.at(self.to).unwrap_or(0);
            self.enter = Some((ws, at - last));
            self.sheet.push((ws, at));
        }
        self.to = ws;
    }

    /// The spaces of the workspaces on the sheet.
    pub(crate) fn spaces<'a>(&'a self, desktop: &'a Desktop) -> impl Iterator<Item = SpaceId> + 'a {
        let on_sheet = |id: &SpaceId| self.at(WorkspaceId::from(*id)).is_some();
        desktop.spaces.iter().map(|s| s.id).filter(on_sheet)
    }

    pub(crate) const fn is_drawn(&self) -> bool {
        self.drawn
    }

    /// Where each space of the sheet goes.
    pub(crate) fn arrange(&mut self, desktop: &Desktop, wm: &WmState) -> Vec<(SpaceId, Place)> {
        self.drawn = true;
        let places = desktop.spaces.iter().filter_map(|space| {
            let ws = WorkspaceId::from(space.id);
            let at = self.at(ws)?;
            // The strip space is drawn scrolled; the still space above it is not.
            let strip = space.id == SpaceId::from(ws);
            let scroll = wm.strip_scroll(ws).filter(|_| strip).unwrap_or(0.0);
            let hits = if ws == self.to { self.area } else { Rect::ZERO };
            let shift = self.shift(at);
            let mut place = beside(self.area, shift, scroll, Motion::Settle, Some(hits));
            if let Some((_, from)) = self.enter.filter(|(id, _)| *id == ws) {
                let mut enter = place.view;
                enter.offset.x += from as f32 * self.area.w;
                place.enter_from = Some(enter);
            }
            Some((space.id, place))
        });
        places.collect()
    }
}

/// What an output showed when the stage looked last.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Showed {
    area: Rect,
    ws: WorkspaceId,
    /// Its place in sway's order (`WmState::workspaces_on_output`).
    order: (i32, WorkspaceId),
}

impl Showed {
    pub(crate) fn of(wm: &WmState, output: OutputId) -> Option<Self> {
        let out = wm.outputs.get(&output)?;
        let ws = wm.workspaces.get(&out.active_workspace)?;
        Some(Self {
            area: out.rect,
            ws: ws.id,
            order: (ws.num.unwrap_or(i32::MAX), ws.id),
        })
    }

    pub(crate) const fn workspace(&self) -> WorkspaceId {
        self.ws
    }

    pub(crate) const fn area(&self) -> Rect {
        self.area
    }

    /// Whether this one is to the right of `other`.
    pub(crate) fn is_right_of(&self, other: &Self) -> bool {
        self.order > other.order
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: WorkspaceId = WorkspaceId(1);
    const B: WorkspaceId = WorkspaceId(2);
    const C: WorkspaceId = WorkspaceId(3);
    const E: WorkspaceId = WorkspaceId(5);
    const W: f32 = 1000.0;

    fn from(ws: WorkspaceId) -> WorkspaceSlide {
        let area = Rect::new(0.0, 0.0, W, 600.0);
        WorkspaceSlide::new(OutputId(1), area, vec![(ws, 0)], ws)
    }

    fn goes(slide: &WorkspaceSlide, ws: WorkspaceId) -> Option<f32> {
        slide.at(ws).map(|at| slide.shift(at))
    }

    #[test]
    fn a_far_workspace_comes_in_right_beside_the_last() {
        let mut slide = from(A);
        slide.go(E, true, 0.0);
        assert_eq!((goes(&slide, A), goes(&slide, E)), (Some(-W), Some(0.0)));
        let mut slide = from(E);
        slide.go(A, false, 0.0);
        assert_eq!((goes(&slide, E), goes(&slide, A)), (Some(W), Some(0.0)));
    }

    #[test]
    fn back_on_the_way_turns_the_sheet_round() {
        let mut slide = from(A);
        slide.go(B, true, 0.0);
        slide.go(A, false, 400.0);
        assert_eq!((goes(&slide, A), goes(&slide, B)), (Some(0.0), Some(W)));
        assert_eq!(slide.enter, None);
    }

    #[test]
    fn on_the_way_another_one_is_put_at_its_end() {
        // Half of A is still to be seen beside E, so C cannot lie between them.
        let mut slide = from(A);
        slide.go(E, true, 0.0);
        slide.go(C, false, 500.0);
        assert_eq!(goes(&slide, C), Some(0.0));
        assert_eq!(goes(&slide, A), Some(W));
        assert_eq!(goes(&slide, E), Some(2.0 * W));
    }

    #[test]
    fn what_has_left_the_screen_is_not_passed_again() {
        let mut slide = from(A);
        slide.go(E, true, 0.0);
        slide.go(C, false, 5.0);
        assert_eq!(goes(&slide, A), None);
        assert_eq!(goes(&slide, E), Some(W));
    }
}
