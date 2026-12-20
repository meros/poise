//! Semantic desktop snapshot types exposed over `POISE_AI_SOCK` and MCP resources.

use std::collections::BTreeMap;

use poise_math::{Rect, Size};
use poise_wm::{
    AgentAnnotation, HistoryEntrySummary, LayoutEngineKind, LayoutMode, OutputId, WindowId,
    WmState, WorkspaceId,
};
use serde::{Deserialize, Serialize};

use crate::focus_guard::FocusGuardStatus;

/// Semantic view of a physical or virtual output.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SemanticOutput {
    pub id: u64,
    pub name: String,
    pub make: String,
    pub model: String,
    pub rect: Rect,
    pub usable_area: Rect,
    pub scale: f32,
    pub refresh_mhz: i32,
    pub power: bool,
    pub active_workspace: String,
    pub active_workspace_id: u64,
    pub focused: bool,
}

/// Semantic view of a workspace.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SemanticWorkspace {
    pub id: u64,
    pub name: String,
    pub num: Option<i32>,
    pub output: Option<String>,
    /// `"user"` or `"agent"`.
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logical_size: Option<Size>,
    pub layout: String,
    pub layout_engine: LayoutEngineKind,
    pub focused: bool,
    pub focused_window: Option<u64>,
    pub window_ids: Vec<u64>,
}

/// Semantic view of a managed window (including buffer status and AI annotations).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SemanticWindow {
    pub id: u64,
    pub node_id: u64,
    pub app_id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<i32>,
    pub rect: Rect,
    pub floating: bool,
    pub fullscreen: bool,
    pub sticky: bool,
    pub focused: bool,
    pub visible: bool,
    pub marks: Vec<String>,
    pub workspace_id: u64,
    pub workspace: String,
    pub has_buffer: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub buffer_size: Option<(u32, u32)>,
    #[serde(default)]
    pub annotations: AgentAnnotation,
}

/// Semantic view of a `zwlr-layer-shell-v1` surface.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SemanticLayerSurface {
    pub id: u64,
    pub namespace: String,
    pub layer: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    pub rect: Rect,
    pub anchor: Vec<String>,
    pub exclusive_zone: i32,
    pub interactivity: String,
    pub mapped: bool,
}

/// Undo/redo journal metadata included in desktop snapshots and `poise://desktop/history`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistorySummary {
    pub undo_depth: usize,
    pub redo_depth: usize,
    pub capacity: usize,
    pub undo_entries: Vec<HistoryEntrySummary>,
    pub redo_entries: Vec<HistoryEntrySummary>,
}

/// Complete semantic desktop snapshot suitable for LLM/agent reasoning.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SemanticDesktopSnapshot {
    pub outputs: Vec<SemanticOutput>,
    pub workspaces: Vec<SemanticWorkspace>,
    pub windows: Vec<SemanticWindow>,
    pub layer_surfaces: Vec<SemanticLayerSurface>,
    pub focused_output: Option<String>,
    pub focused_window: Option<u64>,
    pub active_workspace: Option<String>,
    pub composition_mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pip_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peek_workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peek_style: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_label: Option<String>,
    pub session_locked: bool,
    pub inner_gap: f32,
    pub outer_gap: f32,
    pub history: HistorySummary,
    #[serde(default)]
    pub focus_guard: FocusGuardStatus,
    #[serde(default)]
    pub pending_approvals: usize,
}

/// Runtime-only backend state combined with `WmState` to construct a `SemanticDesktopSnapshot`.
#[derive(Debug, Clone, Default)]
pub struct RuntimeDesktopInfo {
    /// Latest committed or frozen buffer dimensions per window, if any buffer exists.
    pub window_buffers: BTreeMap<WindowId, (u32, u32)>,
    pub layer_surfaces: Vec<SemanticLayerSurface>,
    pub composition_mode: String,
    pub pip_window: Option<WindowId>,
    pub peek_workspace: Option<String>,
    pub peek_style: Option<String>,
    pub preview_label: Option<String>,
    pub session_locked: bool,
    pub now_ms: u64,
    pub pending_approvals: usize,
    pub focus_guard: FocusGuardStatus,
}

/// Extract a [`HistorySummary`] directly from [`WmState`].
#[must_use]
pub fn build_history_summary(wm: &WmState) -> HistorySummary {
    HistorySummary {
        undo_depth: wm.history.undo_depth(),
        redo_depth: wm.history.redo_depth(),
        capacity: wm.history.capacity(),
        undo_entries: wm.history.undo_entries(),
        redo_entries: wm.history.redo_entries(),
    }
}

/// Build a deterministic [`SemanticDesktopSnapshot`] from pure `WmState` + backend runtime info.
#[must_use]
pub fn build_semantic_snapshot(
    wm: &WmState,
    runtime: &RuntimeDesktopInfo,
) -> SemanticDesktopSnapshot {
    let focused_output_id: Option<OutputId> = wm.focused_output;
    let focused_window_id: Option<WindowId> = wm.focused_window();
    let active_ws_id: Option<WorkspaceId> = wm.active_workspace_id();

    let outputs: Vec<SemanticOutput> = wm
        .outputs
        .values()
        .map(|o| {
            let active_ws_name = wm
                .workspaces
                .get(&o.active_workspace)
                .map_or_else(|| o.active_workspace.0.to_string(), |w| w.name.clone());
            SemanticOutput {
                id: o.id.0,
                name: o.name.clone(),
                make: o.make.clone(),
                model: o.model.clone(),
                rect: o.rect,
                usable_area: o.usable_area,
                scale: o.scale,
                refresh_mhz: o.refresh_mhz,
                power: o.power,
                active_workspace: active_ws_name,
                active_workspace_id: o.active_workspace.0,
                focused: focused_output_id == Some(o.id),
            }
        })
        .collect();

    let mut windows_by_ws: BTreeMap<WorkspaceId, Vec<u64>> = BTreeMap::new();
    let mut windows: Vec<SemanticWindow> = Vec::with_capacity(wm.window_to_node.len());

    for (&win_id, &node_id) in &wm.window_to_node {
        let Some(container) = wm.containers.get(&node_id) else {
            continue;
        };
        let Some(meta) = container.as_leaf() else {
            continue;
        };
        let ws_id = container.workspace;
        let ws_name = wm
            .workspaces
            .get(&ws_id)
            .map_or_else(|| ws_id.0.to_string(), |w| w.name.clone());
        windows_by_ws.entry(ws_id).or_default().push(win_id.0);

        let buffer_size = runtime.window_buffers.get(&win_id).copied();
        windows.push(SemanticWindow {
            id: win_id.0,
            node_id: node_id.0,
            app_id: meta.app_id.clone(),
            title: meta.title.clone(),
            title_format: meta.title_format.clone(),
            pid: meta.pid,
            rect: container.rect,
            floating: wm.is_floating(node_id),
            fullscreen: container.fullscreen.is_fullscreen(),
            sticky: container.sticky,
            focused: focused_window_id == Some(win_id),
            visible: wm.is_window_visible(win_id),
            marks: container.marks.clone(),
            workspace_id: ws_id.0,
            workspace: ws_name,
            has_buffer: buffer_size.is_some(),
            buffer_size,
            annotations: meta.annotation.clone(),
        });
    }

    let workspaces: Vec<SemanticWorkspace> = wm
        .workspaces
        .values()
        .map(|ws| {
            let output_name = ws
                .output
                .and_then(|oid| wm.outputs.get(&oid))
                .map(|o| o.name.clone());
            let root_layout = wm
                .containers
                .get(&ws.root)
                .and_then(|c| c.layout_mode())
                .unwrap_or(LayoutMode::SplitH)
                .sway_name()
                .to_string();
            let ws_focused_window = wm
                .focus_inactive_window(ws.root)
                .and_then(|node| wm.containers.get(&node)?.as_leaf())
                .map(|m| m.window.0);
            SemanticWorkspace {
                id: ws.id.0,
                name: ws.name.clone(),
                num: ws.num,
                output: output_name,
                kind: ws.kind.as_str().to_string(),
                owner: ws.kind.owner().map(ToOwned::to_owned),
                logical_size: ws.kind.logical_size(),
                layout: root_layout,
                layout_engine: ws.layout_engine,
                focused: active_ws_id == Some(ws.id),
                focused_window: ws_focused_window,
                window_ids: windows_by_ws.remove(&ws.id).unwrap_or_default(),
            }
        })
        .collect();

    let focused_output = focused_output_id
        .and_then(|oid| wm.outputs.get(&oid))
        .map(|o| o.name.clone());
    let active_workspace = active_ws_id
        .and_then(|wid| wm.workspaces.get(&wid))
        .map(|w| w.name.clone());

    let composition_mode = if runtime.composition_mode.is_empty() {
        "normal".to_string()
    } else {
        runtime.composition_mode.clone()
    };

    SemanticDesktopSnapshot {
        outputs,
        workspaces,
        windows,
        layer_surfaces: runtime.layer_surfaces.clone(),
        focused_output,
        focused_window: focused_window_id.map(WindowId::raw),
        active_workspace,
        composition_mode,
        pip_window: runtime.pip_window.map(WindowId::raw),
        peek_workspace: runtime.peek_workspace.clone(),
        peek_style: runtime.peek_style.clone(),
        preview_label: runtime.preview_label.clone(),
        session_locked: runtime.session_locked,
        inner_gap: wm.inner_gap,
        outer_gap: wm.outer_gap,
        history: build_history_summary(wm),
        focus_guard: runtime.focus_guard.clone(),
        pending_approvals: runtime.pending_approvals,
    }
}
