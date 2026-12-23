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
//! state per window; that belongs after v0.8 step 3, when the look gets its own input.
//!
//! Pings are per client, not per window: one `xdg_wm_base` answers for all its windows, so a
//! client with a ping in flight is not pinged again.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use calloop::RegistrationToken;
use calloop::timer::{TimeoutAction, Timer};
use poise_types::WindowId;
use serde_json::{Value, json};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::backend::ClientId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::SERIAL_COUNTER;
use smithay::wayland::shell::xdg::ShellClient;
use tracing::{debug, info, warn};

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

#[derive(Debug)]
struct PendingPing {
    shell: ShellClient,
    sent: Instant,
    window: WindowId,
    reason: PingReason,
    /// The timeout timer, removed when the client answers or goes away, so that an answered ping
    /// does not wake the loop 5 s later. `None` once it has fired.
    timer: Option<RegistrationToken>,
}

/// Pings in flight and clients that stopped answering.
#[derive(Debug, Default)]
pub struct XdgPing {
    pending: HashMap<ClientId, PendingPing>,
    /// Clients past the timeout, with when they stopped answering.
    unresponsive: HashMap<ClientId, Instant>,
    sent: u64,
    answered: u64,
}

impl PoiseState {
    /// Ping the client of `window`, unless it already has a ping in flight.
    pub(crate) fn ping_window(&mut self, window: WindowId, reason: PingReason) {
        self.prune_xdg_pings();
        let Some(toplevel) = self.window_toplevels.get(&window) else {
            return; // X11 windows and windows that are gone have no xdg_wm_base.
        };
        let Some(client) = toplevel.wl_surface().client() else {
            return;
        };
        let id = client.id();
        if self.xdg_ping.pending.contains_key(&id) {
            return;
        }
        let shell = toplevel.client();
        if let Err(err) = shell.send_ping(SERIAL_COUNTER.next_serial()) {
            debug!(?err, "xdg ping not sent");
            return;
        }
        self.xdg_ping.sent += 1;
        self.xdg_ping.pending.insert(
            id.clone(),
            PendingPing {
                shell,
                sent: Instant::now(),
                window,
                reason,
                timer: None,
            },
        );
        let timer = Timer::from_duration(PING_TIMEOUT);
        let client = id.clone();
        match self.loop_handle.insert_source(timer, move |_, _, state| {
            if let Some(p) = state.xdg_ping.pending.get_mut(&client) {
                p.timer = None;
            }
            state.check_xdg_ping_timeouts();
            TimeoutAction::Drop
        }) {
            Ok(token) => {
                if let Some(p) = self.xdg_ping.pending.get_mut(&id) {
                    p.timer = Some(token);
                }
            }
            Err(err) => warn!("xdg ping: cannot schedule the timeout: {err}"),
        }
    }

    fn cancel_ping_timer(&self, ping: &PendingPing) {
        if let Some(token) = ping.timer {
            self.loop_handle.remove(token);
        }
    }

    /// Ping the window that `surface` belongs to (a hook for keyboard focus changes).
    pub(crate) fn ping_surface_window(&mut self, surface: Option<&WlSurface>, reason: PingReason) {
        if let Some(&window) = surface.and_then(|s| self.surface_to_window.get(&s.id())) {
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

    /// Hook for `XdgShellHandler::client_pong`.
    pub(crate) fn xdg_client_pong(&mut self, shell: &ShellClient) {
        let Some(id) = self
            .xdg_ping
            .pending
            .iter()
            .find(|(_, p)| p.shell == *shell)
            .map(|(id, _)| id.clone())
        else {
            return;
        };
        let ping = self.xdg_ping.pending.remove(&id);
        if let Some(p) = &ping {
            self.cancel_ping_timer(p);
        }
        self.xdg_ping.answered += 1;
        if let Some(since) = self.xdg_ping.unresponsive.remove(&id) {
            info!(
                window = ping.map(|p| p.window.raw()),
                app_id = %self.ping_app_ids(&id).join(","),
                silent_ms = since.elapsed().as_millis() as u64,
                "client responds again"
            );
        }
    }

    /// Forget pings to clients that are gone.
    fn prune_xdg_pings(&mut self) {
        let gone: Vec<ClientId> = self
            .xdg_ping
            .pending
            .iter()
            .filter(|(_, p)| !p.shell.alive())
            .map(|(id, _)| id.clone())
            .collect();
        for id in gone {
            if let Some(p) = self.xdg_ping.pending.remove(&id) {
                self.cancel_ping_timer(&p);
            }
        }
        let ping = &mut self.xdg_ping;
        ping.unresponsive
            .retain(|id, _| ping.pending.contains_key(id));
    }

    /// Mark clients whose ping is older than [`PING_TIMEOUT`] as not responding.
    pub(crate) fn check_xdg_ping_timeouts(&mut self) {
        self.prune_xdg_pings();
        let late: Vec<(ClientId, WindowId, PingReason, Instant)> = self
            .xdg_ping
            .pending
            .iter()
            .filter(|(id, p)| {
                p.sent.elapsed() >= PING_TIMEOUT && !self.xdg_ping.unresponsive.contains_key(id)
            })
            .map(|(id, p)| (id.clone(), p.window, p.reason, p.sent))
            .collect();
        for (id, window, reason, sent) in late {
            warn!(
                window = window.raw(),
                app_id = %self.ping_app_ids(&id).join(","),
                reason = reason.as_str(),
                waited_ms = sent.elapsed().as_millis() as u64,
                "client not responding"
            );
            self.xdg_ping.unresponsive.insert(id, sent);
        }
    }

    /// Windows of the client `id`.
    fn ping_windows(&self, id: &ClientId) -> Vec<WindowId> {
        let mut windows: Vec<WindowId> = self
            .window_toplevels
            .iter()
            .filter(|(_, t)| t.wl_surface().client().is_some_and(|c| c.id() == *id))
            .map(|(&w, _)| w)
            .collect();
        windows.sort_by_key(|w| w.raw());
        windows
    }

    fn ping_app_ids(&self, id: &ClientId) -> Vec<String> {
        let mut ids: Vec<String> = self
            .ping_windows(id)
            .into_iter()
            .filter_map(|w| {
                let node = self.shell.wm.window_to_node.get(&w)?;
                Some(
                    self.shell
                        .wm
                        .containers
                        .get(node)?
                        .as_leaf()?
                        .app_id
                        .clone(),
                )
            })
            .collect();
        ids.dedup();
        ids
    }

    /// Whether `window`'s client stopped answering pings.
    #[must_use]
    pub fn is_window_unresponsive(&self, window: WindowId) -> bool {
        self.window_toplevels
            .get(&window)
            .and_then(|t| t.wl_surface().client())
            .is_some_and(|c| self.xdg_ping.unresponsive.contains_key(&c.id()))
    }

    /// The pings for `poisectl debug dump`.
    pub(crate) fn xdg_ping_json(&self) -> Value {
        let unresponsive: Vec<Value> = self
            .xdg_ping
            .unresponsive
            .iter()
            .filter(|(id, _)| {
                self.xdg_ping
                    .pending
                    .get(*id)
                    .is_some_and(|p| p.shell.alive())
            })
            .map(|(id, since)| {
                json!({
                    "windows": self.ping_windows(id).iter().map(|w| w.raw()).collect::<Vec<_>>(),
                    "app_ids": self.ping_app_ids(id),
                    "silent_ms": since.elapsed().as_millis() as u64,
                })
            })
            .collect();
        json!({
            "timeout_ms": PING_TIMEOUT.as_millis() as u64,
            "sent": self.xdg_ping.sent,
            "answered": self.xdg_ping.answered,
            "pending": self.xdg_ping.pending.len(),
            "timers": self.xdg_ping.pending.values().filter(|p| p.timer.is_some()).count(),
            "unresponsive": unresponsive,
        })
    }
}
