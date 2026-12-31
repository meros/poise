//! The full pass: ask the shell for a plan, apply it, and draw it into the scene.

use std::sync::atomic::Ordering;

use poise_math::Rect;
use poise_shell::{Edges, Focus, Shell, WindowPlan, WindowStates};
use poise_types::{OutputId, Wallpaper, WindowId};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::Resource;
use smithay::utils::{Serial, Size as SmithaySize};

use super::PoiseState;
use super::toplevels::{plan_size, set_layout_states, set_state};
use crate::desktop_compat::monotonic_now;

/// New sizes for a window that come sooner after one another than this are a run of them.
const SIZES_APART_MS: u64 = 100;

impl PoiseState {
    /// Returns whether clients may have something to be told: more than places changed.
    pub(crate) fn refresh_plan_with(&mut self, shell: &mut dyn Shell) -> bool {
        let now = self.now_ms();
        let plan = shell.plan(&self.world, now);
        self.store_plan(plan)
    }

    /// Keep a copy of the shell's plan; `plan_rev` changes with it, unless windows are only at
    /// other places (a drag step), which is copied without an allocation. Returns whether
    /// `plan_rev` changed.
    fn store_plan(&mut self, plan: &poise_shell::Plan) -> bool {
        if self.plan == *plan {
            return false;
        }
        if self.plan.differs_in_frames_only(plan) {
            for (kept, new) in self.plan.windows.values_mut().zip(plan.windows.values()) {
                kept.frame = new.frame;
            }
            return false;
        }
        if self.privacy_changes(plan) {
            // Nothing changes on the screen, but every shared picture of it is out of date.
            let screens: Vec<Rect> = self.world.outputs().map(|(_, o)| o.rect).collect();
            self.scene.damage.add_rects(screens);
        }
        self.plan.clone_from(plan);
        self.plan_rev += 1;
        true
    }

    /// Whether `plan` keeps other things out of shared pictures than the plan until now.
    fn privacy_changes(&self, plan: &poise_shell::Plan) -> bool {
        let is_new = |(w, p): (&WindowId, &WindowPlan)| self.window_privacy(*w) != p.private;
        plan.private_layers != self.plan.private_layers || plan.windows.iter().any(is_new)
    }

    /// Changes whenever the plan does, but for places.
    pub(crate) const fn plan_rev(&self) -> u64 {
        self.plan_rev
    }

    /// The window that the shell's plan gives the keyboard.
    #[must_use]
    pub fn focused_window(&self) -> Option<WindowId> {
        match self.plan.focus {
            Focus::Window(w) => Some(w),
            _ => None,
        }
    }

    /// The plan of `window`, as last applied.
    #[must_use]
    pub fn window_plan(&self, window: WindowId) -> Option<&WindowPlan> {
        self.plan.windows.get(&window)
    }

    /// Whether the shell turned the display of `output` off.
    #[must_use]
    pub fn output_off(&self, output: OutputId) -> bool {
        self.plan.outputs_off.contains(&output)
    }

    /// What the shell drew, as the engine needs it now.
    pub(crate) fn shell_drawn(&self) -> poise_shell::Drawn {
        self.shell.get().drawn(&self.scene, self.now_ms())
    }

    /// Whether a layout change waits for its clients (a transaction in flight) or the
    /// look waits to show a new window: the loop wakes for frames meanwhile, though nothing
    /// moves, so that the transaction applies on its timeout.
    #[must_use]
    pub fn look_settling(&self) -> bool {
        self.transactions.is_settling() || self.shell_drawn().settling
    }

    /// Reconcile `poise-wm` -> `poise-scene`, sync subsurfaces, apply Composition Mode Stack (or
    /// Session Lock) overrides, and tick springs.
    /// Runs the full pass that commits of the last dispatch asked for, if any.
    pub fn flush_scene_sync(&mut self) {
        if self.scene_sync_pending {
            self.sync_scene(0.0);
            // What moved under the pointer hears of it with the answer to its requests.
            self.rebase_pointer();
        }
    }

    pub fn sync_scene(&mut self, dt_secs: f32) {
        // For a grab that something else took over.
        self.settle_app_drag();
        let sampled = self.held_motion.map(|_| self.held_since_ms);
        if self.held_motion.is_some() {
            // The newest place of the pointer, for the cursor and for what it holds alike.
            self.about_to_draw = true;
            self.deliver_held_motion();
            self.about_to_draw = false;
        }
        self.scene
            .sampled_at(sampled.unwrap_or_else(|| self.now_ms()));
        self.with_shell(|shell, me| me.sync_scene_with(shell, dt_secs));
    }

    /// [`Self::sync_scene`] while the shell is out of `self` for a call.
    pub(crate) fn sync_scene_with(&mut self, shell: &mut dyn Shell, dt_secs: f32) {
        self.scene_sync_pending = false;
        // Places and sizes rest within a share of a pixel of the densest output.
        let densest = (self.outputs.values()).fold(1.0_f32, |m, o| m.max(o.scale.clamp(0.25, 8.0)));
        self.scene.set_rest_scale(f64::from(densest));
        // The one clock of all that moves goes on first: the look and the springs draw one moment.
        self.scene.begin(f64::from(dt_secs));
        let now = self.now_ms();
        // The settle phase: a transaction whose clients all answered, or whose timeout passed,
        // applies now, and the look draws its windows at their new rects in this frame.
        let applied = self.transactions.tick(now);
        self.settle_leaving_parts();
        self.draw_desktop(shell, now);
        self.keep_carried_out_of_hits();
        self.release_leaving(shell);
        // After that frame, which cross-fades from the frame each window kept: a window the next
        // transaction holds again keeps the frame it has now; the others show their live buffer.
        for win in applied {
            if let Some(sid) = self.window_surface_id(win) {
                if self.transactions.waits_for(win) {
                    self.scene.surfaces.freeze_current_frame(sid);
                } else {
                    self.scene.surfaces.sync_snapshot_to_live(sid);
                }
            }
        }
        // Which bars hide follows what was drawn (a workspace switcher shows them). One plan
        // for both: each asks the desktop again.
        let plan = shell.plan(&self.world, now);
        if self.plan.hidden_panels != plan.hidden_panels {
            self.plan.hidden_panels.clone_from(&plan.hidden_panels);
        }
        if self.plan.panels_under != plan.panels_under {
            self.plan.panels_under.clone_from(&plan.panels_under);
        }
        self.sync_panels();
        self.sync_lags();
        self.sync_subsurface_rects();
        self.sync_window_views(shell);
        // Titles, app ids, focus, fullscreen and outputs are all in the desktop; mapped is a
        // surface fact. Unchanged, the list for foreign-toplevel clients is unchanged too.
        let foreign_key = (
            self.world.names_rev(),
            self.plan_rev,
            shell.surface_facts(&self.scene),
            self.window_toplevels.len(),
        );
        if self.foreign_toplevels_key != Some(foreign_key) {
            self.foreign_toplevels_key = Some(foreign_key);
            self.sync_wlr_foreign_toplevels();
        }
        self.sync_popup_rects();
        self.sync_ime_popup_rects();

        self.step_lock_fade();
        let mut overrides = Vec::new();
        if !self.lock_hides_desktop() {
            let surfaces = |w| self.window_surface_id(w);
            let frame = poise_shell::Frame {
                world: &self.world,
                held: self.transactions.held(),
                surfaces: &surfaces,
                now_ms: self.now_ms(),
            };
            overrides = shell.overrides(&frame);
        }
        if self.is_session_locked() {
            overrides.extend(self.session_lock_overrides());
        }
        self.scene.set_overrides(overrides);

        if dt_secs > 0.0 {
            let _ = self.scene.advance();
            self.sync_subsurface_rects();
            self.sync_window_views(shell);
            self.sync_popup_rects();
            self.sync_ime_popup_rects();
        }
        // Last, when all of the above has let go of what it held (the frame a window kept until its
        // layout applied, a cross-fade that ended). Not left to the next commit: a client that
        // waits for its buffer commits nothing.
        self.prune_what_was_let_go(shell);
        let _ = self.scene.commit_damage_diff();
        crate::counters::PAINT_PATCHES.store(self.scene.paint_order_patches(), Ordering::Relaxed);
        let orders = self.scene.paint_order_cache_rebuilds();
        crate::counters::PAINT_ORDERS.store(orders, Ordering::Relaxed);
        self.refresh_idle_inhibit();
        self.refresh_suspended();
    }

    /// Tell the scene which windows have not drawn the size they were asked for, each with its
    /// subsurfaces.
    fn sync_lags(&mut self) {
        for (&window, toplevel) in &self.window_toplevels {
            if let Some(&sid) = self.surface_to_id.get(&toplevel.wl_surface().id()) {
                let lags = self.transactions.lags(window);
                self.scene.surfaces.set_lags(sid, lags);
            }
        }
        for sub in self.subsurfaces.values() {
            let parent = self.scene.surfaces.get(sub.parent_surface);
            let lags = parent.is_some_and(|s| s.lags);
            self.scene.surfaces.set_lags(sub.surface_id, lags);
        }
    }

    /// Make the desktop anew where something changed, with the styles of this moment, and let
    /// the look draw it.
    fn draw_desktop(&mut self, shell: &mut dyn Shell, now: u64) {
        self.sync_world_seat();
        let toplevels = &self.window_toplevels;
        let surface_ids = &self.surface_to_id;
        let surfaces = |w| {
            let toplevel = toplevels.get(&w)?;
            surface_ids.get(&toplevel.wl_surface().id()).copied()
        };
        let frame = poise_shell::Frame {
            world: &self.world,
            held: self.transactions.held(),
            surfaces: &surfaces,
            now_ms: now,
        };
        // The look runs only when what it reads changed, or something moves.
        if shell.draw(&frame, &mut self.scene) {
            crate::counters::SCENE_SYNCS.fetch_add(1, Ordering::Relaxed);
            // Kept for what places itself on a window while the shell is out of its box for a
            // call (popups, subsurfaces): the scene pass runs inside the call.
            self.window_anchors.clear();
            for &window in self.window_toplevels.keys() {
                if let Some(node) = shell.anchor(window) {
                    self.window_anchors.insert(window, node);
                }
            }
        }
    }

    /// The scene node a window's surface is drawn at (`Shell::anchor`), also inside a shell
    /// call, where the anchors of the shell's last draw stand in.
    pub(crate) fn window_anchor(&self, window: WindowId) -> Option<poise_scene::SceneNodeId> {
        if self.shell.is_out() {
            self.window_anchors.get(&window).copied()
        } else {
            self.shell.get().anchor(window)
        }
    }

    pub(crate) fn set_wallpaper(&mut self, wallpaper: Option<Wallpaper>) {
        if self.wallpaper != wallpaper {
            // Decoded off the drawing thread; the screen keeps the old picture meanwhile.
            if let Some(Wallpaper::Image(path)) = &wallpaper {
                poise_render::gles::prefetch_wallpaper(path);
            }
            self.wallpaper = wallpaper;
            // Nothing in the scene moved, so an idle output would keep the old one.
            self.scene.damage.mark_full();
        }
    }

    /// Tell the clients what the shell's plan says (contract 1), inside the transaction
    /// that the caller formed:
    /// - a window whose plan has a new serial (the WM asked to configure it) gets a configure,
    ///   also when it repeats the last one; its frame freezes until it answers;
    /// - every window whose size, fullscreen or tiled state changed without that gets one;
    /// - keyboard focus follows the plan's focus, and the activated state with it.
    pub(crate) fn apply_plan_with(&mut self, shell: &mut dyn Shell) {
        let now = self.now_ms();
        let plan = shell.plan(&self.world, now);
        self.store_plan(plan);
        // Windows that are told another size out of sight, or come into sight: they may draw at once.
        let mut may_draw = Vec::new();
        // Windows in sight that are told another size.
        let mut resizes = Vec::new();
        let mut told = false;
        for (&window, wp) in &plan.windows {
            let Some(toplevel) = self.window_toplevels.get(&window) else {
                continue;
            };
            let known = self.configure_serials.insert(window, wp.serial);
            let shows = if wp.live {
                self.live_windows.insert(window)
            } else {
                self.live_windows.remove(&window);
                false
            };
            // One that just mapped has just drawn.
            if shows && known.is_some() {
                may_draw.push(window);
            }
            let last = known.unwrap_or(0);
            // A suspended app may not draw: not one that comes into sight, and not one that has
            // to answer. In a configure of its own, so that no transaction waits for this alone.
            if known.is_some()
                && (shows || wp.serial != last)
                && self.suspension.let_draw(window, toplevel, now)
            {
                toplevel.send_pending_configure();
                told = true;
            }
            if wp.serial == last {
                continue;
            }
            told = true;
            let size = Some(SmithaySize::from(plan_size(wp)));
            // The app chose this size: it has it already, so nothing waits for its answer.
            if toplevel.with_pending_state(|state| state.size != size)
                && self.own_sizes.has_already(window, plan_size(wp))
            {
                let _ = Self::configure_toplevel(toplevel, plan_size(wp), &wp.states);
                continue;
            }
            if let Some(&sid) = self.surface_to_id.get(&toplevel.wl_surface().id()) {
                self.scene.surfaces.freeze_current_frame(sid);
            }
            if !wp.live && toplevel.with_pending_state(|state| state.size != size) {
                may_draw.push(window);
            }
            let resized = toplevel.with_pending_state(|state| state.size != size);
            if let Some(serial) = Self::configure_toplevel(toplevel, plan_size(wp), &wp.states) {
                if resized {
                    if wp.live && known.is_some() {
                        resizes.push((window, serial, plan_size(wp)));
                    }
                    self.transactions.send_size(window, serial);
                } else {
                    self.transactions.send(window, serial);
                }
            }
        }
        // Whatever made the change (a key, IPC, a config reload, undo, another window becoming
        // fullscreen), a window whose state or content size changed is told.
        let mut sent = Vec::new();
        for (&window, toplevel) in &self.window_toplevels {
            // The first configure has the state and content size in it.
            if !toplevel.is_initial_configure_sent() {
                continue;
            }
            let wp = plan.windows.get(&window);
            // A drag that resizes the window says so; that alone is no layout change, so it
            // goes out of the transaction.
            let resizing = wp.is_some_and(|p| p.states.resizing);
            let resizing_changed = toplevel.with_pending_state(|state| {
                set_state(state, xdg_toplevel::State::Resizing, resizing)
            });
            let states = wp.map_or(
                WindowStates {
                    tiled: Edges::ALL,
                    ..WindowStates::default()
                },
                |p| p.states,
            );
            let content_size = wp.map(|p| SmithaySize::from(plan_size(p)));
            let mut resized = false;
            let changed = toplevel.with_pending_state(|state| {
                let mut changed = set_layout_states(state, &states);
                if let Some(sz) = content_size
                    && state.size != Some(sz)
                {
                    state.size = Some(sz);
                    changed = true;
                    resized = true;
                    if wp.is_some_and(|p| !p.live) {
                        may_draw.push(window);
                    }
                }
                changed
            });
            told |= changed;
            if changed {
                if self.suspension.let_draw(window, toplevel, now) {
                    may_draw.push(window);
                }
                let serial = toplevel.send_configure();
                if resized && let Some(wp) = wp.filter(|p| p.live) {
                    resizes.push((window, serial, plan_size(wp)));
                }
                sent.push((window, serial, resized));
            } else if resizing_changed {
                toplevel.send_pending_configure();
            }
        }
        let focus = plan.focus;
        for (window, serial, resized) in sent {
            if let Some(sid) = self.window_surface_id(window) {
                self.scene.surfaces.freeze_current_frame(sid);
            }
            if resized {
                self.transactions.send_size(window, serial);
            } else {
                self.transactions.send(window, serial);
            }
        }
        // A drag or a held key tells one size after the other: only the first of a run may be drawn
        // ahead of a frame, and then the frames keep the pace. Each of them comes on top of what
        // the frames let the app draw.
        for &(window, ..) in &resizes {
            let last = self.sized_at.insert(window, now);
            let first = last.is_none_or(|at| now.saturating_sub(at) >= SIZES_APART_MS);
            if first && !plan.dragging {
                self.draws_at_once.insert(window);
                may_draw.push(window);
            }
        }
        // After the configures, so that an app that draws on its callback has the new size by
        // then. And out now: what follows may draw a frame, and this need not wait for it.
        for window in may_draw {
            told = true;
            self.let_draw_now(window);
        }
        if told {
            let _ = self.display_handle.flush_clients();
        }
        if !resizes.is_empty() {
            self.note_resizes(&resizes);
        }
        if focus != self.applied_focus && !self.is_session_locked() {
            self.refresh_keyboard_focus();
        }
    }

    /// `resizes` were told their new sizes just now ([`crate::resize_times`]).
    fn note_resizes(&self, resizes: &[(WindowId, Serial, (i32, i32))]) {
        let mut times = self.resize_times.borrow_mut();
        let asked = times.asked(self.change_began);
        for &(window, serial, new) in resizes {
            let old = self.committed_size(window);
            if old == new {
                // It came back after a live switch, say: it has nothing to draw anew.
                times.forget(window);
                continue;
            }
            let output = self.window_plan(window).and_then(|p| p.output);
            times.told(window, output, serial, (old, new), asked);
        }
        times.flushed(asked, monotonic_now(), |w| {
            self.window_waits_for_callback(w)
        });
    }

    /// The size of `window` as its client last drew it.
    pub(crate) fn committed_size(&self, window: WindowId) -> (i32, i32) {
        self.world.window(window).map_or((0, 0), |w| w.size)
    }

    /// Whether the clock of what moves runs ([`Self::sync_scene`]): something is on its way, or
    /// waits for a time.
    #[must_use]
    pub fn motion_runs(&self) -> bool {
        self.scene.has_active_animations() || self.look_animating() || self.look_settling()
    }

    /// Whether the look runs a timed effect (a window opening or closing, a resize
    /// crossfade): the loop keeps drawing until it ends, as it does for
    /// the scene's springs.
    #[must_use]
    pub fn look_animating(&self) -> bool {
        self.shell_drawn().animating
    }
}
