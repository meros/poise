//! How the WM asks a workspace's [`LayoutEngine`] about its tiled windows.

use crate::command::CommandError;
use crate::id::{NodeId, WorkspaceId};
use crate::layout::{EngineCommand, EngineView, LayoutEngine};
use crate::state::{WmEvent, WmState};

impl WmState {
    /// The tiled windows of `ws` in tree pre-order: what an engine places.
    pub(crate) fn engine_windows(&self, ws: WorkspaceId) -> Vec<NodeId> {
        self.root_of(ws).map_or_else(Vec::new, |root| {
            self.subtree(root)
                .into_iter()
                .filter(|n| self.is_window(*n))
                .collect()
        })
    }

    /// Ask the engine of `ws` something. `None` when there is no such workspace.
    pub(crate) fn ask_engine<R>(
        &self,
        ws: WorkspaceId,
        f: impl FnOnce(&dyn LayoutEngine, &EngineView<'_>) -> R,
    ) -> Option<R> {
        let windows = self.engine_windows(ws);
        let workspace = self.workspaces.get(&ws)?;
        let view = EngineView {
            workspace,
            windows: &windows,
            focused: self.focused_node.filter(|n| windows.contains(n)),
            containers: &self.containers,
        };
        Some(f(
            workspace.engine_state.engine(workspace.layout_engine),
            &view,
        ))
    }

    /// Let the engine of `ws` change its state. While `f` runs, `view.workspace.engine_state` is
    /// empty: the engine's state is the `&mut dyn LayoutEngine` itself.
    pub(crate) fn with_engine<R>(
        &mut self,
        ws: WorkspaceId,
        f: impl FnOnce(&mut dyn LayoutEngine, &EngineView<'_>) -> R,
    ) -> Option<R> {
        let windows = self.engine_windows(ws);
        let workspace = self.workspaces.get_mut(&ws)?;
        let kind = workspace.layout_engine;
        let mut state = std::mem::take(&mut workspace.engine_state);
        let result = {
            let view = EngineView {
                workspace: &self.workspaces[&ws],
                windows: &windows,
                focused: self.focused_node.filter(|n| windows.contains(n)),
                containers: &self.containers,
            };
            f(state.engine_mut(kind), &view)
        };
        if let Some(workspace) = self.workspaces.get_mut(&ws) {
            workspace.engine_state = state;
        }
        Some(result)
    }

    /// `poise_layout ...` on the focused workspace.
    pub(crate) fn engine_command(
        &mut self,
        cmd: &EngineCommand,
        events: &mut Vec<WmEvent>,
    ) -> Result<(), CommandError> {
        let ws = self
            .active_workspace_id()
            .ok_or_else(|| CommandError::failed("No workspace is focused"))?;
        let outcome = self
            .with_engine(ws, |engine, view| engine.command(view, cmd))
            .unwrap_or_else(|| Err("No workspace is focused".into()))
            .map_err(CommandError::failed)?;
        if outcome.relayout {
            self.mark_dirty(ws);
        }
        if let Some(id) = outcome.focus {
            self.set_focus(id, events);
        }
        Ok(())
    }

    /// Tell the engine of the workspace of the focused tiled window that it has the focus.
    pub(crate) fn engine_focus_changed(&mut self) {
        let Some(id) = self
            .focused_node
            .filter(|id| self.is_window(*id) && !self.is_floating(*id))
        else {
            return;
        };
        let Some(ws) = self.workspace_of(id) else {
            return;
        };
        if self.is_flat(ws) {
            self.with_engine(ws, |engine, view| engine.focus_changed(view, id));
        }
    }
}
