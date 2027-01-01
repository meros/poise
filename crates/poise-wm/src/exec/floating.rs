//! `floating`, `sticky`, `fullscreen` and the scratchpad.

use poise_math::{Point, Rect, Size, whole_pixel};
use poise_shell::Edges;

use super::{CommandResult, Target};
use crate::command::CommandError;
use crate::id::{NodeId, OutputId, WorkspaceId};
use crate::state::{ContainerChange, WmEvent, WmState};
use crate::tree::{Container, FloatReason, FullscreenMode, LayoutMode};

/// Smallest floating container (sway `floating_minimum_size`).
pub const FLOATING_MIN: (f32, f32) = (75.0, 50.0);

/// A tiled window that starts to float shrinks by this much on each side, so that it can be told
/// from the tiled ones.
const FLOAT_INSET: f32 = 24.0;

fn centered(within: Rect, w: f32, h: f32) -> Rect {
    Rect::new(
        within.x + (within.w - w) / 2.0,
        within.y + (within.h - h) / 2.0,
        w,
        h,
    )
}

/// How the pointer holds a point of a window ([`WmState::grab`], [`WmState::held_at`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Grab {
    /// From the drawn cursor to the point, in logical pixels.
    pub offset: Point,
    /// The scale of the outputs where the offset is kept as it is, so that nothing shifts on the
    /// screen when a window at rest is grabbed. On others, and with `None` on all of them, it is
    /// rounded to whole pixels.
    pub scale: Option<f32>,
}

/// Where a floating container that the pointer holds was.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct DragHome {
    /// When it was picked up.
    workspace: WorkspaceId,
    /// Its [`crate::Container::floating_rect`].
    rect: Rect,
    maximised: bool,
    /// The last such rect it had that no fullscreen window covers.
    in_reach: Rect,
    /// The size that its app gave it by itself since.
    app_size: Option<(i32, i32)>,
}

impl WmState {
    /// The smallest and largest size of a floating container, honoring configured
    /// `floating_minimum_size` and `floating_maximum_size` (with Sway's `-1` = default,
    /// `0` = unbounded semantics).
    #[must_use]
    pub fn floating_limits(&self) -> ((f32, f32), (f32, f32)) {
        let min_w = match self.floating_min_size.0 {
            v if v < 0 => FLOATING_MIN.0,
            0 => 1.0,
            v => v as f32,
        };
        let min_h = match self.floating_min_size.1 {
            v if v < 0 => FLOATING_MIN.1,
            0 => 1.0,
            v => v as f32,
        };
        let all = self
            .total_output_bounds()
            .map_or((f32::MAX, f32::MAX), |r| (r.w, r.h));
        let max_w = match self.floating_max_size.0 {
            v if v < 0 => all.0.max(min_w),
            0 => f32::MAX,
            v => (v as f32).max(min_w),
        };
        let max_h = match self.floating_max_size.1 {
            v if v < 0 => all.1.max(min_h),
            0 => f32::MAX,
            v => (v as f32).max(min_h),
        };
        ((min_w, min_h), (max_w, max_h))
    }

    /// Begin an interactive floating move/resize drag for `window`, returning where it is with its
    /// frame, if `window` is inside a visible, non-fullscreen floating container. That comes to the
    /// front, as in sway, and stays there however the drag ends.
    pub fn begin_floating_drag(&mut self, window: crate::id::WindowId) -> Option<Rect> {
        let node = *self.window_to_node.get(&window)?;
        let top = self.toplevel(node);
        let c = self.containers.get(&top)?;
        if !c.floating || self.is_scratchpad_hidden(top) || self.has_fullscreen(top) {
            return None;
        }
        let (workspace, rect, maximised) = (c.workspace, c.floating_rect, c.maximised);
        let outer = self.floating_outer(top);
        self.bring_to_front(top);
        self.active_floating_drag = Some(top);
        self.floating_drag_home = Some(DragHome {
            workspace,
            rect,
            maximised,
            in_reach: rect,
            app_size: None,
        });
        self.held_edges = Edges::NONE;
        self.snap_begin(outer);
        Some(outer)
    }

    /// The floating container that the pointer holds, if it still floats.
    fn held_floating(&self) -> Option<NodeId> {
        self.active_floating_drag
            .filter(|top| self.is_floating_toplevel(*top) && !self.is_scratchpad_hidden(*top))
    }

    /// Whether the pointer still holds the floating window `window`, or the one it is in.
    #[must_use]
    pub fn is_floating_drag_of(&self, window: crate::id::WindowId) -> bool {
        let top = (self.window_to_node.get(&window)).map(|n| self.toplevel(*n));
        top.is_some() && self.held_floating() == top
    }

    /// The floating container that the pointer holds and that is drawn above everything until it
    /// is let go. `None` too when something in it is fullscreen: then it follows no more, and only
    /// what is fullscreen shows.
    pub(crate) fn shown_held_floating(&self) -> Option<NodeId> {
        self.held_floating()
            .filter(|top| !self.has_fullscreen(*top))
    }

    /// Whether `id` is [`Self::shown_held_floating`], or in it.
    pub(crate) fn is_held_floating(&self, id: NodeId) -> bool {
        self.shown_held_floating() == Some(self.toplevel(id))
    }

    /// What is fullscreen on `ws` and would hide the floating container `top` there.
    fn fullscreen_over(&self, ws: WorkspaceId, top: NodeId) -> Option<NodeId> {
        self.fullscreen_on(ws)
            .filter(|f| *f != top && !self.is_dialog_of(top, *f))
    }

    /// The pointer holds a floating container over an output where something is fullscreen. It is
    /// still on the workspace it came from: to pass over changes nothing.
    #[must_use]
    pub fn is_held_over_fullscreen(&self) -> bool {
        self.held_in_reach().is_some()
    }

    /// The held container that is over something fullscreen, and its last place that is not.
    pub(crate) fn held_in_reach(&self) -> Option<(NodeId, Rect)> {
        let top = self.active_floating_drag?;
        let c = self.containers.get(&top).filter(|c| c.floating)?;
        let to = self.workspace_at(self.floating_place(top))?;
        if to == c.workspace || self.is_scratchpad_hidden(top) {
            return None;
        }
        self.fullscreen_over(to, top)?;
        Some((top, self.floating_drag_home?.in_reach))
    }

    /// The workspace that a floating container at `rect` is on.
    fn workspace_at(&self, rect: Rect) -> Option<WorkspaceId> {
        let output = self.output_nearest(rect)?;
        Some(self.outputs.get(&output)?.active_workspace)
    }

    /// Whether `top` or anything inside it is fullscreen.
    pub(crate) fn has_fullscreen(&self, top: NodeId) -> bool {
        self.subtree(top)
            .into_iter()
            .any(|n| self.fullscreen_mode(n).is_fullscreen())
    }

    /// The drag that [`Self::begin_floating_drag`] began resizes by `edges`, it does not move. A
    /// look shows them; layout does not read them.
    pub fn hold_edges(&mut self, edges: Edges) {
        if self.active_floating_drag.is_some() {
            self.held_edges = edges;
        }
    }

    /// How the pointer at `pointer` holds `point`, for [`Self::held_at`].
    #[must_use]
    pub fn grab(&self, pointer: Point, point: Point) -> Grab {
        let scale = self
            .output_at(pointer)
            .and_then(|id| self.outputs.get(&id))
            .map_or(1.0, |o| o.scale);
        let from = self.drawn_pointer(pointer);
        Grab {
            offset: Point::new(point.x - from.x, point.y - from.y),
            scale: Some(scale),
        }
    }

    /// Where the hotspot of the cursor is drawn: `pointer`, on a whole pixel of its output.
    pub(crate) fn drawn_pointer(&self, pointer: Point) -> Point {
        self.output_at(pointer)
            .and_then(|id| self.outputs.get(&id))
            .map_or(pointer, |o| {
                Point::new(
                    o.rect.x + whole_pixel((pointer.x - o.rect.x) * o.scale) / o.scale,
                    o.rect.y + whole_pixel((pointer.y - o.rect.y) * o.scale) / o.scale,
                )
            })
    }

    /// Where something held by `grab` is, now that the pointer is at `pointer`: wherever the
    /// pointer goes on an output, the same number of its pixels from the drawn cursor.
    #[must_use]
    pub fn held_at(&self, pointer: Point, grab: Grab) -> Point {
        let at = self.drawn_pointer(pointer);
        let Some(scale) = self
            .output_at(pointer)
            .and_then(|id| self.outputs.get(&id))
            .map(|o| o.scale)
            .filter(|&scale| grab.scale != Some(scale))
        else {
            return at.offset(grab.offset.x, grab.offset.y);
        };
        at.offset(
            whole_pixel(grab.offset.x * scale) / scale,
            whole_pixel(grab.offset.y * scale) / scale,
        )
    }

    /// Update the floating rectangle during an interactive drag/resize without re-running full
    /// tiled `arrange_workspace` or emitting `WmEvent::LayoutChanged`.
    ///
    /// Emits `WmEvent::ConfigureRequested` only for leaf windows whose dimensions changed so
    /// 1000 Hz pointer motion never triggers relayout or snapshot storms.
    pub fn update_floating_drag(
        &mut self,
        window: crate::id::WindowId,
        rect: Rect,
    ) -> Vec<WmEvent> {
        let mut events = Vec::new();
        let Some(&node) = self.window_to_node.get(&window) else {
            return events;
        };
        let top = self.toplevel(node);
        let Some(ws) = self
            .containers
            .get(&top)
            .filter(|c| c.floating)
            .map(|c| c.workspace)
        else {
            return events;
        };
        // Fullscreen can also start during the drag; its place is not the floating one.
        if self.is_scratchpad_hidden(top) || self.has_fullscreen(top) {
            return events;
        }
        self.leave_maximised(top, rect);
        let rect = self.snap_update(top, rect);
        let ((min_w, min_h), (max_w, max_h)) = self.floating_limits();
        let clamped = Rect::new(
            rect.x,
            rect.y,
            rect.w.clamp(min_w, max_w),
            rect.h.clamp(min_h, max_h),
        );
        // A single window that only moves, the usual step: nothing inside it to lay out.
        self.set_floating_outer(top, clamped);
        self.pending.dirty_layout.remove(&ws);
        let own = self.containers[&top].floating_rect;
        let moves = self.containers.get_mut(&top).is_some_and(|c| {
            let moves = c.is_leaf() && c.rect.w == clamped.w && c.rect.h == clamped.h;
            if moves {
                c.rect = clamped;
            }
            moves
        });
        let mut before: Vec<(crate::id::WindowId, Rect)> = Vec::new();
        if !moves {
            if let Some(home) = &mut self.floating_drag_home {
                home.app_size = None;
            }
            before.extend(self.subtree(top).into_iter().filter_map(|nid| {
                let c = self.containers.get(&nid)?;
                let meta = c.as_leaf()?;
                Some((meta.window, c.rect))
            }));
            let spacing = crate::tree_layout::Spacing {
                inner_gap: self.set_gaps_of(ws).inner,
                tab_bar_height: self.tab_bar_height.max(0.0),
                hide_lone_tab: self.hide_lone_tab,
            };
            crate::tree_layout::layout_subtree(top, clamped, spacing, &mut self.containers);
        }

        // If the floating container crossed onto another output, follow it without triggering a
        // full tiled relayout on either workspace. Over something fullscreen it waits for the
        // drop: there it would have the focus and be out of sight.
        let on_output = self.workspaces.get(&ws).is_some_and(|w| w.output.is_some());
        let to = self.workspace_at(clamped).filter(|to| *to != ws);
        let waits = to.is_some_and(|to| self.fullscreen_over(to, top).is_some());
        if !waits && let Some(home) = &mut self.floating_drag_home {
            home.in_reach = own;
        }
        if on_output
            && !waits
            && let Some(to) = to
        {
            self.add_floating(to, top);
            self.remember_area(top);
            self.pending.dirty_layout.remove(&ws);
            self.pending.dirty_layout.remove(&to);
            if let Some(focused) = self.focused_node
                && (focused == top || self.has_ancestor(focused, top))
            {
                self.follow_focus(focused, &mut events);
            }
        }

        for (win, prev_rect) in before {
            if let Some(&nid) = self.window_to_node.get(&win)
                && let Some(cur) = self.containers.get(&nid).map(|c| c.rect)
                && !cur.is_empty()
                && ((prev_rect.w - cur.w).abs() > 0.5 || (prev_rect.h - cur.h).abs() > 0.5)
            {
                events.push(WmEvent::ConfigureRequested {
                    window: win,
                    rect: cur,
                });
            }
        }
        events
    }

    /// A maximised window that is moved gets its own size back, under the pointer; one that is
    /// resized starts from the size it is shown at.
    fn leave_maximised(&mut self, top: NodeId, rect: Rect) {
        if !self.containers.get(&top).is_some_and(|c| c.maximised) {
            return;
        }
        if self.held_edges == Edges::NONE {
            self.snap_out(self.floating_place(top).size(), rect);
        }
        if let Some(c) = self.containers.get_mut(&top) {
            c.maximised = false;
        }
    }

    /// Finish an interactive floating drag/resize and emit a single layout checkpoint.
    pub fn end_floating_drag(&mut self, window: crate::id::WindowId) -> Vec<WmEvent> {
        let mut events = Vec::new();
        let active_top = self.active_floating_drag.take();
        let app_size = self.floating_drag_home.take().and_then(|h| h.app_size);
        self.held_edges = Edges::NONE;
        let top = self
            .window_to_node
            .get(&window)
            .map(|&n| self.toplevel(n))
            .or(active_top);
        let Some(top) = top else {
            return events;
        };
        let Some((ws, rect)) = self
            .containers
            .get(&top)
            .filter(|c| c.floating && !c.maximised)
            .map(|c| (c.workspace, self.floating_place(top)))
        else {
            // One that is maximised still was not moved.
            return events;
        };
        if self.is_scratchpad_hidden(top) {
            return events;
        }
        let snapped = self.snap_end(top, rect);
        // Fullscreen came during the drag: its place is not the floating one.
        if self.has_fullscreen(top) {
            return events;
        }
        if snapped != rect {
            // Tell the window its new size, as a drag that resizes it does.
            events.extend(self.update_floating_drag(window, snapped));
        }
        let rect = snapped;
        let covered = |wm: &Self, ws| wm.fullscreen_on(ws).is_some();
        let was_covered = self.workspace_at(rect).is_some_and(|to| covered(self, to));
        self.place_floating(top, rect, &mut events);
        if !self.is_floating_toplevel(top) {
            // Dropped on a workspace where it is a tile.
            self.finish_changes(&mut events);
            return events;
        }
        // Dropped on something fullscreen, that ends: the window is where it was put, in sight.
        let covering = self
            .workspace_of(top)
            .filter(|to| *to != ws)
            .and_then(|to| self.fullscreen_over(to, top));
        if let Some(covering) = covering {
            self.end_fullscreen(covering, &mut events);
            self.set_focus(self.focus_inactive(top), &mut events);
        }
        // Ensure a single LayoutChanged checkpoint is committed on drag end.
        self.pending.dirty_layout.remove(&ws);
        self.layout_rev = self.layout_rev.wrapping_add(1);
        let final_ws = self.workspace_of(top).unwrap_or(ws);
        for (moved_win, from) in std::mem::take(&mut self.pending.moved) {
            if let Some(to) = self.window_workspace(moved_win).filter(|to| *to != from) {
                events.push(WmEvent::WindowMoved {
                    window: moved_win,
                    from_workspace: from,
                    to_workspace: to,
                });
            }
        }
        let uncovered = was_covered && !covered(self, final_ws);
        self.pending.dirty_layout.remove(&final_ws);
        self.refresh_focus(&mut events);
        self.reap_empty_workspaces(&mut events);
        if uncovered {
            self.relayout_workspace(final_ws, &mut events);
        }
        events.push(WmEvent::LayoutChanged {
            workspace: final_ws,
        });
        if let Some(size) = app_size {
            events.extend(self.follow_app_size(window, size));
        }
        events
    }

    /// Give up the drag of `window`: it has the place and the size back that it had when it was
    /// picked up.
    pub fn cancel_floating_drag(&mut self, window: crate::id::WindowId) -> Vec<WmEvent> {
        let home = self
            .floating_drag_home
            .filter(|home| self.workspaces.contains_key(&home.workspace));
        let top = self.window_to_node.get(&window).map(|&n| self.toplevel(n));
        let (Some(home), Some(top)) = (home, top.filter(|t| self.held_floating() == Some(*t)))
        else {
            return self.end_floating_drag(window);
        };
        let mut events = Vec::new();
        self.active_floating_drag = None;
        self.floating_drag_home = None;
        self.held_edges = Edges::NONE;
        let from = self.containers[&top].workspace;
        if let Some(c) = self.containers.get_mut(&top) {
            c.floating_rect = home.rect;
            c.maximised = home.maximised;
        }
        if from != home.workspace {
            self.add_floating(home.workspace, top);
            self.remember_area(top);
            if let Some(focused) = self.focused_node
                && (focused == top || self.has_ancestor(focused, top))
            {
                self.follow_focus(focused, &mut events);
            }
        }
        self.snap_cancel(top, self.floating_outer(top));
        self.mark_dirty(from);
        self.mark_dirty(home.workspace);
        self.finish_changes(&mut events);
        if let Some(size) = home.app_size {
            events.extend(self.follow_app_size(window, size));
        }
        events
    }

    /// Where a container without a size of its own floats: half the width and three quarters of
    /// the height of its workspace.
    fn default_floating_rect(&self, id: NodeId) -> Rect {
        let area = self
            .workspace_of(id)
            .map_or(Rect::ZERO, |ws| self.workspace_area(ws));
        let (min, max) = self.floating_limits();
        centered(
            area,
            (area.w * 0.5).clamp(min.0, max.0),
            (area.h * 0.75).clamp(min.1, max.1),
        )
    }

    /// The app of `window` drew it in another size by itself. As in sway, a floating window takes
    /// that size and its upper left corner stays; a dialog that is in the middle, where it opened,
    /// stays there. One that has its size from a place (a tile, a side of the screen, all of it) or
    /// from the pointer keeps it.
    pub(crate) fn follow_app_size(
        &mut self,
        window: crate::id::WindowId,
        size: (i32, i32),
    ) -> Vec<WmEvent> {
        let mut events = Vec::new();
        let Some(&id) = self.window_to_node.get(&window) else {
            return events;
        };
        let Some(c) = self.containers.get(&id).filter(|c| !c.maximised) else {
            return events;
        };
        if !self.is_floating_toplevel(id)
            || size.0 <= 0
            || size.1 <= 0
            || self.has_fullscreen(id)
            || self.is_snapped(id)
        {
            return events;
        }
        if self.active_floating_drag == Some(id) {
            // The drag knows the size it began with: once the window is let go.
            if self.held_edges == Edges::NONE
                && let Some(home) = &mut self.floating_drag_home
            {
                home.app_size = Some(size);
            }
            return events;
        }
        let (ws, dialog) = (c.workspace, c.as_leaf().and_then(|m| m.transient_for));
        let before = self.floating_outer(id);
        let (_, (max_w, max_h)) = self.floating_limits();
        let size = self.framed_size(id, Size::new(size.0 as f32, size.1 as f32));
        let size = Size::new(size.w.min(max_w), size.h.min(max_h));
        let middle = self.centred(id, ws, before.size());
        let in_middle = (middle.x - before.x).abs() < 1.0 && (middle.y - before.y).abs() < 1.0;
        let after = if dialog.is_some() && in_middle {
            self.centred(id, ws, size)
        } else {
            Rect::from_origin_size(Point::new(before.x, before.y), size)
        };
        self.set_floating_outer(id, after);
        let containers = &self.containers;
        self.app_sized.retain(|id, _| containers.contains_key(id));
        self.app_size_seq += 1;
        self.app_sized.insert(id, self.app_size_seq);
        if !self.is_scratchpad_hidden(id) {
            self.mark_dirty(ws);
        }
        self.finish_changes(&mut events);
        events
    }

    /// Move a floating container, its title bar included, to `rect`. It goes to the workspace of
    /// the output that its center is on, or nearest to.
    pub(crate) fn place_floating(&mut self, id: NodeId, rect: Rect, events: &mut Vec<WmEvent>) {
        let Some(ws) = (self.containers.get(&id).filter(|c| c.floating)).map(|c| c.workspace)
        else {
            return;
        };
        self.set_floating_outer(id, rect);
        if self.is_scratchpad_hidden(id) {
            return;
        }
        self.mark_dirty(ws);
        self.follow_place(id, ws, rect, events);
        // On another workspace it may be a tile.
        if !self.floats_at(id, self.containers[&id].workspace) {
            self.set_floating(id, false, events);
        }
    }

    /// The floating container `id` of `ws` goes to the workspace that is shown where it is now.
    fn follow_place(&mut self, id: NodeId, ws: WorkspaceId, rect: Rect, events: &mut Vec<WmEvent>) {
        let on_output = self.workspaces.get(&ws).is_some_and(|w| w.output.is_some());
        let Some(to) = self.workspace_at(rect).filter(|to| on_output && *to != ws) else {
            return;
        };
        self.add_floating(to, id);
        self.remember_area(id);
        if let Some(focused) = self.focused_node
            && (focused == id || self.has_ancestor(focused, id))
        {
            // What has the focus is in sight.
            if let Some(covering) = self.fullscreen_over(to, id) {
                self.end_fullscreen(covering, events);
            }
            self.follow_focus(focused, events);
        }
    }

    /// Whether the container `id` floats on `ws`: what floats for the user, a dialog and what is
    /// in the scratchpad do so everywhere, others where windows float. The only place that
    /// decides it for a window that comes from somewhere else.
    pub(crate) fn floats_at(&self, id: NodeId, ws: WorkspaceId) -> bool {
        let asked =
            |c: &Container| c.floating && (c.float_reason == FloatReason::Asked || c.sticky);
        self.scratchpad.contains(&id)
            || self.containers.get(&id).is_some_and(asked)
            || self.workspaces.get(&ws).is_some_and(|ws| ws.floats)
    }

    /// `poise_engine floating` on `ws`, or its end: then what floats there for the desktop only is a
    /// tile again.
    pub(crate) fn set_floats(&mut self, ws: WorkspaceId, on: bool, events: &mut Vec<WmEvent>) {
        let Some(workspace) = self.workspaces.get_mut(&ws) else {
            return;
        };
        workspace.floats = on;
        for id in workspace.floating.clone() {
            if !self.floats_at(id, ws) {
                self.set_floating(id, false, events);
            }
        }
        self.mark_dirty(ws);
    }

    /// Put `id` on the floating desktop `ws`, with its content as large as `size`, or as it was
    /// when it last floated.
    pub(crate) fn float_on(&mut self, ws: WorkspaceId, id: NodeId, size: Option<Size>) {
        let before = self.containers.get(&id).map(|c| c.floating_rect.size());
        let is_size = |s: &Size| s.w > 0.0 && s.h > 0.0;
        self.add_floating(ws, id);
        if let Some(c) = self.containers.get_mut(&id) {
            c.float_reason = FloatReason::Desktop;
        }
        let size = size.filter(is_size).or(before.filter(is_size));
        let outer = match size {
            Some(size) => self.framed_size(id, size),
            None => self.default_floating_rect(id).size(),
        };
        let area = self.workspace_area(ws);
        let outer = Size::new(outer.w.min(area.w), outer.h.min(area.h));
        self.set_floating_outer(id, self.cascade(ws, id, outer));
    }

    /// Where a window of `size` goes on `ws`: in the middle, or a step down and to the right of
    /// each window that is there already.
    fn cascade(&self, ws: WorkspaceId, id: NodeId, size: Size) -> Rect {
        const STEP: f32 = 32.0;
        let area = self.workspace_area(ws);
        let middle = centered(area, size.w, size.h);
        let others: Vec<Rect> = self.workspaces[&ws]
            .floating
            .iter()
            .filter(|n| **n != id)
            .map(|n| self.floating_place(*n))
            .collect();
        // Past the edge it goes on from the other side.
        let along = |start: f32, at: f32, room: f32| start + (at - start) % (room + 1.0).max(1.0);
        (0..64)
            .map(|step| {
                let by = STEP * step as f32;
                let x = along(area.x, middle.x + by, area.w - size.w);
                let y = along(area.y, middle.y + by, area.h - size.h);
                Rect::new(x, y, size.w, size.h)
            })
            .find(|at| {
                let hides = |o: &Rect| (o.x - at.x).abs() < STEP && (o.y - at.y).abs() < STEP;
                !others.iter().any(hides)
            })
            .unwrap_or(middle)
    }

    /// `poise_maximize`: a floating container fills the space that the panels leave, or has its own
    /// place again.
    pub(super) fn maximise_target(&mut self, target: Target, want: Option<bool>) -> CommandResult {
        let top = target.container.map(|id| self.toplevel(id));
        let top = top
            .filter(|id| self.may_fill(*id) && !self.is_scratchpad_hidden(*id))
            .ok_or_else(|| CommandError::invalid("Only a floating window can be maximised"))?;
        self.set_maximised(top, want.unwrap_or(!self.containers[&top].maximised));
        Ok(())
    }

    pub(crate) fn set_maximised(&mut self, id: NodeId, on: bool) {
        let Some(c) = self.containers.get_mut(&id).filter(|c| c.floating) else {
            return;
        };
        if c.maximised == on {
            return;
        }
        c.maximised = on;
        let ws = c.workspace;
        self.restore_floating_place(id);
        self.mark_dirty(ws);
    }

    /// `id` opened maximised, so its app drew it as large as that. It has the usual size when it
    /// is not maximised any more.
    pub(crate) fn forget_filling_size(&mut self, id: NodeId) {
        let own = self.floating_place(id);
        let Some(ws) = self.workspace_of(id) else {
            return;
        };
        let work = self.work_area(ws);
        if own.w >= work.w * 0.95 && own.h >= work.h * 0.95 {
            self.set_floating_outer(id, self.default_floating_rect(id));
            if let Some(c) = self.containers.get_mut(&id) {
                c.maximised = true;
            }
        }
    }

    fn output_nearest(&self, rect: Rect) -> Option<OutputId> {
        let center = rect.center();
        self.outputs
            .values()
            .map(|o| {
                let dx = center.x - center.x.clamp(o.rect.x, o.rect.right());
                let dy = center.y - center.y.clamp(o.rect.y, o.rect.bottom());
                (dx.hypot(dy), o.id)
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, id)| id)
    }

    /// Keep the relative position of a floating container that goes from area `old` to `new`. It is
    /// on its new workspace already.
    pub(crate) fn carry_over(&mut self, id: NodeId, old: Rect, new: Rect) {
        let Some(c) = self.containers.get_mut(&id) else {
            return;
        };
        let r = c.floating_rect;
        c.floating_rect = if old.is_empty() {
            centered(new, r.w, r.h)
        } else {
            let center = r.center();
            Rect::new(
                new.x + (center.x - old.x) * new.w / old.w - r.w / 2.0,
                new.y + (center.y - old.y) * new.h / old.h - r.h / 2.0,
                r.w,
                r.h,
            )
        };
        let ws = c.workspace;
        // Or the scratchpad would carry it over once more.
        self.remember_area(id);
        self.mark_dirty(ws);
    }

    fn output_rect_of(&self, id: NodeId) -> Rect {
        self.workspace_of(id)
            .and_then(|ws| self.outputs.get(&self.workspaces.get(&ws)?.output?))
            .map_or(Rect::ZERO, |o| o.rect)
    }

    /// Note which output a scratchpad container is on, for when it is shown on another one.
    fn remember_area(&mut self, id: NodeId) {
        let area = self.output_rect_of(id);
        if let Some(c) = self.containers.get_mut(&id) {
            c.scratchpad_area = area;
        }
    }

    pub(super) fn float_target(
        &mut self,
        target: Target,
        want: Option<bool>,
        events: &mut Vec<WmEvent>,
    ) -> CommandResult {
        let id = match target.container {
            Some(id) => id,
            None => {
                let (Some(wrap), Some(root)) = (
                    self.wrap_children(target.workspace),
                    self.root_of(target.workspace),
                ) else {
                    return Err(CommandError::invalid("Can't float an empty workspace"));
                };
                self.set_layout(root, LayoutMode::SplitH);
                self.set_focus(wrap, events);
                wrap
            }
        };
        if self.is_scratchpad_hidden(id) {
            return Err(CommandError::invalid(
                "Can't change floating on hidden scratchpad container",
            ));
        }
        // Inside a floating container, this is about that container.
        let id = if self.is_floating(id) {
            self.toplevel(id)
        } else {
            id
        };
        let want = want.unwrap_or(!self.is_floating_toplevel(id));
        self.set_floating(id, want, events);
        Ok(())
    }

    /// Where the tiled container `id` goes when it starts to float: where it is, a little smaller.
    fn place_to_float(&self, id: NodeId) -> Rect {
        let Some(c) = self.containers.get(&id) else {
            return Rect::ZERO;
        };
        let shown_tiled = !c.rect.is_empty() && !c.fullscreen.is_fullscreen();
        if c.is_leaf() && shown_tiled {
            let seen = self.seen_rect(id, self.workspace_area(c.workspace));
            seen.unwrap_or(c.rect).inset(FLOAT_INSET)
        } else if c.is_leaf() && !c.floating_rect.is_empty() {
            self.floating_place(id)
        } else {
            self.default_floating_rect(id)
        }
    }

    /// Put the tiled container `id` right above the floating container `fixed`, so that it floats
    /// too.
    pub(super) fn float_beside(&mut self, fixed: NodeId, id: NodeId) {
        let rect = self.place_to_float(id);
        self.add_sibling(fixed, id, true);
        if let Some(c) = self.containers.get_mut(&id) {
            c.float_reason = FloatReason::Asked;
        }
        self.set_floating_outer(id, rect);
        // `fixed` may be on another output.
        self.restore_floating_place(id);
        self.remember_area(id);
    }

    /// Make a container that is on a workspace float, or tile it next to what was last focused
    /// among the tiled ones.
    pub(crate) fn set_floating(&mut self, id: NodeId, on: bool, events: &mut Vec<WmEvent>) {
        let Some(c) = self.containers.get(&id) else {
            return;
        };
        if self.is_workspace_root(id) {
            return;
        }
        if c.floating == on {
            if let Some(c) = self.containers.get_mut(&id) {
                c.float_reason = FloatReason::Asked;
            }
            return;
        }
        let ws = c.workspace;
        if on {
            let rect = self.place_to_float(id);
            let parent = self.parent_container(id);
            self.add_floating(ws, id);
            if let Some(c) = self.containers.get_mut(&id) {
                c.float_reason = FloatReason::Asked;
            }
            self.set_floating_outer(id, rect);
            if let Some(parent) = parent {
                if self.focused_node == Some(id) {
                    self.raw_focus(parent);
                    self.raw_focus(id);
                }
                self.reap_empty(parent);
            }
        } else {
            self.scratchpad.retain(|n| *n != id);
            self.reset_size(id);
            match self.focus_inactive_layer(ws, false) {
                Some(near) if self.is_window(near) => self.add_sibling(near, id, true),
                Some(near) => self.add_child(near, id),
                None => {
                    self.add_tiling(ws, id);
                }
            }
        }
        self.announce(id, ContainerChange::Floating, events);
    }

    pub(super) fn sticky_target(&mut self, target: Target, want: Option<bool>) -> CommandResult {
        let id = self.container_or_group(target)?;
        let want = want.unwrap_or(!self.containers[&id].sticky);
        self.set_sticky(id, want);
        Ok(())
    }

    /// A sticky floating container is always on the visible workspace of its output.
    pub(crate) fn set_sticky(&mut self, id: NodeId, sticky: bool) {
        let Some(c) = self.containers.get_mut(&id) else {
            return;
        };
        c.sticky = sticky;
        let ws = c.workspace;
        self.mark_dirty(ws);
        if !self.is_sticky(id) || self.is_scratchpad_hidden(id) {
            return;
        }
        let visible = self
            .workspaces
            .get(&ws)
            .and_then(|w| self.outputs.get(&w.output?))
            .map(|o| o.active_workspace);
        if let Some(visible) = visible.filter(|v| *v != ws) {
            self.add_floating(visible, self.toplevel(id));
        }
    }

    pub(super) fn fullscreen_target(
        &mut self,
        target: Target,
        enable: Option<bool>,
        global: bool,
        events: &mut Vec<WmEvent>,
    ) -> CommandResult {
        let id = match target.container {
            Some(id) => id,
            // On the workspace: end what is fullscreen on it, or show everything tiled on it.
            None => match (self.fullscreen_on(target.workspace), enable) {
                (Some(covering), None | Some(false)) => covering,
                (None, Some(false)) => return Ok(()),
                (_, None | Some(true)) => self.container_or_group(target)?,
            },
        };
        let enable = enable.unwrap_or(!self.fullscreen_mode(id).is_fullscreen());
        let mode = match (enable, global) {
            (false, _) => FullscreenMode::None,
            (true, false) => FullscreenMode::Workspace,
            (true, true) => FullscreenMode::Global,
        };
        if enable && self.is_scratchpad_hidden(id) {
            return Err(CommandError::failed(
                "Can't make a hidden scratchpad container fullscreen",
            ));
        }
        self.set_fullscreen(id, mode, events);
        Ok(())
    }

    pub(crate) fn set_fullscreen(
        &mut self,
        id: NodeId,
        mode: FullscreenMode,
        events: &mut Vec<WmEvent>,
    ) {
        let Some(c) = self.containers.get(&id) else {
            return;
        };
        let ws = c.workspace;
        if c.fullscreen == mode || self.is_workspace_root(id) {
            return;
        }
        if mode.is_fullscreen() {
            // As in sway, what covers the workspace stays so below a part of it that covers all
            // outputs, and shows again after that.
            let below = self
                .fullscreen_on(ws)
                .filter(|o| mode != FullscreenMode::Global || !self.has_ancestor(id, *o));
            let covering = [self.global_fullscreen(), below];
            for other in covering.into_iter().flatten().filter(|o| *o != id) {
                self.end_fullscreen(other, events);
            }
        } else {
            self.end_fullscreen(id, events);
            return;
        }
        if let Some(c) = self.containers.get_mut(&id) {
            c.fullscreen = mode;
        }
        self.mark_dirty(ws);
        if mode == FullscreenMode::Global || self.active_workspace_id() == Some(ws) {
            self.set_focus(id, events);
        } else {
            self.set_focus_inactive(id);
        }
        self.announce(id, ContainerChange::FullscreenMode, events);
    }

    fn end_fullscreen(&mut self, id: NodeId, events: &mut Vec<WmEvent>) {
        let Some(c) = self.containers.get_mut(&id) else {
            return;
        };
        if !std::mem::take(&mut c.fullscreen).is_fullscreen() {
            return;
        }
        let ws = c.workspace;
        self.mark_dirty(ws);
        self.restore_floating_place(id);
        self.announce(id, ContainerChange::FullscreenMode, events);
    }

    /// `id` is not fullscreen any more. If it floats, it needs a place on the output it is on now.
    pub(crate) fn restore_floating_place(&mut self, id: NodeId) {
        let Some(c) = self.containers.get(&id).filter(|c| c.floating) else {
            return;
        };
        let (ws, rect) = (c.workspace, c.floating_rect);
        let output = self.workspaces.get(&ws).and_then(|w| w.output);
        let maximised = c.maximised;
        let rect = if rect.is_empty() {
            self.default_floating_rect(id)
        } else if output.is_some() && self.output_nearest(rect) != output {
            let size = self.floating_place(id).size();
            centered(self.workspace_area(ws), size.w, size.h)
        } else {
            return;
        };
        self.set_floating_outer(id, rect);
        if let Some(c) = self.containers.get_mut(&id) {
            c.maximised = maximised;
        }
    }

    pub(super) fn move_to_scratchpad(
        &mut self,
        target: Target,
        events: &mut Vec<WmEvent>,
    ) -> CommandResult {
        let id = match target.container {
            Some(id) => id,
            None => {
                let (Some(wrap), Some(root)) = (
                    self.wrap_children(target.workspace),
                    self.root_of(target.workspace),
                ) else {
                    return Err(CommandError::invalid(
                        "Can't move an empty workspace to the scratchpad",
                    ));
                };
                self.set_layout(root, LayoutMode::SplitH);
                wrap
            }
        };
        let id = if self.is_floating(id) {
            self.toplevel(id)
        } else {
            id
        };
        if !self.is_scratchpad_hidden(id) {
            self.hide_in_scratchpad(id, events);
        }
        Ok(())
    }

    /// Take `id` off its workspace into the scratchpad, as the last one to be shown again.
    pub(crate) fn hide_in_scratchpad(&mut self, id: NodeId, events: &mut Vec<WmEvent>) {
        let Some(ws) = self.workspace_of(id) else {
            return;
        };
        self.remember_area(id);
        for n in self.subtree(id) {
            self.end_fullscreen(n, events);
        }
        let parent = self.parent_container(id);
        let covers_focus = match self.focused_node {
            Some(f) if self.is_workspace_root(f) => self.workspace_of(f) == Some(ws),
            Some(f) => f == id || self.has_ancestor(f, id),
            None => false,
        };
        if !self.is_floating_toplevel(id) {
            let rect = self.default_floating_rect(id);
            self.set_floating(id, true, events);
            self.set_floating_outer(id, rect);
        }
        self.detach_to_scratchpad(id);
        if covers_focus && let Some(next) = self.focus_left_behind(ws, parent) {
            self.set_focus(next, events);
        }
        self.announce(id, ContainerChange::Move, events);
    }

    /// Show a scratchpad container on the focused workspace and focus it.
    pub(crate) fn show_from_scratchpad(&mut self, id: NodeId, events: &mut Vec<WmEvent>) {
        let id = self.toplevel(id);
        let Some(ws) = self.active_workspace_id() else {
            return;
        };
        let covering = [self.global_fullscreen(), self.fullscreen_on(ws)];
        for cover in covering.into_iter().flatten() {
            self.end_fullscreen(cover, events);
        }
        let old_area = self.containers[&id].scratchpad_area;
        self.add_floating(ws, id);
        let new_area = self.output_rect_of(id);
        if !new_area.is_empty() && old_area != new_area {
            self.carry_over(id, old_area, new_area);
        }
        self.remember_area(id);
        self.set_focus(self.focus_inactive(id), events);
    }

    pub(super) fn scratchpad_show(
        &mut self,
        target: Target,
        events: &mut Vec<WmEvent>,
    ) -> CommandResult {
        let Some(&first) = self.scratchpad.first() else {
            return Err(CommandError::invalid("Scratchpad is empty"));
        };
        let top = target.container.map(|id| self.toplevel(id));
        let member = top.filter(|id| self.scratchpad.contains(id));
        let active = self.active_workspace_id();
        if target.selected {
            let id =
                member.ok_or_else(|| CommandError::invalid("Container is not in scratchpad."))?;
            if self.is_scratchpad_hidden(id) || self.workspace_of(id) != active {
                self.show_from_scratchpad(id, events);
                self.announce(id, ContainerChange::Move, events);
            } else {
                self.hide_in_scratchpad(id, events);
            }
            return Ok(());
        }
        if let Some(focused) = member {
            self.hide_in_scratchpad(focused, events);
            return Ok(());
        }
        // One that is on this workspace without focus comes first.
        let here = self
            .workspaces
            .get(&target.workspace)
            .and_then(|w| w.floating.iter().find(|n| self.scratchpad.contains(n)))
            .copied();
        self.show_from_scratchpad(here.unwrap_or(first), events);
        if here.is_none() {
            self.announce(first, ContainerChange::Move, events);
        }
        Ok(())
    }
}
