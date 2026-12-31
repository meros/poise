//! What the i3 shell does with its WM's events and its own actions inside a call from the engine
//! (contract 1): the shell's half of each, and [`Effect`]s for the engine's half.

use poise_config::{FocusOnWindowActivation, InputAction};
use poise_math::Point;
use poise_shell::input_settings::InputChange;
use poise_shell::{Effect, Effects, Engine, Event, PointerWarp, Request};
use poise_types::WindowId;
use poise_wm::{CursorWarp, WmEvent};
use tracing::info;

use crate::hold::Why;
use crate::stage::Arrangement;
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
                let identifier = eng.world().window_identifier(*window);
                self.wm.set_window_identifier(*window, identifier);
                self.wm.set_window_decoration(*window, info.decoration);
                let events = self.wm.return_window(*window, title, app_id, pid);
                self.handle_wm_events(eng, events, fx);
                return;
            }
            Event::Request {
                window,
                request: Request::Activate { by_user },
            } => {
                let events = self.activation(*window, *by_user);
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
            Event::Request {
                window,
                request: Request::Carry { held },
            } => {
                self.app_carries(eng, *window, *held, fx);
                return;
            }
            Event::Request {
                window,
                request: Request::CarryEnd { dropped },
            } => {
                self.app_lets_go(eng, *window, *dropped, fx);
                return;
            }
            // The lock takes the pointer, and the release with it.
            Event::LockChanged => {
                self.stage.close();
                self.end_hold(eng, Why::Lock, fx);
                self.leave_seam(fx);
            }
            _ => {}
        }
        let events = self.deliver(eng.world(), ev);
        self.handle_wm_events(eng, events, fx);
    }

    /// A client asks for attention (xdg-activation), as sway's `view_request_activate`: it gets
    /// the focus as `focus_on_window_activation` says, or is marked urgent. Without the user
    /// behind it (`by_user`) it never gets the focus (sway's `view_request_urgent`).
    fn activation(&mut self, window: WindowId, by_user: bool) -> Vec<WmEvent> {
        let policy = self.config.focus_on_window_activation;
        let allowed = match policy {
            FocusOnWindowActivation::Focus => true,
            FocusOnWindowActivation::Smart => self.wm.is_on_shown_workspace(window),
            FocusOnWindowActivation::Urgent | FocusOnWindowActivation::None => false,
        };
        let should_focus = by_user && allowed;
        match policy {
            _ if should_focus => self.wm.bring_forward(window),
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
        let (mut settings_changed, mut reload) = (false, false);
        for ev in &events {
            self.ai_translate(ev, now_ms);
            self.stage.asked(ev);
            match ev {
                WmEvent::ConfigureRequested { window, .. } => self.request_configure(*window),
                WmEvent::WindowCloseRequested { window } => fx.push(Effect::Close(*window)),
                WmEvent::SpawnRequested(cmd) => fx.push(Effect::Spawn(cmd.clone())),
                WmEvent::WindowClosed { window, .. } => {
                    self.forget_window(*window);
                    self.ai.on_window_closed(*window);
                }
                WmEvent::ReloadRequested | WmEvent::ReloadRefused => reload = true,
                WmEvent::SwitcherStepped { back } => self.step_switcher(eng, *back, fx),
                WmEvent::WindowSwitcherStepped { back, row } => {
                    self.step_window_switcher(eng, *back, *row, fx);
                }
                WmEvent::ShortcutsForgotten { app } => self.forget_shortcuts(app.as_deref(), fx),
                WmEvent::ConfigErrorClosed => self.close_config_notice(),
                WmEvent::WindowMenuRequested(window) => {
                    let actions = if self.system_menu.take().is_some_and(|m| m.window == *window) {
                        Vec::new()
                    } else if self.stage.on_desktop() && self.wm.is_window_visible(*window) {
                        self.open_menu(*window)
                    } else {
                        Vec::new()
                    };
                    self.run_actions(eng, actions, fx);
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
                WmEvent::PointerFollowsFocus { other_layer } => {
                    fx.extend(self.warp_to_focus(*other_layer).map(Effect::WarpPointer));
                }
                WmEvent::InputRequested { selector, change } => {
                    // It counts the layouts that the line set before it.
                    if matches!(**change, InputChange::SwitchLayout(_))
                        && std::mem::take(&mut settings_changed)
                    {
                        self.settings_changed(eng, fx);
                    }
                    settings_changed |= self.change_input(eng, selector, change, fx);
                }
                // Once for all of them: they are in the WM already.
                WmEvent::SettingsChanged => settings_changed = true,
                WmEvent::OutputConfigRequested { target, directives } => {
                    fx.push(Effect::OutputDirectives {
                        target: target.clone(),
                        directives: directives.clone(),
                    });
                }
                _ => {}
            }
        }
        self.hear_of_pins(&events, now_ms, fx);
        self.ipc.events.extend(events);
        if settings_changed {
            self.settings_changed(eng, fx);
        }
        // Last, as in sway: nothing of the line outlives it.
        if reload {
            self.reload(eng, fx);
        }
    }

    /// What commands set over the config changed.
    pub(crate) fn settings_changed(&mut self, eng: &mut dyn Engine, fx: &mut Effects) {
        let events = self.apply_settings(false, fx);
        self.handle_wm_events(eng, events, fx);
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
                ShellAction::Spawn(cmd) => fx.push(Effect::Spawn(cmd)),
                ShellAction::SwitchVt(vt) => fx.push(Effect::SwitchVt(vt)),
                ShellAction::ReloadConfig => self.reload(eng, fx),
                ShellAction::Quit => {
                    info!("quit keybind pressed");
                    fx.push(Effect::Quit);
                }
            }
        }
    }

    /// Run what the user's binding does, however it was given: a key, one held down or tapped, a
    /// gesture, a switch, a click.
    pub fn execute_input_action(
        &mut self,
        eng: &mut dyn Engine,
        action: InputAction,
        fx: &mut Effects,
    ) {
        if let Some(actions) = Self::binding_actions(&action) {
            self.run_user_actions(eng, actions, fx);
            return;
        }
        match action {
            // A key answers what is on the screen (`Self::key_event`); nothing else does.
            InputAction::ApproveRequest | InputAction::RejectRequest => {
                tracing::warn!("only a key binding answers an agent's request, while unlocked");
            }
            InputAction::ToggleClonePreview => {
                self.mode.toggle_clone_preview(self.wm.focused_window());
                self.tell_mode(eng.now_ms());
                fx.push(Effect::Redraw);
            }
            _ => {
                self.stage.run(&action);
                fx.push(Effect::Redraw);
            }
        }
    }

    /// Tell the agents how the windows are shown now.
    pub(crate) fn tell_mode(&mut self, now_ms: u64) {
        let payload = serde_json::json!({
            "composition_mode": self.stage.mode_name(),
            "overview_active": self.stage.arrangement() == Arrangement::Pictures,
            "pip_window": self.mode.clone_preview_window.map(WindowId::raw),
        });
        let topic = crate::ai::EventTopic::Mode;
        self.ai.push_event(now_ms, topic, "mode.changed", payload);
    }

    /// The user's commands go where the stage aims them. Those of a program say what they mean.
    fn run_user_actions(
        &mut self,
        eng: &mut dyn Engine,
        mut actions: Vec<ShellAction>,
        fx: &mut Effects,
    ) {
        for action in &mut actions {
            if let ShellAction::WmList { commands, .. } = action {
                *commands = self.stage.aim(std::mem::take(commands), &self.wm);
            }
        }
        fx.push(Effect::Redraw);
        self.run_actions(eng, actions, fx);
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
        self.run_user_actions(eng, actions, fx);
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
            // An agent's change may have no WM event: draw anyway.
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
