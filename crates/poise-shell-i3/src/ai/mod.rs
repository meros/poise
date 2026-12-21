//! The AI control plane of the i3 shell: the agents' socket (`POISE_AI_SOCK`), their tools, the
//! runtime state behind them (sessions, audit, timeline, approvals, handoffs, focus guard), the
//! event stream and the telemetry. Only with the `ai` feature; without it `crate::ai` is a set of
//! zero-sized stubs and `poise-ai` is not compiled.
//!
//! The engine gives the tools what only it has through [`AiEngine`]: capture, injected input,
//! the lock, layer surfaces and buffers, and the scene. Step 6c moved this here from the
//! backend; see `docs/ENGINE_AND_SHELL.md`, Step 6.

mod bridge;
mod ipc;
mod modes;
mod virtual_input;

use std::collections::BTreeMap;

use poise_input::CompositionModeStack;
use poise_math::Rect;
use poise_presence::ProvenanceKind;
use poise_render::RgbaFrame;
use poise_scene::OverlayState;
use poise_shell::{Delivered, InjectRefused, Injection};
use serde_json::Value;
use poise_wm::{LayoutDiff, TransactionOutcome, WindowId, WmCommand, WmEvent, WmState};

pub use bridge::{AiRuntimeBridge, TelemetryBridge};
pub use ipc::{
    AiIpcClient, AiIpcServer, PendingVisualWait, PendingWait, PoiseAiAdapter,
    default_ai_socket_for_ipc, dispatch_local_approval_action, dispatch_local_palette_intent,
    poll_ai_ipc,
};
pub use modes::{
    palette_spatial_preview, restore_timeline_keyframe_for_current_actor,
    restore_timeline_keyframe_live, toggle_command_palette, toggle_timeline_scrub,
};
pub use poise_ai::EventTopic;

use crate::ShellI3;

/// A layer surface as the engine sees it, for the semantic snapshot.
#[derive(Debug, Clone, PartialEq)]
pub struct LayerSurfaceInfo {
    pub id: u64,
    pub namespace: String,
    /// `background`, `bottom`, `top` or `overlay`.
    pub layer: String,
    pub output: Option<String>,
    pub rect: Rect,
    /// `top`, `bottom`, `left`, `right`, in that order.
    pub anchor: Vec<String>,
    /// The exclusive zone in pixels; 0 neutral, -1 don't care.
    pub exclusive_zone: i32,
    /// `none`, `exclusive` or `on_demand`.
    pub interactivity: String,
    pub mapped: bool,
}

/// What the AI tools need from the engine, and the parts of the shell the engine holds until the
/// WM moves into the shell (step 8). The backend implements it for `PoiseState`.
pub trait AiEngine {
    fn wm(&self) -> &WmState;
    fn wm_mut(&mut self) -> &mut WmState;
    fn shell(&self) -> &ShellI3;
    fn shell_mut(&mut self) -> &mut ShellI3;
    /// The shell and the WM at once, for what records the WM in the shell's state.
    fn shell_and_wm(&mut self) -> (&mut ShellI3, &mut WmState);

    fn now_ms(&self) -> u64;
    /// Bring the scene up to date with the WM, the modes and the overlays now.
    fn sync_scene(&mut self);
    /// Tell clients, IPC and the event stream what `events` changed.
    fn process_wm_events(&mut self, events: Vec<WmEvent>);

    fn is_session_locked(&self) -> bool;
    /// The engine's one check for capture and injected input behind the lock screen. The text
    /// of the error says what was refused.
    fn refuse_while_locked(&self, what: &'static str) -> Result<(), String>;
    /// The window's pixels, and whether they come from a frozen snapshot.
    fn capture_window_rgba(&self, window: WindowId) -> Result<(RgbaFrame, bool), String>;
    /// The size of the buffer each window shows.
    fn window_buffer_sizes(&self) -> BTreeMap<WindowId, (u32, u32)>;
    /// Every layer surface, in no order.
    fn layer_surfaces(&self) -> Vec<LayerSurfaceInfo>;
    /// Deliver input to one window without moving the seat. Refused while locked.
    fn inject_input(
        &mut self,
        window: WindowId,
        injection: &Injection,
    ) -> Result<Delivered, InjectRefused>;

    // The modes and overlays (step 6d moves them into the shell; until then the engine has them).
    fn mode_stack(&self) -> &CompositionModeStack;
    fn mode_stack_mut(&mut self) -> &mut CompositionModeStack;
    fn overlays(&self) -> &OverlayState;
    fn overlays_mut(&mut self) -> &mut OverlayState;
    fn overlay_node_count(&self) -> usize;
    fn sync_agent_hud_state(&mut self);
    fn enter_layout_preview(&mut self, label: String, commands: Vec<WmCommand>, diff: LayoutDiff);
    fn enter_timeline_restore_preview(&mut self, seq: u64, label: String, diff: LayoutDiff);
    fn commit_layout_preview(&mut self) -> Option<TransactionOutcome>;
    fn cancel_layout_preview(&mut self) -> Option<String>;
    /// Open (`Some(true)`), close or toggle the command palette, with its suggestions.
    fn set_command_palette_mode(&mut self, enabled: Option<bool>, initial_query: Option<String>);

    /// Queue an event for the agents' event stream.
    fn push_ai_event(&mut self, topic: EventTopic, kind: impl Into<String>, payload: Value) {
        let now = self.now_ms();
        self.shell_mut().ai.push_event(now, topic, kind, payload);
    }

    /// Queue an event about `window`, for the sessions that may see its workspace.
    fn push_window_ai_event(
        &mut self,
        topic: EventTopic,
        kind: impl Into<String>,
        window: WindowId,
        payload: Value,
    ) {
        let now = self.now_ms();
        let (shell, wm) = self.shell_and_wm();
        shell
            .ai
            .push_window_event(wm, now, topic, kind, window, payload);
    }

    /// Queue an event about `workspace`, for the sessions that may see it.
    fn push_workspace_ai_event(
        &mut self,
        topic: EventTopic,
        kind: impl Into<String>,
        workspace: String,
        window: Option<WindowId>,
        payload: Value,
    ) {
        let now = self.now_ms();
        let (shell, wm) = self.shell_and_wm();
        shell
            .ai
            .push_workspace_event(wm, now, topic, kind, workspace, window, payload);
    }

    /// A provenance pulse on `window`.
    fn trigger_provenance_pulse(&mut self, window: WindowId, kind: ProvenanceKind) {
        let now = self.now_ms();
        self.shell_mut().presence.trigger(window, kind, now);
    }

    /// Arrange pulses on every window an arrangement touched.
    fn trigger_arrange_provenance(&mut self, diff: &LayoutDiff, commands: &[WmCommand]) {
        let now = self.now_ms();
        self.shell_mut()
            .trigger_arrange_provenance(diff, commands, now);
    }
}
