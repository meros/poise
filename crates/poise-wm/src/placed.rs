//! Where a container is: on the plane of its workspace, which a strip scrolls, or on the screen.
//!
//! `Container.rect` is in the coordinates of whichever it is, so what compares it with a screen, a
//! pointer or another workspace reads it through [`WmState::placed`].

use poise_math::{Point, Rect};

use crate::id::{NodeId, WorkspaceId};
use crate::state::WmState;

/// The place of a container, in the coordinates it has.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum At {
    /// On the plane of its workspace, which scrolls.
    Canvas(Rect),
    /// On the screen: it floats, or is fullscreen.
    Screen(Rect),
}

impl WmState {
    #[must_use]
    pub fn placed(&self, id: NodeId) -> Option<At> {
        let rect = self.containers.get(&id)?.rect;
        let still = self.is_floating(id) || self.fullscreen_ancestor(id).is_some();
        Some(if still {
            At::Screen(rect)
        } else {
            At::Canvas(rect)
        })
    }

    /// Where `id` is on the screen when its workspace is shown. Beyond the edges of the screen, on
    /// a strip that is scrolled.
    #[must_use]
    pub fn screen_rect(&self, id: NodeId) -> Option<Rect> {
        Some(match self.placed(id)? {
            At::Canvas(rect) => self.to_screen(self.workspace_of(id)?, rect),
            At::Screen(rect) => rect,
        })
    }

    /// [`Self::screen_rect`], where a column of a strip that is out of sight counts as at the edge of
    /// `within` that it is beyond. What does not scroll is where it is.
    pub(crate) fn seen_rect(&self, id: NodeId, within: Rect) -> Option<Rect> {
        let rect = self.screen_rect(id)?;
        let scrolls = matches!(self.placed(id)?, At::Canvas(_))
            && self.strip_scroll(self.workspace_of(id)?).is_some();
        Some(if scrolls { kept_in(rect, within) } else { rect })
    }

    /// `rect` of the plane of `ws`, on the screen.
    #[must_use]
    pub fn to_screen(&self, ws: WorkspaceId, rect: Rect) -> Rect {
        rect.translate(-self.strip_scroll(ws).unwrap_or(0.0), 0.0)
    }

    /// The point `at` of the screen, on the plane of `ws`.
    #[must_use]
    pub fn to_canvas(&self, ws: WorkspaceId, at: Point) -> Point {
        at.offset(self.strip_scroll(ws).unwrap_or(0.0), 0.0)
    }
}

/// `rect` moved as little as it takes to lie in `within`, at its start when it is too large.
fn kept_in(rect: Rect, within: Rect) -> Rect {
    let keep = |at: f32, length: f32, start: f32, end: f32| at.min(end - length).max(start);
    Rect::new(
        keep(rect.x, rect.w, within.x, within.right()),
        keep(rect.y, rect.h, within.y, within.bottom()),
        rect.w,
        rect.h,
    )
}
