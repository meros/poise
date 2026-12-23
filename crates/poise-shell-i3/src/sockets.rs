//! The i3 shell's sockets on the engine's loop (contract 1, step 8): Sway IPC and the agents'
//! socket. The shell owns both; the engine only wakes its loop when one is readable
//! (`Engine::fd_watch`) and calls `Shell::poll`. What only the engine can answer goes to it as
//! `Effect::EngineCommand`, and its reply comes back as `Event::EngineReply`.

use std::time::Instant;

use poise_shell::{Effect, Effects, Engine, Focus, Shell};
use poise_types::WindowId;
use poise_wm::{WmEvent, WmState};
use serde_json::{Value, json};

use crate::call::ShellCall;
use crate::ipc::{self, DrawnFrames, IpcHost, ModeFacts, SessionFacts};
use crate::{OverviewMode, ShellI3};

/// The timer that wakes the engine when an agent's wait ends.
pub(crate) const AI_WAIT_TIMER: u64 = 2;

impl ShellI3 {
    /// Let the engine's loop wake for the sockets.
    pub(crate) fn watch_sockets(&mut self, eng: &dyn Engine) {
        let Some(watch) = eng.fd_watch() else {
            return;
        };
        if let Some(server) = &mut self.ipc.server {
            server.attach_loop(watch.clone());
        }
        if let Some(server) = &mut self.ai_server {
            server.attach_loop(watch);
        }
    }

    /// Answer what waits on the sockets, and send what happened since the last time.
    pub(crate) fn poll_sockets(&mut self, eng: &mut dyn Engine, fx: &mut Effects) {
        if let Some(mut server) = self.ipc.server.take() {
            server.flush_pending_writes();
            ipc::poll(&mut server, &mut ShellCall::new(self, eng, fx));
            self.ipc.server = Some(server);
        }
        if let Some(mut server) = self.ai_server.take() {
            ai::poll(&mut server, &mut ShellCall::new(self, eng, fx));
            self.ai_server = Some(server);
        }
        self.flush_ipc_events(eng);
        if let Some(server) = &mut self.ipc.server {
            server.sync_loop_sources();
        }
        let deadline = self.ai_server.as_ref().and_then(ai::next_deadline);
        if deadline != self.ai_deadline {
            self.ai_deadline = deadline;
            if let Some(deadline) = deadline {
                let after = deadline.saturating_duration_since(Instant::now());
                let after_ms = u64::try_from(after.as_millis()).unwrap_or(u64::MAX);
                fx.push(Effect::Timer {
                    token: AI_WAIT_TIMER,
                    after_ms,
                });
            }
        }
    }

    /// The engine's reply to the oldest command a client waits on.
    pub(crate) fn engine_reply(
        &mut self,
        eng: &mut dyn Engine,
        reply: Option<String>,
        fx: &mut Effects,
    ) {
        if let Some(mut server) = self.ipc.server.take() {
            ipc::engine_reply(&mut server, &mut ShellCall::new(self, eng, fx), reply);
            self.ipc.server = Some(server);
        }
    }

    /// Send the WM events queued since the last time to IPC subscribers.
    fn flush_ipc_events(&mut self, eng: &dyn Engine) {
        if self.ipc.events.is_empty() {
            return;
        }
        let events = std::mem::take(&mut self.ipc.events);
        let Some(mut server) = self.ipc.server.take() else {
            return;
        };
        let drawn = server
            .needs_drawn(&events)
            .then(|| self.drawn_frames(eng.world(), &events, eng.now_ms()));
        server.broadcast(&events, &self.wm, drawn.as_ref());
        self.ipc.server = Some(server);
    }

    /// The reply to `poise_inspect_overview`.
    fn inspect_overview(&self, eng: &dyn Engine) -> Value {
        let overview = self.mode_stack.overview();
        let scene = eng.scene();
        let windows: Vec<_> = self
            .wm
            .window_to_node
            .keys()
            .filter_map(|&w| {
                let node = Shell::anchor(self, w)?;
                let r = scene.world_bounds(node)?;
                Some(json!({
                    "id": w.raw(),
                    "drawn": [r.x, r.y, r.w, r.h],
                }))
            })
            .collect();
        let focused = match self.plan.focus {
            Focus::Window(w) => Some(w.raw()),
            _ => None,
        };
        json!({
            "success": true,
            "settle_held": eng.held().iter().map(|w| w.raw()).collect::<Vec<_>>(),
            "active": overview.is_some(),
            "mode": self.mode_stack.active_mode_name(),
            "progress": overview.map(|o| o.progress),
            "held": overview.is_some_and(OverviewMode::is_held),
            "hovered": overview.and_then(|o| o.hovered).map(WindowId::raw),
            "tiles": overview.map(|o| o.tiles.iter().map(|w| w.raw()).collect::<Vec<_>>()),
            "windows": windows,
            "focused": focused,
            "workspace": self
                .wm
                .active_workspace_id()
                .and_then(|id| self.wm.workspaces.get(&id))
                .map(|ws| ws.name.clone()),
            "swipe": self.swipe_state().map(|(shift, held)| json!({
                "shift": shift,
                "held": held,
            })),
        })
    }
}

impl IpcHost for ShellCall<'_> {
    fn wm(&mut self) -> &mut WmState {
        &mut self.shell.wm
    }

    fn session_facts(&mut self) -> SessionFacts {
        let (xkb_layouts, xkb_active_layout) = self.eng.keyboard_layouts();
        SessionFacts {
            mode_name: self.shell.mode_stack.active_mode_name().to_string(),
            config_text: self.shell.config_raw.clone(),
            xkb_layouts,
            xkb_active_layout,
        }
    }

    fn set_at_runtime(&mut self) -> serde_json::Value {
        serde_json::to_value(self.shell.runtime_settings()).unwrap_or_default()
    }

    fn drawn(&mut self, events: &[WmEvent]) -> DrawnFrames {
        let now = self.eng.now_ms();
        self.shell.drawn_frames(self.eng.world(), events, now)
    }

    fn ask_engine(&mut self, command: &str) {
        self.fx.push(Effect::EngineCommand(command.to_string()));
    }

    fn inspect_visuals(&mut self) -> Value {
        self.settle();
        let shell = &*self.shell;
        let modes = ModeFacts {
            name: shell.mode_stack.active_mode_name().to_string(),
            preview_active: shell.mode_stack.is_layout_preview_active(),
            preview_label: shell
                .mode_stack
                .active_layout_preview()
                .map(|p| p.label.clone()),
        };
        let now = self.eng.now_ms();
        shell.inspect_visuals(&shell.wm, self.eng.scene(), &shell.presence, &modes, now)
    }

    fn inspect_overview(&mut self) -> Value {
        self.settle();
        self.shell.inspect_overview(self.eng)
    }

    fn process_wm_events(&mut self, events: Vec<WmEvent>) {
        self.shell.handle_wm_events(self.eng, events, self.fx);
        self.settle();
    }
}

/// The agents' socket, with the `ai` feature.
#[cfg(feature = "ai")]
mod ai {
    use std::time::Instant;

    use crate::ai::{AiIpcServer, poll_ai_ipc};
    use crate::call::ShellCall;

    pub(super) fn poll(server: &mut AiIpcServer, call: &mut ShellCall<'_>) {
        poll_ai_ipc(server, call);
    }

    pub(super) fn next_deadline(server: &AiIpcServer) -> Option<Instant> {
        server.next_deadline()
    }
}

/// Without the `ai` feature there is no agents' socket.
#[cfg(not(feature = "ai"))]
mod ai {
    use std::time::Instant;

    use crate::ai::AiIpcServer;
    use crate::call::ShellCall;

    pub(super) fn poll(_server: &mut AiIpcServer, _call: &mut ShellCall<'_>) {}

    pub(super) fn next_deadline(_server: &AiIpcServer) -> Option<Instant> {
        None
    }
}
