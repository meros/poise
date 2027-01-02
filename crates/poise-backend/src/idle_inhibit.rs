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
//! The user can have a window keep the screen awake too, with a rule (`inhibit_idle`). The shell says
//! which ones do now ([`poise_shell::WindowPlan::keeps_awake`]). They never count while the session
//! is locked.
//!
//! Visibility changes with the tree, so `refresh_idle_inhibit` runs at the end of every
//! `sync_scene`: after workspace switches, closes, scratchpad moves, tab changes, fullscreen,
//! output power changes, lock, unlock and commits (a lock surface getting its buffer). It only
//! tells the idle notifier when the answer changes.

use std::collections::BTreeSet;
use std::time::Duration;

use poise_types::{OutputId, SurfaceId, WindowId};
use serde_json::{Value, json};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::compositor::get_parent;
use tracing::info;

use crate::state::PoiseState;

/// The window or layer surface that `surface` belongs to: a subsurface counts as that.
fn root_of(surface: &WlSurface) -> WlSurface {
    std::iter::successors(Some(surface.clone()), get_parent)
        .last()
        .expect("it starts with one")
}

impl PoiseState {
    /// Tell the idle notifier whether a visible inhibitor exists, if that changed.
    pub(crate) fn refresh_idle_inhibit(&mut self) {
        let active = self.active_idle_inhibitors();
        let by_rule = self.kept_awake_by_rule();
        let inhibited = active + by_rule > 0;
        if inhibited != self.idle_inhibited {
            self.idle_inhibited = inhibited;
            let inhibitors = self.clients.idle_inhibitors().count();
            info!(
                inhibited,
                active, by_rule, inhibitors, "idle inhibition changed"
            );
            self.clients.keep_awake(inhibited, self.now_ms());
        }
    }

    /// How long until somebody waited long enough for the user to do nothing. While the apps of the
    /// last Poise come back nobody has: what keeps the screen awake may not be there yet.
    pub(crate) fn next_idle(&self) -> Option<Duration> {
        if self.apps_come_back() {
            return None;
        }
        let due = self.clients.next_idle()?;
        Some(Duration::from_millis(due.saturating_sub(self.now_ms())))
    }

    /// Tell who waits for it that the user is idle.
    pub(crate) fn tick_idle(&mut self) {
        if self.apps_come_back() {
            return;
        }
        self.clients.tell_idle(self.now_ms());
    }

    fn active_idle_inhibitors(&self) -> usize {
        self.clients
            .idle_inhibitors()
            .filter(|surface| self.idle_inhibitor_counts(*surface))
            .count()
    }

    /// How many windows keep the screen awake by rule.
    fn kept_awake_by_rule(&self) -> usize {
        if self.is_session_locked() {
            return 0;
        }
        let windows = self.plan.windows.values();
        windows.filter(|plan| plan.keeps_awake).count()
    }

    pub(crate) fn windows_with_idle_inhibitors(&self) -> BTreeSet<WindowId> {
        let surfaces = self.clients.idle_inhibitors();
        let objects = surfaces.filter_map(|id| self.clients.surfaces.object(id));
        objects
            .filter(|surface| surface.is_alive())
            .filter_map(|surface| self.window_of(&root_of(surface)))
            .collect()
    }

    fn idle_inhibitor_counts(&self, surface: SurfaceId) -> bool {
        let surface = self.clients.surfaces.object(surface);
        let Some(surface) = surface.filter(|s| s.is_alive()) else {
            return false;
        };
        let root = root_of(surface);
        if self.is_session_locked() {
            let root = self.clients.surfaces.id(&root);
            return root
                .filter(|root| self.lock_screens.shows(*root))
                .and_then(|root| self.scene.surfaces.get(root))
                .is_some_and(|s| s.live_buffer.is_some());
        }
        if let Some(window) = self.window_of(&root) {
            return self.window_plan(window).is_some_and(|p| p.live)
                && self.output_is_on(self.window_plan(window).and_then(|p| p.output));
        }
        if let Some(layer) = self.layer_of(&root) {
            let shown = self.scene.get(layer.scene_node).is_some_and(|n| n.visible);
            return layer.mapped && shown && self.output_is_on(layer.output_id);
        }
        true
    }

    fn output_is_on(&self, output: Option<OutputId>) -> bool {
        output.is_some_and(|id| self.world.output(id).is_some() && !self.output_off(id))
    }

    /// The inhibitors for `poisectl debug dump`.
    pub(crate) fn idle_inhibit_json(&self) -> Value {
        json!({
            "inhibited": self.idle_inhibited,
            "inhibitors": self.clients.idle_inhibitors().count(),
            "visible": self.active_idle_inhibitors(),
            "by_rule": self.kept_awake_by_rule(),
        })
    }
}
