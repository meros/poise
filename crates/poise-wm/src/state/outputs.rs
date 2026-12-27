//! Outputs come, change and go, and each always shows one workspace.

use std::collections::{BTreeMap, BTreeSet};

use poise_math::{Point, Rect};

use super::WmState;
use super::event::WmEvent;
use crate::command::CommandError;
use crate::homes::OutputRef;
use crate::id::{OutputId, WorkspaceId};
use crate::session::SessionOutput;
use crate::tree::Output;
use crate::workspace_ops::OutputNames;

impl WmState {
    /// Add an output and assign it an initial workspace (creating workspace "1" or next number).
    pub fn add_output(
        &mut self,
        name: impl Into<String>,
        rect: Rect,
        scale: f32,
    ) -> (OutputId, Vec<WmEvent>) {
        self.add_output_detailed(name, "Poise", "Virtual", "", rect, scale, 60_000)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn add_output_detailed(
        &mut self,
        name: impl Into<String>,
        make: impl Into<String>,
        model: impl Into<String>,
        serial: impl Into<String>,
        rect: Rect,
        scale: f32,
        refresh_mhz: i32,
    ) -> (OutputId, Vec<WmEvent>) {
        let output_id = self.alloc_output_id();
        let events = self.add_output_as(
            output_id,
            name.into(),
            [make.into(), model.into(), serial.into()],
            rect,
            scale,
            refresh_mhz,
        );
        (output_id, events)
    }

    /// Add an output that the engine named. The WM's own ids (for tests, and the stand-in output
    /// while there is none) stay above it.
    pub(crate) fn add_output_as(
        &mut self,
        output_id: OutputId,
        name: String,
        [make, model, serial]: [String; 3],
        rect: Rect,
        scale: f32,
        refresh_mhz: i32,
    ) -> Vec<WmEvent> {
        let mut events = Vec::new();
        self.next_output_id = self.next_output_id.max(output_id.raw() + 1);
        if self.outputs.contains_key(&output_id) {
            return events;
        }
        self.disabled_outputs.retain(|d| d.name != name);
        let output = Output {
            id: output_id,
            name,
            make,
            model,
            serial,
            rect,
            usable_area: rect,
            scale: scale.clamp(0.25, 8.0),
            refresh_mhz,
            power: true,
            active_workspace: WorkspaceId(0),
            mode_size: (
                (rect.w * scale).round().max(1.0) as u32,
                (rect.h * scale).round().max(1.0) as u32,
            ),
            modes: Vec::new(),
            transform: crate::output::OutputTransform::Normal,
            adaptive_sync: false,
        };
        let monitor = output.output_ref();
        self.output_came(output, None, &mut events);
        if self.take_powered_off(&monitor)
            && let Some(output) = self.outputs.get_mut(&output_id)
        {
            output.power = false;
        }
        self.refresh_tiled_drag();
        events.push(WmEvent::OutputAdded(output_id));
        events
    }

    /// `output` is there now: the workspaces that belong on it go there, and it shows one of them,
    /// or a new one: `shows`, or else what it showed when it went away.
    fn output_came(
        &mut self,
        mut output: Output,
        shows: Option<WorkspaceId>,
        events: &mut Vec<WmEvent>,
    ) {
        let output_id = output.id;
        let names = OutputNames::new(&output.name, &output.make, &output.model, &output.serial);
        let monitor = output.output_ref();
        self.recognise_monitor(&monitor);

        // Sway semantics: workspaces evacuated from this output (or pinned to it via
        // `workspace <ws> output <name>`) move back; orphaned workspaces are adopted.
        let mut returning: Vec<WorkspaceId> = self
            .workspaces
            .values()
            .filter(|ws| {
                self.belongs_on(ws.id, &monitor)
                    || self.is_assigned_to_new_output(&ws.name, &names)
                    || ws.output.is_none_or(|o| o == output_id)
            })
            .map(|ws| ws.id)
            .collect();
        // A returning workspace that another output shows stays in view: the focused one (or
        // else the first) is shown here and keeps the focus, and any other stays where it is.
        // Hidden here, an empty one would be dropped, though sway keeps it.
        let shown = |ws: &WorkspaceId| self.outputs.values().any(|o| o.active_workspace == *ws);
        let focused = self
            .active_workspace_id()
            .filter(|ws| returning.contains(ws));
        let in_view = focused.or_else(|| returning.iter().copied().find(shown));
        returning.retain(|ws| Some(*ws) == in_view || !shown(ws));
        let last = self.take_last_active(&monitor);
        let remembered = shows.filter(|ws| returning.contains(ws)).or(last);
        output.active_workspace = match in_view.or(remembered.filter(|w| returning.contains(w))) {
            Some(ws) => ws,
            None => match returning.first() {
                Some(&ws) => ws,
                None => {
                    let ws_name = self.next_workspace_name(&names);
                    let ws = self.create_workspace_internal(ws_name, Some(output_id));
                    if let Some(w) = self.workspaces.get_mut(&ws) {
                        w.output = Some(output_id);
                    }
                    ws
                }
            },
        };
        self.outputs.insert(output_id, output);

        let mut previous_owners = BTreeSet::new();
        for &ws_id in &returning {
            if let Some(ws) = self.workspaces.get_mut(&ws_id) {
                if let Some(prev) = ws.output {
                    previous_owners.insert(prev);
                }
                ws.output = Some(output_id);
            }
            self.forget_reached_home(ws_id, &monitor);
        }
        for prev in previous_owners {
            if prev != output_id && self.outputs.contains_key(&prev) {
                self.ensure_output_has_active_workspace(prev, events);
            }
        }

        if focused.is_some()
            || self
                .focused_output
                .is_none_or(|o| !self.outputs.contains_key(&o))
        {
            self.focused_output = Some(output_id);
        }
        self.relayout_output(output_id, events);
        // Where the same workspace is still in view, whatever has the focus on it keeps it.
        if self.focused_node.and_then(|id| self.workspace_of(id)) != self.active_workspace_id() {
            self.sync_focus_to_active_workspace(events);
        }
    }

    /// Make sure `output_id`'s `active_workspace` actually lives on it, picking another of its
    /// workspaces or creating a fresh one (Sway never leaves an output without a workspace).
    pub(crate) fn ensure_output_has_active_workspace(
        &mut self,
        output_id: OutputId,
        events: &mut Vec<WmEvent>,
    ) {
        let Some(current) = self.outputs.get(&output_id).map(|o| o.active_workspace) else {
            return;
        };
        if self
            .workspaces
            .get(&current)
            .is_some_and(|ws| ws.output == Some(output_id))
        {
            return;
        }
        let replacement = self
            .workspaces
            .values()
            .filter(|ws| ws.output == Some(output_id))
            .min_by_key(|ws| (ws.num.unwrap_or(i32::MAX), ws.id))
            .map(|ws| ws.id);
        let ws_id = replacement.unwrap_or_else(|| {
            let ws_name = self.next_workspace_name_on(output_id);
            let ws = self.create_workspace_internal(ws_name, Some(output_id));
            if let Some(w) = self.workspaces.get_mut(&ws) {
                w.output = Some(output_id);
            }
            ws
        });
        if let Some(out) = self.outputs.get_mut(&output_id) {
            out.active_workspace = ws_id;
        }
        if let Some(t) = self.workspace_transforms.get_mut(&ws_id) {
            t.on_shown();
        }
        self.relayout_workspace(ws_id, events);
    }

    /// Lay out what a new place or size of `output_id` changes: the workspaces on it, and the
    /// container that covers all outputs, wherever its workspace is.
    fn relayout_output(&mut self, output_id: OutputId, events: &mut Vec<WmEvent>) {
        let spanning = self.global_fullscreen().and_then(|n| self.workspace_of(n));
        let ws_ids: Vec<WorkspaceId> = self
            .workspaces
            .values()
            .filter(|ws| ws.output == Some(output_id) || Some(ws.id) == spanning)
            .map(|ws| ws.id)
            .collect();
        for ws_id in ws_ids {
            self.relayout_workspace(ws_id, events);
        }
    }

    /// Resize an existing output (e.g. nested window resized or DRM mode change).
    pub fn resize_output(&mut self, output_id: OutputId, new_rect: Rect) -> Vec<WmEvent> {
        let mut events = Vec::new();
        if let Some(out) = self.outputs.get_mut(&output_id) {
            out.rect = new_rect;
            out.usable_area = new_rect;
        }
        self.relayout_output(output_id, &mut events);
        events
    }

    /// Update an output's logical geometry and fractional scale factor atomically.
    pub fn configure_output(
        &mut self,
        output_id: OutputId,
        new_rect: Rect,
        new_scale: f32,
        refresh_mhz: i32,
    ) -> Vec<WmEvent> {
        let mut events = Vec::new();
        if let Some(out) = self.outputs.get_mut(&output_id) {
            out.rect = new_rect;
            out.usable_area = new_rect;
            out.scale = new_scale.clamp(0.25, 8.0);
            out.refresh_mhz = refresh_mhz;
        }
        self.relayout_output(output_id, &mut events);
        events
    }

    /// Update an output's usable area (after `zwlr_layer_shell_v1` exclusive zones are reserved)
    /// and relayout all workspaces bound to that output.
    pub fn set_output_usable_area(
        &mut self,
        output_id: OutputId,
        usable_area: Rect,
    ) -> Vec<WmEvent> {
        let mut events = Vec::new();
        let changed = if let Some(out) = self.outputs.get_mut(&output_id) {
            let clamped = usable_area.intersection(out.rect).unwrap_or(out.rect);
            if out.usable_area.approx_eq(clamped, 0.25) {
                false
            } else {
                out.usable_area = clamped;
                true
            }
        } else {
            false
        };
        if !changed {
            return events;
        }
        let ws_ids: Vec<WorkspaceId> = self
            .workspaces
            .values()
            .filter(|ws| ws.output == Some(output_id))
            .map(|ws| ws.id)
            .collect();
        for ws_id in ws_ids {
            self.relayout_workspace(ws_id, &mut events);
        }
        events
    }

    /// Remove an output (unplug or `output <name> disable`), migrating its workspaces to the
    /// focused (or first) remaining output and remembering where they came from so they
    /// return when the output comes back.
    pub fn remove_output(&mut self, output_id: OutputId) -> Vec<WmEvent> {
        let mut events = Vec::new();
        let Some(removed) = self.outputs.remove(&output_id) else {
            return events;
        };
        let monitor = removed.output_ref();
        if !removed.power {
            self.output_powered_off.insert(monitor.clone());
        }
        let migrated: Vec<WorkspaceId> = self
            .workspaces
            .values()
            .filter(|ws| ws.output == Some(output_id))
            .map(|ws| ws.id)
            .collect();
        // What covers all outputs covers one less now, also from a workspace that stays.
        if let Some(spanning) = self
            .global_fullscreen()
            .and_then(|n| self.workspace_of(n))
            .filter(|ws| !migrated.contains(ws))
        {
            self.relayout_workspace(spanning, &mut events);
        }
        self.output_went(&monitor, removed.active_workspace, migrated, &mut events);
        self.refresh_tiled_drag();
        events.push(WmEvent::OutputRemoved(output_id));
        events
    }

    /// `monitor`, which showed `shown`, is gone: its `workspaces` go to another output, and wait
    /// there for it to come back.
    fn output_went(
        &mut self,
        monitor: &OutputRef,
        shown: WorkspaceId,
        workspaces: Vec<WorkspaceId>,
        events: &mut Vec<WmEvent>,
    ) {
        let had_focus = self
            .focused_output
            .is_none_or(|o| !self.outputs.contains_key(&o));
        let fallback = self
            .focused_output
            .filter(|_| !had_focus)
            .or_else(|| self.outputs.keys().next().copied());
        self.output_last_active.insert(monitor.clone(), shown);
        for ws_id in workspaces {
            self.remember_home(ws_id, monitor.clone());
            if let Some(ws) = self.workspaces.get_mut(&ws_id) {
                ws.output = fallback;
            }
            self.relayout_workspace(ws_id, events);
        }
        if had_focus {
            self.focused_output = fallback;
            self.sync_focus_to_active_workspace(events);
        }
    }

    /// The workspaces and the focus are those of an earlier time, when the outputs were `saved`.
    /// Put them on the outputs that are there now, as if the ones that are missing were unplugged
    /// after that time, and the new ones plugged in.
    ///
    /// A workspace whose output is not in `saved` is on one of now already. `showing` is what new
    /// outputs show, if that comes to them.
    pub(crate) fn settle_on_outputs(
        &mut self,
        saved: &[SessionOutput],
        showing: &BTreeMap<OutputId, WorkspaceId>,
    ) {
        let mut events = Vec::new();
        let mut came = std::mem::take(&mut self.outputs);
        let mut now: BTreeMap<OutputId, OutputId> = came.keys().map(|id| (*id, *id)).collect();
        for old in saved {
            now.remove(&old.id);
        }
        for old in saved {
            let old_ref = old.output_ref();
            let same = came.values().find(|o| o.output_ref().may_be(&old_ref));
            if let Some(mut output) = same.map(|o| o.id).and_then(|id| came.remove(&id)) {
                output.active_workspace = old.active_workspace;
                now.insert(old.id, output.id);
                self.outputs.insert(output.id, output);
            }
        }
        let mut waiting: BTreeMap<OutputId, Vec<WorkspaceId>> = BTreeMap::new();
        for ws in self.workspaces.values_mut() {
            let old = ws.output.take();
            ws.output = old.and_then(|o| now.get(&o).copied());
            if let (Some(old), None) = (old, ws.output) {
                waiting.entry(old).or_default().push(ws.id);
            }
        }
        self.focused_output = self.focused_output.and_then(|o| now.get(&o).copied());
        for old in saved.iter().filter(|o| !now.contains_key(&o.id)) {
            let workspaces = waiting.remove(&old.id).unwrap_or_default();
            self.output_went(
                &old.output_ref(),
                old.active_workspace,
                workspaces,
                &mut events,
            );
        }
        // An older Poise may have left one on no output.
        let fallback = self.focused_output;
        let fallback = fallback.or_else(|| self.outputs.keys().next().copied());
        for ws in self.workspaces.values_mut() {
            ws.output = ws.output.or(fallback);
        }
        for output in came.into_values() {
            let shows = showing.get(&output.id).copied();
            self.output_came(output, shows, &mut events);
        }
        let workspaces = &self.workspaces;
        self.workspace_home
            .retain(|w, _| workspaces.contains_key(w));
        self.output_last_active
            .retain(|_, w| workspaces.contains_key(w));
    }

    /// Find which output contains logical point `pos`, if any.
    #[must_use]
    pub fn output_at(&self, pos: Point) -> Option<OutputId> {
        self.outputs
            .values()
            .find(|o| o.rect.contains(pos))
            .map(|o| o.id)
    }

    /// Compute the bounding box covering all active outputs in logical coordinates.
    #[must_use]
    pub fn total_output_bounds(&self) -> Option<Rect> {
        let mut iter = self.outputs.values().map(|o| o.rect);
        let first = iter.next()?;
        let (mut min_x, mut min_y, mut max_x, mut max_y) =
            (first.x, first.y, first.right(), first.bottom());
        for r in iter {
            min_x = min_x.min(r.x);
            min_y = min_y.min(r.y);
            max_x = max_x.max(r.right());
            max_y = max_y.max(r.bottom());
        }
        Some(Rect::new(
            min_x,
            min_y,
            (max_x - min_x).max(0.0),
            (max_y - min_y).max(0.0),
        ))
    }

    #[must_use]
    pub fn find_output_by_name(&self, name: &str) -> Option<OutputId> {
        self.outputs
            .values()
            .find(|o| {
                o.name == name || format!("{} {} {}", o.make, o.model, o.serial).trim() == name
            })
            .map(|o| o.id)
    }

    /// Whether `target` is an output, one that is disabled too, or `*`.
    pub(super) fn check_output(&self, target: &str) -> Result<(), CommandError> {
        let disabled = |o: &poise_types::DisabledOutput| {
            o.name == target || format!("{} {} {}", o.make, o.model, o.serial) == target
        };
        if target == "*"
            || self.find_output_by_name(target).is_some()
            || self.disabled_outputs.iter().any(disabled)
        {
            return Ok(());
        }
        Err(CommandError::failed(format!(
            "There is no output '{target}'"
        )))
    }
}
