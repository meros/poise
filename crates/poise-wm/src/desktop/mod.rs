//! The WM's side of contract 2: the [`Desktop`] that a look draws and that the engine's plan is
//! derived from. See `docs/ENGINE_AND_SHELL.md`.

mod build;

use std::collections::{BTreeMap, BTreeSet};

use poise_desktop::{
    Desktop, GroupId, Item, LookMetrics, Motion, Space, SpaceId, StyleOverrides, View,
};
use poise_math::Rect;
use poise_shell::Edges;
use poise_types::{Border, OutputId, WindowId};

use crate::gaps::{OwnGaps, SideGaps};
use crate::id::{NodeId, WorkspaceId};
use crate::seams::SeamGrip;
use crate::state::WmState;
use crate::tiled_drag::TiledDrag;
use crate::tree::{Container, HideEdgeBorders, SmartBorders, SmartGaps, Workspace};
use crate::workspace_transform::WorkspaceTransform;

/// Set in the [`SpaceId`] of the still space of a workspace whose engine scrolls a strip: the
/// floating and fullscreen windows of the workspace, which do not move with the strip.
const STILL: u64 = 1 << 63;

impl From<WorkspaceId> for SpaceId {
    fn from(id: WorkspaceId) -> Self {
        Self(id.raw())
    }
}

/// Both spaces of a workspace belong to it.
impl From<SpaceId> for WorkspaceId {
    fn from(id: SpaceId) -> Self {
        Self(id.raw() & !STILL)
    }
}

pub(crate) use build::viewport_of;

/// The still space of `ws`, above its strip.
pub(crate) const fn still_space(ws: WorkspaceId) -> SpaceId {
    SpaceId(ws.raw() | STILL)
}

/// Whether `space` is the still space of a workspace, not its strip.
pub(crate) const fn is_still(space: SpaceId) -> bool {
    space.raw() & STILL != 0
}

impl From<NodeId> for GroupId {
    fn from(id: NodeId) -> Self {
        Self(id.raw())
    }
}

impl From<GroupId> for NodeId {
    fn from(id: GroupId) -> Self {
        Self(id.raw())
    }
}

/// Makes the [`Desktop`] of a [`WmState`], and keeps it until something in it changes.
///
/// `layout_rev` is not enough to tell: it stands still when focus moves between tiles, a title
/// changes or a floating window is dragged, and the fields of `WmState` are public. So this keeps
/// a copy of what the desktop is made from and compares. That allocates nothing while idle.
#[derive(Debug, Clone, Default)]
pub struct DesktopCache {
    inputs: Inputs,
    desktop: Desktop,
    builds: u64,
    /// How far the strip of each scrolling workspace was scrolled in `desktop`.
    viewports: BTreeMap<WorkspaceId, f32>,
    /// See [`Self::moved`].
    moved: Option<Moved>,
}

/// Where the pointer took a held window, when nothing else is new.
#[derive(Debug, Clone, Copy)]
enum Step {
    /// A floating window: its place.
    Outer(Rect),
    /// A carried tile: its view. The place it has in the layout stays.
    View(View),
}

/// A held window that went to another place, and nothing else ([`DesktopCache::moved`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Moved {
    pub window: WindowId,
    /// The first build that differs from the current one only in the place of `window`.
    pub since: u64,
}

impl DesktopCache {
    /// `metrics` are those of the look for each output. `styles` are what the shell sets for
    /// single windows; what the WM's own rules set is added to them, and the shell comes first.
    pub fn desktop(
        &mut self,
        wm: &WmState,
        metrics: &BTreeMap<OutputId, LookMetrics>,
        styles: &BTreeMap<WindowId, StyleOverrides>,
    ) -> &Desktop {
        let first = self.builds == 0;
        let resize_seq = self.inputs.resize_command_seq;
        let held = self.inputs.active_floating_drag;
        let moved = self.inputs.follow_drag(wm);
        let changed = self.inputs.update(wm, metrics, styles);
        // The usual step of a drag: one place is new, so only that is written.
        if !changed
            && let Some((window, step)) = moved
            && self.move_window(window, step)
        {
            // What was resized last goes along when it is this window.
            let resized = wm.held_edges != Edges::NONE
                || wm.last_resize.map(|(id, _)| id) == wm.active_floating_drag;
            if resized
                && let Step::Outer(outer) = step
                && let Some(resize) = &mut self.desktop.resize
            {
                resize.rect = outer;
            }
            debug_assert_eq!(
                self.desktop,
                {
                    let mut next = build::desktop(wm, metrics, styles);
                    let context = MotionContext {
                        wm,
                        resized: None,
                        released: None,
                        viewports: &self.viewports,
                    };
                    context.set_motions(&mut next, &self.desktop);
                    next
                },
                "a moved window gives the desktop that a full build gives"
            );
            let since = self.moved.filter(|m| m.window == window);
            self.moved = Some(since.unwrap_or(Moved {
                window,
                since: self.builds,
            }));
            self.builds += 1;
        } else if !changed && moved.is_none() && !first && self.inputs.seam_grip != wm.seam_grip {
            // The pointer went along the edges it is on.
            self.inputs.seam_grip.clone_from(&wm.seam_grip);
            self.desktop.seams = wm.drawn_seams();
            self.builds += 1;
            self.moved = None;
        } else if changed || moved.is_some() || first {
            self.inputs.seam_grip.clone_from(&wm.seam_grip);
            let mut next = build::desktop(wm, metrics, styles);
            let context = MotionContext {
                wm,
                resized: (!first && resize_seq != wm.resize_command_seq)
                    .then_some(&wm.last_resized_windows),
                released: held.filter(|top| {
                    wm.active_floating_drag != Some(*top) && wm.is_floating_toplevel(*top)
                }),
                viewports: &self.viewports,
            };
            context.set_motions(&mut next, &self.desktop);
            self.viewports = wm
                .workspaces
                .values()
                .filter_map(|ws| build::viewport_of(ws).map(|x| (ws.id, x)))
                .collect();
            self.desktop = next;
            self.builds += 1;
            self.moved = None;
        }
        &self.desktop
    }

    /// The held window whose place is all that is new since build [`Moved::since`], for a look
    /// that has drawn that build or a later one. `None` after any other change.
    #[must_use]
    pub const fn moved(&self) -> Option<Moved> {
        self.moved
    }

    /// Let `window` take `step` in the kept desktop. `false`, with nothing written, when a full
    /// build has more to say than that.
    fn move_window(&mut self, window: WindowId, step: Step) -> bool {
        // A view that says "back at scale 1" says so in one desktop only.
        let mut at = None;
        for (index, item) in self.desktop.items.iter().enumerate() {
            let Item::Window(p) = item else { continue };
            if p.view.is_some_and(|v| v.scale == 1.0) {
                return false;
            }
            if p.window == window {
                at = Some(index);
            }
        }
        let Some(Item::Window(p)) = at.and_then(|index| self.desktop.items.get_mut(index)) else {
            return false;
        };
        let outer = match step {
            Step::Outer(outer) => outer,
            Step::View(view) => {
                p.view = Some(view);
                return true;
            }
        };
        let metrics = p.plan.output.and_then(|o| self.inputs.metrics.get(&o));
        let Some(metrics) = metrics else {
            return false;
        };
        p.outer = outer;
        p.plan.frame = outer;
        p.content = metrics.content_rect(p.frame.kind, &p.frame.style, outer, p.zoom);
        true
    }

    /// [`Self::desktop`] and how often it was made anew, so a look can tell that it has drawn
    /// this one already.
    pub fn desktop_with_builds(
        &mut self,
        wm: &WmState,
        metrics: &BTreeMap<OutputId, LookMetrics>,
        styles: &BTreeMap<WindowId, StyleOverrides>,
    ) -> (&Desktop, u64) {
        self.desktop(wm, metrics, styles);
        self.kept()
    }

    /// The desktop as [`Self::desktop`] last returned it, and how often it was made anew.
    #[must_use]
    pub const fn kept(&self) -> (&Desktop, u64) {
        (&self.desktop, self.builds)
    }

    /// How often the desktop was made anew, for tests and telemetry.
    #[must_use]
    pub const fn builds(&self) -> u64 {
        self.builds
    }
}

/// Everything of [`WmState`] and the arguments that `build::desktop` and [`MotionContext`] read.
/// Windows and the tree are in `containers`.
#[derive(Debug, Clone, Default)]
struct Inputs {
    /// Id, rect, usable area (what layer-shell panels leave) and the workspace shown.
    outputs: Vec<(OutputId, Rect, Rect, WorkspaceId)>,
    workspaces: BTreeMap<WorkspaceId, Workspace>,
    workspace_gaps: BTreeMap<String, OwnGaps>,
    containers: BTreeMap<NodeId, Container>,
    scratchpad: Vec<NodeId>,
    transforms: BTreeMap<WorkspaceId, WorkspaceTransform>,
    settings: Settings,
    active_floating_drag: Option<NodeId>,
    tiled_drag: Option<TiledDrag>,
    snap_preview: Option<crate::snap::SnapPreview>,
    snapped: Option<NodeId>,
    lifted: Option<NodeId>,
    resize_command_seq: u64,
    split_command_seq: u64,
    held_edges: Edges,
    seam_grip: Option<SeamGrip>,
    metrics: BTreeMap<OutputId, LookMetrics>,
    styles: BTreeMap<WindowId, StyleOverrides>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Settings {
    focused_output: Option<OutputId>,
    focused_node: Option<NodeId>,
    inner_gap: f32,
    outer_gap: f32,
    side_gaps: SideGaps,
    smart_gaps: SmartGaps,
    floating_border_width: Option<f32>,
    floating_border: Option<Border>,
    smart_borders: SmartBorders,
    hide_edge_borders: HideEdgeBorders,
    smart_corner_radius: bool,
    tab_bar_height: f32,
    hide_lone_tab: bool,
}

impl Inputs {
    /// Take over the place of the held window alone, when the hold goes on, it holds one window
    /// and that kept its size. Returns that window and its step when the place is new.
    fn follow_drag(&mut self, wm: &WmState) -> Option<(WindowId, Step)> {
        if let (Some(kept), Some(now)) = (&mut self.tiled_drag, &wm.tiled_drag) {
            if kept == now || !kept.follow(now) {
                return None;
            }
            // The shell draws the copy: nothing here changes.
            if now.over().is_some() {
                return None;
            }
            let node = wm.window_to_node.get(&now.window())?;
            let zoom = wm.tile_zoom(*node);
            let outer = wm.containers.get(node)?.rect.scaled(1.0 / zoom);
            return Some((now.window(), Step::View(now.view(outer, zoom))));
        }
        let top = wm
            .active_floating_drag
            .filter(|top| self.active_floating_drag == Some(*top))?;
        let now = wm.containers.get(&top)?;
        let window = now.as_leaf()?.window;
        let kept = self.containers.get_mut(&top)?;
        let same_size = kept.rect.w == now.rect.w && kept.rect.h == now.rect.h;
        if kept.rect == now.rect || !same_size {
            return None;
        }
        kept.rect = now.rect;
        kept.floating_rect = now.floating_rect;
        Some((window, Step::Outer(now.rect)))
    }

    /// Take over what is new. Returns whether anything is.
    fn update(
        &mut self,
        wm: &WmState,
        metrics: &BTreeMap<OutputId, LookMetrics>,
        styles: &BTreeMap<WindowId, StyleOverrides>,
    ) -> bool {
        fn take<T: Clone + PartialEq>(old: &mut T, new: &T) -> bool {
            let changed = old != new;
            if changed {
                old.clone_from(new);
            }
            changed
        }
        let settings = Settings {
            focused_output: wm.focused_output,
            focused_node: wm.focused_node,
            inner_gap: wm.inner_gap,
            outer_gap: wm.outer_gap,
            side_gaps: wm.side_gaps,
            smart_gaps: wm.smart_gaps,
            floating_border_width: wm.floating_border_width,
            floating_border: wm.floating_border,
            smart_borders: wm.smart_borders,
            hide_edge_borders: wm.hide_edge_borders,
            smart_corner_radius: wm.smart_corner_radius,
            tab_bar_height: wm.tab_bar_height,
            hide_lone_tab: wm.hide_lone_tab,
        };
        let outputs = || {
            wm.outputs
                .values()
                .map(|o| (o.id, o.rect, o.usable_area, o.active_workspace))
        };
        let mut changed = !self.outputs.iter().copied().eq(outputs());
        if changed {
            self.outputs = outputs().collect();
        }
        // No short circuit: all of them have to be taken over.
        changed |= take(&mut self.workspaces, &wm.workspaces);
        changed |= take(&mut self.workspace_gaps, &wm.workspace_gaps);
        changed |= take(&mut self.containers, &wm.containers);
        changed |= take(&mut self.scratchpad, &wm.scratchpad);
        changed |= take(&mut self.transforms, &wm.workspace_transforms);
        changed |= take(&mut self.settings, &settings);
        changed |= take(&mut self.active_floating_drag, &wm.active_floating_drag);
        changed |= take(&mut self.tiled_drag, &wm.tiled_drag);
        changed |= take(&mut self.lifted, &wm.lifted);
        changed |= take(&mut self.snap_preview, &wm.snap.preview);
        changed |= take(&mut self.snapped, &wm.snap.snapped);
        changed |= take(&mut self.resize_command_seq, &wm.resize_command_seq);
        changed |= take(&mut self.split_command_seq, &wm.split_command_seq);
        changed |= take(&mut self.held_edges, &wm.held_edges);
        if !WmState::only_seam_pointer_moved(self.seam_grip.as_ref(), wm.seam_grip.as_ref()) {
            changed |= take(&mut self.seam_grip, &wm.seam_grip);
        }
        changed |= take(&mut self.metrics, metrics);
        changed |= take(&mut self.styles, styles);
        changed
    }
}

/// Says how each change should feel. `Motion` belongs to the last change of a place, so it stays
/// as it is until the place changes again.
struct MotionContext<'a> {
    wm: &'a WmState,
    /// Windows that a resize key has changed since the last desktop.
    resized: Option<&'a BTreeSet<WindowId>>,
    /// The floating container that was held until now and still floats: it stays where it was let
    /// go, so it has nowhere to settle to.
    released: Option<NodeId>,
    /// How far each scrolling workspace was scrolled in the last desktop.
    viewports: &'a BTreeMap<WorkspaceId, f32>,
}

impl MotionContext<'_> {
    fn set_motions(&self, next: &mut Desktop, last: &Desktop) {
        for space in &mut next.spaces {
            self.move_space(space, last);
        }

        let before: BTreeMap<_, _> = last
            .items
            .iter()
            .map(|item| match item {
                Item::Window(p) => (item.key(), (p.outer, p.motion, p.zoom)),
                Item::Group(g) => (item.key(), (g.outer, g.motion, 1.0)),
            })
            .collect();
        let views_before: BTreeMap<WindowId, poise_desktop::View> = last
            .items
            .iter()
            .filter_map(|item| match item {
                Item::Window(p) => p.view.map(|v| (p.window, v)),
                Item::Group(_) => None,
            })
            .collect();
        for item in &mut next.items {
            let before = before.get(&item.key()).copied();
            let zoom_before = before.map(|(.., zoom)| zoom);
            let before = before.map(|(outer, motion, _)| (outer, motion));
            match item {
                Item::Window(p) => {
                    if let Some(&node) = self.wm.window_to_node.get(&p.window) {
                        p.motion = self.motion(node, p.outer, before);
                    }
                    // Back to scale 1: say so once, so that it settles back instead of jumping.
                    if p.view.is_none()
                        && views_before.get(&p.window).is_some_and(|v| v.scale != 1.0)
                    {
                        p.view = Some(poise_desktop::View::REST);
                    }
                    // A window shown at another scale grows or shrinks there.
                    if let Some(view) = p.view.as_mut() {
                        let last = views_before.get(&p.window);
                        view.motion = match last {
                            _ if p.carried.is_some() => Motion::Follow,
                            Some(last) if last.same_place(view) => last.motion,
                            Some(_) => Motion::Settle,
                            None if before.is_some() => Motion::Settle,
                            None => Motion::Jump,
                        };
                    }
                    // Zoomed in or out in its place, its frame stands still on screen. The larger
                    // rect and the smaller scale would not cancel out on their way.
                    if let (Some(zoom), Some((outer, _))) = (zoom_before, before)
                        && zoom != p.zoom
                        && p.carried.is_none()
                        && outer.scaled(zoom).approx_eq(p.place(), 0.5)
                    {
                        p.motion = Motion::Jump;
                        if let Some(view) = p.view.as_mut() {
                            view.motion = Motion::Jump;
                        }
                    }
                }
                Item::Group(g) => g.motion = self.motion(g.id.into(), g.outer, before),
            }
        }
    }

    fn motion(&self, node: NodeId, outer: Rect, before: Option<(Rect, Motion)>) -> Motion {
        let top = Some(self.wm.toplevel(node));
        if self.wm.active_floating_drag.is_some() && top == self.wm.active_floating_drag {
            return Motion::Follow;
        }
        let Some((last, motion)) = before else {
            return Motion::Jump;
        };
        // The edges that the pointer holds are under it in every frame.
        let held = self.wm.seam_grip.as_ref().is_some_and(|grip| {
            self.wm.workspace_of(node).is_some_and(|ws| grip.holds(ws))
                && !self.wm.is_floating(node)
        });
        if held && last != outer {
            return Motion::Follow;
        }
        if self.released.is_some() && top == self.released {
            // Let go over an edge, it settles into the place it snapped to.
            return if top == self.wm.snap.snapped {
                Motion::Settle
            } else {
                Motion::Jump
            };
        }
        if last == outer {
            // Let go, it is where it was held.
            if motion == Motion::Follow && !held {
                return Motion::Jump;
            }
            return motion;
        }
        let by_key = self
            .resized
            .is_some_and(|set| self.wm.windows_under(node).iter().any(|w| set.contains(w)));
        if by_key {
            Motion::SettleFast
        } else {
            Motion::Settle
        }
    }

    /// Switching workspaces has no motion. Only what `workspace_transform` does has, and the
    /// scrolling of a strip: it follows a key or a finger 1:1 and settles when let go.
    fn move_space(&self, space: &mut Space, last: &Desktop) {
        let Some(before) = last.space(space.id).map(|s| s.view) else {
            return;
        };
        let ws = self.wm.workspaces.get(&WorkspaceId::from(space.id));
        let viewport = ws
            .filter(|_| !is_still(space.id))
            .and_then(|ws| ws.engine_state.engine(ws.layout_engine).viewport());
        if viewport.is_some_and(|v| v.held) {
            space.view.motion = Motion::Follow;
            return;
        }
        let x_now = viewport.map_or(0.0, |v| v.x);
        let x_before = if is_still(space.id) {
            0.0
        } else {
            self.viewports
                .get(&WorkspaceId::from(space.id))
                .copied()
                .unwrap_or(0.0)
        };
        // Judge the rest of the view as if nothing were scrolled.
        let now = build::scrolled(space.view, -x_now);
        let before_unscrolled = build::scrolled(before, -x_before);
        let moved = |v: &poise_desktop::View| v.scale != 1.0 || v.offset != poise_math::Point::ZERO;
        // At rest or plainly out of sight, with nothing in between.
        let plain = |v: &poise_desktop::View| !moved(v) && (v.opacity == 1.0 || v.opacity == 0.0);
        let rest = if before_unscrolled.same_place(&now) {
            before.motion
        } else if (plain(&before_unscrolled) && plain(&now))
            || (!before.is_visible() && !space.view.is_visible())
        {
            Motion::Jump
        } else {
            Motion::Settle
        };
        let scrolled =
            (x_now - x_before).abs() > 0.01 && before.is_visible() && space.view.is_visible();
        space.view.motion = if scrolled { Motion::Settle } else { rest };
    }
}

#[cfg(test)]
mod tests;
