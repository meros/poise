//! How the WM asks a workspace's [`LayoutEngine`] about its tiled windows.

use crate::id::{NodeId, WorkspaceId};
use crate::layout::{EngineView, LayoutEngine};
use crate::state::WmState;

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
}
