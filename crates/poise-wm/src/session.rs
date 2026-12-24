//! The state that a new Poise takes over from the one before it (see `docs/LIVE_SWITCH.md`).
//!
//! It holds the tree with what was set on its workspaces and windows. Other settings come from the
//! config that the new Poise read, and from the backend for what commands changed since. Outputs
//! are matched by name, because their ids belong to one process. Windows keep their ids; their
//! containers stay empty until the apps are connected again ([`WmState::return_window`]).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::id::{NodeId, OutputId, WindowId, WorkspaceId};
use crate::state::{WmEvent, WmState};
use crate::tree::{Container, ContainerKind, Workspace};
use crate::workspace_transform::WorkspaceTransform;

/// Raise this when an older Poise could misread a session of this one. Poise ignores sessions with
/// another number and lays the windows out as if they were new.
pub const SESSION_FORMAT: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionOutput {
    pub id: OutputId,
    pub name: String,
    pub active_workspace: WorkspaceId,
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
    #[serde(default)]
    pub workspace_home: BTreeMap<WorkspaceId, String>,
    #[serde(default)]
    pub output_last_active: BTreeMap<String, WorkspaceId>,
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
                })
                .collect(),
            workspaces: self.workspaces.clone(),
            containers: self.containers_in_reach(),
            scratchpad: self.scratchpad.clone(),
            focused_output: self.focused_output,
            focused_node: self.focused_node,
            previous_workspace: self.previous_workspace.clone(),
            workspace_home: self.workspace_home.clone(),
            output_last_active: self.output_last_active.clone(),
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
        let by_name: BTreeMap<String, OutputId> = self
            .outputs
            .values()
            .map(|o| (o.name.clone(), o.id))
            .collect();
        let now: BTreeMap<OutputId, OutputId> = session
            .outputs
            .iter()
            .filter_map(|o| Some((o.id, *by_name.get(&o.name)?)))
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
        self.workspace_home = session.workspace_home;
        self.output_last_active = session.output_last_active;
        self.previous_workspace = session.previous_workspace;
        self.previous_workspace_id = None;
        self.take_transforms(session.workspace_transforms);

        for old in &session.outputs {
            if let Some(output) = now.get(&old.id).and_then(|id| self.outputs.get_mut(id)) {
                output.active_workspace = old.active_workspace;
            } else {
                self.output_last_active
                    .insert(old.name.clone(), old.active_workspace);
            }
        }
        for (id, workspace) in &mut self.workspaces {
            // A workspace waits for its home output only if that was missing in the session; an
            // entry for an output that was there is left as it was, and moves nothing.
            let home = self
                .workspace_home
                .get(id)
                .filter(|n| !session.outputs.iter().any(|o| &o.name == *n))
                .and_then(|n| by_name.get(n));
            let old = workspace.output;
            let stays = old.and_then(|o| now.get(&o));
            workspace.output = home.or(stays).copied();
            if home.is_some() {
                self.workspace_home.remove(id);
            } else if workspace.output.is_none() && !workspace.kind.is_agent() {
                workspace.output = fallback;
                let name = session.outputs.iter().find(|o| Some(o.id) == old);
                if let Some(output) = name {
                    self.workspace_home
                        .entry(*id)
                        .or_insert_with(|| output.name.clone());
                }
            }
        }
        // An output that was not there before shows what it showed last.
        for output in self.outputs.values_mut() {
            if session.outputs.iter().any(|o| o.name == output.name) {
                continue;
            }
            let shown = self.output_last_active.remove(&output.name);
            let here = shown.filter(|w| {
                self.workspaces
                    .get(w)
                    .is_some_and(|w| w.output == Some(output.id))
            });
            if let Some(workspace) = here {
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
        if new_title {
            vec![WmEvent::WindowTitleChanged { window }]
        } else {
            Vec::new()
        }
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
