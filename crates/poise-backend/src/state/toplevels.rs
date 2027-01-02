//! Windows: what their apps do with them, and what they are told.

use poise_shell::{DecorationWish, Edges, SizeRule, WindowPlan, WindowStates};
use poise_types::{SurfaceId, WindowId};
use poise_wayland::{
    Clients, Serial, Sides, TitleBar, TitleBarWish, ToplevelAct, ToplevelEvent, ToplevelState,
};

use super::PoiseState;
use crate::clock::monotonic_now;

impl PoiseState {
    /// The initial configure of a window that mapped before it was sent one: what the plan says.
    pub(crate) fn configure_from_plan(&mut self, window: WindowId) {
        let now = self.now_ms();
        let plan = self.shell.get_mut().plan(&self.world, now);
        let (Some(wp), Some(&surface)) = (
            plan.windows.get(&window),
            self.window_toplevels.get(&window),
        ) else {
            return;
        };
        self.configure_serials.insert(window, wp.serial);
        let size = plan_size(wp);
        if let Some(serial) = Self::configure_toplevel(&mut self.clients, surface, size, &wp.states)
        {
            self.transactions.send_size(window, serial);
        }
    }

    /// Send the window `surface` a configure with the content size `size` and `states`. Returns its
    /// serial when it changes something the client was last told, for
    /// [`crate::transaction::Transactions::send`]: as sway's `should_configure`, a configure
    /// that repeats the last one is nothing to wait for.
    pub(crate) fn configure_toplevel(
        clients: &mut Clients<PoiseState>,
        surface: SurfaceId,
        size: (i32, i32),
        states: &WindowStates,
    ) -> Option<Serial> {
        clients.plan_toplevel(surface, |state| {
            state.size = Some(size);
            set_layout_states(state, states);
            state.activated = states.activated;
            state.resizing = states.resizing;
        });
        let changed = clients.toplevel_has_news(surface);
        clients.configure_toplevel(surface).filter(|_| changed)
    }
}

/// The states and the capabilities of a toplevel that say how it is laid out.
pub(super) const fn set_layout_states(state: &mut ToplevelState, states: &WindowStates) {
    state.fullscreen = states.fullscreen;
    state.maximised = states.maximised;
    state.tiled = Sides {
        left: states.tiled.left,
        right: states.tiled.right,
        top: states.tiled.top,
        bottom: states.tiled.bottom,
    };
    state.can_maximise = states.can_maximise;
    state.can_minimise = states.can_minimise;
}

impl PoiseState {
    pub(crate) fn toplevel_event(&mut self, event: ToplevelEvent) {
        match event {
            ToplevelEvent::Opened { surface } => self.toplevel_opened(surface),
            ToplevelEvent::Did { surface, act } => self.toplevel_did(surface, act),
            ToplevelEvent::Closed { surface } => self.toplevel_closed(surface),
            ToplevelEvent::Ponged { client } => self.xdg_client_pong(&client),
        }
    }

    fn toplevel_opened(&mut self, surface: SurfaceId) {
        let Some(object) = self.clients.surfaces.object(surface).cloned() else {
            return;
        };
        self.ensure_surface_id(&object);
        self.pending_toplevels.insert(surface);
        self.update_surface_output(&object);
        // GTK says it of the surface, which may not have been a window then.
        if let Some(wish) = self.clients.title_bar_wish(surface) {
            self.title_bar_asked(surface, wish);
        }
    }

    fn title_bar_asked(&mut self, surface: SurfaceId, wish: TitleBarWish) {
        let wish = match wish {
            TitleBarWish::Open => DecorationWish::Open,
            TitleBarWish::Drawn(TitleBar::App) => DecorationWish::Client,
            TitleBarWish::Drawn(TitleBar::Host) => DecorationWish::Server,
        };
        self.decoration_asked(surface, wish);
    }

    fn toplevel_closed(&mut self, surface: SurfaceId) {
        self.pending_toplevels.remove(&surface);
        self.forget_ready_window(surface);
        self.toplevel_policy.forget_surface(surface);
        if let Some(&window) = self.surface_to_window.get(&surface) {
            self.unmap_toplevel(window);
        }
        // The surface itself may live on, and become another window.
        self.activation.forget_surface(surface);
        self.surface_latest_buffer.remove(&surface);
        self.scene.surfaces.remove(surface);
        self.prune_unused_textures();
    }

    fn toplevel_did(&mut self, surface: SurfaceId, act: ToplevelAct) {
        let window = self.surface_to_window.get(&surface).copied();
        match act {
            ToplevelAct::Title => {
                self.crash_if_asked(surface);
                if let Some(window) = window {
                    self.toplevel_renamed(window, surface);
                }
            }
            ToplevelAct::Parent => {
                if let Some(window) = window {
                    self.toplevel_parent_changed(window, surface);
                }
            }
            ToplevelAct::Fullscreen { on, screen } => {
                self.toplevel_fullscreen_requested(surface, on, screen);
            }
            // The shell does it for some windows. The answer is what the window has then.
            ToplevelAct::Maximise(on) => self.toplevel_maximise_requested(surface, on),
            ToplevelAct::Minimise => self.toplevel_minimise_requested(surface),
            ToplevelAct::Move => self.toplevel_dragged(window, poise_shell::Request::Move),
            ToplevelAct::Resize(sides) => {
                let edges = Edges {
                    left: sides.left,
                    right: sides.right,
                    top: sides.top,
                    bottom: sides.bottom,
                };
                self.toplevel_dragged(window, poise_shell::Request::Resize { edges });
            }
            ToplevelAct::TitleBar(wish) => {
                self.title_bar_asked(surface, wish);
            }
            ToplevelAct::Answered(serial) => {
                let mut times = self.resize_times.borrow_mut();
                if let Some(window) = window.filter(|_| !times.is_idle()) {
                    times.acked(window, serial, monotonic_now());
                }
            }
            ToplevelAct::Modal(on) => {
                if let Some(window) = window {
                    self.toplevel_modal_changed(window, on);
                }
            }
        }
    }

    /// The app drags its window.
    fn toplevel_dragged(&mut self, window: Option<WindowId>, request: poise_shell::Request) {
        // A drag ends when the button comes up, which a finger or a pen in the app has not.
        if self.is_session_locked() || self.pressed_without_button() {
            return;
        }
        if let Some(window) = window {
            self.drag_for_client(window, request);
        }
    }

    /// For the tests of what happens when Poise does.
    fn crash_if_asked(&self, surface: SurfaceId) {
        if let Some(deadly) = crate::host::CRASH_ON_TITLE.get() {
            let title = self
                .clients
                .toplevel_wish(surface)
                .and_then(|says| says.title);
            assert!(title.as_ref() != Some(deadly), "asked to crash on {deadly}");
        }
    }
}

/// The content size a window plan gives a client: exact, or 0 x 0 (the client picks).
pub(super) fn plan_size(wp: &WindowPlan) -> (i32, i32) {
    match wp.size {
        SizeRule::Exact(size) => (size.w as i32, size.h as i32),
        SizeRule::ClientChooses { .. } => (0, 0),
    }
}
