//! A call to the shell and what follows it (contract 1): the shell gets an event, the
//! engine runs the effects it asked for in order, tells clients the plan inside one transaction,
//! and draws.

use poise_math::Point;
use poise_shell::{Effect, Effects, PointerWarp, Shell};
use tracing::info;

use crate::state::PoiseState;

impl PoiseState {
    /// Call the shell with the engine and an empty effect list, then do what it asked
    /// ([`Self::finish_shell_call`]).
    pub(crate) fn call_shell<R>(
        &mut self,
        f: impl FnOnce(&mut dyn Shell, &mut Self, &mut Effects) -> R,
    ) -> R {
        // In the order it happened: the motion first.
        self.deliver_held_motion();
        self.sync_world_seat();
        let result = self.with_shell(|shell, me| {
            let mut fx = std::mem::take(&mut me.effects);
            let result = f(shell, me, &mut fx);
            me.finish_shell_call(shell, &mut fx);
            me.effects = fx;
            result
        });
        self.after_shell_call();
        result
    }

    /// Do what `fx` asks, in order, then send the plan's configures and keyboard focus as one
    /// transaction and draw (or leave the drawing to the build that is forming).
    /// A call that asked for nothing changed nothing that the engine shows.
    pub(crate) fn finish_shell_call(&mut self, shell: &mut dyn Shell, fx: &mut Effects) {
        if fx.is_empty() {
            return;
        }
        // A drag step right before a frame: when it moved windows and nothing else, no client has
        // anything to be told, and the pass that follows draws it.
        if self.about_to_draw
            && self.plan.dragging
            && fx.as_slice().iter().all(|e| matches!(e, Effect::Redraw))
            && !self.refresh_plan_with(shell)
        {
            fx.drain();
            self.scene_sync_pending = true;
            return;
        }
        self.finish_shell_call_in_full(shell, fx);
    }

    /// [`Self::finish_shell_call`] for a call that may have something to tell clients.
    pub(crate) fn finish_shell_call_in_full(&mut self, shell: &mut dyn Shell, fx: &mut Effects) {
        self.transactions.begin();
        // What the effects read of the plan (focus, frames, outputs) is the shell's new state,
        // though its configures go out after them.
        self.refresh_plan_with(shell);
        // Ahead of the configures, so that a window draws once for its new output.
        self.update_all_surface_scales();
        self.run_effects(shell, fx);
        self.apply_plan_with(shell);
        self.transactions.set_dragging(self.plan.dragging);
        self.transactions.see_resize(self.plan.resize_serial);
        self.transactions.finish(self.now_ms());
        // Inside a larger build (a window that maps), the pass waits until that build's
        // transaction is formed, so that no frame shows its layout unheld. Right before a pass,
        // that pass draws it.
        if self.transactions.building() || self.about_to_draw {
            self.scene_sync_pending = true;
        } else {
            self.sync_scene_with(shell, 0.0);
        }
    }

    /// Run the effects in order. An effect that gives the shell an event (a window that closes)
    /// adds that call's effects at the end.
    pub(crate) fn run_effects(&mut self, shell: &mut dyn Shell, fx: &mut Effects) {
        let mut batch = std::mem::take(&mut self.effect_batch);
        while !fx.is_empty() {
            batch.extend(fx.drain());
            for effect in batch.drain(..) {
                self.run_effect(shell, effect, fx);
            }
        }
        self.effect_batch = batch;
    }

    fn run_effect(&mut self, shell: &mut dyn Shell, effect: Effect, fx: &mut Effects) {
        match effect {
            // The call ends with a draw.
            Effect::Redraw => {}
            Effect::Close(window) => {
                if let Some(toplevel) = self.window_toplevels.get(&window) {
                    toplevel.send_close();
                    self.ping_window(window, crate::xdg_ping::PingReason::Close);
                } else {
                    // Nothing to ask: the window goes now.
                    let last = self.world.close_window(window).unwrap_or_default();
                    let ev = poise_shell::Event::WindowClosed {
                        window,
                        last: Box::new(last),
                    };
                    self.forget_closed_window(window);
                    let _ = shell.event(self, &ev, fx);
                }
            }
            // What the shell starts with waits for the backend to say it is time.
            Effect::Spawn(cmd) if self.shell_starting => self.startup_commands.push(cmd),
            Effect::Spawn(cmd) => {
                let place = shell.place();
                if !self.use_ready_window(&cmd, place.as_ref()) {
                    self.spawn_app(&cmd, place);
                }
            }
            Effect::SwitchVt(vt) => {
                info!(vt, "VT switch requested");
                self.pending_vt_switch = Some(vt);
            }
            Effect::Quit => {
                info!("quit requested");
                self.running = false;
            }
            Effect::Configure(config) => self.configure_engine(*config),
            Effect::ReloadOutputs { changed } => {
                self.request_output_reload(changed);
                // The lid's bindings run again once the shell is back.
                if changed && self.output_mgmt.lid_closed == Some(true) {
                    self.deferred_switch_triggers.push("lid:on");
                }
            }
            Effect::OutputDirectives { target, directives } => {
                self.request_output_directives(&target, &directives);
            }
            Effect::Wallpaper(wallpaper) => self.set_wallpaper(wallpaper),
            Effect::DamageAll => self.scene.damage.mark_full(),
            Effect::DismissPopups => self.dismiss_grabbed_popups(),
            Effect::WarpPointer(warp) => {
                let target = match warp {
                    PointerWarp::Relative { dx, dy } => {
                        let base = self.pending_pointer_warps.last().copied();
                        let base = base.unwrap_or(self.pointer_pos);
                        self.along_screens(base, Point::new(base.x + dx, base.y + dy))
                    }
                    PointerWarp::Absolute(at) => at,
                };
                self.pointer_is_back(false);
                // Moving the pointer gives the shell events: after the call.
                self.pending_pointer_warps.push(target);
            }
            Effect::OutputPower { output, on } => {
                if let Some(id) = self.world.output_named(&output) {
                    self.pending_output_power.push((id, on));
                }
            }
            Effect::ToggleShortcutsInhibitor => self.toggle_focused_inhibitor(),
            Effect::CapturePointer => self.shell_pointer_capture = true,
            Effect::ReleasePointer => self.shell_pointer_capture = false,
            Effect::Timer { token, after_ms } => {
                let due = self.now_ms() + after_ms;
                self.shell_timers.insert(token, due);
            }
            Effect::CursorShape(shape) => self.set_shell_cursor(shape),
            // Answered after the call, with the shell in place again: a command may send input.
            Effect::SwitchLayout { selector, step } => self.switch_layout(&selector, step),
            Effect::EngineCommand(command) => self.engine_commands.push_back(command),
            Effect::TellShortcuts(news) => self.tell_shortcuts(news),
        }
    }

    /// New engine settings from the shell: the input devices take what changed.
    fn configure_engine(&mut self, config: poise_shell::config::EngineConfig) {
        let input_changed = config.input != self.engine_config.input;
        self.transactions
            .set_hold_ms(config.settle_hold_ms.unwrap_or(crate::transaction::HOLD_MS));
        self.engine_config = config;
        let ready = self.engine_config.keep_ready.clone();
        self.set_keep_ready(&ready);
        if input_changed {
            let input = self.engine_config.input.clone();
            // Programs started from now on get the new pointer theme.
            crate::xcursor::configure_theme(
                input
                    .xcursor_theme
                    .as_ref()
                    .map(|t| (t.name.clone(), t.size)),
            );
            self.apply_input_config(&input);
        }
    }

    /// The engine's own records of a window that is gone.
    pub(crate) fn forget_closed_window(&mut self, window: poise_types::WindowId) {
        self.transactions.forget(window);
        self.configure_serials.remove(&window);
        self.live_windows.remove(&window);
        self.let_draw_at.remove(&window);
        self.filmed.borrow_mut().forget(window);
        self.suspension.forget(window);
    }

    /// What waited for the shell to be back: pointer warps (on DRM they wait for the frame) and
    /// switch bindings.
    pub(crate) fn after_shell_call(&mut self) {
        if !self.defer_pointer_warps && !self.pending_pointer_warps.is_empty() {
            let now = self.now_ms() as u32;
            for target in std::mem::take(&mut self.pending_pointer_warps) {
                self.forward_pointer_motion_unconstrained(target, now);
            }
            self.cursor_dirty = true;
        }
        self.tell_input_news();
        self.open_ready_windows();
        for trigger in std::mem::take(&mut self.deferred_switch_triggers) {
            self.handle_switch_trigger(trigger);
        }
    }
}
