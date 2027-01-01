//! Frozen apps: ping a window's client (`xdg_wm_base.ping`) when the user deals with it, and
//! record a client that does not answer in time.
//!
//! A window is pinged when it gets the keyboard focus, when the user clicks it and when it is
//! asked to close (`kill`, or a taskbar's close over foreign-toplevel management).
//!
//! A client that has not answered after [`PING_TIMEOUT`] (Mutter's default) is "not
//! responding": the log says so, and `poisectl debug dump` lists it with its windows under
//! `xdg_ping`. When it answers later, the log says it responds again. Nothing is killed and no
//! dialog is shown.
//!
//! The Sway IPC tree has no field for this (`urgent` means something else), so it is not there.
//! A "not responding" look (dimming the window, a title suffix) would need the look to read this
//! state per window. It is not built.
//!
//! Pings are per client, not per window: one `xdg_wm_base` answers for all its windows, so a
//! client with a ping in flight is not pinged again.
//!
//! `pings` keeps the questions. This file asks them and tells what came of it.

use std::time::Duration;

use calloop::RegistrationToken;
use calloop::timer::{TimeoutAction, Timer};
use poise_types::WindowId;
use poise_wayland::ClientId;
use serde_json::{Value, json};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use tracing::{debug, info, warn};

mod pings;

use pings::{Ping, Pings};

use crate::clock;
use crate::state::PoiseState;

/// How long a client may take to answer a ping before it counts as not responding.
pub const PING_TIMEOUT: Duration = Duration::from_secs(5);

/// Why a window was pinged, for the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PingReason {
    Focus,
    Click,
    Close,
}

impl PingReason {
    fn as_str(self) -> &'static str {
        match self {
            Self::Focus => "focus",
            Self::Click => "click",
            Self::Close => "close",
        }
    }
}

/// Pings in flight and clients that stopped answering.
pub(crate) type XdgPing = Pings<ClientId, RegistrationToken>;

impl PoiseState {
    /// Ping the client of `window`, unless it already has a ping in flight.
    pub(crate) fn ping_window(&mut self, window: WindowId, reason: PingReason) {
        self.prune_xdg_pings();
        let Some(&surface) = self.window_toplevels.get(&window) else {
            return; // It is gone.
        };
        let object = self.clients.surfaces.object(surface);
        let Some(client) = object.and_then(Resource::client) else {
            return;
        };
        let id = client.id();
        if self.xdg_ping.is_open(&id) {
            return;
        }
        if !self.clients.ping(surface) {
            debug!("xdg ping not sent");
            return;
        }
        let asked = id.clone();
        let timer = Timer::from_duration(PING_TIMEOUT);
        let alarm = self.loop_handle.insert_source(timer, move |_, _, state| {
            state.xdg_ping_rang(&asked, reason);
            TimeoutAction::Drop
        });
        let alarm = alarm
            .map_err(|err| warn!("xdg ping: cannot schedule the timeout: {err}"))
            .ok();
        let sent = clock::now();
        self.xdg_ping.sent(
            id,
            Ping {
                sent,
                window,
                alarm,
            },
        );
    }

    /// Ping the window that `surface` belongs to (a hook for keyboard focus changes).
    pub(crate) fn ping_surface_window(&mut self, surface: Option<&WlSurface>, reason: PingReason) {
        if let Some(window) = surface.and_then(|s| self.window_of(s)) {
            self.ping_window(window, reason);
        }
    }

    /// Ping the window under the pointer (a hook for button presses).
    pub(crate) fn ping_window_under_pointer(&mut self) {
        if let Some(poise_input::SceneHit::Surface(hit)) =
            poise_input::hit_test_scene(&self.scene, self.pointer_pos)
            && let Some(window) = hit.window_id
        {
            self.ping_window(window, PingReason::Click);
        }
    }

    /// The client `id` answered.
    pub(crate) fn xdg_client_pong(&mut self, id: &ClientId) {
        let Some(answer) = self.xdg_ping.answered(id, clock::now()) else {
            return;
        };
        if let Some(alarm) = answer.alarm {
            // An answered ping does not wake the loop 5 s later.
            self.loop_handle.remove(alarm);
        }
        if let Some(silent) = answer.was_silent {
            info!(
                window = answer.window.raw(),
                app_id = %self.ping_app_ids(id).join(","),
                silent_ms = silent.as_millis() as u64,
                "client responds again"
            );
        }
    }

    /// Forget pings to clients that are gone.
    fn prune_xdg_pings(&mut self) {
        for alarm in self.xdg_ping.keep(|id| self.clients.can_pong(id)) {
            self.loop_handle.remove(alarm);
        }
    }

    /// The client `id` had [`PING_TIMEOUT`] to answer.
    fn xdg_ping_rang(&mut self, id: &ClientId, reason: PingReason) {
        self.prune_xdg_pings();
        if let Some(ping) = self.xdg_ping.rang(id) {
            warn!(
                window = ping.window.raw(),
                app_id = %self.ping_app_ids(id).join(","),
                reason = reason.as_str(),
                waited_ms = clock::since(ping.sent).as_millis() as u64,
                "client not responding"
            );
        }
    }

    /// Windows of the client `id`.
    fn ping_windows(&self, id: &ClientId) -> Vec<WindowId> {
        let mut windows: Vec<WindowId> = self
            .window_toplevels
            .iter()
            .filter(|(_, s)| {
                let client = self.clients.surfaces.object(**s).and_then(Resource::client);
                client.is_some_and(|c| c.id() == *id)
            })
            .map(|(&w, _)| w)
            .collect();
        windows.sort_by_key(|w| w.raw());
        windows
    }

    fn ping_app_ids(&self, id: &ClientId) -> Vec<String> {
        let mut ids: Vec<String> = self
            .ping_windows(id)
            .into_iter()
            .filter_map(|w| Some(self.world.window(w)?.app_id.clone()))
            .collect();
        ids.dedup();
        ids
    }

    /// The pings for `poisectl debug dump`.
    pub(crate) fn xdg_ping_json(&self) -> Value {
        let silent = self.xdg_ping.silent();
        let unresponsive: Vec<Value> = silent
            .filter(|(id, _)| self.clients.can_pong(id))
            .map(|(id, since)| {
                json!({
                    "windows": self.ping_windows(id).iter().map(|w| w.raw()).collect::<Vec<_>>(),
                    "app_ids": self.ping_app_ids(id),
                    "silent_ms": clock::since(since).as_millis() as u64,
                })
            })
            .collect();
        let counts = self.xdg_ping.counts();
        json!({
            "timeout_ms": PING_TIMEOUT.as_millis() as u64,
            "sent": counts.sent,
            "answered": counts.answered,
            "pending": counts.open,
            "timers": counts.alarms,
            "unresponsive": unresponsive,
        })
    }
}
