//! Several commands as one step: try them, take them back, and do them again.

use std::collections::{BTreeMap, BTreeSet};

use super::WmState;
use super::event::WmEvent;
use crate::command::WmCommand;
use crate::history::{
    CommandPreview, HistoryStepOutcome, LayoutDiff, TransactionOutcome, WmCheckpoint, WmHistory,
    WmSnapshot,
};
use crate::id::{NodeId, OutputId, WindowId, WorkspaceId};
use crate::session::SessionOutput;
use crate::tree::{Container, FullscreenMode, Workspace};

impl WmState {
    /// Evaluate `commands` against an isolated clone of `self` without mutating live state,
    /// returning a structured [`LayoutDiff`] describing every window, focus, and workspace change.
    #[must_use]
    pub fn dry_run_transaction(&self, commands: &[WmCommand]) -> LayoutDiff {
        self.preview_commands(commands).diff
    }

    /// Run `commands` on a copy and report what they do, without changing anything.
    #[must_use]
    pub fn preview_commands(&self, commands: &[WmCommand]) -> CommandPreview {
        let before = WmSnapshot::capture(self);
        let mut preview = self.clone_without_history();
        let mut events = Vec::new();
        let mut failures = Vec::new();
        for (index, cmd) in commands.iter().enumerate() {
            let (changes, result) = preview.try_apply(cmd.clone());
            events.extend(changes);
            if let Err(error) = result {
                failures.push((index, error.to_string()));
            }
        }
        let after = WmSnapshot::capture(&preview);
        let diff = before.diff_against(&after, &events);
        let touched_workspaces = before.touched_workspaces(&after, &diff);
        CommandPreview {
            diff,
            failures,
            touched_workspaces,
        }
    }

    /// Execute a batch of commands atomically and record a single undo checkpoint in `self.history`
    /// whenever state changed.
    pub fn apply_transaction(
        &mut self,
        label: impl Into<String>,
        commands: Vec<WmCommand>,
    ) -> TransactionOutcome {
        let label = label.into();
        let command_count = commands.len();
        let before = WmSnapshot::capture(self);
        let mut events = Vec::new();
        let mut failures = Vec::new();
        for (index, cmd) in commands.into_iter().enumerate() {
            let (changes, result) = self.try_apply(cmd);
            events.extend(changes);
            if let Err(error) = result {
                failures.push((index, error.to_string()));
            }
        }
        let after = WmSnapshot::capture(self);
        let diff = before.diff_against(&after, &events);

        let checkpoint_id = if self.is_step_from(&before) {
            Some(
                self.history
                    .push_undo(label.clone(), command_count, self.clock_ms, before),
            )
        } else {
            None
        };

        if checkpoint_id.is_some() {
            events.push(WmEvent::TransactionCommitted {
                label: label.clone(),
                checkpoint_id,
            });
        }

        TransactionOutcome {
            label,
            checkpoint_id,
            diff,
            events,
            applied_commands: command_count - failures.len(),
            failures,
        }
    }

    /// Undo the most recent checkpoint in `self.history` in one atomic step.
    pub fn undo(&mut self) -> Option<HistoryStepOutcome> {
        let checkpoint = self.history.pop_undo()?;
        let mut events = self.give_back_held_seams();
        let current = WmSnapshot::capture(self);
        let entry = checkpoint.summary.clone();
        self.history.push_redo(WmCheckpoint {
            summary: entry.clone(),
            snapshot: current.clone(),
        });
        events.extend(self.restore_snapshot(checkpoint.snapshot, &current, &entry.label, false));
        let after = WmSnapshot::capture(self);
        let diff = current.diff_against(&after, &events);
        Some(HistoryStepOutcome {
            entry,
            diff,
            events,
        })
    }

    /// Redo the most recently undone checkpoint in `self.history` in one atomic step.
    pub fn redo(&mut self) -> Option<HistoryStepOutcome> {
        let checkpoint = self.history.pop_redo()?;
        let mut events = self.give_back_held_seams();
        let current = WmSnapshot::capture(self);
        let entry = checkpoint.summary.clone();
        self.history.push_undo_raw(WmCheckpoint {
            summary: entry.clone(),
            snapshot: current.clone(),
        });
        events.extend(self.restore_snapshot(checkpoint.snapshot, &current, &entry.label, true));
        let after = WmSnapshot::capture(self);
        let diff = current.diff_against(&after, &events);
        Some(HistoryStepOutcome {
            entry,
            diff,
            events,
        })
    }

    pub(crate) fn clone_without_history(&self) -> Self {
        Self {
            next_output_id: self.next_output_id,
            next_workspace_id: self.next_workspace_id,
            next_node_id: self.next_node_id,
            next_window_id: self.next_window_id,
            outputs: self.outputs.clone(),
            workspaces: self.workspaces.clone(),
            containers: self.containers.clone(),
            window_to_node: self.window_to_node.clone(),
            scratchpad: self.scratchpad.clone(),
            focused_output: self.focused_output,
            focused_node: self.focused_node,
            next_focus_seq: self.next_focus_seq,
            focused_whole: self.focused_whole.clone(),
            told_workspaces: self.told_workspaces.clone(),
            urgent_workspaces: self.urgent_workspaces.clone(),
            focus_wrapping: self.focus_wrapping,
            pointer: self.pointer,
            pending: self.pending.clone(),
            criteria_matches: self.criteria_matches.clone(),
            inner_gap: self.inner_gap,
            outer_gap: self.outer_gap,
            side_gaps: self.side_gaps,
            workspace_gaps: self.workspace_gaps.clone(),
            smart_gaps: self.smart_gaps,
            border_width: self.border_width,
            floating_border_width: self.floating_border_width,
            floating_border: self.floating_border,
            look_metrics: self.look_metrics.clone(),
            smart_borders: self.smart_borders,
            hide_edge_borders: self.hide_edge_borders,
            smart_corner_radius: self.smart_corner_radius,
            settings_now: self.settings_now.clone(),
            workspace_auto_back_and_forth: self.workspace_auto_back_and_forth,
            floating_min_size: self.floating_min_size,
            floating_max_size: self.floating_max_size,
            tab_bar_height: self.tab_bar_height,
            hide_lone_tab: self.hide_lone_tab,
            default_blur_enabled: self.default_blur_enabled,
            default_shadows_enabled: self.default_shadows_enabled,
            default_layout: self.default_layout,
            active_binding_mode: self.active_binding_mode.clone(),
            layer_effects: self.layer_effects.clone(),
            config_private_layers: self.config_private_layers.clone(),
            overrides: self.overrides.clone(),
            pins: self.pins.clone(),
            put_away_marks: self.put_away_marks.clone(),
            window_rules: self.window_rules.clone(),
            applied_window_rules: self.applied_window_rules.clone(),
            window_assigns: self.window_assigns.clone(),
            no_focus: self.no_focus.clone(),
            applied_window_assigns: self.applied_window_assigns.clone(),
            workspace_outputs: self.workspace_outputs.clone(),
            workspace_bindings: self.workspace_bindings.clone(),
            previous_workspace: self.previous_workspace.clone(),
            previous_workspace_id: self.previous_workspace_id,
            layout_rev: self.layout_rev,
            active_floating_drag: self.active_floating_drag,
            floating_drag_home: self.floating_drag_home,
            tiled_drag: None,
            lifted: self.lifted,
            passes: self.passes,
            snap: self.snap.clone(),
            active_binding_trigger: self.active_binding_trigger.clone(),
            input_devices: self.input_devices.clone(),
            idle_facts: self.idle_facts.clone(),
            binding_modes: self.binding_modes.clone(),
            config_check: self.config_check.clone(),
            seat_name: self.seat_name.clone(),
            history: WmHistory::new(self.history.capacity()),
            workspace_home: self.workspace_home.clone(),
            output_last_active: self.output_last_active.clone(),
            output_powered_off: self.output_powered_off.clone(),
            disabled_outputs: self.disabled_outputs.clone(),
            resize_command_seq: self.resize_command_seq,
            split_command_seq: self.split_command_seq,
            last_resized_windows: self.last_resized_windows.clone(),
            last_resize: self.last_resize,
            app_size_seq: self.app_size_seq,
            app_sized: self.app_sized.clone(),
            held_edges: self.held_edges,
            seam_grip: None,
            seam_before: None,
            clock_ms: self.clock_ms,
            recent: self.recent.clone(),
        }
    }

    fn restore_snapshot(
        &mut self,
        snapshot: WmSnapshot,
        now: &WmSnapshot,
        label: &str,
        is_redo: bool,
    ) -> Vec<WmEvent> {
        let outputs = self.take_layout(snapshot, now);
        let opened = self.keep_opened_since(now);
        let showing = self.keep_shown_on_new_outputs(&outputs, now);
        self.settle_on_outputs(&outputs, &showing);
        for id in opened {
            // Sticky, it is on whatever its output shows.
            if self.is_sticky(id)
                && let Some(ws) = self.workspace_of(id)
                && let Some(output) = self.workspaces.get(&ws).and_then(|w| w.output)
                && let Some(shown) = self.outputs.get(&output).map(|o| o.active_workspace)
                && shown != ws
            {
                self.move_sticky(ws, shown);
            }
        }
        let closed: Vec<WindowId> = self
            .window_to_node
            .keys()
            .copied()
            .filter(|w| !now.window_to_node.contains_key(w))
            .collect();
        for window in closed {
            let _ = self.close_window(window);
        }
        // The events come from the comparison with `now`.
        let mut settled = Vec::new();
        self.finish_restored(&mut settled);
        let mut events = self.events_since(now, label, is_redo);
        // But for the pins and the workspaces that came back, which are not in it.
        settled.retain(|e| {
            matches!(
                e,
                WmEvent::PinsChanged { .. } | WmEvent::WorkspaceCreated { .. }
            )
        });
        settled.append(&mut events);
        settled
    }

    /// Put the layout of `snapshot` in place of `now`. Returns the outputs it is for.
    fn take_layout(&mut self, snapshot: WmSnapshot, now: &WmSnapshot) -> Vec<SessionOutput> {
        self.workspaces = snapshot.workspaces;
        for workspace in self.workspaces.values_mut() {
            workspace.engine_state.let_go();
        }
        self.containers = snapshot.containers;
        self.window_to_node = snapshot.window_to_node;
        self.scratchpad = snapshot.scratchpad;
        self.focused_output = snapshot.focused_output;
        self.focused_node = snapshot.focused_node;
        self.workspace_home = snapshot.workspace_home;
        self.output_last_active = snapshot.output_last_active;
        // Settings, which a reload takes back.
        for (id, workspace) in &mut self.workspaces {
            workspace.gaps = now.workspaces.get(id).map(|ws| ws.gaps).unwrap_or_default();
        }
        let leaves = self.containers.values_mut();
        for meta in leaves.filter_map(Container::as_leaf_mut) {
            if let Some(now) = now.window(meta.window) {
                meta.keep_facts(now);
            }
        }
        snapshot.outputs
    }

    /// The windows of `now` that the restored layout does not know stay on their workspace, or in
    /// the scratchpad. Returns their containers.
    fn keep_opened_since(&mut self, now: &WmSnapshot) -> Vec<NodeId> {
        let opened: Vec<(WindowId, &Container)> = now
            .window_to_node
            .iter()
            .filter(|(w, _)| !self.window_to_node.contains_key(w))
            .filter_map(|(w, id)| Some((*w, now.containers.get(id)?)))
            .collect();
        let mut kept = Vec::new();
        for (window, was) in opened {
            let id = was.id;
            let Some(ws) = self.keep_workspace(now, was.workspace) else {
                continue;
            };
            let floats = now.is_floating(id);
            let container = Container {
                parent: None,
                workspace: ws,
                fullscreen: FullscreenMode::None,
                focus_seq: 0,
                floating: floats,
                ..was.clone()
            };
            self.containers.insert(id, container);
            if was.parent.is_some()
                && floats
                && let Some(c) = self.containers.get_mut(&id)
            {
                // It floated as a part of a group, which had the place.
                let group = &now.containers[&now.toplevel(id)];
                c.floating_rect = was.rect;
                c.sticky = group.sticky;
                c.float_reason = group.float_reason;
            }
            self.window_to_node.insert(window, id);
            self.reset_size(id);
            // The restored workspace may have the place and size that its output had then.
            let area = |containers: &BTreeMap<NodeId, Container>, ws: Option<&Workspace>| {
                Some(containers.get(&ws?.root)?.rect)
            };
            let from = area(&now.containers, now.workspaces.get(&was.workspace));
            let to = area(&self.containers, self.workspaces.get(&ws));
            if let (Some(from), Some(to)) = (from, to)
                && floats
                && from != to
                && !from.is_empty()
            {
                self.carry_over(id, from, to);
            }
            if now.scratchpad.contains(&now.toplevel(id)) {
                self.scratchpad.push(id);
            }
            if floats && now.is_hidden(id) {
                // It stays in the scratchpad.
            } else if !self.floats_at(id, ws) {
                self.add_tiling(ws, id);
            } else if floats {
                self.add_floating(ws, id);
            } else {
                self.float_on(ws, id, None);
            }
            kept.push(id);
        }
        kept
    }

    /// What the outputs that are not in `saved` show. They go on with it, unless the restored layout
    /// has it on another output.
    fn keep_shown_on_new_outputs(
        &mut self,
        saved: &[SessionOutput],
        now: &WmSnapshot,
    ) -> BTreeMap<OutputId, WorkspaceId> {
        let mut showing = BTreeMap::new();
        for output in &now.outputs {
            let output_ref = output.output_ref();
            let known = |o: &SessionOutput| {
                o.output_ref().may_be(&output_ref)
                    || o.monitor.is_some() && o.monitor == output.monitor
            };
            if saved.iter().any(known) {
                continue;
            }
            if let Some(shown) = self.keep_workspace(now, output.active_workspace) {
                showing.insert(output.id, shown);
            }
        }
        showing
    }

    /// The workspace that `id` of `now` is in the restored layout: by its id, else by its name.
    /// Where there is none it comes along, without its windows.
    fn keep_workspace(&mut self, now: &WmSnapshot, id: WorkspaceId) -> Option<WorkspaceId> {
        if self.workspaces.contains_key(&id) {
            return Some(id);
        }
        let was = now.workspaces.get(&id)?;
        if let Some(same) = self.find_workspace_by_name(&was.name) {
            return Some(same);
        }
        let old_root = now.containers.get(&was.root)?;
        let layout = self.initial_layout(was.output);
        let mut root = Container::new_branch(was.root, id, layout);
        root.rect = old_root.rect;
        self.containers.insert(was.root, root);
        let floating = Vec::new();
        self.workspaces.insert(
            id,
            Workspace {
                floating,
                ..was.clone()
            },
        );
        if let Some(homes) = now.workspace_home.get(&id) {
            self.workspace_home.insert(id, homes.clone());
        }
        Some(id)
    }

    /// Whether an undo to `before` would change anything. A command that only changes a setting
    /// moves windows too, and undo does not take that back.
    pub(crate) fn is_step_from(&self, before: &WmSnapshot) -> bool {
        let now = WmSnapshot::capture(self);
        if before.structural_eq(&now) {
            return false;
        }
        let mut back = self.clone_without_history();
        back.restore_snapshot(before.clone(), &now, "", false);
        !WmSnapshot::capture(&back).structural_eq(&now)
    }

    /// Downstream configure, focus, workspace, and layout events for every change since `before`.
    fn events_since(&self, before: &WmSnapshot, label: &str, is_redo: bool) -> Vec<WmEvent> {
        let mut events = Vec::new();
        let mut changed_workspaces = BTreeSet::new();

        for (&oid, out) in &self.outputs {
            let prev_ws = before.shown_on(oid);
            if prev_ws != Some(out.active_workspace)
                && let Some(ws) = self.workspaces.get(&out.active_workspace)
            {
                events.push(WmEvent::WorkspaceChanged {
                    workspace: ws.id,
                    name: ws.name.clone(),
                });
                changed_workspaces.insert(ws.id);
            }
        }

        let after_focus = self.focused_window();
        if before.focused_window() != after_focus {
            events.push(WmEvent::FocusChanged {
                window: after_focus,
            });
        }

        for (&win, &node_id) in &self.window_to_node {
            let Some(after_c) = self.containers.get(&node_id) else {
                continue;
            };
            let prev_rect = before
                .window_to_node
                .get(&win)
                .and_then(|nid| before.containers.get(nid))
                .map(|c| c.rect);
            if prev_rect.is_none_or(|r| !r.approx_eq(after_c.rect, 0.25)) {
                events.push(WmEvent::ConfigureRequested {
                    window: win,
                    rect: after_c.rect,
                });
                changed_workspaces.insert(after_c.workspace);
            }
        }

        for ws_id in changed_workspaces {
            events.push(WmEvent::LayoutChanged { workspace: ws_id });
        }
        events.push(WmEvent::HistoryRestored {
            label: label.to_string(),
            is_redo,
        });
        events
    }
}
