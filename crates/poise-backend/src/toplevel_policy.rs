//! First-commit placement of `xdg_toplevel`s (Wayland-native and X11 through satellite):
//! tag X11 windows with `shell: xwayland`, then tile or float them by
//! [`poise_wm::placement::initial_placement`].

use std::collections::HashSet;

use poise_wm::{WindowHints, WindowId, WindowShell, initial_placement};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::compositor::with_states;
use smithay::wayland::shell::xdg::SurfaceCachedState;
use tracing::debug;

use crate::state::PoiseState;

/// Windows whose initial placement has been decided.
#[derive(Default)]
pub struct ToplevelPolicy {
    placed: HashSet<WindowId>,
}

impl ToplevelPolicy {
    pub fn forget(&mut self, window: WindowId) {
        self.placed.remove(&window);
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
    pub(crate) fn place_new_toplevel(&mut self, window: WindowId, surface: &WlSurface) {
        if !self.toplevel_policy.placed.insert(window) {
            return;
        }
        let hints = self.toplevel_hints(window, surface);
        let placement = initial_placement(&hints);
        debug!(?window, ?hints, ?placement, "initial toplevel placement");
        let mut events = self.wm.set_window_shell(window, hints.shell);
        let parent = self.parent_window(window);
        let size = hints.fixed_size().map(|(w, h)| (w as f32, h as f32));
        events.extend(self.wm.apply_initial_placement(window, placement, size));
        events.extend(self.wm.set_transient_for(window, parent));
        if !events.is_empty() {
            self.process_wm_events(events);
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
