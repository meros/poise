//! Without the `ai` feature: zero-sized stand-ins for the AI control plane, so the engine's calls
//! stay where they are and cost nothing, and `poise-ai` is not compiled.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Instant;

use calloop::LoopHandle;
use poise_wm::{WindowId, WmEvent, WmState};

/// Stand-in for `poise_ai::EventTopic`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventTopic {
    Window,
    Workspace,
    Focus,
    Output,
    Layer,
    Layout,
    Mode,
    Annotation,
    Transaction,
    History,
    Approval,
    Handoff,
    Overlay,
    Input,
    All,
}

/// No telemetry without agents.
#[derive(Debug, Default)]
pub struct TelemetryBridge;

impl TelemetryBridge {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    #[inline]
    pub fn record_frame(&mut self, _frame_us: u64, _direct_scanout: bool) {}
}

/// No AI runtime state without agents.
#[derive(Debug, Default)]
pub struct AiRuntimeBridge;

impl AiRuntimeBridge {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    #[inline]
    pub fn record_human_input(&mut self, _now_ms: u64) {}

    #[inline]
    pub fn mark_window_visually_dirty(&mut self, _window: WindowId) {}

    #[inline]
    pub fn on_window_closed(&mut self, _window: WindowId) {}

    #[inline]
    #[must_use]
    pub const fn has_pending_work(&self) -> bool {
        false
    }

    #[inline]
    #[must_use]
    pub const fn pending_approvals(&self) -> usize {
        0
    }

    #[inline]
    #[must_use]
    pub const fn focus_guard_enabled(&self) -> bool {
        false
    }

    #[inline]
    pub fn record_initial_timeline(&mut self, _ts: u64, _wm: &WmState) {}

    #[inline]
    pub fn translate_wm_event(&mut self, _ev: &WmEvent, _wm: &WmState, _now_ms: u64) {}

    #[inline]
    pub fn record_timeline_from_events(
        &mut self,
        _events: &[WmEvent],
        _wm: &WmState,
        _now_ms: u64,
    ) {
    }

    #[inline]
    pub fn push_event(
        &mut self,
        _now_ms: u64,
        _topic: EventTopic,
        _kind: impl Into<String>,
        _payload: serde_json::Value,
    ) {
    }

    #[inline]
    #[must_use]
    pub fn profile_names(&self) -> Vec<String> {
        Vec::new()
    }
}

/// Derive a deterministic sibling `POISE_AI_SOCK` path next to `ipc_socket`.
#[must_use]
pub fn default_ai_socket_for_ipc(ipc_socket: &Path) -> PathBuf {
    let parent = ipc_socket.parent().unwrap_or_else(|| Path::new("/tmp"));
    let stem = ipc_socket
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("poise");
    parent.join(format!("{stem}.ai.sock"))
}

/// No socket without agents.
#[derive(Debug)]
pub struct AiIpcServer<D: 'static>(std::marker::PhantomData<fn(D)>);

impl<D: 'static> AiIpcServer<D> {
    pub fn bind(_path: impl AsRef<Path>) -> io::Result<Self> {
        Ok(Self(std::marker::PhantomData))
    }

    #[inline]
    pub fn attach_loop(&mut self, _loop_handle: LoopHandle<'static, D>) {}

    #[inline]
    #[must_use]
    pub const fn next_deadline(&self) -> Option<Instant> {
        None
    }
}

#[inline]
pub fn poll_ai_ipc<D: 'static, E>(_server: &mut AiIpcServer<D>, _state: &mut E) {}

#[inline]
pub fn dispatch_local_approval_action<E>(
    _state: &mut E,
    _approve: bool,
    _workspace: Option<String>,
    _window: Option<WindowId>,
) {
}

#[inline]
pub fn dispatch_local_palette_intent<E>(_state: &mut E, _query: &str) {}
