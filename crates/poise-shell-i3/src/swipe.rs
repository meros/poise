//! Swipes that follow the fingers: between workspaces, and along a scrolling strip.
//!
//! A horizontal swipe with the overview's finger count moves the workspaces of the focused output
//! sideways: the one shown follows the fingers and its neighbours come in beside it, live. Past
//! the first or the last workspace the fingers pull against a rubber band (`poise_math`). On
//! release it switches to the workspace it would land nearest to, as the overview does
//! ([`Fingers::landing`]), and every space settles from the speed the fingers had.
//!
//! It says where the spaces of three workspaces are shown; the stage ([`crate::stage`]) shows them
//! there. The WM switches workspace once, on release, so clients,
//! IPC and focus see one ordinary switch.

use std::collections::BTreeMap;

use poise_desktop::{Desktop, Motion, SpaceId};
use poise_math::Rect;
use poise_types::OutputId;
use poise_wm::{LayoutEngineKind, WmState, WorkspaceId};

use crate::fingers::{Ends, Fingers};
use crate::slide::{self, WorkspaceSlide};
use crate::stage::Place;

/// A workspace that takes part in a swipe.
#[derive(Debug, Clone)]
struct Member {
    id: WorkspaceId,
    name: String,
    /// The viewport of its strip, when its engine scrolls one: its strip space is drawn shifted
    /// by that already.
    scroll: Option<f32>,
}

/// A swipe between the workspaces of one output.
#[derive(Debug, Clone)]
pub struct WorkspaceSwipe {
    pub output: OutputId,
    area: Rect,
    from: Member,
    prev: Option<Member>,
    next: Option<Member>,
    fingers: Fingers,
    /// How far the shown workspace is moved right, in logical pixels.
    pub shift: f32,
    /// After the release: the workspace that settles in place, and whether a frame has drawn it.
    settle: Option<(WorkspaceId, bool)>,
}

/// What the drawn desktop depends on in a swipe.
pub type SwipeKey = (u32, bool);

impl WorkspaceSwipe {
    /// A swipe on the focused output, with the workspaces beside the shown one in sway's order
    /// (`workspace prev_on_output` and `next_on_output`, without going round).
    #[must_use]
    pub fn begin(wm: &WmState, time_ms: u32) -> Option<Self> {
        let output = wm.focused_output?;
        let area = wm.outputs.get(&output)?.rect;
        let from = wm.active_workspace_id()?;
        let list = wm.workspaces_on_output(output);
        let at = list.iter().position(|w| *w == from)?;
        let member = |id: WorkspaceId| {
            let ws = wm.workspaces.get(&id)?;
            let scroll = (ws.layout_engine == LayoutEngineKind::Scrolling)
                .then(|| {
                    ws.engine_state
                        .engine(ws.layout_engine)
                        .viewport()
                        .map(|v| v.x)
                })
                .flatten();
            Some(Member {
                id,
                name: ws.name.clone(),
                scroll,
            })
        };
        let prev = at.checked_sub(1).and_then(|i| member(list[i]));
        let next = list.get(at + 1).and_then(|&id| member(id));
        Some(Self {
            output,
            area,
            from: member(from)?,
            fingers: Self::fingers(area.w, prev.is_some(), next.is_some(), time_ms),
            prev,
            next,
            shift: 0.0,
            settle: None,
        })
    }

    /// Left of the first workspace and right of the last, a rubber band.
    fn fingers(width: f32, prev: bool, next: bool, time_ms: u32) -> Fingers {
        let ends = Ends::Band {
            min: if next { -width } else { 0.0 },
            max: if prev { width } else { 0.0 },
            size: width,
        };
        Fingers::hold(0.0, ends, time_ms)
    }

    /// The fingers moved right by `dx`.
    pub fn follow(&mut self, dx: f32, time_ms: u32) {
        if self.settle.is_none() {
            self.shift = self.fingers.follow(dx, time_ms);
        }
    }

    /// The fingers let go: the name of the workspace to switch to, if not the one shown.
    pub fn release(&mut self, cancelled: bool, time_ms: u32) -> Option<String> {
        // Given back, it stays, also when the fingers took it on its way.
        let ahead = if cancelled {
            0.0
        } else {
            self.fingers.landing(false, time_ms)
        };
        let half = self.area.w / 2.0;
        let to = if ahead <= -half {
            self.next.as_ref()
        } else if ahead >= half {
            self.prev.as_ref()
        } else {
            None
        };
        self.settle = Some((to.map_or(self.from.id, |m| m.id), false));
        to.map(|m| m.name.clone())
    }

    /// The fingers took the workspaces while the one shown was `shift` to the right of its place.
    pub(crate) fn start_from(&mut self, shift: f32) {
        if self.settle.is_none() {
            self.shift = self.fingers.start_from(shift);
        }
    }

    /// The workspace that settles in place after the release.
    pub(crate) fn settles_to(&self) -> Option<WorkspaceId> {
        self.settle.map(|(to, _)| to)
    }

    /// After the release, for a switch that comes before it is at rest: the same workspaces, on
    /// their way without fingers.
    pub(crate) fn into_slide(self) -> Option<WorkspaceSlide> {
        let to = self.settles_to()?;
        let places = [(Some(self.from), 0), (self.prev, -1), (self.next, 1)];
        let sheet = places.into_iter().filter_map(|(m, at)| Some((m?.id, at)));
        Some(WorkspaceSlide::new(
            self.output,
            self.area,
            sheet.collect(),
            to,
        ))
    }

    #[must_use]
    pub fn is_held(&self) -> bool {
        self.settle.is_none()
    }

    #[must_use]
    pub fn key(&self) -> SwipeKey {
        (self.shift.to_bits(), self.settle.is_some())
    }

    /// The spaces this swipe moves.
    pub fn spaces<'a>(&'a self, desktop: &'a Desktop) -> impl Iterator<Item = SpaceId> + 'a {
        desktop
            .spaces
            .iter()
            .filter(|s| self.member_of(s.id).is_some())
            .map(|s| s.id)
    }

    fn members(&self) -> impl Iterator<Item = &Member> {
        std::iter::once(&self.from)
            .chain(self.prev.as_ref())
            .chain(self.next.as_ref())
    }

    fn member_of(&self, space: SpaceId) -> Option<&Member> {
        let ws = WorkspaceId::from(space);
        self.members().find(|m| m.id == ws)
    }

    /// How far each workspace is moved right now.
    fn shifts(&self) -> BTreeMap<WorkspaceId, f32> {
        let w = self.area.w;
        let base = match self.settle {
            None => self.shift,
            Some((to, _)) if Some(to) == self.next.as_ref().map(|m| m.id) => -w,
            Some((to, _)) if Some(to) == self.prev.as_ref().map(|m| m.id) => w,
            Some(_) => 0.0,
        };
        let mut out = BTreeMap::new();
        out.insert(self.from.id, base);
        if let Some(p) = &self.prev {
            out.insert(p.id, base - w);
        }
        if let Some(n) = &self.next {
            out.insert(n.id, base + w);
        }
        out
    }

    /// The workspaces side by side, cut to the output: where each of their spaces is shown now.
    pub fn arrange(&mut self, desktop: &Desktop) -> Vec<(SpaceId, Place)> {
        let shifts = self.shifts();
        let motion = if self.settle.is_some() {
            Motion::Settle
        } else {
            Motion::Follow
        };
        let places = desktop.spaces.iter().filter_map(|space| {
            let member = self.member_of(space.id)?;
            let shift = shifts.get(&member.id).copied().unwrap_or(0.0);
            // The strip space is drawn scrolled; the still space above it is not.
            let scroll = if space.id == SpaceId::from(member.id) {
                member.scroll.unwrap_or(0.0)
            } else {
                0.0
            };
            let hits = self.settles_to().map(|to| {
                // Released: clicks go to what stays.
                if to == member.id {
                    self.area
                } else {
                    Rect::ZERO
                }
            });
            Some((
                space.id,
                slide::beside(self.area, shift, scroll, motion, hits),
            ))
        });
        let places = places.collect();
        if let Some((_, drawn)) = &mut self.settle {
            *drawn = true;
        }
        places
    }

    /// Whether the release has been drawn: from then on the look can say when it is at rest.
    #[must_use]
    pub fn settle_drawn(&self) -> bool {
        self.settle.is_some_and(|(_, drawn)| drawn)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn swipe(prev: bool, next: bool) -> WorkspaceSwipe {
        let m = |id| Member {
            id: WorkspaceId(id),
            name: id.to_string(),
            scroll: None,
        };
        WorkspaceSwipe {
            output: OutputId(1),
            area: Rect::new(0.0, 0.0, 1000.0, 600.0),
            from: m(2),
            prev: prev.then(|| m(1)),
            next: next.then(|| m(3)),
            fingers: WorkspaceSwipe::fingers(1000.0, prev, next, 0),
            shift: 0.0,
            settle: None,
        }
    }

    #[test]
    fn follows_the_fingers_between_neighbours() {
        let mut s = swipe(true, true);
        s.follow(-300.0, 10);
        assert_eq!(s.shift, -300.0);
        s.follow(100.0, 20);
        assert_eq!(s.shift, -200.0);
    }

    #[test]
    fn the_ends_pull_against_a_rubber_band() {
        let mut s = swipe(false, true);
        s.follow(400.0, 10);
        assert!(
            s.shift > 0.0 && s.shift < 400.0 * poise_math::DEFAULT_RUBBER_BAND_RESISTANCE as f32
        );
        // However far, it never reaches a workspace that is not there.
        s.follow(100_000.0, 20);
        assert!(s.shift < 1000.0);
        assert_eq!(s.release(false, 200), None);
    }

    #[test]
    fn speed_or_distance_decides_the_switch() {
        // A flick left: 150 px in 30 ms.
        let mut flick = swipe(true, true);
        for i in 1..=3 {
            flick.follow(-50.0, i * 10);
        }
        assert_eq!(flick.release(false, 35).as_deref(), Some("3"));
        // Slowly past half to the right.
        let mut slow = swipe(true, true);
        slow.follow(600.0, 10);
        assert_eq!(slow.release(false, 500).as_deref(), Some("1"));
        // Slowly, not far: stays.
        let mut stay = swipe(true, true);
        stay.follow(-300.0, 10);
        assert_eq!(stay.release(false, 500), None);
        // Cancelled: stays.
        let mut cancel = swipe(true, true);
        cancel.follow(-900.0, 10);
        assert_eq!(cancel.release(true, 20), None);
    }
}
