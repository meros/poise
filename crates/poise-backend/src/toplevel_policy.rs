//! What a toplevel asks for before it maps, kept until it is a window of `World`, and
//! `xdg_toplevel.set_fullscreen` as a request to the shell. Placement on the first commit is the
//! WM's ([`poise_wm::WmState::window_opened`]).

use std::collections::HashMap;

use poise_shell::{Decoration, Event, Request};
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
    /// Surfaces that asked for fullscreen before their first commit, with the output they named.
    early_fullscreen: HashMap<ObjectId, Option<OutputId>>,
    /// `xdg-decoration` modes asked for before the first commit.
    decoration_wishes: HashMap<ObjectId, Option<Decoration>>,
}

impl ToplevelPolicy {
    pub fn forget_surface(&mut self, surface: &ObjectId) {
        self.early_fullscreen.remove(surface);
        self.decoration_wishes.remove(surface);
    }

    pub(crate) fn take_early_fullscreen(&mut self, surface: &ObjectId) -> Option<Option<OutputId>> {
        self.early_fullscreen.remove(surface)
    }

    /// The early fullscreen request of a toplevel that has not mapped, left in place.
    pub(crate) fn early_fullscreen(&self, surface: &ObjectId) -> Option<Option<OutputId>> {
        self.early_fullscreen.get(surface).copied()
    }

    /// The decoration wish of a toplevel that has not mapped, left in place.
    pub(crate) fn decoration_wish(&self, surface: &ObjectId) -> Option<Decoration> {
        self.decoration_wishes.get(surface).copied().flatten()
    }

    pub(crate) fn wish_decoration(&mut self, surface: ObjectId, wish: Option<Decoration>) {
        self.decoration_wishes.insert(surface, wish);
    }

    pub(crate) fn take_decoration_wish(&mut self, surface: &ObjectId) -> Option<Decoration> {
        self.decoration_wishes.remove(surface).flatten()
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
            if on {
                self.toplevel_policy
                    .early_fullscreen
                    .insert(key.clone(), output);
            } else {
                self.toplevel_policy.early_fullscreen.remove(&key);
            }
            // Past its initial configure but not mapped: the answer is a new configure with the
            // rect it will map at, fullscreen or not.
            if toplevel.is_initial_configure_sent() && self.pending_toplevels.contains_key(&key) {
                let surface = toplevel.wl_surface().clone();
                let sid = self.ensure_surface_id(&surface);
                self.configure_unmapped_toplevel(&surface, toplevel, sid);
            }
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
        let events = self.deliver(&Event::Request { window, request });
        debug!(%window, on, ?output, "client asked for fullscreen");
        self.process_wm_events(events);
        // A change was sent by `sync_toplevel_fullscreen`.
        if self
            .window_plan(window)
            .is_some_and(|p| p.states.fullscreen)
            == before
        {
            Self::answer_with_configure(toplevel);
        }
    }

    /// `maximize`, `unmaximize` and `minimize`. The shell decides; the client hears the state it
    /// has then.
    pub(crate) fn toplevel_requested(&mut self, toplevel: &ToplevelSurface, request: Request) {
        if let Some(&window) = self.surface_to_window.get(&toplevel.wl_surface().id()) {
            let events = self.deliver(&Event::Request { window, request });
            if !events.is_empty() {
                self.process_wm_events(events);
            }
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
