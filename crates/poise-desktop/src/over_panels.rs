//! Which spaces are drawn above the panels of an output while the spaces move.
//!
//! A panel belongs to its screen, not to a workspace. What is fullscreen covers it, and still does
//! while its space moves: the panel stays where it is, and the space slides or fades over it. So a
//! space with something fullscreen lies above the panels, and every other one below them.

use std::collections::BTreeSet;

use poise_math::Rect;
use poise_shell::World;
use poise_types::OutputId;

use crate::{Camera, Desktop, Shown, Space, SpaceId};

/// Less than this of a side is no part that is seen, in logical pixels.
const NOTHING: f32 = 0.5;
/// How far from its edges an output counts as covered, as for a window that becomes fullscreen.
const EDGE: f32 = 1.0;

/// The spaces above the panels, as the look draws them now.
#[derive(Debug, Clone, Default)]
pub struct OverPanels {
    /// Those that had an output for themselves last, or go there. One that is a picture meanwhile
    /// is above only while it is in the way of a panel.
    whole: BTreeSet<SpaceId>,
    above: BTreeSet<SpaceId>,
    /// Where they cover what of an output.
    parts: Vec<(SpaceId, OutputId, Rect)>,
}

impl OverPanels {
    /// `drawn` says how a space is seen now and what it is cut to, or `None` when nothing of it
    /// is seen.
    ///
    /// A space that turns into a picture, as in the overview, lies above the panels until it has
    /// left their place, and again on its way back.
    pub fn step(
        &mut self,
        desktop: &Desktop,
        world: &World,
        drawn: impl Fn(&Space) -> Option<(Camera, Option<Rect>)>,
    ) {
        self.parts.clear();
        self.above.clear();
        for space in &desktop.spaces {
            let mut full = desktop
                .placements()
                .filter(|p| {
                    p.space == Some(space.id) && p.in_fullscreen && p.shown == Shown::Normal
                })
                .peekable();
            let seen = full.peek().and_then(|_| drawn(space));
            let Some((camera, clip)) = seen else {
                self.whole.remove(&space.id);
                continue;
            };
            // What is fullscreen has the whole output, also a group with gaps in it.
            let whole = full.map(|p| p.place()).reduce(Rect::union);
            let whole = whole.unwrap_or_default();
            let mut in_the_way = false;
            let before = self.parts.len();
            for (_, covered) in world
                .outputs()
                .filter(|(_, o)| meet(o.rect, whole).is_some())
            {
                let shows = camera.rect_to_screen(covered.rect);
                let Some(shows) = clip.map_or(Some(shows), |clip| meet(shows, clip)) else {
                    continue;
                };
                for (id, output) in world.outputs() {
                    if let Some(part) = meet(shows, output.rect) {
                        self.parts.push((space.id, id, part));
                        in_the_way |= !meet(part, output.usable)
                            .is_some_and(|free| free.approx_eq(part, NOTHING));
                    }
                }
            }
            let is_picture = space.picture.is_some();
            if !is_picture || space.view.is_visible() && space.view.scale == 1.0 {
                self.whole.insert(space.id);
            }
            if !is_picture || in_the_way && self.whole.contains(&space.id) {
                self.above.insert(space.id);
            } else {
                self.parts.truncate(before);
            }
        }
        self.whole.retain(|id| desktop.space(*id).is_some());
    }

    #[must_use]
    pub fn contains(&self, space: SpaceId) -> bool {
        self.above.contains(&space)
    }

    /// None is above the panels.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.above.is_empty()
    }

    /// Those that cover some of `output`.
    pub fn on(&self, output: OutputId) -> impl Iterator<Item = SpaceId> + '_ {
        let mine = move |(_, o, _): &&(SpaceId, OutputId, Rect)| *o == output;
        self.parts.iter().filter(mine).map(|(s, ..)| *s)
    }

    /// Whether together they cover all of `output`, which is at `rect`. They never overlap but
    /// where they fade, which is for the look to tell.
    #[must_use]
    pub fn cover(&self, output: OutputId, rect: Rect) -> bool {
        let mine = self.parts.iter().filter(|(_, o, _)| *o == output);
        let covered: f32 = mine.map(|(.., part)| part.w * part.h).sum();
        rect.w * rect.h - covered <= EDGE * rect.w.min(rect.h)
    }
}

/// What two rectangles share, if that is anything to see.
fn meet(a: Rect, b: Rect) -> Option<Rect> {
    a.intersection(b).filter(|i| i.w > NOTHING && i.h > NOTHING)
}

#[cfg(test)]
mod tests {
    use poise_math::Point;

    use super::*;

    const LEFT: OutputId = OutputId(1);
    const RIGHT: OutputId = OutputId(2);
    const AREA: Rect = Rect::new(0.0, 0.0, 1000.0, 600.0);
    const NEXT: Rect = Rect::new(1000.0, 0.0, 1000.0, 600.0);

    fn over(parts: &[(u64, OutputId, Rect)]) -> OverPanels {
        let part = |&(s, o, r): &(u64, OutputId, Rect)| (SpaceId(s), o, r);
        OverPanels {
            parts: parts.iter().map(part).collect(),
            ..OverPanels::default()
        }
    }

    /// Where a swipe has a space of `AREA`, cut to it.
    fn moved(x: f32) -> Rect {
        let camera = Camera {
            pivot: AREA.center(),
            offset: Point::new(x, 0.0),
            scale: 1.0,
            scroll: 0.0,
        };
        meet(camera.rect_to_screen(AREA), AREA).unwrap_or_default()
    }

    #[test]
    fn it_covers_an_output_only_where_it_has_arrived() {
        for x in [1000.0, 600.0, 200.0, 5.0, 2.0] {
            assert!(!over(&[(1, LEFT, moved(x))]).cover(LEFT, AREA), "at {x}");
        }
        for x in [0.5, 0.0, -0.5] {
            assert!(over(&[(1, LEFT, moved(x))]).cover(LEFT, AREA), "at {x}");
        }
        assert!(!over(&[(1, LEFT, AREA)]).cover(RIGHT, NEXT));
    }

    #[test]
    fn two_beside_each_other_cover_it_wherever_they_are() {
        for x in [0.0, 1.0, 333.3, 999.0] {
            let both = over(&[(1, LEFT, moved(-x)), (2, LEFT, moved(1000.0 - x))]);
            assert!(both.cover(LEFT, AREA), "at {x}");
        }
    }
}
