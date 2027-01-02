//! The life of a window: where it opens, what is known about it, and how it closes.

use poise_desktop::FrameKind;
use poise_math::{Point, Rect, Size};
use poise_shell::DecorationWish;
use poise_types::Privacy;

use super::WmState;
use super::event::{ClosedWindow, ClosedWorkspace, ContainerContext, ShownBorder, WmEvent};
use crate::id::{NodeId, WindowId, WorkspaceId};
use crate::tiled_drop::Drop;
use crate::tree::{AgentAnnotation, Container, LayoutMode, WindowMeta};
use crate::tree_ops::Way;

/// Optional generic placement and metadata overrides when opening a new managed window.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OpenWindowOptions {
    /// Target workspace to open the window on (`None` uses the active workspace).
    pub target_workspace: Option<WorkspaceId>,
    /// Where its app was started. An `assign` rule and [`Self::target_workspace`] come first.
    pub started_at: Option<poise_shell::Place>,
    /// When true, do not focus the newly opened window even if placed on the active workspace.
    pub skip_focus: bool,
    /// Initial container marks attached before running `for_window` rules.
    pub marks: Vec<String>,
    /// Optional initial floating override (`Some(true)` floats, `Some(false)` tiles).
    pub floating: Option<bool>,
    /// Optional initial structured metadata annotation.
    pub annotation: AgentAnnotation,
    /// What its app asks for with `xdg-decoration`.
    pub decoration: DecorationWish,
    /// The size its app gave it.
    pub size: Option<Size>,
    /// The pointer carries it already, by this point of its content
    /// ([`poise_shell::WindowInfo::carried`]). Where it goes is said by the drop alone.
    pub carried: Option<Point>,
}

impl WmState {
    /// Open a new managed window on the active workspace with default options.
    ///
    /// For tests: the window takes [`Self::fresh_window_id`].
    #[cfg(any(test, feature = "test-support"))]
    pub fn open_window(
        &mut self,
        title: impl Into<String>,
        app_id: impl Into<String>,
    ) -> (WindowId, Vec<WmEvent>) {
        let window = self.fresh_window_id();
        let events =
            self.open_window_with_options(window, title, app_id, OpenWindowOptions::default());
        (window, events)
    }

    /// Open `window`, which the engine named, with optional target workspace, focus suppression,
    /// marks, initial floating state, and structured metadata annotation. A window the WM has
    /// already is left alone.
    pub fn open_window_with_options(
        &mut self,
        window: WindowId,
        title: impl Into<String>,
        app_id: impl Into<String>,
        options: OpenWindowOptions,
    ) -> Vec<WmEvent> {
        let (mut events, waits) = self.put_new_window(window, title.into(), app_id.into(), options);
        if waits {
            self.focus_unless_told_not_to(window, &mut events);
        }
        events
    }

    /// The first half of [`Self::open_window_with_options`]. `true`: the window would get the
    /// focus, but there are `no_focus` rules. They are about the window as it is once it is placed,
    /// so [`Self::focus_unless_told_not_to`] comes after that.
    pub(crate) fn put_new_window(
        &mut self,
        window: WindowId,
        title: String,
        app_id: String,
        options: OpenWindowOptions,
    ) -> (Vec<WmEvent>, bool) {
        if self.window_to_node.contains_key(&window) {
            return (Vec::new(), false);
        }
        let mut events = Vec::new();
        let active_ws_id = match self.active_workspace_id() {
            Some(id) => id,
            None => {
                let (_, mut out_ev) =
                    self.add_output("headless-0", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
                events.append(&mut out_ev);
                self.active_workspace_id().expect("just created output")
            }
        };

        let mut meta = self.new_window_meta(window, title, app_id);
        let window_id = meta.window;
        meta.annotation = options.annotation;
        meta.decoration = options.decoration;
        let has_initial_annotation = !meta.annotation.is_empty();

        // An explicit target first, then Sway `assign [criteria] [→] [number] <workspace>`, then
        // where the app was started.
        let carried = options.carried;
        let (ws_id, assigned_by_sway) = if carried.is_some() {
            (active_ws_id, true)
        } else if let Some(explicit_ws) = options
            .target_workspace
            .filter(|id| self.workspaces.contains_key(id))
        {
            (explicit_ws, false)
        } else if let Some((target_ws, by_number)) =
            self.matching_assign_for_meta(&meta, active_ws_id)
        {
            (self.find_or_create_workspace(&target_ws, by_number), true)
        } else if let Some(place) = &options.started_at {
            (self.workspace_of_place(place), false)
        } else {
            (active_ws_id, false)
        };
        if assigned_by_sway {
            self.applied_window_assigns.insert(window_id);
        }
        let node_id = self.insert_new_window(ws_id, meta, options.size, carried.is_some());
        if let Some(held) = carried {
            self.open_in_hand(node_id, held);
        }
        if let Some(c) = self.containers.get_mut(&node_id) {
            c.marks = options.marks;
        }

        let should_focus = ws_id == active_ws_id && !options.skip_focus && carried.is_none();
        let waits = should_focus && !self.no_focus.is_empty();
        if should_focus && !waits {
            self.focus_new_window(node_id, &mut events);
        } else {
            self.set_focus_inactive(node_id);
        }

        events.push(WmEvent::WindowOpened {
            window: window_id,
            workspace: ws_id,
        });
        if has_initial_annotation {
            events.push(WmEvent::WindowAnnotated { window: window_id });
        }
        if let Some(want_float) = options.floating {
            self.set_floating(node_id, want_float, &mut events);
        }
        self.apply_rules_for_window(window_id, &mut events);
        self.finish_changes(&mut events);
        (events, waits)
    }

    /// Focus the new `window` unless a `no_focus` rule is about it, or a `for_window` rule put it
    /// out of sight.
    pub(crate) fn focus_unless_told_not_to(&mut self, window: WindowId, events: &mut Vec<WmEvent>) {
        let Some(&id) = self.window_to_node.get(&window) else {
            return;
        };
        if self.focused_node == Some(id)
            || self.is_scratchpad_hidden(id)
            || self.workspace_of(id) != self.active_workspace_id()
            || self.opens_without_focus(id)
        {
            return;
        }
        self.focus_new_window(id, events);
        self.finish_changes(events);
    }

    /// Open a new window directly on a specific workspace.
    ///
    /// For tests: the window takes [`Self::fresh_window_id`].
    #[cfg(any(test, feature = "test-support"))]
    pub fn open_window_on_workspace(
        &mut self,
        ws_id: WorkspaceId,
        title: impl Into<String>,
        app_id: impl Into<String>,
    ) -> Result<(WindowId, Vec<WmEvent>), String> {
        if !self.workspaces.contains_key(&ws_id) {
            return Err(format!("workspace {ws_id} not found"));
        }
        let mut events = Vec::new();
        let window_id = self.fresh_window_id();
        let meta = self.new_window_meta(window_id, title.into(), app_id.into());
        let node_id = self.insert_new_window(ws_id, meta, None, false);
        self.focus_new_window(node_id, &mut events);
        events.push(WmEvent::WindowOpened {
            window: window_id,
            workspace: ws_id,
        });
        self.apply_rules_for_window(window_id, &mut events);
        self.finish_changes(&mut events);
        Ok((window_id, events))
    }

    /// Where a new window would open now ([`Self::workspace_of_place`] finds it again).
    #[must_use]
    pub fn place(&self) -> Option<poise_shell::Place> {
        let ws = self.workspaces.get(&self.active_workspace_id()?)?;
        Some(poise_shell::Place {
            id: ws.id.raw(),
            name: ws.name.clone(),
            output: ws.output,
        })
    }

    /// The workspace that `place` names. An empty one goes away when it is left; then it is made
    /// again, on its output while that is there (as sway's `launcher_ctx_get_workspace`).
    fn workspace_of_place(&mut self, place: &poise_shell::Place) -> WorkspaceId {
        let same = self.workspaces.keys().find(|id| id.raw() == place.id);
        if let Some(&id) = same {
            return id;
        }
        if let Some(id) = self.find_workspace_by_name(&place.name) {
            return id;
        }
        let output = place.output.filter(|o| self.outputs.contains_key(o));
        self.create_workspace_internal(place.name.clone(), output.or(self.focused_output))
    }

    fn new_window_meta(&mut self, window: WindowId, title: String, app_id: String) -> WindowMeta {
        self.next_window_id = self.next_window_id.max(window.raw() + 1);
        WindowMeta {
            window,
            title,
            app_id,
            pid: None,
            foreign_toplevel_id: format!("poise-win-{}", window.raw()),
            border: None,
            title_format: None,
            annotation: AgentAnnotation::default(),
            shell: crate::tree::WindowShell::XdgShell,
            transient_for: None,
            blur: None,
            shadows: None,
            view_scale: 1.0,
            zoom: None,
            border_width: None,
            corner_radius: None,
            dim_inactive: None,
            opacity: 1.0,
            private: Privacy::Off,
            inhibit_idle: None,
            decoration: DecorationWish::None,
            urgent: false,
            urgent_order: 0,
        }
    }

    /// Put a new window on `ws`: after the container that was last focused there, and tiled even
    /// when that one floats, unless it is inside a floating split. On a floating desktop it
    /// floats, as large as its app wants, and so it does in the hand ([`Self::is_in_hand`]).
    fn insert_new_window(
        &mut self,
        ws: WorkspaceId,
        meta: WindowMeta,
        size: Option<Size>,
        in_hand: bool,
    ) -> NodeId {
        let window = meta.window;
        let id = self.alloc_node_id();
        self.containers
            .insert(id, Container::new_leaf(id, ws, meta));
        self.window_to_node.insert(window, id);
        let size = size.filter(|s| s.w > 0.0 && s.h > 0.0);
        if let Some(size) = size {
            // For when it floats, now or later.
            let place = self.centred(id, ws, size);
            if let Some(c) = self.containers.get_mut(&id) {
                c.floating_rect = place;
            }
        }
        if in_hand {
            let at = self.a_free_place(id, ws);
            self.put_at(id, Drop::Float { ws, at });
            return id;
        }
        let root = self.workspaces[&ws].root;
        let focused = self.focus_inactive(root);
        let near = if self.is_floating_toplevel(focused) {
            self.focus_inactive_layer(ws, false)
                .map(|t| self.focus_inactive_window(t).unwrap_or(t))
        } else {
            Some(focused).filter(|f| *f != root && *f != id)
        };
        self.arrive(id, ws, near.map_or(Way::Sent, Way::After));
        id
    }

    fn focus_new_window(&mut self, id: NodeId, events: &mut Vec<WmEvent>) {
        if self.obstructing_fullscreen(id).is_none() {
            self.set_focus(id, events);
            events.push(WmEvent::POINTER_FOLLOWS);
        }
    }

    /// Apply the initial placement decided by [`crate::placement::initial_placement`]: float the
    /// window or leave it where it is. With a fixed `size` it is in the middle; on a floating
    /// desktop, where it has the size of its app already, over its parent.
    pub fn apply_initial_placement(
        &mut self,
        window: WindowId,
        placement: crate::placement::Placement,
        size: Option<(f32, f32)>,
    ) -> Vec<WmEvent> {
        let mut events = Vec::new();
        if placement != crate::placement::Placement::Floating {
            return events;
        }
        let Some(&node_id) = self.window_to_node.get(&window) else {
            return events;
        };
        let ws_id = match self.containers.get(&node_id) {
            Some(c) => c.workspace,
            None => return events,
        };
        let covered = self.obstructing_fullscreen(node_id);
        self.set_floating(node_id, true, &mut events);
        self.focus_uncovered(node_id, covered, &mut events);
        let desktop = self.workspaces.get(&ws_id).is_some_and(|ws| ws.floats);
        let own =
            (self.containers.get(&node_id).filter(|_| desktop)).map(|c| c.floating_rect.size());
        let size = size
            .filter(|(w, h)| *w > 0.0 && *h > 0.0)
            .map(|(w, h)| Size::new(w, h))
            .or(own);
        if let Some(size) = size {
            let rect = self.centred(node_id, ws_id, self.framed_size(node_id, size));
            self.place_floating(node_id, rect, rect.center(), &mut events);
        }
        self.finish_changes(&mut events);
        events
    }

    /// Where the floating container `id` of `size`, its frame included, opens on `ws`: in the middle,
    /// on a floating desktop of its parent.
    pub(crate) fn centred(&self, id: NodeId, ws: WorkspaceId, size: Size) -> Rect {
        let area = self.workspace_area(ws);
        let desktop = self.workspaces.get(&ws).is_some_and(|ws| ws.floats);
        let leaf = self.containers.get(&id).and_then(Container::as_leaf);
        let over = leaf
            .and_then(|meta| meta.transient_for)
            .filter(|_| desktop)
            .and_then(|parent| self.window_rect(parent))
            .map_or(area, |r| r.intersection(area).unwrap_or(area));
        let (w, h) = (size.w.min(area.w), size.h.min(area.h));
        let x = over.x + (over.w - w) * 0.5;
        let y = over.y + (over.h - h) * 0.5;
        Rect::new(
            x.clamp(area.x, area.right() - w),
            y.clamp(area.y, area.bottom() - h),
            w,
            h,
        )
    }

    /// Move `window` to `workspace_name` without switching the user's active workspace or
    /// stealing human focus.
    pub(super) fn assign_window_to_workspace(
        &mut self,
        window: WindowId,
        workspace_name: &str,
        match_by_number: bool,
    ) -> Vec<WmEvent> {
        let mut events = Vec::new();
        let Some(&id) = self.window_to_node.get(&window) else {
            return events;
        };
        let dst = self.find_or_create_workspace(workspace_name, match_by_number);
        let hidden = self.is_scratchpad_hidden(id);
        if self.workspace_of(id) == Some(dst) && !hidden {
            return events;
        }
        let parent = self.parent(id);
        if hidden {
            self.scratchpad.retain(|n| *n != id);
        }
        self.arrive(id, dst, Way::Sent);
        if let Some(parent) = parent {
            self.reap_empty(parent);
        }
        self.set_focus_inactive(id);
        self.finish_changes(&mut events);
        events
    }

    /// What other programs know the window by (`World::window_identifier`).
    pub fn set_window_identifier(&mut self, window: WindowId, identifier: String) {
        if let Some(meta) = self
            .window_to_node
            .get(&window)
            .and_then(|n| self.containers.get_mut(n))
            .and_then(Container::as_leaf_mut)
        {
            meta.foreign_toplevel_id = identifier;
        }
    }

    /// Note what the app of `window` asks for with `xdg-decoration`.
    pub fn set_window_decoration(&mut self, window: WindowId, wish: DecorationWish) {
        let Some(&id) = self.window_to_node.get(&window) else {
            return;
        };
        if let Some(meta) = self
            .containers
            .get_mut(&id)
            .and_then(Container::as_leaf_mut)
            && meta.decoration != wish
        {
            meta.decoration = wish;
            // It may have a title bar now, or none.
            self.mark_node_dirty(id);
        }
    }

    pub fn set_window_pid(&mut self, window: WindowId, pid: Option<i32>) {
        if let Some(&node_id) = self.window_to_node.get(&window)
            && let Some(meta) = self
                .containers
                .get_mut(&node_id)
                .and_then(Container::as_leaf_mut)
        {
            meta.pid = pid;
        }
    }

    /// Record which protocol a window speaks (`xdg_shell` or `xwayland`) and re-run
    /// `for_window` rules, since `class`/`shell` criteria depend on it.
    pub fn set_window_shell(
        &mut self,
        window: WindowId,
        shell: crate::tree::WindowShell,
    ) -> Vec<WmEvent> {
        let mut events = Vec::new();
        let changed = self
            .window_to_node
            .get(&window)
            .and_then(|n| self.containers.get_mut(n))
            .and_then(Container::as_leaf_mut)
            .is_some_and(|meta| {
                let changed = meta.shell != shell;
                meta.shell = shell;
                changed
            });
        if changed {
            self.apply_assign_for_window(window, &mut events);
            self.apply_rules_for_window(window, &mut events);
            self.finish_changes(&mut events);
        }
        events
    }

    /// `window` is a dialog of `parent`. It shows above its parent when that is fullscreen, and
    /// gets the focus that it could not have before this was known.
    pub fn set_transient_for(
        &mut self,
        window: WindowId,
        parent: Option<WindowId>,
    ) -> Vec<WmEvent> {
        let mut events = Vec::new();
        let Some(&id) = self.window_to_node.get(&window) else {
            return events;
        };
        let covered = self.obstructing_fullscreen(id);
        if let Some(meta) = self
            .containers
            .get_mut(&id)
            .and_then(Container::as_leaf_mut)
        {
            meta.transient_for = parent.filter(|p| *p != window);
        }
        self.focus_uncovered(id, covered, &mut events);
        self.finish_changes(&mut events);
        events
    }

    /// Focus the new window `id` when something fullscreen covered it (`covered`) until it became
    /// known as a dialog of that: a dialog is one that floats and has a parent, in either order.
    fn focus_uncovered(&mut self, id: NodeId, covered: Option<NodeId>, events: &mut Vec<WmEvent>) {
        if covered.is_some()
            && self.obstructing_fullscreen(id).is_none()
            && self.workspace_of(id) == self.active_workspace_id()
            && !self.opens_without_focus(id)
        {
            self.set_focus(id, events);
            events.push(WmEvent::POINTER_FOLLOWS);
        }
    }

    pub fn update_window_metadata(
        &mut self,
        window: WindowId,
        title: Option<String>,
        app_id: Option<String>,
    ) -> Vec<WmEvent> {
        let mut changed = false;
        let mut title_changed = false;
        if let Some(&node_id) = self.window_to_node.get(&window)
            && let Some(meta) = self
                .containers
                .get_mut(&node_id)
                .and_then(Container::as_leaf_mut)
        {
            if let Some(t) = title
                && meta.title != t
            {
                meta.title = t;
                changed = true;
                title_changed = true;
            }
            if let Some(a) = app_id
                && meta.app_id != a
            {
                meta.app_id = a;
                changed = true;
            }
        }
        let mut events = Vec::new();
        if title_changed {
            events.push(WmEvent::WindowTitleChanged { window });
        }
        if changed {
            events.push(WmEvent::WindowMetadataChanged { window });
            self.apply_assign_for_window(window, &mut events);
            self.apply_rules_for_window(window, &mut events);
            self.finish_changes(&mut events);
        }
        events
    }

    /// Read structured AI-agent annotations attached to `window`, if it exists.
    #[must_use]
    pub fn window_annotation(&self, window: WindowId) -> Option<&AgentAnnotation> {
        let node_id = *self.window_to_node.get(&window)?;
        self.containers
            .get(&node_id)
            .and_then(Container::as_leaf)
            .map(|m| &m.annotation)
    }

    /// Set or replace structured AI-agent annotations on `window`.
    pub fn annotate_window(
        &mut self,
        window: WindowId,
        annotation: AgentAnnotation,
    ) -> Vec<WmEvent> {
        let Some(&node_id) = self.window_to_node.get(&window) else {
            return Vec::new();
        };
        if let Some(meta) = self
            .containers
            .get_mut(&node_id)
            .and_then(Container::as_leaf_mut)
        {
            meta.annotation = annotation;
            return vec![WmEvent::WindowAnnotated { window }];
        }
        Vec::new()
    }

    /// What the tree around `id` says about it.
    #[must_use]
    pub fn container_context(&self, id: NodeId) -> Option<ContainerContext> {
        let c = self.containers.get(&id)?;
        let parent_rect = c
            .parent
            .and_then(|parent| self.containers.get(&parent))
            .map_or_else(|| self.workspace_area(c.workspace), |parent| parent.rect);
        Some(ContainerContext {
            parent_rect,
            deco_rect: self.deco_rect_for_node(id),
            focused: self.focused_node == Some(id),
            in_scratchpad: self.scratchpad.contains(&id),
            visible: c
                .as_leaf()
                .is_some_and(|meta| self.is_window_visible(meta.window)),
            border_width: self.effective_border_width(id).round() as i32,
            border_thickness: self.border_thickness(id).round() as i32,
            border: self.shown_border(id),
            title_bar: if c.fullscreen.is_fullscreen() {
                0.0
            } else {
                self.title_bar_height(id)
            },
        })
    }

    fn shown_border(&self, id: NodeId) -> ShownBorder {
        let leaf = (self.containers.get(&id)).and_then(|c| Some((c, c.as_leaf()?)));
        let Some((c, meta)) = leaf else {
            return ShownBorder::Pixel;
        };
        match self.frame_at_rest(c, meta) {
            FrameKind::Bare => ShownBorder::None,
            _ if self.title_bar_height(id) > 0.0 => ShownBorder::Normal,
            _ if c.floating && meta.decoration == DecorationWish::Client => ShownBorder::Csd,
            _ => ShownBorder::Pixel,
        }
    }

    /// What [`WmEvent::WorkspaceDestroyed`] tells about `id`. Call it before removing anything.
    pub(crate) fn closing_workspace(&self, id: WorkspaceId) -> Option<ClosedWorkspace> {
        let workspace = self.workspaces.get(&id)?.clone();
        let output = workspace.output.and_then(|o| self.outputs.get(&o));
        Some(ClosedWorkspace {
            layout: self.layout_of(workspace.root).unwrap_or(LayoutMode::SplitH),
            area: self.workspace_area(id),
            output: output.map(|o| o.name.clone()),
            workspace,
        })
    }

    /// Close and remove a window from the container tree, collapsing empty splits and restoring focus.
    pub fn close_window(&mut self, window: WindowId) -> Vec<WmEvent> {
        let mut events = Vec::new();
        let Some(&id) = self.window_to_node.get(&window) else {
            return events;
        };
        let last = self
            .container_context(id)
            .map(|context| ClosedWindow {
                container: self.containers[&id].clone(),
                context,
            })
            .expect("a window has a container in the tree");
        self.window_to_node.remove(&window);
        self.recent.forget(window);
        self.applied_window_rules.remove(&window);
        self.applied_window_assigns.remove(&window);
        let parent = self.parent(id);
        let had_focus = self.focused_node == Some(id);
        self.remove_container(id);
        if let Some(parent) = parent {
            self.reap_empty(parent);
        }
        events.push(WmEvent::WindowClosed {
            window,
            last: Box::new(last),
        });
        self.finish_changes(&mut events);
        if had_focus {
            events.push(WmEvent::POINTER_FOLLOWS);
        }
        events
    }
}
