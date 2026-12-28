//! Swipes that follow the fingers: between workspaces, and along a scrolling strip.
//!
//! A horizontal swipe moves the workspaces of the focused output
//! sideways: the one shown follows the fingers and its neighbours come in beside it, live. Past
//! the first or the last workspace the fingers pull against a rubber band (`poise_math`). On
//! release it switches to the workspace it would land nearest to ([`Fingers::landing`]), and every space settles from the speed the fingers had.
//!
//! It says where the spaces of three workspaces are shown; the stage ([`crate::stage`]) shows them
//! there. The WM switches workspace once, on release, so clients,
//! IPC and focus see one ordinary switch. What the pointer lets go meanwhile lands on the workspace
//! that is drawn below it, and the swipe ends there ([`WorkspaceSwipe::land`]).

use std::collections::BTreeMap;

use poise_desktop::{Camera, Desktop, Motion, SpaceId};
use poise_math::{Point, Rect};
use poise_types::OutputId;
use poise_wm::{Over, WmState, WorkspaceId};

use crate::fingers::{Ends, Fingers};
use crate::stage::Place;

/// A workspace that takes part in a swipe.
#[derive(Debug, Clone)]
struct Member {
    id: WorkspaceId,
    name: String,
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
    /// How far each strip was scrolled when it was arranged last.
    scrolled: BTreeMap<SpaceId, f32>,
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
            Some(Member {
                id,
                name: ws.name.clone(),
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
            scrolled: BTreeMap::new(),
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

    /// The fingers let go: the name of the workspace to switch to, if not the one shown. Nothing
    /// when it ended before.
    pub fn release(&mut self, cancelled: bool, time_ms: u32) -> Option<String> {
        if self.settle.is_some() {
            return None;
        }
        let ahead = self.fingers.landing(cancelled, time_ms);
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

    /// It ends at `ws`, whatever the fingers still do: the name to switch to, if that is not the
    /// one shown.
    pub fn land(&mut self, ws: WorkspaceId) -> Option<String> {
        let member = self.members().find(|m| m.id == ws)?;
        let name = (member.id != self.from.id).then(|| member.name.clone());
        self.settle = Some((ws, false));
        name
    }

    /// What is below the point `at` of the screen, where the fingers have the workspaces now.
    #[must_use]
    pub fn over(&self, at: Point, wm: &WmState) -> Over {
        let output = wm.output_at(at);
        if output != Some(self.output) {
            let shown = output.and_then(|o| wm.outputs.get(&o));
            return shown.map_or(Over::Nothing, |o| Over::Workspace(o.active_workspace, at));
        }
        let below = self.members().find_map(|m| {
            let point = self.camera(m.id).to_canvas(at);
            (self.area.contains(point)).then_some(Over::Workspace(m.id, point))
        });
        below.unwrap_or(Over::Nothing)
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

    /// Whether `wm` shows the workspace that it is on, or settles on.
    #[must_use]
    pub fn goes_with(&self, wm: &WmState) -> bool {
        let shown = wm.outputs.get(&self.output).map(|o| o.active_workspace);
        shown == Some(self.settle.map_or(self.from.id, |(to, _)| to))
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

    /// How `workspace`, one of the members, is seen now.
    fn camera(&self, workspace: WorkspaceId) -> Camera {
        self.camera_at(workspace, self.shift)
    }

    /// The same when the fingers moved them by `shift`.
    fn camera_at(&self, workspace: WorkspaceId, shift: f32) -> Camera {
        let w = self.area.w;
        let is = |m: &Option<Member>, ws| m.as_ref().is_some_and(|m| m.id == ws);
        // How far to the right of the first one it is.
        let place = |ws| f32::from(i8::from(is(&self.next, ws)) - i8::from(is(&self.prev, ws)));
        let shift = self.settle.map_or(shift, |(to, _)| -w * place(to));
        Camera {
            pivot: self.area.center(),
            offset: Point::new(shift + w * place(workspace), 0.0),
            scale: 1.0,
            scroll: 0.0,
        }
    }

    /// The workspaces side by side, cut to the output: where each of their spaces is shown now.
    pub fn arrange(&mut self, desktop: &Desktop, wm: &WmState) -> Vec<(SpaceId, Place)> {
        let mut scrolled = BTreeMap::new();
        let motion = if self.settle.is_some() {
            Motion::Settle
        } else {
            Motion::Follow
        };
        let places = desktop.spaces.iter().filter_map(|space| {
            let ws = self.member_of(space.id)?.id;
            // The strip scrolls. The still space above it does not.
            let scroll = wm
                .strip_scroll(ws)
                .filter(|_| space.id == SpaceId::from(ws));
            let scroll = scroll.unwrap_or(0.0);
            scrolled.insert(space.id, scroll);
            // A strip that its layout scrolls under the fingers is no step of theirs: it glides.
            let still =
                (self.scrolled.get(&space.id)).is_none_or(|was| (was - scroll).abs() < 0.01);
            let motion = if still { motion } else { Motion::Settle };
            let seen = |camera: Camera| {
                let camera = camera.scrolled(scroll);
                camera.view(1.0, motion)
            };
            let place = Place {
                view: seen(self.camera(ws)),
                clip: self.area,
                // The neighbours lie beside the screen.
                enter_from: Some(seen(self.camera_at(ws, 0.0))),
            };
            Some((space.id, place))
        });
        let places = places.collect();
        self.scrolled = scrolled;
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
            scrolled: BTreeMap::new(),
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

    #[test]
    fn a_window_let_go_ends_it_at_the_workspace_below() {
        let mut s = swipe(true, true);
        s.follow(-700.0, 10);
        let below = |s: &WorkspaceSwipe, x| {
            let camera = |ws| s.camera(WorkspaceId(ws)).to_canvas(Point::new(x, 10.0)).x;
            [camera(1), camera(2), camera(3)]
        };
        assert_eq!(below(&s, 100.0), [1800.0, 800.0, -200.0]);
        assert_eq!(below(&s, 500.0), [2200.0, 1200.0, 200.0]);
        assert_eq!(s.land(WorkspaceId(3)).as_deref(), Some("3"));
        // The fingers are still down: they change nothing any more.
        s.follow(700.0, 20);
        assert_eq!(s.release(false, 30), None);
        assert_eq!(below(&s, 100.0), [2100.0, 1100.0, 100.0]);
        assert_eq!(swipe(true, true).land(WorkspaceId(2)), None);
    }
}
