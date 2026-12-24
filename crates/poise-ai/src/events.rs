//! Reactive JSON-RPC 2.0 event stream types, topic subscriptions, and declarative wait filters.
//!
//! Strict dependency quarantine: pure Rust with ZERO Smithay, Wayland, DRM, or GPU dependencies.

use std::collections::BTreeSet;

use poise_wm::{WindowId, WmEvent, WmState};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::protocol::JSONRPC_VERSION;
use crate::snapshot::SemanticWindow;

/// JSON-RPC notification method pushed over `POISE_AI_SOCK` for live compositor events.
pub const AI_EVENT_NOTIFICATION_METHOD: &str = "poise.event";

/// Subscription topics supported by `ai.subscribe` / `poise.subscribe`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EventTopic {
    Window,
    Workspace,
    Focus,
    Layout,
    Annotation,
    Layer,
    Mode,
    Input,
    Overlay,
    Approval,
    Handoff,
}

impl EventTopic {
    pub const ALL: [Self; 11] = [
        Self::Window,
        Self::Workspace,
        Self::Focus,
        Self::Layout,
        Self::Annotation,
        Self::Layer,
        Self::Mode,
        Self::Input,
        Self::Overlay,
        Self::Approval,
        Self::Handoff,
    ];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Window => "window",
            Self::Workspace => "workspace",
            Self::Focus => "focus",
            Self::Layout => "layout",
            Self::Annotation => "annotation",
            Self::Layer => "layer",
            Self::Mode => "mode",
            Self::Input => "input",
            Self::Overlay => "overlay",
            Self::Approval => "approval",
            Self::Handoff => "handoff",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "window" | "windows" => Some(Self::Window),
            "workspace" | "workspaces" => Some(Self::Workspace),
            "focus" => Some(Self::Focus),
            "layout" => Some(Self::Layout),
            "annotation" | "annotations" => Some(Self::Annotation),
            "layer" | "layers" => Some(Self::Layer),
            "mode" | "modes" => Some(Self::Mode),
            "input" | "inputs" => Some(Self::Input),
            "overlay" | "overlays" | "callout" | "callouts" | "spotlight" | "walkthrough" => {
                Some(Self::Overlay)
            }
            "approval" | "approvals" | "focus_guard" | "focus-guard" => Some(Self::Approval),
            "handoff" | "handoffs" => Some(Self::Handoff),
            _ => None,
        }
    }

    /// Parse a list of topic strings (supporting `"*"` / `"all"` and treating an empty slice as all).
    pub fn parse_list(names: &[String]) -> Result<BTreeSet<Self>, String> {
        if names.is_empty() {
            return Ok(Self::ALL.into_iter().collect());
        }
        let mut out = BTreeSet::new();
        for name in names {
            let trimmed = name.trim();
            if trimmed == "*" || trimmed.eq_ignore_ascii_case("all") {
                out.extend(Self::ALL);
                continue;
            }
            let Some(topic) = Self::parse(trimmed) else {
                return Err(format!(
                    "unknown event topic `{trimmed}` (expected one of: window, workspace, focus, layout, annotation, layer, mode, input, overlay, approval, handoff, all)"
                ));
            };
            out.insert(topic);
        }
        Ok(out)
    }
}

/// Structured compositor event pushed to `POISE_AI_SOCK` subscribers and evaluated against
/// declarative `ai.wait_for_event` / `ai.wait_for_window` triggers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AiEvent {
    pub seq: u64,
    pub timestamp_ms: u64,
    pub topic: EventTopic,
    /// Dot-separated event kind (e.g. `"window.opened"`, `"window.updated"`, `"window.closed"`,
    /// `"window.moved"`, `"focus.changed"`, `"workspace.changed"`, `"workspace.created"`,
    /// `"workspace.destroyed"`, `"layout.changed"`, `"annotation.updated"`, `"layer.opened"`,
    /// `"layer.closed"`, `"layer.updated"`, `"mode.changed"`, `"input.injected"`).
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotation_status: Option<String>,
    #[serde(default)]
    pub payload: Value,
}

impl AiEvent {
    /// Wrap this event in a JSON-RPC 2.0 notification (`method: "poise.event"`).
    #[must_use]
    pub fn to_notification(&self) -> JsonRpcNotification {
        JsonRpcNotification {
            jsonrpc: JSONRPC_VERSION.to_string(),
            method: AI_EVENT_NOTIFICATION_METHOD.to_string(),
            params: json!(self),
        }
    }
}

/// JSON-RPC 2.0 server-pushed notification envelope (no `id` field).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsonRpcNotification {
    pub jsonrpc: String,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

/// Declarative filter predicate used by `ai.wait_for_event` and `ai.wait_for_window`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventFilter {
    #[serde(default)]
    pub topics: Vec<EventTopic>,
    #[serde(default)]
    pub event_kind: Option<String>,
    #[serde(default)]
    pub app_id: Option<String>,
    #[serde(default)]
    pub title_contains: Option<String>,
    #[serde(default)]
    pub workspace: Option<String>,
    #[serde(default)]
    pub annotation_status: Option<String>,
    #[serde(default)]
    pub window_id: Option<u64>,
}

impl EventFilter {
    /// Check whether a live [`AiEvent`] satisfies all non-empty predicates of this filter.
    #[must_use]
    pub fn matches_event(&self, event: &AiEvent) -> bool {
        if !self.topics.is_empty() && !self.topics.contains(&event.topic) {
            return false;
        }
        if let Some(kind) = &self.event_kind
            && event.kind != *kind
        {
            return false;
        }
        if let Some(wid) = self.window_id
            && event.window_id != Some(wid)
        {
            return false;
        }
        if let Some(app) = &self.app_id {
            let ok = event
                .app_id
                .as_deref()
                .is_some_and(|ea| ea == app || ea.contains(app.as_str()));
            if !ok {
                return false;
            }
        }
        if let Some(needle) = &self.title_contains {
            let ok = event
                .title
                .as_deref()
                .is_some_and(|et| et.contains(needle.as_str()));
            if !ok {
                return false;
            }
        }
        if let Some(ws) = &self.workspace
            && event.workspace.as_deref() != Some(ws.as_str())
        {
            return false;
        }
        if let Some(status) = &self.annotation_status
            && event.annotation_status.as_deref() != Some(status.as_str())
        {
            return false;
        }
        true
    }

    /// Check whether an existing [`SemanticWindow`] satisfies this filter (used when
    /// `include_existing: true` on `ai.wait_for_window` / `ai.wait_for_event`).
    #[must_use]
    pub fn matches_window(&self, win: &SemanticWindow) -> bool {
        if let Some(wid) = self.window_id
            && win.id != wid
        {
            return false;
        }
        if let Some(app) = &self.app_id
            && win.app_id != *app
            && !win.app_id.contains(app.as_str())
        {
            return false;
        }
        if let Some(needle) = &self.title_contains
            && !win.title.contains(needle.as_str())
        {
            return false;
        }
        if let Some(ws) = &self.workspace
            && win.workspace != *ws
        {
            return false;
        }
        if let Some(status) = &self.annotation_status
            && win.annotations.status.as_deref() != Some(status.as_str())
        {
            return false;
        }
        true
    }

    /// Check whether an [`AiEvent`] is eligible to unblock `ai.wait_for_window`.
    #[must_use]
    pub fn matches_window_wait_event(&self, event: &AiEvent) -> bool {
        let is_window_lifecycle = matches!(
            event.kind.as_str(),
            "window.opened" | "window.updated" | "window.moved"
        ) || (self.annotation_status.is_some()
            && event.kind == "annotation.updated");
        if !is_window_lifecycle {
            return false;
        }
        self.matches_event(event)
    }
}

/// Parameters for `ai.subscribe` / `poise.subscribe`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubscribeParams {
    #[serde(default)]
    pub topics: Vec<String>,
}

/// Result of `ai.subscribe` / `ai.unsubscribe`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubscribeResult {
    pub topics: Vec<EventTopic>,
}

/// Parameters for `ai.wait_for_event` / `poise.wait_for_event`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitForEventParams {
    #[serde(flatten)]
    pub filter: EventFilter,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub include_existing: bool,
}

/// Parameters for `ai.wait_for_window` / `poise.wait_for_window`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitForWindowParams {
    #[serde(default)]
    pub app_id: Option<String>,
    #[serde(default)]
    pub title_contains: Option<String>,
    #[serde(default)]
    pub workspace: Option<String>,
    #[serde(default)]
    pub annotation_status: Option<String>,
    #[serde(default)]
    pub event_kind: Option<String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub include_existing: bool,
}

impl WaitForWindowParams {
    #[must_use]
    pub fn to_filter(&self) -> EventFilter {
        EventFilter {
            topics: Vec::new(),
            event_kind: self.event_kind.clone(),
            app_id: self.app_id.clone(),
            title_contains: self.title_contains.clone(),
            workspace: self.workspace.clone(),
            annotation_status: self.annotation_status.clone(),
            window_id: None,
        }
    }
}

/// Result returned by `ai.wait_for_event` and `ai.wait_for_window`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WaitResult {
    pub matched: bool,
    pub timed_out: bool,
    pub from_existing: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<AiEvent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<SemanticWindow>,
}

fn window_fields(
    wm: &WmState,
    window: WindowId,
) -> (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
) {
    let Some(&node_id) = wm.window_to_node.get(&window) else {
        return (None, None, None, None);
    };
    let Some(container) = wm.containers.get(&node_id) else {
        return (None, None, None, None);
    };
    let ws_name = wm
        .workspaces
        .get(&container.workspace)
        .map(|w| w.name.clone());
    let Some(meta) = container.as_leaf() else {
        return (None, None, ws_name, None);
    };
    (
        Some(meta.app_id.clone()),
        Some(meta.title.clone()),
        ws_name,
        meta.annotation.status.clone(),
    )
}

/// Translate a Plane 1 [`WmEvent`] into an enriched [`AiEvent`] using current [`WmState`].
pub fn translate_wm_event(
    ev: &WmEvent,
    wm: &WmState,
    seq: &mut u64,
    timestamp_ms: u64,
) -> Option<AiEvent> {
    let mut next_seq = || {
        let s = *seq;
        *seq += 1;
        s
    };

    match ev {
        WmEvent::WindowOpened { window, workspace } => {
            let (app_id, title, ws_name, annotation_status) = window_fields(wm, *window);
            let ws_name = ws_name.or_else(|| wm.workspaces.get(workspace).map(|w| w.name.clone()));
            Some(AiEvent {
                seq: next_seq(),
                timestamp_ms,
                topic: EventTopic::Window,
                kind: "window.opened".to_string(),
                window_id: Some(window.raw()),
                app_id,
                title,
                workspace: ws_name.clone(),
                annotation_status,
                payload: json!({
                    "window_id": window.raw(),
                    "workspace_id": workspace.0,
                    "workspace": ws_name,
                }),
            })
        }
        WmEvent::WindowClosed { window, .. } => Some(AiEvent {
            seq: next_seq(),
            timestamp_ms,
            topic: EventTopic::Window,
            kind: "window.closed".to_string(),
            window_id: Some(window.raw()),
            app_id: None,
            title: None,
            workspace: None,
            annotation_status: None,
            payload: json!({ "window_id": window.raw() }),
        }),
        // Sway-IPC-only `window title` signal; `WindowMetadataChanged` carries it for agents.
        WmEvent::WindowTitleChanged { .. } => None,
        // Also for Sway IPC; `layout.changed` and `window.moved` tell agents.
        WmEvent::ContainerChanged { .. } => None,
        WmEvent::WindowMetadataChanged { window } => {
            let (app_id, title, ws_name, annotation_status) = window_fields(wm, *window);
            Some(AiEvent {
                seq: next_seq(),
                timestamp_ms,
                topic: EventTopic::Window,
                kind: "window.updated".to_string(),
                window_id: Some(window.raw()),
                app_id: app_id.clone(),
                title: title.clone(),
                workspace: ws_name,
                annotation_status,
                payload: json!({
                    "window_id": window.raw(),
                    "app_id": app_id,
                    "title": title,
                }),
            })
        }
        WmEvent::WindowMoved {
            window,
            from_workspace,
            to_workspace,
        } => {
            let (app_id, title, ws_name, annotation_status) = window_fields(wm, *window);
            let from_name = wm.workspaces.get(from_workspace).map(|w| w.name.clone());
            let to_name = wm
                .workspaces
                .get(to_workspace)
                .map(|w| w.name.clone())
                .or(ws_name);
            Some(AiEvent {
                seq: next_seq(),
                timestamp_ms,
                topic: EventTopic::Window,
                kind: "window.moved".to_string(),
                window_id: Some(window.raw()),
                app_id,
                title,
                workspace: to_name.clone(),
                annotation_status,
                payload: json!({
                    "window_id": window.raw(),
                    "from_workspace": from_name,
                    "to_workspace": to_name,
                }),
            })
        }
        WmEvent::FocusChanged { window } => {
            let (app_id, title, ws_name, annotation_status) = window
                .map(|w| window_fields(wm, w))
                .unwrap_or((None, None, None, None));
            Some(AiEvent {
                seq: next_seq(),
                timestamp_ms,
                topic: EventTopic::Focus,
                kind: "focus.changed".to_string(),
                window_id: window.map(WindowId::raw),
                app_id,
                title,
                workspace: ws_name,
                annotation_status,
                payload: json!({
                    "window_id": window.map(WindowId::raw),
                }),
            })
        }
        WmEvent::WorkspaceChanged { workspace, name } => Some(AiEvent {
            seq: next_seq(),
            timestamp_ms,
            topic: EventTopic::Workspace,
            kind: "workspace.changed".to_string(),
            window_id: None,
            app_id: None,
            title: None,
            workspace: Some(name.clone()),
            annotation_status: None,
            payload: json!({
                "workspace_id": workspace.0,
                "name": name,
            }),
        }),
        WmEvent::WorkspaceCreated {
            workspace,
            name,
            is_agent,
            owner,
        } => Some(AiEvent {
            seq: next_seq(),
            timestamp_ms,
            topic: EventTopic::Workspace,
            kind: "workspace.created".to_string(),
            window_id: None,
            app_id: None,
            title: None,
            workspace: Some(name.clone()),
            annotation_status: None,
            payload: json!({
                "workspace_id": workspace.0,
                "name": name,
                "kind": if *is_agent { "agent" } else { "user" },
                "owner": owner,
            }),
        }),
        WmEvent::WorkspaceDestroyed {
            workspace, name, ..
        } => Some(AiEvent {
            seq: next_seq(),
            timestamp_ms,
            topic: EventTopic::Workspace,
            kind: "workspace.destroyed".to_string(),
            window_id: None,
            app_id: None,
            title: None,
            workspace: Some(name.clone()),
            annotation_status: None,
            payload: json!({
                "workspace_id": workspace.0,
                "name": name,
            }),
        }),
        WmEvent::WorkspaceRenamed { workspace, name } => Some(AiEvent {
            seq: next_seq(),
            timestamp_ms,
            topic: EventTopic::Workspace,
            kind: "workspace.renamed".to_string(),
            window_id: None,
            app_id: None,
            title: None,
            workspace: Some(name.clone()),
            annotation_status: None,
            payload: json!({
                "workspace_id": workspace.0,
                "name": name,
            }),
        }),
        WmEvent::WorkspaceMoved { workspace, name } => Some(AiEvent {
            seq: next_seq(),
            timestamp_ms,
            topic: EventTopic::Workspace,
            kind: "workspace.moved".to_string(),
            window_id: None,
            app_id: None,
            title: None,
            workspace: Some(name.clone()),
            annotation_status: None,
            payload: json!({
                "workspace_id": workspace.0,
                "name": name,
            }),
        }),
        WmEvent::LayoutChanged { workspace } => {
            let ws_name = wm.workspaces.get(workspace).map(|w| w.name.clone());
            Some(AiEvent {
                seq: next_seq(),
                timestamp_ms,
                topic: EventTopic::Layout,
                kind: "layout.changed".to_string(),
                window_id: None,
                app_id: None,
                title: None,
                workspace: ws_name.clone(),
                annotation_status: None,
                payload: json!({
                    "workspace_id": workspace.0,
                    "workspace": ws_name,
                }),
            })
        }
        WmEvent::WindowAnnotated { window } => {
            let (app_id, title, ws_name, annotation_status) = window_fields(wm, *window);
            let annotations = wm.window_annotation(*window).cloned().unwrap_or_default();
            Some(AiEvent {
                seq: next_seq(),
                timestamp_ms,
                topic: EventTopic::Annotation,
                kind: "annotation.updated".to_string(),
                window_id: Some(window.raw()),
                app_id,
                title,
                workspace: ws_name,
                annotation_status,
                payload: json!({
                    "window_id": window.raw(),
                    "annotations": annotations,
                }),
            })
        }
        WmEvent::LayerEffectsUpdated { namespace } => Some(AiEvent {
            seq: next_seq(),
            timestamp_ms,
            topic: EventTopic::Layer,
            kind: "layer.updated".to_string(),
            window_id: None,
            app_id: None,
            title: None,
            workspace: None,
            annotation_status: None,
            payload: json!({ "namespace": namespace }),
        }),
        WmEvent::BindingModeChanged { mode } => Some(AiEvent {
            seq: next_seq(),
            timestamp_ms,
            topic: EventTopic::Mode,
            kind: "mode.changed".to_string(),
            window_id: None,
            app_id: None,
            title: None,
            workspace: None,
            annotation_status: None,
            payload: json!({ "binding_mode": mode }),
        }),
        WmEvent::OverviewToggled => Some(AiEvent {
            seq: next_seq(),
            timestamp_ms,
            topic: EventTopic::Mode,
            kind: "mode.changed".to_string(),
            window_id: None,
            app_id: None,
            title: None,
            workspace: None,
            annotation_status: None,
            payload: json!({ "overview_toggled": true }),
        }),
        WmEvent::AgentHudToggled => Some(AiEvent {
            seq: next_seq(),
            timestamp_ms,
            topic: EventTopic::Mode,
            kind: "mode.changed".to_string(),
            window_id: None,
            app_id: None,
            title: None,
            workspace: None,
            annotation_status: None,
            payload: json!({ "agent_hud_toggled": true }),
        }),
        WmEvent::TimelineScrubToggled => Some(AiEvent {
            seq: next_seq(),
            timestamp_ms,
            topic: EventTopic::Mode,
            kind: "mode.changed".to_string(),
            window_id: None,
            app_id: None,
            title: None,
            workspace: None,
            annotation_status: None,
            payload: json!({ "timeline_scrub_toggled": true }),
        }),
        WmEvent::CommandPaletteToggled => Some(AiEvent {
            seq: next_seq(),
            timestamp_ms,
            topic: EventTopic::Mode,
            kind: "mode.changed".to_string(),
            window_id: None,
            app_id: None,
            title: None,
            workspace: None,
            annotation_status: None,
            payload: json!({ "command_palette_toggled": true }),
        }),
        WmEvent::AgentPeekRequested { workspace } => Some(AiEvent {
            seq: next_seq(),
            timestamp_ms,
            topic: EventTopic::Mode,
            kind: "mode.peek_requested".to_string(),
            window_id: None,
            app_id: None,
            title: None,
            workspace: Some(workspace.clone()),
            annotation_status: None,
            payload: json!({ "peek_workspace": workspace }),
        }),
        WmEvent::TransactionCommitted {
            label,
            checkpoint_id,
        } => Some(AiEvent {
            seq: next_seq(),
            timestamp_ms,
            topic: EventTopic::Layout,
            kind: "history.committed".to_string(),
            window_id: None,
            app_id: None,
            title: None,
            workspace: None,
            annotation_status: None,
            payload: json!({
                "label": label,
                "checkpoint_id": checkpoint_id,
            }),
        }),
        WmEvent::HistoryRestored { label, is_redo } => Some(AiEvent {
            seq: next_seq(),
            timestamp_ms,
            topic: EventTopic::Layout,
            kind: if *is_redo {
                "history.redone".to_string()
            } else {
                "history.undone".to_string()
            },
            window_id: None,
            app_id: None,
            title: None,
            workspace: None,
            annotation_status: None,
            payload: json!({
                "label": label,
                "is_redo": is_redo,
            }),
        }),
        WmEvent::OutputAdded(_)
        | WmEvent::OutputRemoved(_)
        | WmEvent::OutputPowerChanged { .. }
        | WmEvent::BackgroundChanged { .. }
        | WmEvent::OutputConfigRequested { .. }
        | WmEvent::WindowCloseRequested { .. }
        | WmEvent::ConfigureRequested { .. }
        | WmEvent::NopTriggered { .. }
        | WmEvent::SpawnRequested(_)
        | WmEvent::ReloadRequested
        | WmEvent::LookRequested(_)
        | WmEvent::TitleColorsRequested(..)
        | WmEvent::ExitRequested
        | WmEvent::CursorWarpRequested(_)
        | WmEvent::WorkspaceTransformUpdated { .. } => None,
    }
}

#[cfg(test)]
mod tests {
    use poise_math::Rect;
    use poise_wm::AgentAnnotation;

    use super::*;

    #[test]
    fn topic_parsing_supports_all_and_rejects_unknown() {
        let all = EventTopic::parse_list(&[]).unwrap();
        assert_eq!(all.len(), 11);
        assert!(all.contains(&EventTopic::Input));
        assert!(all.contains(&EventTopic::Overlay));
        assert!(all.contains(&EventTopic::Approval));
        assert!(all.contains(&EventTopic::Handoff));

        let subset = EventTopic::parse_list(&["window".into(), "annotation".into()]).unwrap();
        assert!(subset.contains(&EventTopic::Window));
        assert!(subset.contains(&EventTopic::Annotation));
        assert!(!subset.contains(&EventTopic::Focus));

        assert!(EventTopic::parse_list(&["bogus".into()]).is_err());
    }

    #[test]
    fn event_filter_matches_all_predicates() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (w1, open_events) = wm.open_window("PR #42 - Firefox", "firefox");
        let ann_events = wm.annotate_window(
            w1,
            AgentAnnotation {
                badge: Some("AI".into()),
                status: Some("ready".into()),
                owner: Some("agent-1".into()),
                ..AgentAnnotation::default()
            },
        );

        let mut seq = 1;
        let open_ai = open_events
            .iter()
            .filter_map(|e| translate_wm_event(e, &wm, &mut seq, 100))
            .find(|e| e.kind == "window.opened")
            .expect("window.opened event");

        let ann_ai = ann_events
            .iter()
            .filter_map(|e| translate_wm_event(e, &wm, &mut seq, 200))
            .find(|e| e.kind == "annotation.updated")
            .expect("annotation.updated event");

        let filter = EventFilter {
            app_id: Some("firefox".into()),
            title_contains: Some("PR #42".into()),
            workspace: Some("1".into()),
            annotation_status: Some("ready".into()),
            ..EventFilter::default()
        };
        assert!(filter.matches_event(&open_ai));
        assert!(filter.matches_window_wait_event(&open_ai));
        assert!(filter.matches_window_wait_event(&ann_ai));

        let wrong_ws = EventFilter {
            workspace: Some("2".into()),
            ..filter.clone()
        };
        assert!(!wrong_ws.matches_event(&open_ai));

        let wrong_kind = EventFilter {
            event_kind: Some("window.closed".into()),
            ..filter
        };
        assert!(!wrong_kind.matches_event(&open_ai));
    }
}
