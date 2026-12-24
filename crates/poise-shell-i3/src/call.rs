//! What the i3 shell does with its WM's events and its own actions inside a call from the engine
//! (contract 1, step 8): the shell's half of each, and [`Effect`]s for the engine's half.

use poise_config::{FocusOnWindowActivation, InputAction};
use poise_math::Point;
use poise_shell::{Effect, Effects, Engine, Event, PointerWarp, Request};
use poise_types::WindowId;
use poise_wm::{CursorWarp, WmCommand, WmEvent};
use serde_json::json;
use tracing::{info, warn};

use crate::{ShellAction, ShellI3};

impl ShellI3 {
    /// A world event from the engine: the WM takes it, and its events follow.
    pub(crate) fn world_event(&mut self, eng: &mut dyn Engine, ev: &Event, fx: &mut Effects) {
        if let Event::WindowClosed { window, .. } = ev {
            self.ai.on_window_closed(*window);
        }
        if let Event::WindowOpened { window } | Event::WindowReturned { window } = ev
            && let Some(surface) = eng.window_surface(*window)
        {
            self.look.bind_surface(*window, surface);
        }
        match ev {
            Event::WindowReturned { window } => {
                let Some(info) = eng.world().window(*window) else {
                    return;
                };
                let (title, app_id, pid) = (info.title.clone(), info.app_id.clone(), info.pid);
                let events = self.wm.return_window(*window, title, app_id, pid);
                self.handle_wm_events(eng, events, fx);
                return;
            }
            Event::Request {
                window,
                request: Request::Activate,
            } => {
                let events = self.activation(*window);
                self.handle_wm_events(eng, events, fx);
                return;
            }
            // A client asks to be moved or resized with the pointer: a floating one is.
            Event::Request {
                window,
                request: Request::Move,
            } => {
                self.begin_drag(eng, *window, |_, _| None, fx);
                return;
            }
            Event::Request {
                window,
                request: Request::Resize { edges },
            } => {
                let edges = crate::pointer::DragEdges {
                    left: edges.left,
                    right: edges.right,
                    top: edges.top,
                    bottom: edges.bottom,
                };
                self.begin_drag(eng, *window, |_, _| Some(edges), fx);
                return;
            }
            Event::WindowClosed { window, .. } => self.forget_drag_of(*window, fx),
            // The lock takes the pointer, and the release with it.
            Event::LockChanged => {
                self.cancel_tile_drag(fx);
                // The release would drop it there and end that fullscreen.
                if self.wm.is_held_over_fullscreen() {
                    self.cancel_drag(eng, fx);
                }
            }
            _ => {}
        }
        let events = self.deliver(eng.world(), ev);
        self.handle_wm_events(eng, events, fx);
    }

    /// A client asks for attention (xdg-activation), as sway's `view_request_activate`: it gets
    /// the focus as `focus_on_window_activation` says, or is marked urgent.
    fn activation(&mut self, window: WindowId) -> Vec<WmEvent> {
        let policy = self.config.focus_on_window_activation;
        let should_focus = match policy {
            FocusOnWindowActivation::Focus => true,
            FocusOnWindowActivation::Smart => {
                self.wm.window_workspace(window) == self.wm.active_workspace_id()
            }
            FocusOnWindowActivation::Urgent | FocusOnWindowActivation::None => false,
        };
        match policy {
            _ if should_focus => self.wm.apply(WmCommand::FocusWindow(window)),
            FocusOnWindowActivation::None => Vec::new(),
            _ => self.wm.set_urgent(window, true),
        }
    }

    /// The shell's half of what its WM's events ask for; the engine's half goes into `fx`.
    pub fn handle_wm_events(
        &mut self,
        eng: &mut dyn Engine,
        events: Vec<WmEvent>,
        fx: &mut Effects,
    ) {
        if events.is_empty() {
            return;
        }
        // The plan, the scene or IPC may show it.
        fx.push(Effect::Redraw);
        let now_ms = eng.now_ms();
        for ev in &events {
            self.ai_translate(ev, now_ms);
            // The overview, HUD and peek requests are the shell's. An overview that opens takes
            // the screen from grabbing popups, as a click outside them would.
            let was_overview = self.mode_stack.is_overview_active();
            if self.wm_event(ev) && !was_overview && self.mode_stack.is_overview_active() {
                fx.push(Effect::DismissPopups);
            }
            match ev {
                WmEvent::ConfigureRequested { window, .. } => self.request_configure(*window),
                WmEvent::WindowCloseRequested { window } => fx.push(Effect::Close(*window)),
                WmEvent::SpawnRequested(cmd) => fx.push(Effect::Spawn(cmd.clone())),
                WmEvent::TimelineScrubToggled => self.toggle_timeline_scrub(eng, fx),
                WmEvent::CommandPaletteToggled => self.toggle_command_palette(eng, fx),
                WmEvent::WindowClosed { window, .. } => {
                    self.forget_window(*window);
                    self.ai.on_window_closed(*window);
                }
                WmEvent::ReloadRequested => self.reload(eng, fx),
                WmEvent::LookRequested(look) => {
                    let events = self.change_look(*look);
                    self.handle_wm_events(eng, events, fx);
                }
                WmEvent::ExitRequested => {
                    info!("exit command received");
                    fx.push(Effect::Quit);
                }
                WmEvent::OutputPowerChanged { output, power } => {
                    if let Some(o) = eng.world().output(*output) {
                        fx.push(Effect::OutputPower {
                            output: o.name.clone(),
                            on: *power,
                        });
                    }
                }
                WmEvent::CursorWarpRequested(warp) => {
                    fx.push(Effect::WarpPointer(match *warp {
                        CursorWarp::Relative { dx, dy } => PointerWarp::Relative { dx, dy },
                        CursorWarp::Absolute { x, y } => PointerWarp::Absolute(Point::new(x, y)),
                    }));
                }
                WmEvent::BackgroundChanged { path, mode, .. } => {
                    self.set_background(path, mode, fx);
                }
                WmEvent::OutputConfigRequested { target, directives } => {
                    fx.push(Effect::OutputDirectives {
                        target: target.clone(),
                        directives: directives.clone(),
                    });
                }
                _ => {}
            }
        }
        self.ai_record_timeline(&events, now_ms);
        self.ipc.events.extend(events);
        self.check_tile_drag(fx);
    }

    /// Do the shell's actions; what is the engine's goes into `fx`.
    pub fn run_actions(
        &mut self,
        eng: &mut dyn Engine,
        actions: Vec<ShellAction>,
        fx: &mut Effects,
    ) {
        for action in actions {
            match action {
                ShellAction::Wm(command) => {
                    let events = self.wm.apply(command);
                    self.handle_wm_events(eng, events, fx);
                }
                ShellAction::FocusAndDrag { window, edge } => {
                    self.focus_and_drag(eng, window, edge, fx);
                }
                ShellAction::Redraw => fx.push(Effect::Redraw),
                ShellAction::DismissPopups => fx.push(Effect::DismissPopups),
                // Only mode changes so far, which go out on the mode topic.
                ShellAction::Notify(notice) => {
                    let now = eng.now_ms();
                    let topic = crate::ai::EventTopic::Mode;
                    self.ai.push_event(now, topic, notice.kind, notice.payload);
                }
                ShellAction::WmList {
                    commands,
                    stop_at_list_end,
                } => {
                    let mut all_events = Vec::new();
                    for cmd in commands {
                        let (events, result) = self.wm.try_apply(cmd);
                        all_events.extend(events);
                        if let Err(err) = result {
                            info!("binding command failed: {err}");
                            if stop_at_list_end && err.ends_list() {
                                break;
                            }
                        }
                    }
                    self.handle_wm_events(eng, all_events, fx);
                }
                ShellAction::WmEvents(events) => self.handle_wm_events(eng, events, fx),
                ShellAction::Spawn(cmd) => fx.push(Effect::Spawn(cmd)),
                ShellAction::SwitchVt(vt) => fx.push(Effect::SwitchVt(vt)),
                ShellAction::ReloadConfig => self.reload(eng, fx),
                ShellAction::Quit => {
                    info!("quit keybind pressed");
                    fx.push(Effect::Quit);
                }
                ShellAction::ReloadOutputs => fx.push(Effect::ReloadOutputs),
                ShellAction::SetWallpaper(wallpaper) => {
                    self.background_set = None;
                    fx.push(Effect::Wallpaper(wallpaper));
                }
                ShellAction::DamageAll => fx.push(Effect::DamageAll),
                // The engine settings that went out with the reload carry the input config.
                ShellAction::ApplyInput(_) => {}
            }
        }
    }

    /// Run what a binding or a mode's key does.
    pub fn execute_input_action(
        &mut self,
        eng: &mut dyn Engine,
        action: InputAction,
        fx: &mut Effects,
    ) {
        if let Some(actions) = Self::binding_actions(&action) {
            self.run_actions(eng, actions, fx);
            return;
        }
        match action {
            InputAction::CommitTransaction { label, commands } => {
                let outcome = self.wm.apply_transaction(label, commands.clone());
                let now = eng.now_ms();
                self.trigger_arrange_provenance(&outcome.diff, &commands, now);
                self.handle_wm_events(eng, outcome.events, fx);
            }
            InputAction::RestoreTimelineKeyframe { seq, .. } => {
                if let Err(err) = self.restore_keyframe(eng, seq, fx) {
                    warn!(seq, "failed to restore timeline keyframe: {err}");
                }
                let payload = json!({
                    "action": "timeline_restore",
                    "composition_mode": self.mode_stack.active_mode_name(),
                    "timeline_scrub_active": self.mode_stack.is_timeline_scrub_active(),
                    "restored_seq": seq,
                });
                self.push_mode_event(eng, payload);
            }
            InputAction::ToggleTimelineScrub => self.toggle_timeline_scrub(eng, fx),
            InputAction::ToggleCommandPalette => self.toggle_command_palette(eng, fx),
            InputAction::SubmitPaletteIntent { query } => {
                crate::ai::dispatch_local_palette_intent(
                    &mut ShellCall::new(self, eng, fx),
                    &query,
                );
                fx.push(Effect::Redraw);
                let payload = json!({
                    "action": "palette_submit",
                    "composition_mode": self.mode_stack.active_mode_name(),
                    "command_palette_active": self.mode_stack.is_command_palette_active(),
                    "query": query,
                });
                self.push_mode_event(eng, payload);
            }
            InputAction::ApprovePendingRequest { workspace, window } => {
                let mut call = ShellCall::new(self, eng, fx);
                crate::ai::dispatch_local_approval_action(&mut call, true, workspace, window);
                self.sync_agent_hud();
                fx.push(Effect::Redraw);
            }
            InputAction::RejectPendingRequest { workspace, window } => {
                let mut call = ShellCall::new(self, eng, fx);
                crate::ai::dispatch_local_approval_action(&mut call, false, workspace, window);
                self.sync_agent_hud();
                fx.push(Effect::Redraw);
            }
            InputAction::ToggleOverview
            | InputAction::ToggleAgentHud
            | InputAction::PeekWorkspace { .. }
            | InputAction::ToggleClonePreview => {
                if let Some(actions) = self.mode_action(&action) {
                    self.run_actions(eng, actions, fx);
                }
            }
            InputAction::Wm(_)
            | InputAction::WmSequence { .. }
            | InputAction::Spawn(_)
            | InputAction::SwitchVt(_)
            | InputAction::ReloadConfig
            | InputAction::Quit => unreachable!("the shell's binding actions"),
        }
    }

    fn push_mode_event(&mut self, eng: &dyn Engine, payload: serde_json::Value) {
        let now = eng.now_ms();
        let topic = crate::ai::EventTopic::Mode;
        self.ai.push_event(now, topic, "mode.changed", payload);
    }

    #[cfg(feature = "ai")]
    fn restore_keyframe(
        &mut self,
        eng: &mut dyn Engine,
        seq: u64,
        fx: &mut Effects,
    ) -> Result<(), String> {
        let mut call = ShellCall::new(self, eng, fx);
        crate::ai::restore_timeline_keyframe_for_current_actor(&mut call, seq).map(|_| ())
    }

    #[cfg(not(feature = "ai"))]
    fn restore_keyframe(
        &mut self,
        _eng: &mut dyn Engine,
        _seq: u64,
        _fx: &mut Effects,
    ) -> Result<(), String> {
        Err("timeline restore requires the `ai` Cargo feature".to_string())
    }

    /// A lid or tablet switch: its `bindswitch` bindings run (behind the lock only `--locked`).
    pub(crate) fn switch_event(
        &mut self,
        eng: &mut dyn Engine,
        switch: poise_shell::Switch,
        on: bool,
        fx: &mut Effects,
    ) {
        let actions = self.switch_actions(switch.trigger(on), eng.world().locked());
        self.run_actions(eng, actions, fx);
    }

    /// Read the config again; the shell applies what changed, and the engine gets its settings.
    pub fn reload(&mut self, eng: &mut dyn Engine, fx: &mut Effects) {
        // What the look reads of the config is compared, but a reload is rare: draw anew.
        self.look.invalidate();
        let primary = self
            .wm
            .focused_output
            .or_else(|| eng.world().outputs().next().map(|(id, _)| id));
        let actions = self.reload_config(primary);
        fx.push(Effect::Configure(Box::new(self.engine.clone())));
        self.run_actions(eng, actions, fx);
    }

    #[cfg(feature = "ai")]
    fn toggle_timeline_scrub(&mut self, eng: &mut dyn Engine, fx: &mut Effects) {
        let mut call = ShellCall::new(self, eng, fx);
        let _ = crate::ai::toggle_timeline_scrub(&mut call, None, None);
    }

    #[cfg(not(feature = "ai"))]
    fn toggle_timeline_scrub(&mut self, _eng: &mut dyn Engine, _fx: &mut Effects) {}

    #[cfg(feature = "ai")]
    fn toggle_command_palette(&mut self, eng: &mut dyn Engine, fx: &mut Effects) {
        let mut call = ShellCall::new(self, eng, fx);
        let _ = crate::ai::toggle_command_palette(&mut call, None, None);
    }

    #[cfg(not(feature = "ai"))]
    fn toggle_command_palette(&mut self, _eng: &mut dyn Engine, fx: &mut Effects) {
        self.set_command_palette(None, None);
        fx.push(Effect::Redraw);
    }
}

/// The shell, the engine and the effects of one call: what the AI tools work on.
pub struct ShellCall<'a> {
    pub shell: &'a mut ShellI3,
    pub eng: &'a mut dyn Engine,
    pub fx: &'a mut Effects,
}

impl<'a> ShellCall<'a> {
    pub fn new(shell: &'a mut ShellI3, eng: &'a mut dyn Engine, fx: &'a mut Effects) -> Self {
        Self { shell, eng, fx }
    }

    /// Let the engine do what was asked so far, so that what follows reads the result.
    pub fn settle(&mut self) {
        self.eng.settle(self.shell, self.fx);
    }
}

#[cfg(feature = "ai")]
mod ai_engine {
    use std::collections::BTreeMap;

    use poise_render::RgbaFrame;
    use poise_shell::{Delivered, InjectRefused, Injection, LayerSurfaceInfo};
    use poise_wm::{WindowId, WmEvent};

    use super::ShellCall;
    use crate::ai::AiEngine;
    use crate::{ShellAction, ShellI3};

    impl AiEngine for ShellCall<'_> {
        fn shell(&self) -> &ShellI3 {
            self.shell
        }

        fn shell_mut(&mut self) -> &mut ShellI3 {
            self.shell
        }

        fn now_ms(&self) -> u64 {
            self.eng.now_ms()
        }

        fn sync_scene(&mut self) {
            // An agent's change (callouts, spotlight) may have no WM event: draw anyway.
            self.fx.push(poise_shell::Effect::Redraw);
            self.settle();
        }

        fn process_wm_events(&mut self, events: Vec<WmEvent>) {
            self.shell.handle_wm_events(self.eng, events, self.fx);
            self.settle();
        }

        fn is_session_locked(&self) -> bool {
            self.eng.world().locked()
        }

        fn refuse_while_locked(&self, what: &'static str) -> Result<(), String> {
            self.eng.refuse_while_locked(what)
        }

        fn capture_window_rgba(&self, window: WindowId) -> Result<(RgbaFrame, bool), String> {
            let (image, opaque) = self.eng.capture_window(window)?;
            let frame = RgbaFrame {
                width: image.width,
                height: image.height,
                data: image.data,
            };
            Ok((frame, opaque))
        }

        fn window_buffer_sizes(&self) -> BTreeMap<WindowId, (u32, u32)> {
            self.eng.window_buffer_sizes()
        }

        fn layer_surfaces(&self) -> Vec<LayerSurfaceInfo> {
            self.eng.layer_surfaces()
        }

        fn inject_input(
            &mut self,
            window: WindowId,
            injection: &Injection,
        ) -> Result<Delivered, InjectRefused> {
            self.eng.inject(window, injection)
        }

        fn run_shell_actions(&mut self, actions: Vec<ShellAction>) {
            self.shell.run_actions(self.eng, actions, self.fx);
            self.settle();
        }
    }
}
