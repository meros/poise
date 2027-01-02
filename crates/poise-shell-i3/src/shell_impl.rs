//! The i3 shell behind contract 1 (`trait Shell`): the engine holds it as a
//! `Box<dyn Shell>` and calls it through the trait.

use std::any::Any;

use poise_math::Rect;
use poise_scene::{SceneGraph, SceneNodeId, SceneOverride};
use poise_shell::{
    Drawn, Effect, Effects, Engine, EngineConfig, Event, Frame, Handled, Plan, Shell, ShellView,
    World,
};
use poise_types::WindowId;

use crate::ShellI3;

impl Shell for ShellI3 {
    fn engine_config(&self) -> &EngineConfig {
        &self.engine
    }

    fn start(&mut self, eng: &mut dyn Engine, fx: &mut Effects) {
        self.bind_sockets(eng.ipc_relayed());
        self.watch_sockets(eng);
        for cmd in self.startup_commands() {
            fx.push(poise_shell::Effect::Spawn(cmd));
        }
    }

    fn event(&mut self, eng: &mut dyn Engine, ev: &Event, fx: &mut Effects) -> Handled {
        // The keyboard is gone, or nobody sees the screen: this is no release of the user's.
        if let Event::Key { held: true, .. } = ev {
            self.stage.end_switcher(false, &self.wm);
            self.give_up_window_switcher(fx);
        }
        let handled = self.take_event(eng, ev, fx);
        self.check_switcher(eng, fx);
        self.check_window_switcher(eng, fx);
        self.check_hold(eng, fx);
        handled
    }

    fn plan(&mut self, world: &World, _now_ms: u64) -> &Plan {
        self.world_next_window_id = world.next_window_id();
        self.current_plan(world)
    }

    fn draw(&mut self, frame: &Frame<'_>, scene: &mut SceneGraph) -> bool {
        self.update_approval_prompt(frame.world.locked());
        self.update_config_notice(frame.world.locked());
        self.update_shortcut_question(frame.world.locked());
        self.make_room_for_panels(scene);
        let drew = self.draw_desktop(frame.world, frame.held, scene, frame.now_ms);
        let pins = self.draw_pins(frame.world, scene);
        let row = self.draw_window_row(frame.world, scene);
        self.views.clear();
        self.views.extend_from_slice(self.pins.views());
        self.views.extend_from_slice(self.window_row.views());
        row | pins | drew
    }

    fn overrides(&self, frame: &Frame<'_>) -> Vec<SceneOverride> {
        let output = self
            .wm
            .focused_output
            .or_else(|| frame.world.outputs().next().map(|(id, _)| id))
            .and_then(|id| self.wm.outputs.get(&id))
            .map_or(Rect::new(0.0, 0.0, 1280.0, 720.0), |o| o.rect);
        // A picture in picture is on the desktop alone.
        let mut nodes = if self.stage.on_desktop() {
            self.mode.scene_overrides(frame.surfaces, output)
        } else {
            Vec::new()
        };
        nodes.extend(self.config_notice_nodes());
        nodes.extend(self.shortcut_question_nodes());
        nodes.extend(self.approval_prompt_nodes());
        nodes
    }

    fn window_views(&self) -> &[ShellView] {
        &self.views
    }

    fn drawn(&self, _scene: &SceneGraph, _now_ms: u64) -> Drawn {
        Drawn {
            settling: self.look.is_settling(),
            // The stage draws until the look has the spaces at rest.
            animating: self.look.has_running_effects()
                || self.stage.is_settling()
                || self.pins.is_leaving()
                || self.window_row.is_leaving(),
            overlay: !self.stage.on_desktop(),
        }
    }

    fn surface_facts(&self, scene: &SceneGraph) -> u64 {
        self.look.surface_facts(scene)
    }

    fn anchor(&self, window: WindowId) -> Option<SceneNodeId> {
        self.look.anchor_node(window)
    }

    fn retained_buffers(&self) -> Vec<u64> {
        self.look.retained_buffer_ids()
    }

    fn preview_open(
        &mut self,
        world: &World,
        window: poise_types::WindowId,
        asked: poise_shell::AskedEarly,
        _now_ms: u64,
    ) -> Option<poise_shell::OpenPreview> {
        self.open_preview(world, window, asked)
    }

    fn place(&self) -> Option<poise_shell::Place> {
        self.wm.place()
    }

    fn poll(&mut self, eng: &mut dyn Engine, fx: &mut Effects) {
        self.poll_sockets(eng, fx);
        self.check_switcher(eng, fx);
        self.check_window_switcher(eng, fx);
    }

    fn snapshot(&self) -> Vec<u8> {
        self.session_snapshot()
    }

    fn restore(&mut self, eng: &mut dyn Engine, bytes: &[u8], fx: &mut Effects) {
        self.restore_session(eng, bytes, fx);
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

impl ShellI3 {
    fn take_event(&mut self, eng: &mut dyn Engine, ev: &Event, fx: &mut Effects) -> Handled {
        match ev {
            Event::Key {
                key,
                readings,
                pressed,
                inhibitor,
                held,
                from_device,
                ..
            } => {
                let key = crate::bindings::KeyEvent {
                    id: *key,
                    readings,
                    pressed: *pressed,
                    inhibitor: *inhibitor,
                    held: *held,
                    from_device: *from_device,
                };
                self.key_event(eng, &key, fx)
            }
            Event::LockedBinding {
                binding,
                pressed,
                held,
            } => {
                self.locked_binding(eng, *binding, *pressed, *held, fx);
                Handled::No
            }
            Event::Timer(crate::bindings::KEY_REPEAT_TIMER) => {
                self.key_repeat_due(eng, fx);
                Handled::No
            }
            Event::Timer(crate::pins::PIN_TIMER) => {
                self.pin_timer_due(eng.now_ms(), fx);
                Handled::No
            }
            Event::Timer(crate::window_switcher::ROW_TIMER) => {
                self.window_row_due(eng.now_ms(), fx);
                Handled::No
            }
            Event::PointerMotion { at, to_focus, .. } => {
                self.pointer_motion_event(eng, *at, *to_focus, fx)
            }
            Event::PointerButton {
                button,
                pressed,
                at,
                modifiers,
                from_device,
                ..
            } => {
                let real = *from_device && *button == 0x110;
                if *pressed
                    && !self.on_approval_prompt(*at)
                    && self.press_shortcut_question(*at, real, eng.now_ms(), fx)
                {
                    return Handled::Yes;
                }
                self.pointer_button_event(eng, *button, *pressed, *at, *modifiers, fx)
            }
            Event::PointerAxis {
                axis,
                at,
                modifiers,
                ..
            } => self.pointer_axis_event(eng, *axis, *at, *modifiers, fx),
            Event::Gesture(gesture) => {
                // A finger that only rests on the touchpad is a hold.
                if gesture.kind != poise_shell::GestureKind::Hold {
                    self.no_tap();
                }
                let route = self.gesture(gesture);
                // A swipe the shell takes moves what it shows (a strip, the workspaces)
                // also when the WM has no event for it.
                if !route.forward && !route.pending {
                    fx.push(Effect::Redraw);
                }
                self.run_actions(eng, route.actions, fx);
                if let Some(action) = route.binding {
                    tracing::info!(?action, "gesture binding fired");
                    self.execute_input_action(eng, action, fx);
                }
                if route.pending {
                    Handled::Pending
                } else {
                    Handled::from_bool(!route.forward)
                }
            }
            Event::Switch { switch, on } => {
                self.switch_event(eng, *switch, *on, fx);
                Handled::No
            }
            Event::LayerOpened {
                id,
                namespace,
                layer,
            } => {
                let payload =
                    serde_json::json!({ "id": id, "namespace": namespace, "layer": layer });
                let topic = crate::ai::EventTopic::Layer;
                self.ai
                    .push_event(eng.now_ms(), topic, "layer.opened", payload);
                Handled::No
            }
            Event::LayerClosed { id, namespace } => {
                let payload = serde_json::json!({ "id": id, "namespace": namespace });
                let topic = crate::ai::EventTopic::Layer;
                self.ai
                    .push_event(eng.now_ms(), topic, "layer.closed", payload);
                Handled::No
            }
            Event::ContentChanged(windows) => {
                for &window in windows {
                    self.ai.mark_window_visually_dirty(window);
                }
                Handled::No
            }
            Event::Presented { .. } => {
                self.approval_prompt_presented(eng.now_ms());
                self.shortcut_question_presented(eng.now_ms());
                Handled::No
            }
            Event::ShortcutsAsked {
                session,
                app,
                shortcuts,
            } => {
                self.shortcuts_asked(*session, app, shortcuts, fx);
                Handled::Yes
            }
            Event::WorkspaceAsked { workspace } => {
                let id = poise_wm::WorkspaceId(workspace.raw());
                if let Some(ws) = self.wm.workspaces.get(&id) {
                    let command = poise_wm::WmCommand::FocusWorkspaceNoBackAndForth {
                        name: ws.name.clone(),
                        by_number: false,
                    };
                    let events = self.wm.apply(command);
                    self.handle_wm_events(eng, events, fx);
                }
                Handled::No
            }
            Event::ShortcutsGone { session } => {
                self.shortcuts_gone(*session, fx);
                Handled::No
            }
            Event::LockChanged => {
                self.app_shortcuts.release_all(fx);
                self.forget_mouse();
                self.hide_approval_prompt();
                self.hide_shortcut_question();
                self.world_event(eng, ev, fx);
                Handled::No
            }
            Event::OutputPowerAsked { output, on } => {
                if let Some(out) = self.wm.outputs.get(output) {
                    let command = poise_wm::WmCommand::OutputPower {
                        target: out.name.clone(),
                        action: if *on {
                            poise_wm::OutputPowerAction::On
                        } else {
                            poise_wm::OutputPowerAction::Off
                        },
                    };
                    let events = self.wm.apply(command);
                    self.handle_wm_events(eng, events, fx);
                }
                Handled::No
            }
            Event::OutputPowered { output, power } => {
                if let Some(out) = self.wm.outputs.get_mut(output)
                    && out.power != *power
                {
                    out.power = *power;
                    let event = poise_wm::WmEvent::OutputPowerChanged {
                        output: *output,
                        power: *power,
                    };
                    self.ipc.events.push(event);
                    // The plan's `outputs_off` changes.
                    fx.push(poise_shell::Effect::Redraw);
                }
                Handled::No
            }
            Event::InputChanged { change, device } => {
                let (change, device) = (*change, device.clone());
                let event = poise_wm::WmEvent::InputChanged { change, device };
                self.ipc.events.push(event);
                Handled::No
            }
            Event::Restored => {
                self.restored(eng, fx);
                Handled::No
            }
            Event::HdrHeldOff(held) => {
                self.hdr_was_held_off(*held);
                fx.push(poise_shell::Effect::Redraw);
                Handled::No
            }
            Event::EngineReply(reply) => {
                self.engine_reply(eng, reply.clone(), fx);
                Handled::No
            }
            Event::Timer(_) | Event::Frame { .. } => Handled::No,
            _ => {
                self.world_event(eng, ev, fx);
                Handled::No
            }
        }
    }
}
