//! Idle inhibitors (`zwp_idle_inhibitor_v1`) count only while their surface can be seen.
//!
//! A browser asks for one while a tab plays video, a video call while it runs. Counting every
//! inhibitor kept the screen awake for a tab on another workspace. As in sway
//! (`sway/desktop/idle_inhibit_v1.c`), an inhibitor on a window counts while the window is
//! visible: on a workspace that is shown, not hidden in the scratchpad, not behind a fullscreen
//! window or an inactive tab. Poise also asks that its output be on: a screen turned off with
//! `output … power off` shows nothing to keep awake. An inhibitor on a layer surface counts while
//! it is mapped and shown on an output that is on. On any other surface (a bare surface) it counts.
//!
//! While the session is locked (from the lock request, before it is confirmed, until unlock) only
//! an inhibitor on a mapped lock surface counts, as in sway 1.12 (`sway_idle_inhibit_v1_is_active`):
//! a video playing behind the lock screen must not keep the screen lit.
//!
//! Visibility changes with the tree, so `refresh_idle_inhibit` runs at the end of every
//! `sync_scene`: after workspace switches, closes, scratchpad moves, tab changes, fullscreen,
//! output power changes, lock, unlock and commits (a lock surface getting its buffer). It only
//! tells the idle notifier when the answer changes.

use serde_json::{Value, json};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::backend::ObjectId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::compositor::get_parent;
use tracing::info;

use std::collections::HashMap;

use poise_types::OutputId;
use smithay::reexports::wayland_server::Weak;

use crate::state::PoiseState;

/// What the inhibitors are on, and whether the idle notifier was last told to stay awake.
#[derive(Debug, Default)]
pub struct IdleInhibit {
    surfaces: HashMap<ObjectId, Weak<WlSurface>>,
    inhibited: bool,
}

impl PoiseState {
    /// Hook for `IdleInhibitHandler::inhibit`.
    pub(crate) fn idle_inhibitor_added(&mut self, surface: &WlSurface) {
        self.idle_inhibitors.insert(surface.id());
        self.idle_inhibit
            .surfaces
            .insert(surface.id(), surface.downgrade());
        self.refresh_idle_inhibit();
    }

    /// Hook for `IdleInhibitHandler::uninhibit`.
    pub(crate) fn idle_inhibitor_removed(&mut self, surface: &WlSurface) {
        self.idle_inhibitors.remove(&surface.id());
        self.idle_inhibit.surfaces.remove(&surface.id());
        self.refresh_idle_inhibit();
    }

    /// Tell the idle notifier whether a visible inhibitor exists, if that changed.
    pub(crate) fn refresh_idle_inhibit(&mut self) {
        // smithay does not call `uninhibit` when a client dies: forget inhibitors on dead surfaces.
        let surfaces = &mut self.idle_inhibit.surfaces;
        surfaces.retain(|_, w| w.upgrade().is_ok());
        self.idle_inhibitors.retain(|k| surfaces.contains_key(k));
        let active = self.active_idle_inhibitors();
        let inhibited = active > 0;
        if inhibited != self.idle_inhibit.inhibited {
            self.idle_inhibit.inhibited = inhibited;
            info!(
                inhibited,
                active,
                inhibitors = self.idle_inhibitors.len(),
                "idle inhibition changed"
            );
            self.idle_notifier_state.set_is_inhibited(inhibited);
        }
    }

    fn active_idle_inhibitors(&self) -> usize {
        self.idle_inhibitors
            .iter()
            .filter(|key| self.idle_inhibitor_counts(key))
            .count()
    }

    fn idle_inhibitor_counts(&self, key: &ObjectId) -> bool {
        let Some(surface) = self
            .idle_inhibit
            .surfaces
            .get(key)
            .and_then(|w| w.upgrade().ok())
        else {
            return false;
        };
        // Subsurfaces count as their root: the window or layer surface they belong to.
        let mut root = surface;
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        if self.is_session_locked() {
            return self
                .session_lock
                .surfaces()
                .and_then(|all| all.values().find(|l| *l.lock_surface.wl_surface() == root))
                .and_then(|l| self.scene.surfaces.get(l.surface_id))
                .is_some_and(|s| s.live_buffer.is_some());
        }
        let root_key = root.id();
        if let Some(&window) = self.surface_to_window.get(&root_key) {
            return self.window_plan(window).is_some_and(|p| p.live)
                && self.output_is_on(self.window_plan(window).and_then(|p| p.output));
        }
        if let Some(layer) = self.layer_surfaces.get(&root_key) {
            let shown = self.scene.get(layer.scene_node).is_some_and(|n| n.visible);
            return layer.mapped && shown && self.output_is_on(layer.output_id);
        }
        true
    }

    fn output_is_on(&self, output: Option<OutputId>) -> bool {
        output
            .and_then(|id| self.shell.wm.outputs.get(&id))
            .is_some_and(|o| o.power)
    }

    /// The inhibitors for `poisectl debug dump`.
    pub(crate) fn idle_inhibit_json(&self) -> Value {
        json!({
            "inhibited": self.idle_inhibit.inhibited,
            "inhibitors": self.idle_inhibitors.len(),
            "visible": self.active_idle_inhibitors(),
        })
    }
}
