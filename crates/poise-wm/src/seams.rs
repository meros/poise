//! The edges between tiles, and how the pointer moves them.
//!
//! A [`Seam`] is the gap between two neighbours that share a length: two halves of a split, the
//! master column and the stack, two columns of a strip. The pointer can be on one, or on two where
//! they meet ([`WmState::hover_seams`]), hold them ([`WmState::hold_seams`]) and let go or give
//! them back. A move is worked out from where the pointer is, never from how far it went, so
//! nothing adds up.

use poise_desktop::{SeamMark, Seams};
use poise_math::{Point, Rect};

use crate::command::ResizeEdge;
use crate::history::WmSnapshot;
use crate::id::{NodeId, WindowId, WorkspaceId};
use crate::state::{WmEvent, WmState};
use crate::tree::LayoutMode;

/// How wide the area is where the pointer has an edge, at least: a gap alone is hard to hit.
const REACH: f32 = 10.0;
/// What of it lies on each side of a gap at least: the border of a window.
const BESIDE: f32 = 2.0;
/// How near the pointer is to where two edges meet when it has both.
const MEET: f32 = 15.0;
/// No tile gets smaller than this, as with `resize`.
const LEAST: (f32, f32) = (100.0, 60.0);

/// The gap between two neighbours that share a length.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Seam {
    /// The tile or the container left of it or above it.
    pub before: NodeId,
    /// It runs from top to bottom, and moves sideways.
    pub upright: bool,
    /// In layout coordinates: those of the strip, on a strip.
    pub rect: Rect,
    /// How much each side has of what they are parts of.
    pub shares: [f32; 2],
}

impl Seam {
    /// Which one it is, also after it moved.
    const fn key(&self) -> SeamKey {
        (self.before, self.upright)
    }

    /// Where its middle is, along the axis it moves on.
    fn at(&self) -> f32 {
        let center = self.rect.center();
        if self.upright { center.x } else { center.y }
    }

    /// The edge of what is before it that moves it.
    pub(crate) const fn edge(&self) -> ResizeEdge {
        if self.upright {
            ResizeEdge::Right
        } else {
            ResizeEdge::Down
        }
    }

    /// Where the pointer has it.
    fn reach(&self) -> Rect {
        let grown = |gap: f32| ((REACH - gap) * 0.5).max(BESIDE);
        let r = self.rect;
        if self.upright {
            let by = grown(r.w);
            Rect::new(r.x - by, r.y, r.w + 2.0 * by, r.h)
        } else {
            let by = grown(r.h);
            Rect::new(r.x, r.y - by, r.w, r.h + 2.0 * by)
        }
    }
}

type SeamKey = (NodeId, bool);

/// The edges that the pointer is on or holds.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SeamGrip {
    workspace: WorkspaceId,
    upright: Option<NodeId>,
    level: Option<NodeId>,
    /// Where the pointer is, in layout coordinates.
    at: Point,
    /// From the pointer to the middle of the edges, once it holds them.
    held: Option<Point>,
    /// They went somewhere since.
    moved: bool,
}

impl SeamGrip {
    const fn keys(&self) -> [Option<SeamKey>; 2] {
        [
            match self.upright {
                Some(id) => Some((id, true)),
                None => None,
            },
            match self.level {
                Some(id) => Some((id, false)),
                None => None,
            },
        ]
    }

    /// Whether these are the same edges, held or not alike.
    fn same_edges(&self, other: &Self) -> bool {
        self.keys() == other.keys() && self.held.is_some() == other.held.is_some()
    }

    pub(crate) const fn holds(&self, ws: WorkspaceId) -> bool {
        self.held.is_some() && self.workspace.0 == ws.0
    }
}

/// Which edges the pointer has: from top to bottom, and from side to side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SeamAxes {
    pub upright: bool,
    pub level: bool,
}

impl WmState {
    pub(crate) fn tree_seams(&self, ws: WorkspaceId) -> Vec<Seam> {
        let mut out = Vec::new();
        if let Some(root) = self.root_of(ws) {
            self.seams_below(root, &mut out);
        }
        out
    }

    fn seams_below(&self, id: NodeId, out: &mut Vec<Seam>) {
        let Some(c) = self.containers.get(&id) else {
            return;
        };
        let upright = match self.layout_of(id) {
            None => return,
            Some(LayoutMode::Tabbed | LayoutMode::Stacked) => {
                if let Some(shown) = self.active_child(id) {
                    self.seams_below(shown, out);
                }
                return;
            }
            Some(layout) => layout == LayoutMode::SplitH,
        };
        let children = c.children();
        for pair in children.windows(2) {
            let (Some(a), Some(b)) = (self.containers.get(&pair[0]), self.containers.get(&pair[1]))
            else {
                continue;
            };
            let rect = if upright {
                Rect::new(
                    a.rect.right(),
                    c.rect.y,
                    (b.rect.x - a.rect.right()).max(0.0),
                    c.rect.h,
                )
            } else {
                Rect::new(
                    c.rect.x,
                    a.rect.bottom(),
                    c.rect.w,
                    (b.rect.y - a.rect.bottom()).max(0.0),
                )
            };
            let shares = if upright {
                [a.width_fraction, b.width_fraction]
            } else {
                [a.height_fraction, b.height_fraction]
            };
            out.push(Seam {
                before: a.id,
                upright,
                rect,
                shares,
            });
        }
        for &child in children {
            self.seams_below(child, out);
        }
    }

    /// The workspace whose tiles are on the screen at `at`, and that point in its layout. `None`
    /// where something fullscreen covers it, or it is shown elsewhere than it lies.
    fn tiles_at(&self, at: Point) -> Option<(WorkspaceId, Point)> {
        let ws = self.outputs.get(&self.output_at(at)?)?.active_workspace;
        if self.fullscreen_on(ws).is_some()
            || self.global_fullscreen().is_some()
            || self.workspace_transforms.contains_key(&ws)
        {
            return None;
        }
        Some((ws, self.to_canvas(ws, at)))
    }

    fn seams_at(&self, at: Point) -> Option<SeamGrip> {
        let (workspace, at) = self.tiles_at(at)?;
        let seams = self.seams(workspace);
        let hit = |s: &&Seam| s.reach().contains(at);
        let first = seams.iter().find(hit)?;
        // The one across it whose end or middle is nearest, when they meet here.
        let away = |s: &Seam| {
            let (up, across) = if first.upright {
                (first, s)
            } else {
                (s, first)
            };
            let meet = Point::new(up.at(), across.at());
            let touches = |r: Rect, other: Rect| {
                let by = BESIDE + 1.0;
                r.expand(by).intersection(other.expand(by)).is_some()
            };
            let near = (meet.x - at.x).hypot(meet.y - at.y);
            // Of two that end at the same place, the one on the pointer's side.
            let r = s.rect;
            let side = (r.x - at.x).max(at.x - r.right()).max(0.0)
                + (r.y - at.y).max(at.y - r.bottom()).max(0.0);
            (near < MEET && touches(up.rect, across.rect)).then_some(near + side)
        };
        let second = seams
            .iter()
            .filter(|s| s.upright != first.upright)
            .filter_map(|s| Some((s, away(s)?)))
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(s, _)| s);
        let pick = |upright: bool| {
            [Some(first), second]
                .into_iter()
                .flatten()
                .find(|s| s.upright == upright)
                .map(|s| s.before)
        };
        Some(SeamGrip {
            workspace,
            upright: pick(true),
            level: pick(false),
            at,
            held: None,
            moved: false,
        })
    }

    /// Whether the pointer at `at`, over `window`, is too far inside it to be on an edge. Cheap,
    /// for a mouse that tells a thousand times a second where it is.
    #[must_use]
    pub fn is_inside_tile(&self, window: WindowId, at: Point) -> bool {
        self.window_to_node
            .get(&window)
            .and_then(|id| self.containers.get(id))
            .is_some_and(|c| {
                let at = self.to_canvas(c.workspace, at);
                c.rect.expand(-REACH * 0.5 - 1.0).contains(at)
            })
    }

    /// The pointer is at `at` and holds nothing: take note of the edges it is on, for the look.
    /// `None` when it is on none.
    pub fn hover_seams(&mut self, at: Point) -> Option<SeamAxes> {
        self.seam_grip = self.seams_at(at);
        self.seam_axes()
    }

    /// The pointer, which holds no edge, is on none any more. Returns whether it was.
    pub fn leave_seams(&mut self) -> bool {
        self.seam_grip.take().is_some()
    }

    /// The edges the pointer is on or holds.
    #[must_use]
    pub fn seam_axes(&self) -> Option<SeamAxes> {
        self.seam_grip.as_ref().map(|g| SeamAxes {
            upright: g.upright.is_some(),
            level: g.level.is_some(),
        })
    }

    /// Whether the edges the pointer is on or holds are still there and in sight.
    #[must_use]
    pub fn has_seams(&self) -> bool {
        self.seam_grip.as_ref().is_some_and(|g| {
            let shown = self.is_workspace_shown(g.workspace)
                && self.fullscreen_on(g.workspace).is_none()
                && self.global_fullscreen().is_none();
            let seams = self.seams(g.workspace);
            shown
                && g.keys()
                    .into_iter()
                    .flatten()
                    .all(|key| seams.iter().any(|s| s.key() == key))
        })
    }

    /// The pointer takes hold of the edges it is on ([`Self::hover_seams`]). `false`: of none.
    pub fn hold_seams(&mut self) -> bool {
        let Some(grip) = self.seam_grip.clone() else {
            return false;
        };
        let seams = self.seams(grip.workspace);
        let middle = |key: Option<SeamKey>| {
            key.and_then(|key| seams.iter().find(|s| s.key() == key))
                .map(Seam::at)
        };
        let [x, y] = grip.keys().map(middle);
        let held = Point::new(
            x.map_or(0.0, |x| x - grip.at.x),
            y.map_or(0.0, |y| y - grip.at.y),
        );
        self.seam_before = Some(Box::new(WmSnapshot::capture(self)));
        self.seam_grip = Some(SeamGrip {
            held: Some(held),
            ..grip
        });
        true
    }

    /// The pointer at `at` takes hold of the edges of the tile `window` that are nearest to it,
    /// one on each axis. An edge that is the screen's cannot move: the one across from it does.
    pub fn hold_seams_of(&mut self, window: WindowId, at: Point) -> bool {
        let Some(&id) = self.window_to_node.get(&window) else {
            return false;
        };
        let Some((workspace, at)) = self.tiles_at(at) else {
            return false;
        };
        if self.is_floating(id) || self.workspace_of(id) != Some(workspace) {
            return false;
        }
        let Some(rect) = self.containers.get(&id).map(|c| c.rect) else {
            return false;
        };
        let around = self.seams_around(workspace, id);
        let center = rect.center();
        let pick = |[near, far]: [Option<NodeId>; 2], low: bool| {
            if low { near.or(far) } else { far.or(near) }
        };
        let [upright, level] = around;
        let grip = SeamGrip {
            workspace,
            upright: pick(upright, at.x < center.x),
            level: pick(level, at.y < center.y),
            at,
            held: None,
            moved: false,
        };
        if grip.upright.is_none() && grip.level.is_none() {
            return false;
        }
        self.seam_grip = Some(grip);
        self.hold_seams()
    }

    /// The upright edges left and right of the tile `id` in the tree, and the level ones above and
    /// below it.
    pub(crate) fn tree_seams_around(&self, id: NodeId) -> [[Option<NodeId>; 2]; 2] {
        [LayoutMode::SplitH, LayoutMode::SplitV].map(|layout| {
            let beside = |forward: bool| {
                std::iter::successors(Some(id), |n| self.parent_container(*n)).find_map(|n| {
                    if self.parent(n).and_then(|p| self.layout_of(p)) != Some(layout) {
                        return None;
                    }
                    let (at, all) = (self.sibling_index(n)?, self.siblings(n));
                    if forward {
                        (at + 1 < all.len()).then_some(n)
                    } else {
                        all.get(at.checked_sub(1)?).copied()
                    }
                })
            };
            [beside(false), beside(true)]
        })
    }

    /// The pointer went to `at` with the edges it holds: they go along, as far as the tiles let
    /// them.
    pub fn move_seams(&mut self, at: Point) -> Vec<WmEvent> {
        let mut events = Vec::new();
        let Some((ws, keys, held)) = self
            .seam_grip
            .as_ref()
            .and_then(|g| Some((g.workspace, g.keys(), g.held?)))
        else {
            return events;
        };
        let at = self.to_canvas(ws, at);
        if let Some(grip) = &mut self.seam_grip {
            grip.at = at;
        }
        let seams = self.seams(ws);
        let mut moved = false;
        for (key, to) in keys.into_iter().zip([at.x + held.x, at.y + held.y]) {
            let seam = key.and_then(|key| seams.iter().find(|s| s.key() == key));
            if let Some(seam) = seam {
                moved |= self.shift_seam(ws, seam, to - seam.at());
            }
        }
        if moved {
            if let Some(grip) = &mut self.seam_grip {
                grip.moved = true;
            }
            self.mark_dirty(ws);
            self.finish_changes(&mut events);
        }
        events
    }

    /// Move `seam` of the tree by `px`, or as far as there is room.
    pub(crate) fn shift_tree_seam(&mut self, seam: &Seam, px: f32) -> bool {
        let Some((after, total)) = self.across(seam) else {
            return false;
        };
        let least = if seam.upright { LEAST.0 } else { LEAST.1 } / total;
        let [a, b] = seam.shares;
        // One that is smaller already may stay so.
        let first = (a + px / total).min(a + b - least.min(b)).max(least.min(a));
        self.share_out(seam, after, [first, a + b - first])
    }

    /// What is on the other side of `seam` in the tree, and the length that shares are parts of.
    fn across(&self, seam: &Seam) -> Option<(NodeId, f32)> {
        let siblings = self.siblings(seam.before);
        let after = *siblings.get(self.sibling_index(seam.before)? + 1)?;
        let parent = self.containers.get(&self.parent(seam.before)?)?;
        let (length, gap) = if seam.upright {
            (parent.rect.w, seam.rect.w)
        } else {
            (parent.rect.h, seam.rect.h)
        };
        let total = length - gap * (siblings.len() - 1) as f32;
        (total > 0.0).then_some((after, total))
    }

    pub(crate) fn even_tree_seam(&mut self, seam: &Seam) {
        if let Some((after, _)) = self.across(seam) {
            let half = (seam.shares[0] + seam.shares[1]) * 0.5;
            self.share_out(seam, after, [half; 2]);
        }
    }

    fn share_out(&mut self, seam: &Seam, after: NodeId, shares: [f32; 2]) -> bool {
        if shares == seam.shares {
            return false;
        }
        for (id, share) in [seam.before, after].into_iter().zip(shares) {
            if let Some(c) = self.containers.get_mut(&id) {
                if seam.upright {
                    c.width_fraction = share;
                } else {
                    c.height_fraction = share;
                }
            }
        }
        true
    }

    /// Give both sides of the edges the pointer is on the same length, as one step to undo.
    pub fn even_seams(&mut self) -> Vec<WmEvent> {
        let mut events = Vec::new();
        let Some((ws, keys)) = self.seam_grip.as_ref().map(|g| (g.workspace, g.keys())) else {
            return events;
        };
        let before = WmSnapshot::capture(self);
        let seams = self.seams(ws);
        for key in keys.into_iter().flatten() {
            if let Some(seam) = seams.iter().find(|s| s.key() == key) {
                self.even_seam(ws, seam);
            }
        }
        self.mark_dirty(ws);
        self.finish_changes(&mut events);
        self.commit_seams(before, &mut events);
        events
    }

    /// The pointer lets the edges go: they stay, as one step to undo.
    pub fn drop_seams(&mut self) -> Vec<WmEvent> {
        let mut events = Vec::new();
        let grip = self.seam_grip.take();
        self.settle_strip(grip.as_ref(), &mut events);
        // What else changed meanwhile, such as a window that closed, is no resize.
        let before = self.seam_before.take();
        if let Some(before) = before.filter(|_| grip.is_some_and(|g| g.moved)) {
            self.commit_seams(*before, &mut events);
        }
        events
    }

    /// The edges go back to where the pointer took them.
    pub fn cancel_seams(&mut self) -> Vec<WmEvent> {
        let mut events = Vec::new();
        let grip = self.seam_grip.take();
        let ws = grip.as_ref().map(|g| g.workspace);
        let before = self.seam_before.take();
        if let (Some(ws), Some(before)) = (ws, before) {
            for (id, was) in &before.containers {
                if was.workspace == ws
                    && let Some(c) = self.containers.get_mut(id)
                {
                    c.width_fraction = was.width_fraction;
                    c.height_fraction = was.height_fraction;
                }
            }
            if let (Some(was), Some(now)) =
                (before.workspaces.get(&ws), self.workspaces.get_mut(&ws))
                && was.layout_engine == now.layout_engine
            {
                now.engine_state = was.engine_state.clone();
                now.engine_state.let_go();
            }
            self.mark_dirty(ws);
            self.finish_changes(&mut events);
        }
        self.settle_strip(grip.as_ref(), &mut events);
        events
    }

    /// Before an undo: what it brings back has no edges that a pointer holds.
    pub(crate) fn give_back_held_seams(&mut self) -> Vec<WmEvent> {
        if self.seam_before.is_some() {
            self.cancel_seams()
        } else {
            Vec::new()
        }
    }

    fn commit_seams(&mut self, before: WmSnapshot, events: &mut Vec<WmEvent>) {
        if !self.is_step_from(&before) {
            return;
        }
        let label = "resize tiles".to_string();
        let id = self
            .history
            .push_undo(label.clone(), 1, self.clock_ms, before);
        events.push(WmEvent::TransactionCommitted {
            label,
            checkpoint_id: Some(id),
        });
    }

    /// `grip` let go. A strip stood still under the held edges, as scrolling to the focused column
    /// would pull them from under the pointer; now it shows that column again.
    fn settle_strip(&mut self, grip: Option<&SeamGrip>, events: &mut Vec<WmEvent>) {
        let held = grip.filter(|g| g.held.is_some()).map(|g| g.workspace);
        if let Some(ws) = held.filter(|ws| self.viewport(*ws).is_some()) {
            self.mark_dirty(ws);
            self.finish_changes(events);
        }
    }

    /// The edges that the pointer is on or holds, for a look.
    pub(crate) fn drawn_seams(&self) -> Option<Seams> {
        let grip = self.seam_grip.as_ref()?;
        let seams = self.seams(grip.workspace);
        let mark = |key: Option<SeamKey>| {
            let key = key?;
            seams.iter().find(|s| s.key() == key).map(|s| SeamMark {
                rect: s.rect,
                shares: s.shares,
            })
        };
        let [upright, level] = grip.keys().map(mark);
        (upright.is_some() || level.is_some()).then_some(Seams {
            space: grip.workspace.into(),
            upright,
            level,
            at: grip.at,
            held: grip.held.is_some(),
        })
    }

    /// Whether `now` is what [`Self::drawn_seams`] was made from, but for the pointer's place.
    pub(crate) fn only_seam_pointer_moved(old: Option<&SeamGrip>, now: Option<&SeamGrip>) -> bool {
        matches!((old, now), (Some(a), Some(b)) if a.workspace == b.workspace && a.same_edges(b))
    }
}

/// What has the upright edges left and right of `rect` before it, and the level ones above and below.
pub(crate) fn around(seams: &[Seam], rect: Rect) -> [[Option<NodeId>; 2]; 2] {
    let find = |upright: bool, after: bool| {
        let near = |a: f32, b: f32| (a - b).abs() < 1.0;
        let beside = |s: &&Seam| {
            let r = s.rect;
            let (touches, along) = if upright {
                let touches = if after {
                    near(r.x, rect.right())
                } else {
                    near(r.right(), rect.x)
                };
                (
                    touches,
                    r.y < rect.bottom() - 1.0 && r.bottom() > rect.y + 1.0,
                )
            } else {
                let touches = if after {
                    near(r.y, rect.bottom())
                } else {
                    near(r.bottom(), rect.y)
                };
                (
                    touches,
                    r.x < rect.right() - 1.0 && r.right() > rect.x + 1.0,
                )
            };
            s.upright == upright && touches && along
        };
        seams.iter().find(beside).map(|s| s.before)
    };
    [true, false].map(|upright| [find(upright, false), find(upright, true)])
}
