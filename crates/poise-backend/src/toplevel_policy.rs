//! What a toplevel asks for before it maps, kept until it is a window of `World`, and what it asks
//! for later (fullscreen, maximised, minimised) as requests to the shell. Placement on the first
//! commit is the WM's ([`poise_wm::WmState::window_opened`]).

use std::collections::HashMap;

use poise_shell::{AskedEarly, DecorationWish, Event, Request};
use poise_types::OutputId;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::backend::ObjectId;
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::wayland::shell::xdg::ToplevelSurface;
use tracing::debug;

use crate::state::PoiseState;

/// Requests of toplevels that are not windows yet.
#[derive(Default)]
pub struct ToplevelPolicy {
    asked_early: HashMap<ObjectId, AskedEarly>,
    /// What `xdg-decoration` asked for before the first commit.
    decoration_wishes: HashMap<ObjectId, DecorationWish>,
    /// The output a toplevel will open on, as its first configure had it.
    opens_on: HashMap<ObjectId, OutputId>,
}

impl ToplevelPolicy {
    pub fn forget_surface(&mut self, surface: &ObjectId) {
        self.asked_early.remove(surface);
        self.decoration_wishes.remove(surface);
        self.opens_on.remove(surface);
    }

    pub(crate) fn set_opens_on(&mut self, surface: ObjectId, output: Option<OutputId>) {
        match output {
            Some(output) => self.opens_on.insert(surface, output),
            None => self.opens_on.remove(&surface),
        };
    }

    pub(crate) fn opens_on(&self, surface: &ObjectId) -> Option<OutputId> {
        self.opens_on.get(surface).copied()
    }

    pub(crate) fn take_asked_early(&mut self, surface: &ObjectId) -> AskedEarly {
        self.asked_early.remove(surface).unwrap_or_default()
    }

    /// The same, left in place.
    pub(crate) fn asked_early(&self, surface: &ObjectId) -> AskedEarly {
        self.asked_early.get(surface).copied().unwrap_or_default()
    }

    /// The decoration wish of a toplevel that has not mapped, left in place.
    pub(crate) fn decoration_wish(&self, surface: &ObjectId) -> DecorationWish {
        self.decoration_wishes
            .get(surface)
            .copied()
            .unwrap_or_default()
    }

    pub(crate) fn wish_decoration(&mut self, surface: ObjectId, wish: DecorationWish) {
        self.decoration_wishes.insert(surface, wish);
    }

    pub(crate) fn take_decoration_wish(&mut self, surface: &ObjectId) -> DecorationWish {
        self.decoration_wishes.remove(surface).unwrap_or_default()
    }
}

impl PoiseState {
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
            self.asks_early(toplevel, |asked| asked.fullscreen = on.then_some(output));
            return;
        };
        let before = self
            .window_plan(window)
            .is_some_and(|p| p.states.fullscreen);
        let request = if on {
            Request::Fullscreen {
                output,
                before_open: false,
            }
        } else {
            Request::Unfullscreen
        };
        debug!(%window, on, ?output, "client asked for fullscreen");
        self.deliver(&Event::Request { window, request });
        // A change was sent by `sync_toplevel_fullscreen`.
        if self
            .window_plan(window)
            .is_some_and(|p| p.states.fullscreen)
            == before
        {
            Self::answer_with_configure(toplevel);
        }
    }

    /// A toplevel that has not mapped asks for something. Past its initial configure, the answer is
    /// a new one with the rect it will map at.
    fn asks_early(&mut self, toplevel: &ToplevelSurface, ask: impl FnOnce(&mut AskedEarly)) {
        let surface = toplevel.wl_surface().clone();
        let key = surface.id();
        ask(self
            .toplevel_policy
            .asked_early
            .entry(key.clone())
            .or_default());
        if toplevel.is_initial_configure_sent() && self.pending_toplevels.contains_key(&key) {
            let sid = self.ensure_surface_id(&surface);
            self.configure_unmapped_toplevel(&surface, toplevel, sid);
        }
    }

    /// `set_maximized` and `unset_maximized`. The shell decides; the client hears the state it has
    /// then.
    pub(crate) fn toplevel_maximise_requested(&mut self, toplevel: &ToplevelSurface, on: bool) {
        let Some(&window) = self.surface_to_window.get(&toplevel.wl_surface().id()) else {
            self.asks_early(toplevel, |asked| asked.maximised = on);
            return;
        };
        let request = if on {
            Request::Maximise { before_open: false }
        } else {
            Request::Unmaximise
        };
        self.deliver(&Event::Request { window, request });
        Self::answer_with_configure(toplevel);
    }

    /// `set_minimized`. An app can put away only the window with the focus: some games do it by
    /// themselves when they lose it, and would be gone when the user comes back.
    pub(crate) fn toplevel_minimise_requested(&mut self, toplevel: &ToplevelSurface) {
        let window = self.surface_to_window.get(&toplevel.wl_surface().id());
        if let Some(window) = window
            .copied()
            .filter(|w| self.focused_window() == Some(*w))
        {
            let request = Request::Minimise;
            self.deliver(&Event::Request { window, request });
        }
        Self::answer_with_configure(toplevel);
    }

    /// Repeat the current state to a client that asked for something it does not get.
    pub(crate) fn answer_with_configure(toplevel: &ToplevelSurface) {
        // Nothing may be sent before the first commit, which gets a configure anyway.
        if toplevel.is_initial_configure_sent() {
            toplevel.send_configure();
        }
    }
}
