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
use crate::workspace_transform::WorkspaceTransform;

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
    fn output_ref(&self) -> OutputRef {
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
    /// The client that set them (`workspace_transform`) lives on and may take them back later.
    #[serde(default)]
    pub workspace_transforms: BTreeMap<WorkspaceId, WorkspaceTransform>,
}

impl WmState {
    /// What the next Poise needs to show the same windows in the same places.
    #[must_use]
    pub fn session(&self) -> WmSession {
        WmSession {
            next_workspace_id: self.next_workspace_id_raw(),
            next_node_id: self.next_node_id_raw(),
            next_window_id: self.next_window_id_raw(),
            next_focus_seq: self.next_focus_seq,
            outputs: self
                .outputs
                .values()
                .map(|o| SessionOutput {
                    id: o.id,
                    name: o.name.clone(),
                    active_workspace: o.active_workspace,
                    monitor: o.output_ref().monitor,
                })
                .collect(),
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
            workspace_transforms: self
                .workspace_transforms
                .iter()
                .filter(|(_, t)| t.active || t.staged.is_some())
                .map(|(id, t)| (*id, *t))
                .collect(),
        }
    }

    /// The containers. One that the pointer holds over something fullscreen is where it last was in
    /// sight: nobody holds it any more once they are read.
    fn containers_in_reach(&self) -> BTreeMap<NodeId, Container> {
        let mut containers = self.containers.clone();
        if let Some((held, rect)) = self.held_in_reach()
            && let Some(c) = containers.get_mut(&held)
        {
            c.floating_rect = rect;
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
        next.repair_fullscreen();
        let mut events = Vec::new();
        let outputs: Vec<OutputId> = next.outputs.keys().copied().collect();
        for output in outputs {
            next.ensure_output_has_active_workspace(output, &mut events);
        }
        let workspaces: Vec<WorkspaceId> = next.workspaces.keys().copied().collect();
        for workspace in workspaces {
            next.mark_dirty(workspace);
        }
        next.finish_changes(&mut events);
        next.check_invariants()?;

        let history = std::mem::take(&mut self.history);
        *self = next;
        self.history = history;
        events.push(WmEvent::FocusChanged {
            window: self.focused_window(),
        });
        Ok(events)
    }

    fn take_session(&mut self, session: WmSession) {
        let now: BTreeMap<OutputId, OutputId> = session
            .outputs
            .iter()
            .filter_map(|old| {
                let old_ref = old.output_ref();
                let same = self
                    .outputs
                    .values()
                    .find(|o| o.output_ref().may_be(&old_ref))?;
                Some((old.id, same.id))
            })
            .collect();
        let fallback = session
            .focused_output
            .and_then(|o| now.get(&o).copied())
            .or_else(|| self.outputs.keys().next().copied());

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
        self.take_transforms(session.workspace_transforms);

        for old in &session.outputs {
            if let Some(output) = now.get(&old.id).and_then(|id| self.outputs.get_mut(id)) {
                output.active_workspace = old.active_workspace;
            } else {
                self.output_last_active
                    .insert(old.output_ref(), old.active_workspace);
            }
        }
        let mut gone = Vec::new();
        for (id, workspace) in &mut self.workspaces {
            let old = workspace.output;
            workspace.output = old.and_then(|o| now.get(&o).copied());
            if workspace.output.is_none() {
                workspace.output = fallback;
                let output = session.outputs.iter().find(|o| Some(o.id) == old);
                gone.extend(output.map(|o| (*id, o.output_ref())));
            }
        }
        for (id, output) in gone {
            self.remember_home(id, output);
        }
        // An output that was not there before gets the workspaces that waited for it, and shows
        // what it showed last. One that was there moves nothing.
        let came: Vec<(OutputId, OutputRef)> = self
            .outputs
            .values()
            .filter(|o| !now.values().any(|id| *id == o.id))
            .map(|o| (o.id, Output::output_ref(o)))
            .collect();
        for (output, monitor) in came {
            self.recognise_monitor(&monitor);
            let returning: Vec<WorkspaceId> = self
                .workspaces
                .keys()
                .copied()
                .filter(|id| self.belongs_on(*id, &monitor))
                .collect();
            for id in returning {
                if let Some(workspace) = self.workspaces.get_mut(&id) {
                    workspace.output = Some(output);
                }
                self.forget_reached_home(id, &monitor);
            }
            let shown = self.take_last_active(&monitor).filter(|w| {
                let shown = self.workspaces.get(w);
                shown.is_some_and(|w| w.output == Some(output))
            });
            if let Some(workspace) = shown
                && let Some(output) = self.outputs.get_mut(&output)
            {
                output.active_workspace = workspace;
            }
        }
        let workspaces = &self.workspaces;
        self.workspace_home
            .retain(|w, _| workspaces.contains_key(w));
        self.output_last_active
            .retain(|_, w| workspaces.contains_key(w));
        self.focused_output = fallback;
        self.focused_node = session.focused_node;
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
