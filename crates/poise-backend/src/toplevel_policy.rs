//! First-commit placement of `xdg_toplevel`s (Wayland-native and X11 through satellite):
//! tag X11 windows with `shell: xwayland`, then tile or float them by
//! [`poise_wm::placement::initial_placement`].

use std::collections::{HashMap, HashSet};

use poise_wm::{OutputId, WindowHints, WindowId, WindowShell, WmEvent, initial_placement};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::backend::ObjectId;
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::compositor::with_states;
use smithay::wayland::shell::xdg::{SurfaceCachedState, ToplevelSurface};
use tracing::debug;

use crate::state::PoiseState;

/// Windows whose initial placement has been decided.
#[derive(Default)]
pub struct ToplevelPolicy {
    placed: HashSet<WindowId>,
    /// Surfaces that asked for fullscreen before their first commit, with the output they named.
    early_fullscreen: HashMap<ObjectId, Option<OutputId>>,
}

impl ToplevelPolicy {
    pub fn forget(&mut self, window: WindowId) {
        self.placed.remove(&window);
    }

    /// `window` comes back with `surface` and keeps the place it had.
    pub fn returned(&mut self, window: WindowId, surface: &ObjectId) {
        self.placed.insert(window);
        self.early_fullscreen.remove(surface);
    }

    pub fn forget_surface(&mut self, surface: &ObjectId) {
        self.early_fullscreen.remove(surface);
    }
}

fn nonzero(size: (i32, i32)) -> Option<(i32, i32)> {
    (size.0 > 0 || size.1 > 0).then_some(size)
}

impl PoiseState {
    /// Hints Poise can read from a toplevel at its first commit.
    fn toplevel_hints(&self, window: WindowId, surface: &WlSurface) -> WindowHints {
        let shell = if self.is_xwayland_surface(surface) {
            WindowShell::Xwayland
        } else {
            WindowShell::XdgShell
        };
        let has_parent = self
            .window_toplevels
            .get(&window)
            .is_some_and(|t| t.parent().is_some());
        let (min, max) = with_states(surface, |states| {
            let mut cached = states.cached_state.get::<SurfaceCachedState>();
            let c = cached.current();
            ((c.min_size.w, c.min_size.h), (c.max_size.w, c.max_size.h))
        });
        WindowHints {
            shell,
            has_parent,
            min_size: nonzero(min),
            max_size: nonzero(max),
            ..WindowHints::default()
        }
    }

    /// Run once per toplevel, on its first commit (before its first configure is answered).
    /// The caller processes the events.
    pub(crate) fn place_new_toplevel(
        &mut self,
        window: WindowId,
        surface: &WlSurface,
    ) -> Vec<WmEvent> {
        if !self.toplevel_policy.placed.insert(window) {
            return Vec::new();
        }
        let hints = self.toplevel_hints(window, surface);
        let placement = initial_placement(&hints);
        debug!(?window, ?hints, ?placement, "initial toplevel placement");
        let mut events = self.wm.set_window_shell(window, hints.shell);
        let parent = self.parent_window(window);
        let size = hints.fixed_size().map(|(w, h)| (w as f32, h as f32));
        events.extend(self.wm.apply_initial_placement(window, placement, size));
        events.extend(self.wm.set_transient_for(window, parent));
        if let Some(output) = self.toplevel_policy.early_fullscreen.remove(&surface.id()) {
            // As in sway, a window that opens on another output does not take the focus there.
            events.extend(self.fullscreen_window(window, output, false));
        }
        events
    }

    fn fullscreen_window(
        &mut self,
        window: WindowId,
        output: Option<OutputId>,
        follow: bool,
    ) -> Vec<WmEvent> {
        match output {
            Some(output) => self.wm.set_window_fullscreen_on(window, output, follow),
            None => self.wm.set_window_fullscreen(window, true),
        }
    }

    /// `xdg_toplevel.set_fullscreen` and `unset_fullscreen`. Always answered with a configure,
    /// also when nothing changes; before the first commit, the first configure is the answer.
    pub(crate) fn toplevel_fullscreen_requested(
        &mut self,
        toplevel: &ToplevelSurface,
        on: bool,
        output: Option<&WlOutput>,
    ) {
        let output = output.and_then(|o| self.output_id_for_wl_output(o));
        let key = toplevel.wl_surface().id();
        let Some(&window) = self.surface_to_window.get(&key) else {
            if on {
                self.toplevel_policy.early_fullscreen.insert(key, output);
            } else {
                self.toplevel_policy.early_fullscreen.remove(&key);
            }
            return;
        };
        let before = self.wm.is_window_fullscreen(window);
        let events = if on {
            self.fullscreen_window(window, output, true)
        } else {
            self.wm.set_window_fullscreen(window, false)
        };
        debug!(%window, on, ?output, "client asked for fullscreen");
        self.process_wm_events(events);
        // A change was sent by `sync_toplevel_fullscreen`.
        if self.wm.is_window_fullscreen(window) == before {
            Self::answer_with_configure(toplevel);
        }
    }

    /// Repeat the current state to a client that asked for something it does not get.
    pub(crate) fn answer_with_configure(toplevel: &ToplevelSurface) {
        // Nothing may be sent before the first commit, which gets a configure anyway.
        if toplevel.is_initial_configure_sent() {
            toplevel.send_configure();
        }
    }

    /// The window that `xdg_toplevel.set_parent` named for `window`.
    fn parent_window(&self, window: WindowId) -> Option<WindowId> {
        let parent = self.window_toplevels.get(&window)?.parent()?;
        self.surface_to_window.get(&parent.id()).copied()
    }

    /// `xdg_toplevel.set_parent` after the window was mapped: float it, like a new dialog.
    pub(crate) fn toplevel_parent_changed(&mut self, window: WindowId, has_parent: bool) {
        if !self.toplevel_policy.placed.contains(&window) {
            return;
        }
        let mut events = Vec::new();
        if has_parent {
            events = self
                .wm
                .apply_initial_placement(window, poise_wm::Placement::Floating, None);
        }
        let parent = self.parent_window(window);
        events.extend(self.wm.set_transient_for(window, parent));
        if !events.is_empty() {
            self.process_wm_events(events);
        }
    }
}
