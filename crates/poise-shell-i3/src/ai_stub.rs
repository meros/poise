//! Without the `ai` feature: zero-sized stand-ins for the AI control plane, so the engine's calls
//! stay where they are and cost nothing, and `poise-ai` is not compiled.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Instant;

use poise_scene::SceneOverride;
use poise_shell::{Effects, Engine, FdWatch};
use poise_wm::{WindowId, WmEvent, WmState};

use crate::ShellI3;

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
    Input,
    All,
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
    pub fn translate_wm_event(&mut self, _ev: &WmEvent, _wm: &WmState, _now_ms: u64) {}

    #[inline]
    pub fn push_event(
        &mut self,
        _now_ms: u64,
        _topic: EventTopic,
        _kind: impl Into<String>,
        _payload: serde_json::Value,
    ) {
    }
}

/// Derive a deterministic sibling `POISE_AI_SOCK` path next to `ipc_socket`.
#[must_use]
pub fn default_ai_socket_for_ipc(ipc_socket: &Path) -> PathBuf {
    poise_shell::default_ai_socket(ipc_socket)
}

/// No socket without agents.
#[derive(Debug)]
pub struct AiIpcServer;

impl AiIpcServer {
    pub fn bind(_path: impl AsRef<Path>) -> io::Result<Self> {
        Ok(Self)
    }

    #[inline]
    pub fn attach_loop(&mut self, _watch: FdWatch) {}

    #[inline]
    #[must_use]
    pub const fn next_deadline(&self) -> Option<Instant> {
        None
    }
}

#[inline]
pub fn poll_ai_ipc<E>(_server: &mut AiIpcServer, _state: &mut E) {}

/// No agent asks for anything.
impl ShellI3 {
    pub(crate) fn update_approval_prompt(&mut self, _locked: bool) {}

    pub(crate) fn approval_prompt_bottom(&self, _output: poise_types::OutputId) -> Option<f32> {
        None
    }

    pub(crate) fn approval_prompt_nodes(&self) -> Vec<SceneOverride> {
        Vec::new()
    }

    pub(crate) fn approval_prompt_presented(&mut self, _now_ms: u64) {}

    pub(crate) fn hide_approval_prompt(&mut self) {}

    pub(crate) fn answer_approval_prompt(
        &mut self,
        _eng: &mut dyn Engine,
        _approve: bool,
        _fx: &mut Effects,
    ) {
    }
}
