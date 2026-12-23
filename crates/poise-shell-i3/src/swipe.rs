//! Swipes that follow the fingers: between workspaces, and along a scrolling strip.
//!
//! A horizontal swipe with the overview's finger count moves the workspaces of the focused output
//! sideways: the one shown follows the fingers and its neighbours come in beside it, live. Past
//! the first or the last workspace the fingers pull against a rubber band (`poise_math`). On
//! release the speed over the last 100 ms decides, as for the overview: the workspace that
//! `shift + speed * FLICK_TAU_S` lands nearest to is switched to, and every space settles from the
//! speed the fingers had.
//!
//! Like the overview, this is the shell changing views before the look runs: here `Space.view`
//! of the spaces of three workspaces. The WM switches workspace once, on release, so clients,
//! IPC and focus see one ordinary switch.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};

use poise_desktop::{Desktop, Motion, SpaceId, View};
use poise_math::{DEFAULT_RUBBER_BAND_RESISTANCE, Point, Rect, rubber_band_clamp};
use poise_types::OutputId;
use poise_wm::{LayoutEngineKind, WmState, WorkspaceId};

/// How far ahead a release looks at the fingers' speed, in seconds.
pub const FLICK_TAU_S: f32 = 0.2;
const VELOCITY_WINDOW_MS: u32 = 100;
const STILL_MS: u32 = 50;

static EPOCH: AtomicU64 = AtomicU64::new(1);

/// The fingers' positions over the last 100 ms, for their speed at the release.
#[derive(Debug, Clone, Default)]
pub struct Speed {
    samples: VecDeque<(u32, f32)>,
}

impl Speed {
    pub fn push(&mut self, time_ms: u32, at: f32) {
        self.samples.push_back((time_ms, at));
        while self
            .samples
            .front()
            .is_some_and(|&(t, _)| time_ms.saturating_sub(t) > VELOCITY_WINDOW_MS)
            && self.samples.len() > 2
        {
            self.samples.pop_front();
        }
    }

    /// Units a second at `time_ms`; none when held still for 50 ms.
    #[must_use]
    pub fn at(&self, time_ms: u32) -> f32 {
        let (Some(&(t1, p1)), Some(&(t0, p0))) = (self.samples.back(), self.samples.front()) else {
            return 0.0;
        };
        if time_ms.saturating_sub(t1) >= STILL_MS || t1 <= t0 {
            return 0.0;
        }
        (p1 - p0) / ((t1 - t0) as f32 / 1000.0)
    }
}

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
    /// Where the fingers have it, before the rubber band.
    raw: f32,
    /// How far the shown workspace is moved right, in logical pixels.
    pub shift: f32,
    speed: Speed,
    /// After the release: the workspace that settles in place, and whether a frame has drawn it.
    settle: Option<(WorkspaceId, bool)>,
    epoch: u64,
}

/// What the drawn desktop depends on in a swipe.
pub type SwipeKey = (u64, u32, bool);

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
        let mut speed = Speed::default();
        speed.push(time_ms, 0.0);
        Some(Self {
            output,
            area,
            from: member(from)?,
            prev: at.checked_sub(1).and_then(|i| member(list[i])),
            next: list.get(at + 1).and_then(|&id| member(id)),
            raw: 0.0,
            shift: 0.0,
            speed,
            settle: None,
            epoch: EPOCH.fetch_add(1, Ordering::Relaxed),
        })
    }

    /// The fingers moved right by `dx`.
    pub fn follow(&mut self, dx: f32, time_ms: u32) {
        if self.settle.is_some() {
            return;
        }
        self.raw += dx;
        let w = self.area.w;
        // Left of the first workspace and right of the last, a rubber band.
        let lo = if self.next.is_some() { -w } else { 0.0 };
        let hi = if self.prev.is_some() { w } else { 0.0 };
        self.shift = rubber_band_clamp(
            f64::from(self.raw),
            f64::from(lo),
            f64::from(hi),
            f64::from(w),
            DEFAULT_RUBBER_BAND_RESISTANCE,
        ) as f32;
        self.speed.push(time_ms, self.shift);
    }

    /// The fingers let go: the name of the workspace to switch to, if not the one shown.
    pub fn release(&mut self, cancelled: bool, time_ms: u32) -> Option<String> {
        let ahead = if cancelled {
            0.0
        } else {
            self.shift + self.speed.at(time_ms) * FLICK_TAU_S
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

    #[must_use]
    pub fn is_held(&self) -> bool {
        self.settle.is_none()
    }

    #[must_use]
    pub fn key(&self) -> SwipeKey {
        (self.epoch, self.shift.to_bits(), self.settle.is_some())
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

    /// Move the spaces of the swiped workspaces in `desktop`, cut to the output.
    pub fn apply(&mut self, desktop: &mut Desktop) {
        let shifts = self.shifts();
        let motion = if self.settle.is_some() {
            Motion::Settle
        } else {
            Motion::Follow
        };
        for space in &mut desktop.spaces {
            let Some(member) = self.member_of(space.id) else {
                continue;
            };
            let shift = shifts.get(&member.id).copied().unwrap_or(0.0);
            // The strip space is drawn scrolled; the still space above it is not.
            let scroll = if space.id == SpaceId::from(member.id) {
                member.scroll.unwrap_or(0.0)
            } else {
                0.0
            };
            space.view = View {
                offset: Point::new(shift - scroll, 0.0),
                scale: 1.0,
                opacity: 1.0,
                motion,
            };
            space.clip = self.area;
            space.enter_from = None;
        }
        if let Some((_, drawn)) = &mut self.settle {
            *drawn = true;
        }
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
            raw: 0.0,
            shift: 0.0,
            speed: Speed::default(),
            settle: None,
            epoch: 0,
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
        assert!(s.shift > 0.0 && s.shift < 400.0 * DEFAULT_RUBBER_BAND_RESISTANCE as f32);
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
