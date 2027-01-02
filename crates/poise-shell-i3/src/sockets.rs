//! The i3 shell's sockets on the engine's loop (contract 1): Sway IPC and the agents'
//! socket. The shell owns both; the engine only wakes its loop when one is readable
//! (`Engine::fd_watch`) and calls `Shell::poll`. What only the engine can answer goes to it as
//! `Effect::EngineCommand`, and its reply comes back as `Event::EngineReply`.

use std::time::Instant;

use poise_shell::{Effect, Effects, Engine, Focus, Shell};
use poise_types::WindowId;
use poise_wm::{WmEvent, WmState};
use serde_json::{Value, json};

use crate::call::ShellCall;
use crate::ipc::{self, DrawnFrames, IpcHost, SessionFacts};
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
        // First: a client that subscribes now does not hear what came before.
        self.flush_ipc_events(eng);
        if let Some(mut server) = self.ipc.server.take() {
            server.flush_pending_writes();
            ipc::poll(&mut server, &mut ShellCall::new(self, eng, fx));
            self.ipc.server = Some(server);
        }
        if let Some(mut server) = self.ai_server.take() {
            ai::poll(&mut server, &mut ShellCall::new(self, eng, fx));
            self.ai_server = Some(server);
        }
        self.check_hold(eng, fx);
        if std::mem::take(&mut self.ai_socket_stale) {
            let had_one = self.ai_server.is_some();
            self.apply_ai_socket();
            if let (false, Some(server), Some(watch)) =
                (had_one, &mut self.ai_server, eng.fd_watch())
            {
                server.attach_loop(watch);
            }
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

    /// Bring `WmState::idle_facts` up to date, which the nodes of IPC tell.
    fn know_idle(&mut self, eng: &dyn Engine) {
        self.wm.idle_facts = poise_wm::IdleFacts {
            locked: eng.world().locked(),
            apps: eng.idle_inhibitors(),
        };
    }

    /// Send the WM events queued since the last time to IPC subscribers. This is the one place that
    /// tells programs and agents that the overview opened or closed, however it did.
    fn flush_ipc_events(&mut self, eng: &dyn Engine) {
        if let Some(open) = self.stage.opened_or_closed() {
            self.ipc.events.push(WmEvent::OverviewShown(open));
            self.tell_mode(eng.now_ms());
        }
        if self.ipc.events.is_empty() {
            return;
        }
        let events = std::mem::take(&mut self.ipc.events);
        let Some(mut server) = self.ipc.server.take() else {
            return;
        };
        if server.needs_drawn(&events) {
            self.know_idle(eng);
        }
        let drawn = server
            .needs_drawn(&events)
            .then(|| self.drawn_frames(eng.world(), &events));
        server.broadcast(&events, &self.wm, drawn.as_ref());
        self.ipc.server = Some(server);
    }

    /// The reply to `PoiseInspect` of `overview`.
    fn inspect_overview(&self, eng: &dyn Engine) -> Value {
        let overview = self.stage.overview();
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
        let order = scene.collect_paint_order();
        let texts = order.iter().filter_map(|node| match &node.kind {
            poise_scene::SceneNodeKind::TextLabel { text, .. } => {
                let r = node.world_bounds;
                Some(json!([text, [r.x, r.y, r.w, r.h]]))
            }
            _ => None,
        });
        let texts: Vec<_> = texts.collect();
        let focused = match self.plan.focus {
            Focus::Window(w) => Some(w.raw()),
            _ => None,
        };
        json!({
            "success": true,
            "texts": texts,
            "settle_held": eng.held().iter().map(|w| w.raw()).collect::<Vec<_>>(),
            "active": overview.is_some(),
            "mode": self.stage.mode_name(),
            "progress": overview.map(|o| o.progress),
            "held": overview.is_some_and(OverviewMode::is_held),
            "marked": overview.and_then(OverviewMode::marked_window).map(WindowId::raw),
            "tiles": overview.map(|o| {
                let windows = o.arranged.tiles.iter().filter_map(|t| t.target.window());
                windows.map(WindowId::raw).collect::<Vec<_>>()
            }),
            "pictures": overview.map(|o| {
                let pictures = o.arranged.pictures.iter().filter_map(|p| {
                    let (name, r) = (&self.wm.workspaces.get(&p.workspace)?.name, p.rect);
                    Some(json!({ "workspace": name, "rect": [r.x, r.y, r.w, r.h] }))
                });
                pictures.collect::<Vec<_>>()
            }),
            "names": overview.map(|o| {
                let names = o.arranged.names.iter().map(|n| {
                    let r = n.rect;
                    json!({ "id": n.window.raw(), "text": n.title, "rect": [r.x, r.y, r.w, r.h] })
                });
                names.collect::<Vec<_>>()
            }),
            "new_places": overview.map(|o| {
                let places = o.arranged.new_places.iter().zip(&o.new_names);
                let places = places.map(|(p, (_, key, name))| {
                    let r = p.rect;
                    json!({ "key": key, "name": name, "rect": [r.x, r.y, r.w, r.h] })
                });
                places.collect::<Vec<_>>()
            }),
            "put_away": overview.map(|o| {
                let places = o.arranged.put_away.iter().map(|p| {
                    let r = p.rect;
                    json!({ "id": p.window.raw(), "rect": [r.x, r.y, r.w, r.h] })
                });
                let four = |r: &poise_math::Rect| [r.x, r.y, r.w, r.h];
                let words = o.arranged.plate.iter().flat_map(|p| &p.words);
                let (key, note) = &o.put_away;
                json!({
                    "key": key,
                    "note": note,
                    "places": places.collect::<Vec<_>>(),
                    "band": o.arranged.band.as_ref().map(four),
                    "asking": o.arranged.asking.iter().map(four).collect::<Vec<_>>(),
                    "words": words.map(|(a, r)| json!([a.word(), four(r)])).collect::<Vec<_>>(),
                })
            }),
            "previews": self.stage.previews(),
            "pins": self.pins.inspect(),
            "window_row": self.window_row.inspect(),
            "labels": overview.map(|o| {
                let labels = o.labels.iter().map(|l| json!([l.key, l.name, l.note]));
                labels.collect::<Vec<_>>()
            }),
            "typed": overview.map(|o| &o.typed),
            "windows": windows,
            "focused": focused,
            "workspace": self
                .wm
                .active_workspace_id()
                .and_then(|id| self.wm.workspaces.get(&id))
                .map(|ws| ws.name.clone()),
            "switcher": self.stage.switcher().map(|s| {
                let name = |id| self.wm.workspaces.get(id).map(|ws| &ws.name);
                json!({
                    "row": s.row().iter().map(name).collect::<Vec<_>>(),
                    "picked": name(&s.picked()),
                    "pinned": self.wm.is_workspace_pinned(s.picked()),
                })
            }),
            "window_switcher": self.stage.window_switcher().map(|s| {
                json!({
                    "picked": s.picked().map(WindowId::raw),
                    "stays": s.stays(),
                    "shows": s.shows(),
                })
            }),
            "windows_used": self.wm.windows_used_last().map(WindowId::raw).collect::<Vec<_>>(),
            "swipe": self.stage.swipe_state().map(|(shift, held)| json!({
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
        self.shell.wm.input_devices = self.eng.input_devices();
        self.shell.know_idle(self.eng);
        SessionFacts {
            mode_name: self.shell.stage.mode_name().to_string(),
            binding_modes: self.shell.wm.binding_modes.clone(),
            config_text: self.shell.config_raw.clone(),
            config_path: (self.shell.config_path.as_ref())
                .map(|path| path.to_string_lossy().into_owned())
                .unwrap_or_default(),
        }
    }

    fn config_report(&self) -> &poise_types::ConfigReport {
        self.shell.config_report()
    }

    fn set_at_runtime(&mut self) -> serde_json::Value {
        let settings = self.shell.runtime_settings();
        let look = settings.overrides.look.map(poise_types::LookKind::as_str);
        let mut value = serde_json::to_value(settings).unwrap_or_default();
        value["look"] = json!(look);
        value
    }

    fn drawn(&mut self, events: &[WmEvent]) -> DrawnFrames {
        self.shell.drawn_frames(self.eng.world(), events)
    }

    fn ask_engine(&mut self, command: &str) {
        self.fx.push(Effect::EngineCommand(command.to_string()));
    }

    fn inspect_visuals(&mut self) -> Value {
        self.settle();
        let shell = &*self.shell;
        let mode = shell.stage.mode_name();
        let now = self.eng.now_ms();
        shell.inspect_visuals(&shell.wm, self.eng.scene(), &shell.presence, mode, now)
    }

    fn inspect_overview(&mut self) -> Value {
        self.settle();
        self.shell.inspect_overview(self.eng)
    }

    fn inspect_shortcuts(&mut self) -> Value {
        self.shell.inspect_shortcuts(self.eng.now_ms())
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
