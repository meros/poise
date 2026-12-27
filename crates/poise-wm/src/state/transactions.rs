//! Several commands as one step: try them, take them back, and do them again.

use std::collections::{BTreeMap, BTreeSet};

use poise_shell::DecorationWish;
use poise_types::Privacy;

use super::WmState;
use super::event::WmEvent;
use crate::command::WmCommand;
use crate::history::{
    CommandPreview, HistoryStepOutcome, LayoutDiff, TransactionOutcome, WmCheckpoint, WmHistory,
    WmSnapshot,
};
use crate::id::{OutputId, WindowId};
use crate::tree::{Container, FullscreenMode};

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

        let checkpoint_id = if !before.structural_eq(&after) {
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
        let current = WmSnapshot::capture(self);
        let entry = checkpoint.summary.clone();
        self.history.push_redo(WmCheckpoint {
            summary: entry.clone(),
            snapshot: current.clone(),
        });
        let events = self.restore_snapshot(checkpoint.snapshot, &current, &entry.label, false);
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
        let current = WmSnapshot::capture(self);
        let entry = checkpoint.summary.clone();
        self.history.push_undo_raw(WmCheckpoint {
            summary: entry.clone(),
            snapshot: current.clone(),
        });
        let events = self.restore_snapshot(checkpoint.snapshot, &current, &entry.label, true);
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
            private_layers: self.private_layers.clone(),
            workspace_transforms: self.workspace_transforms.clone(),
            next_transform_revision: self.next_transform_revision,
            window_rules: self.window_rules.clone(),
            applied_window_rules: self.applied_window_rules.clone(),
            window_assigns: self.window_assigns.clone(),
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
            snap: self.snap.clone(),
            active_binding_trigger: self.active_binding_trigger.clone(),
            input_devices: self.input_devices.clone(),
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
            held_edges: self.held_edges,
            seam_grip: None,
            seam_before: None,
            clock_ms: self.clock_ms,
        }
    }

    fn restore_snapshot(
        &mut self,
        snapshot: WmSnapshot,
        before: &WmSnapshot,
        label: &str,
        is_redo: bool,
    ) -> Vec<WmEvent> {
        // Track currently live windows so restoring a snapshot never resurrects destroyed Wayland
        // clients or orphans windows opened after the checkpoint was captured.
        let live_windows: BTreeSet<WindowId> = self.window_to_node.keys().copied().collect();
        let added_since = self.opened_since(&snapshot);
        self.take_layout(snapshot);

        // Reconcile windows closed since the checkpoint was taken.
        let vanished: Vec<WindowId> = self
            .window_to_node
            .keys()
            .copied()
            .filter(|w| !live_windows.contains(w))
            .collect();
        for w in vanished {
            let _ = self.close_window(w);
        }

        self.attach_again(added_since);
        // Outputs may have changed since the snapshot, and with them every size. The events for
        // that come from the comparison with `before`.
        self.finish_changes(&mut Vec::new());
        self.events_since(before, label, is_redo)
    }

    /// The windows that are not in `snapshot`, with what to give them back in it.
    fn opened_since(&self, snapshot: &WmSnapshot) -> Vec<(WindowId, Container)> {
        self.window_to_node
            .iter()
            .filter(|(w, _)| !snapshot.window_to_node.contains_key(w))
            .filter_map(|(&w, &nid)| {
                let mut c = self.containers.get(&nid)?.clone();
                c.floating = self.is_floating(nid);
                Some((w, c))
            })
            .collect()
    }

    /// Put the layout of `snapshot` in place of this one.
    fn take_layout(&mut self, snapshot: WmSnapshot) {
        // Preserve monotonic ID allocators so future nodes/workspaces never collide.
        self.next_output_id = self.next_output_id.max(snapshot.next_output_id);
        self.next_workspace_id = self.next_workspace_id.max(snapshot.next_workspace_id);
        self.next_node_id = self.next_node_id.max(snapshot.next_node_id);
        self.next_window_id = self.next_window_id.max(snapshot.next_window_id);
        self.next_focus_seq = self.next_focus_seq.max(snapshot.next_focus_seq);

        // Undo is about the layout: it never turns a screen on or off.
        let live_power: BTreeMap<OutputId, bool> =
            self.outputs.iter().map(|(&id, o)| (id, o.power)).collect();
        self.outputs = snapshot.outputs;
        for (id, out) in &mut self.outputs {
            if let Some(&power) = live_power.get(id) {
                out.power = power;
            }
        }
        self.workspaces = snapshot.workspaces;
        // Nor does it make a window public again, or take back what an app said.
        let live: BTreeMap<WindowId, (Privacy, DecorationWish)> = (self.containers.values())
            .filter_map(|c| c.as_leaf())
            .map(|meta| (meta.window, (meta.private, meta.decoration)))
            .collect();
        self.containers = snapshot.containers;
        for meta in self
            .containers
            .values_mut()
            .filter_map(Container::as_leaf_mut)
        {
            if let Some(&now) = live.get(&meta.window) {
                (meta.private, meta.decoration) = now;
            }
        }
        self.window_to_node = snapshot.window_to_node;
        self.scratchpad = snapshot.scratchpad;
        self.focused_output = snapshot.focused_output;
        self.focused_node = snapshot.focused_node;
        self.inner_gap = snapshot.inner_gap;
        self.outer_gap = snapshot.outer_gap;
        self.side_gaps = snapshot.side_gaps;
        self.default_layout = snapshot.default_layout;
        self.active_binding_mode = snapshot.active_binding_mode;
        self.layer_effects = snapshot.layer_effects;
        self.workspace_transforms
            .retain(|ws, _| self.workspaces.contains_key(ws));
    }

    /// Re-attach windows opened since the checkpoint so they are never lost.
    fn attach_again(&mut self, opened: Vec<(WindowId, Container)>) {
        for (window, mut container) in opened {
            let Some(ws) = Some(container.workspace)
                .filter(|ws| self.workspaces.contains_key(ws))
                .or_else(|| self.active_workspace_id())
                .or_else(|| self.workspaces.keys().next().copied())
            else {
                continue;
            };
            let id = self.alloc_node_id();
            let has_place = container.floating && !container.floating_rect.is_empty();
            container.id = id;
            container.parent = None;
            container.workspace = ws;
            container.fullscreen = FullscreenMode::None;
            container.focus_seq = 0;
            self.containers.insert(id, container);
            self.window_to_node.insert(window, id);
            self.reset_size(id);
            if self.floats_at(id, ws) && has_place {
                self.add_floating(ws, id);
            } else if self.floats_at(id, ws) {
                self.float_on(ws, id, None);
            } else {
                self.add_tiling(ws, id);
            }
        }
    }

    /// Downstream configure, focus, workspace, and layout events for every change since `before`.
    fn events_since(&self, before: &WmSnapshot, label: &str, is_redo: bool) -> Vec<WmEvent> {
        let mut events = Vec::new();
        let mut changed_workspaces = BTreeSet::new();

        for (&oid, out) in &self.outputs {
            let prev_ws = before.outputs.get(&oid).map(|o| o.active_workspace);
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
