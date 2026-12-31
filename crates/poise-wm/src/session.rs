//! The state that a new Poise takes over from the one before it (see `docs/LIVE_SWITCH.md`).
//!
//! It holds the tree with what was set on its workspaces and windows. Other settings come from the
//! config that the new Poise read, and from the backend for what commands changed since. Outputs
//! are matched by port and monitor, because their ids belong to one process. Windows keep their
//! ids; their containers stay empty until the apps are connected again
//! ([`WmState::return_window`]).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::homes::OutputRef;
use crate::id::{NodeId, OutputId, WindowId, WorkspaceId};
use crate::state::{WmEvent, WmState};
use crate::tree::{Container, ContainerKind, Output, Workspace};

/// Raise this when an older Poise could misread a session of this one. Poise ignores sessions with
/// another number and lays the windows out as if they were new.
pub const SESSION_FORMAT: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionOutput {
    pub id: OutputId,
    pub name: String,
    pub active_workspace: WorkspaceId,
    /// `make model serial`; an older Poise does not say.
    #[serde(default)]
    pub monitor: Option<String>,
}

impl SessionOutput {
    pub(crate) fn of(output: &Output) -> Self {
        Self {
            id: output.id,
            name: output.name.clone(),
            active_workspace: output.active_workspace,
            monitor: output.output_ref().monitor,
        }
    }

    pub(crate) fn output_ref(&self) -> OutputRef {
        OutputRef {
            port: self.name.clone(),
            monitor: self.monitor.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WmSession {
    pub next_workspace_id: u64,
    pub next_node_id: u64,
    pub next_window_id: u64,
    pub next_focus_seq: u64,
    pub outputs: Vec<SessionOutput>,
    pub workspaces: BTreeMap<WorkspaceId, Workspace>,
    pub containers: BTreeMap<NodeId, Container>,
    pub scratchpad: Vec<NodeId>,
    pub focused_output: Option<OutputId>,
    pub focused_node: Option<NodeId>,
    #[serde(default)]
    pub previous_workspace: Option<String>,
    /// The port of the first of `homes`, for an older Poise.
    #[serde(default)]
    pub workspace_home: BTreeMap<WorkspaceId, String>,
    /// `last_active` by port, for an older Poise.
    #[serde(default)]
    pub output_last_active: BTreeMap<String, WorkspaceId>,
    /// `None`: an older Poise wrote this.
    #[serde(default)]
    pub homes: Option<BTreeMap<WorkspaceId, Vec<OutputRef>>>,
    #[serde(default)]
    pub last_active: Option<Vec<(OutputRef, WorkspaceId)>>,
    #[serde(default)]
    pub pins: crate::pins::Pins,
    /// The last used one first. An older Poise does not say.
    #[serde(default)]
    pub recent_windows: Vec<WindowId>,
}

impl WmState {
    /// What the next Poise needs to show the same windows in the same places.
    #[must_use]
    pub fn session(&self) -> WmSession {
        if self.containers.keys().any(|id| self.is_in_hand(*id)) {
            // Nobody holds it any more once this is read.
            let mut landed = self.clone_without_history();
            landed.finish_changes(&mut Vec::new());
            return landed.session();
        }
        WmSession {
            next_workspace_id: self.next_workspace_id_raw(),
            next_node_id: self.next_node_id_raw(),
            next_window_id: self.next_window_id_raw(),
            next_focus_seq: self.next_focus_seq,
            outputs: self.outputs.values().map(SessionOutput::of).collect(),
            workspaces: self.workspaces.clone(),
            containers: self.containers_in_reach(),
            scratchpad: self.scratchpad.clone(),
            focused_output: self.focused_output,
            focused_node: self.focused_node,
            previous_workspace: self.previous_workspace.clone(),
            workspace_home: self
                .workspace_home
                .iter()
                .filter_map(|(id, homes)| Some((*id, homes.first()?.port.clone())))
                .collect(),
            output_last_active: self
                .output_last_active
                .iter()
                .map(|(output, id)| (output.port.clone(), *id))
                .collect(),
            homes: Some(self.workspace_home.clone()),
            last_active: Some(
                self.output_last_active
                    .iter()
                    .map(|(output, id)| (output.clone(), *id))
                    .collect(),
            ),
            pins: self.pins.clone(),
            recent_windows: self.recent_for_session(),
        }
    }

    /// The containers. One that the pointer holds over something fullscreen is where it last was in
    /// sight: nobody holds it any more once they are read. In a session a floating one has its place
    /// with its border, as builds from before the title bars know it ([`Self::take_session`]).
    fn containers_in_reach(&self) -> BTreeMap<NodeId, Container> {
        let mut containers = self.containers.clone();
        if let Some((held, rect)) = self.held_in_reach()
            && let Some(c) = containers.get_mut(&held)
        {
            c.floating_rect = rect;
        }
        for c in containers.values_mut().filter(|c| c.floating) {
            c.floating_rect = c.floating_rect.expand(self.floating_frame(c.id).0);
        }
        containers
    }

    /// Replace the tree with that of `session`, on the outputs that are there now. Workspaces whose
    /// output is missing wait for it on another one, as after an unplug.
    ///
    /// # Errors
    /// The session does not fit together. Nothing has changed then.
    pub fn restore_session(&mut self, session: WmSession) -> Result<Vec<WmEvent>, String> {
        check_links(&session)?;
        let mut next = self.clone_without_history();
        next.take_session(session);
        let mut events = Vec::new();
        next.finish_restored(&mut events);
        next.check_invariants()?;

        let history = std::mem::take(&mut self.history);
        *self = next;
        self.history = history;
        events.push(WmEvent::FocusChanged {
            window: self.focused_window(),
        });
        Ok(events)
    }

    /// Every output shows a workspace, and every workspace is laid out again.
    pub(crate) fn finish_restored(&mut self, events: &mut Vec<WmEvent>) {
        let outputs: Vec<OutputId> = self.outputs.keys().copied().collect();
        for output in outputs {
            self.ensure_output_has_active_workspace(output, events);
        }
        let workspaces: Vec<WorkspaceId> = self.workspaces.keys().copied().collect();
        for workspace in workspaces {
            self.mark_dirty(workspace);
        }
        self.finish_changes(events);
    }

    fn take_session(&mut self, session: WmSession) {
        self.raise_ids(
            session.next_workspace_id,
            session.next_node_id,
            session.next_window_id,
        );
        self.next_focus_seq = self.next_focus_seq.max(session.next_focus_seq);
        self.workspaces = session.workspaces;
        self.containers = session.containers;
        self.scratchpad = session.scratchpad;
        self.window_to_node = self
            .containers
            .values()
            .filter_map(|c| Some((c.as_leaf()?.window, c.id)))
            .collect();
        let floating = self.containers.values().filter(|c| c.floating);
        let borders: Vec<(NodeId, f32)> = floating
            .map(|c| (c.id, self.floating_frame(c.id).0))
            .collect();
        for (id, border) in borders {
            if let Some(c) = self.containers.get_mut(&id) {
                c.floating_rect = c.floating_rect.inset(border);
            }
        }
        self.workspace_home = session.homes.unwrap_or_else(|| {
            let ports = session.workspace_home.into_iter();
            ports
                .map(|(id, p)| (id, vec![OutputRef::port(p)]))
                .collect()
        });
        self.output_last_active = match session.last_active {
            Some(last) => last.into_iter().collect(),
            None => {
                let ports = session.output_last_active.into_iter();
                ports.map(|(p, id)| (OutputRef::port(p), id)).collect()
            }
        };
        self.previous_workspace = session.previous_workspace;
        self.previous_workspace_id = None;
        self.pins = session.pins;
        let recent = session.recent_windows.into_iter();
        let there = recent.filter(|w| self.window_to_node.contains_key(w));
        self.recent = crate::recent::Recent::new(there);

        self.focused_output = session.focused_output;
        self.focused_node = session.focused_node;
        self.settle_on_outputs(&session.outputs, &BTreeMap::new());
        self.repair_fullscreen();
    }

    /// The app of a restored window is connected again. The window keeps its place, so rules that
    /// match it now are not run: they ran when it opened.
    pub fn return_window(
        &mut self,
        window: WindowId,
        title: String,
        app_id: String,
        pid: Option<i32>,
    ) -> Vec<WmEvent> {
        let Some(meta) = self
            .window_to_node
            .get(&window)
            .and_then(|n| self.containers.get_mut(n))
            .and_then(Container::as_leaf_mut)
        else {
            return Vec::new();
        };
        let new_title = meta.title != title;
        meta.title = title;
        meta.app_id = app_id;
        meta.pid = pid;
        self.skip_matching_rules(window);
        let mut events = Vec::new();
        if new_title {
            events.push(WmEvent::WindowTitleChanged { window });
        }
        // What its app asks for is known only now, and with it the frame.
        self.finish_changes(&mut events);
        events
    }
}

/// Every id in `session` names something, and each container is in one place.
fn check_links(session: &WmSession) -> Result<(), String> {
    let mut seen = BTreeSet::new();
    let mut windows = BTreeSet::new();
    let mut todo = Vec::new();
    for (id, workspace) in &session.workspaces {
        if workspace.id != *id || id.raw() >= session.next_workspace_id {
            return Err(format!("{id}: wrong id"));
        }
        todo.push((workspace.root, None, *id));
        todo.extend(workspace.floating.iter().map(|n| (*n, None, *id)));
    }
    for id in &session.scratchpad {
        let container = session.containers.get(id);
        let container = container.ok_or_else(|| format!("{id} is missing"))?;
        if !todo.iter().any(|(n, ..)| n == id) {
            todo.push((*id, None, container.workspace));
        }
    }
    while let Some((id, parent, workspace)) = todo.pop() {
        if !seen.insert(id) {
            return Err(format!("{id} is in two places"));
        }
        let container = session.containers.get(&id);
        let container = container.ok_or_else(|| format!("{id} is missing"))?;
        let fits = container.id == id
            && id.raw() < session.next_node_id
            && container.parent == parent
            && container.workspace == workspace
            && session.workspaces.contains_key(&workspace);
        if !fits {
            return Err(format!("{id} has wrong links"));
        }
        match &container.kind {
            ContainerKind::Branch { children, .. } => {
                todo.extend(children.iter().map(|c| (*c, Some(id), workspace)));
            }
            ContainerKind::Leaf(meta) => {
                if !windows.insert(meta.window) || meta.window.raw() >= session.next_window_id {
                    return Err(format!("{}: wrong id", meta.window));
                }
            }
        }
    }
    if seen.len() != session.containers.len() {
        return Err("a container is nowhere".into());
    }
    let focus_exists = session.focused_node.is_none_or(|n| seen.contains(&n));
    focus_exists
        .then_some(())
        .ok_or_else(|| "the focus is nowhere".into())
}
