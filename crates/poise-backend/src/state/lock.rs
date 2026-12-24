//! The session lock (`ext-session-lock-v1`) and its surfaces.

use std::collections::HashMap;
use std::time::Instant;

use poise_math::{Point, Rect};
use poise_scene::SurfaceId;
use poise_shell::Event;
use poise_types::OutputId;
use smithay::reexports::wayland_protocols::ext::session_lock::v1::server::ext_session_lock_manager_v1::ExtSessionLockManagerV1;
use smithay::reexports::wayland_protocols::ext::session_lock::v1::server::ext_session_lock_surface_v1::ExtSessionLockSurfaceV1;
use smithay::reexports::wayland_protocols::ext::session_lock::v1::server::ext_session_lock_v1::{self, ExtSessionLockV1};
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, DataInit, Dispatch, DisplayHandle, Resource, delegate_dispatch, delegate_global_dispatch};
use smithay::utils::{Logical, Point as SmithayPoint, SERIAL_COUNTER};
use smithay::wayland::selection::data_device::set_data_device_focus;
use smithay::wayland::selection::primary_selection::set_primary_focus;
use smithay::wayland::session_lock::{ExtLockSurfaceUserData, LockSurface, SessionLockHandler, SessionLockManagerGlobalData, SessionLockManagerState, SessionLockState, SessionLocker};
use tracing::{debug, info, warn};

use super::PoiseState;

/// Tracked `ext-session-lock-v1` surface bound to a specific output.
pub struct TrackedLockSurface {
    pub lock_surface: LockSurface,
    pub surface_id: SurfaceId,
    pub output_id: OutputId,
}

/// Lifecycle state of `ext-session-lock-v1`.
pub enum SessionLockStatus {
    Unlocked,
    /// Lock requested; waiting for outputs to present a cleared/lock frame before confirming.
    Locking {
        locker: Option<SessionLocker>,
        owner: ExtSessionLockV1,
        surfaces: HashMap<OutputId, TrackedLockSurface>,
        since: Instant,
    },
    /// Lock confirmed (`ext_session_lock_v1.locked` sent to the lock client).
    Locked {
        /// `None` when the lock is from before this Poise and its client is not back yet.
        owner: Option<ExtSessionLockV1>,
        surfaces: HashMap<OutputId, TrackedLockSurface>,
    },
}

impl SessionLockStatus {
    #[must_use]
    pub fn is_locked(&self) -> bool {
        !matches!(self, Self::Unlocked)
    }

    /// The lock object that holds the session. It can be dead: a crashed locker does not unlock.
    #[must_use]
    pub fn owner(&self) -> Option<&ExtSessionLockV1> {
        match self {
            Self::Unlocked => None,
            Self::Locking { owner, .. } => Some(owner),
            Self::Locked { owner, .. } => owner.as_ref(),
        }
    }

    #[must_use]
    pub fn surfaces(&self) -> Option<&HashMap<OutputId, TrackedLockSurface>> {
        match self {
            Self::Unlocked => None,
            Self::Locking { surfaces, .. } | Self::Locked { surfaces, .. } => Some(surfaces),
        }
    }

    pub fn surfaces_mut(&mut self) -> Option<&mut HashMap<OutputId, TrackedLockSurface>> {
        match self {
            Self::Unlocked => None,
            Self::Locking { surfaces, .. } | Self::Locked { surfaces, .. } => Some(surfaces),
        }
    }
}

impl PoiseState {
    #[must_use]
    pub fn is_session_locked(&self) -> bool {
        self.session_lock.is_locked()
    }

    /// Confirm the pending lock. Backends call [`Self::confirm_session_lock`], which decides when.
    pub(crate) fn confirm_session_lock_presented(&mut self) {
        if let SessionLockStatus::Locking {
            locker,
            owner,
            surfaces,
            ..
        } = &mut self.session_lock
        {
            if let Some(l) = locker.take() {
                l.lock();
                info!("ext-session-lock-v1 confirmed locked after cleared frame presentation");
            }
            self.session_lock = SessionLockStatus::Locked {
                owner: Some(owner.clone()),
                surfaces: std::mem::take(surfaces),
            };
            self.sync_world_lock();
        }
    }

    pub(super) fn reconfigure_lock_surface(&self, output_id: OutputId, rect: Rect) {
        if let Some(lock_surfaces) = self.session_lock.surfaces()
            && let Some(ls) = lock_surfaces.get(&output_id)
        {
            let (_, _, w, h) = rect.to_i32_rounded();
            ls.lock_surface.with_pending_state(|state| {
                state.size = Some((w.max(1) as u32, h.max(1) as u32).into());
            });
            ls.lock_surface.send_configure();
        }
    }

    /// Drop a dead lock surface (Smithay has no callback for it). The session stays locked: a lock
    /// client that dies must never reveal the desktop, so its output turns black instead.
    pub(super) fn forget_lock_surface(&mut self, surface: &WlSurface) {
        let Some(surfaces) = self.session_lock.surfaces_mut() else {
            return;
        };
        let before = surfaces.len();
        surfaces.retain(|_, s| s.lock_surface.wl_surface() != surface);
        if surfaces.len() == before {
            return;
        }
        self.cut_lock_fade("a lock surface is gone");
        let Some(surfaces) = self.session_lock.surfaces_mut() else {
            return;
        };
        let next_focus = surfaces
            .values()
            .map(|s| s.lock_surface.wl_surface())
            .find(|s| s.is_alive())
            .cloned();
        self.forget_surface(&surface.id());
        let focus_lost = self
            .seat
            .get_keyboard()
            .and_then(|k| k.current_focus())
            .is_none_or(|f| f == *surface);
        if focus_lost {
            self.set_lock_keyboard_focus(next_focus);
        }
        self.scene.damage.mark_full();
        self.sync_scene(0.0);
    }

    fn drop_lock_surfaces(&mut self) {
        if let Some(surfaces) = self.session_lock.surfaces_mut() {
            for (_, entry) in surfaces.drain() {
                self.surface_to_id
                    .remove(&entry.lock_surface.wl_surface().id());
                self.surface_id_to_wl.remove(&entry.surface_id);
                self.scene.surfaces.remove(entry.surface_id);
            }
        }
    }

    fn set_lock_keyboard_focus(&mut self, surface: Option<WlSurface>) {
        let serial = SERIAL_COUNTER.next_serial();
        if let Some(keyboard) = self.seat.get_keyboard() {
            keyboard.set_focus(self, surface, serial);
        }
        set_data_device_focus(&self.display_handle, &self.seat, None);
        set_primary_focus(&self.display_handle, &self.seat, None);
    }

    pub(crate) fn lock_surface_focus_at(
        &self,
        pos: Point,
    ) -> Option<(WlSurface, SmithayPoint<f64, Logical>)> {
        let oid = self.output_at(pos).or(self.primary_output_id)?;
        let ls = self.session_lock.surfaces()?.get(&oid)?;
        let rect = self.output_rect_for(oid)?;
        Some((
            ls.lock_surface.wl_surface().clone(),
            SmithayPoint::from((f64::from(rect.x), f64::from(rect.y))),
        ))
    }
}

impl SessionLockHandler for PoiseState {
    fn lock_state(&mut self) -> &mut SessionLockManagerState {
        &mut self.session_lock_state
    }

    fn lock(&mut self, confirmation: SessionLocker) {
        if !self.may_lock(confirmation.ext_session_lock().client().as_ref()) {
            warn!("rejecting a lock request while the lock client is on its way back");
            return;
        }
        // The client was told that the lock holds, and nothing was shown since.
        let confirmed = self.inherits_confirmed_lock();
        match self.session_lock.owner() {
            Some(owner) if owner.is_alive() => {
                // Per ext-session-lock-v1 spec: reject duplicate lock attempts by dropping
                // `confirmation`, which emits `ext_session_lock_v1.finished`.
                warn!("rejecting duplicate ext-session-lock-v1 lock request");
                drop(confirmation);
                return;
            }
            // The spec lets a new client take over a lock whose client died. Nothing else could
            // unlock the session. It goes from locked to locking, so the desktop stays hidden.
            Some(_) => warn!("ext-session-lock-v1 lock client is gone; a new one takes over"),
            None => info!(
                "ext-session-lock-v1 lock requested; clearing regular client focus and hiding scene"
            ),
        }
        // First of all, so that the shell can give up what the pointer holds.
        self.world.set_locked(true);
        self.deliver(&Event::LockChanged);
        // Before the lock holds: apps hear that their fingers and pens are gone, and what a finger
        // drags is let go.
        self.let_go_of_screen_input();
        if self.shell_pointer_capture {
            // Ends the drag as releasing the button does.
            self.forward_pointer_button(0x110, false, self.now_ms() as u32);
        }
        // A gesture the shell holds ends, as cancelled.
        self.cancel_shell_gesture(self.now_ms() as u32);
        // Only from the desktop: after a lock client that died nothing may show through.
        let fades = !self.is_session_locked();
        self.drop_lock_surfaces();
        self.set_lock_keyboard_focus(None);
        let owner = confirmation.ext_session_lock().clone();
        self.session_lock = if confirmed {
            confirmation.lock();
            SessionLockStatus::Locked {
                owner: Some(owner),
                surfaces: HashMap::new(),
            }
        } else {
            SessionLockStatus::Locking {
                owner,
                locker: Some(confirmation),
                surfaces: HashMap::new(),
                since: Instant::now(),
            }
        };
        self.start_lock_fade(fades);
        self.sync_world_lock();
        self.move_pointer_to_lock_surface();
        self.scene.damage.mark_full();
        self.sync_scene(0.0);
    }

    fn unlock(&mut self) {
        info!("ext-session-lock-v1 unlocked; restoring workspace scene and keyboard focus");
        self.let_go_of_screen_input();
        self.drop_lock_surfaces();
        self.session_lock = SessionLockStatus::Unlocked;
        self.lock_fade.end();
        self.sync_world_lock();
        self.deliver(&Event::LockChanged);
        self.scene.damage.mark_full();
        self.refresh_keyboard_focus();
        self.sync_scene(0.0);
        self.return_pointer_from_lock_surface();
    }

    fn new_surface(&mut self, surface: LockSurface, output: WlOutput) {
        // A rejected locker can ask for surfaces before it reads `finished`. They must not replace
        // those of the client that holds the lock.
        let owner = self.session_lock.owner().and_then(Resource::client);
        if owner.is_none() || owner != surface.wl_surface().client() {
            debug!("ignoring an ext-session-lock-v1 surface from a client without the lock");
            return;
        }
        let Some(output_id) = self
            .output_id_for_wl_output(&output)
            .or(self.primary_output_id)
        else {
            warn!("ext-session-lock-v1 surface requested for unknown output");
            return;
        };

        let wl_surface = surface.wl_surface().clone();
        let sid = self.ensure_surface_id(&wl_surface);
        let scale = f64::from(self.output_scale(output_id));
        Self::set_surface_preferred_scale(&wl_surface, scale);

        let rect = self
            .output_rect_for(output_id)
            .unwrap_or_else(|| self.output_rect());
        let (_, _, w, h) = rect.to_i32_rounded();
        surface.with_pending_state(|state| {
            state.size = Some((w.max(1) as u32, h.max(1) as u32).into());
        });
        surface.send_configure();

        let give_focus = self.focused_output().or(self.primary_output_id) == Some(output_id);
        if let Some(surfaces) = self.session_lock.surfaces_mut() {
            surfaces.insert(
                output_id,
                TrackedLockSurface {
                    lock_surface: surface,
                    surface_id: sid,
                    output_id,
                },
            );
        }
        if give_focus {
            self.set_lock_keyboard_focus(Some(wl_surface));
        }
        self.move_pointer_to_lock_surface();
        self.scene.damage.mark_full();
        self.sync_scene(0.0);
    }
}

/// Stands in for this part of Smithay's `delegate_session_lock!`: Smithay 0.7.1 reports an
/// `unlock_and_destroy` on a lock that was never confirmed as an error, but still calls
/// [`SessionLockHandler::unlock`], so any client could unlock the session.
impl Dispatch<ExtSessionLockV1, SessionLockState> for PoiseState {
    fn request(
        state: &mut Self,
        client: &Client,
        lock: &ExtSessionLockV1,
        request: ext_session_lock_v1::Request,
        data: &SessionLockState,
        display: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if matches!(request, ext_session_lock_v1::Request::UnlockAndDestroy)
            && !matches!(&state.session_lock, SessionLockStatus::Locked { owner: Some(owner), .. } if owner == lock)
        {
            warn!("rejecting ext-session-lock-v1 unlock from a client without the lock");
            lock.post_error(
                ext_session_lock_v1::Error::InvalidUnlock,
                "This lock does not hold the session.",
            );
            return;
        }
        <SessionLockManagerState as Dispatch<ExtSessionLockV1, SessionLockState, Self>>::request(
            state, client, lock, request, data, display, data_init,
        );
    }
}

delegate_global_dispatch!(PoiseState: [ExtSessionLockManagerV1: SessionLockManagerGlobalData] => SessionLockManagerState);
delegate_dispatch!(PoiseState: [ExtSessionLockManagerV1: ()] => SessionLockManagerState);
delegate_dispatch!(PoiseState: [ExtSessionLockSurfaceV1: ExtLockSurfaceUserData] => SessionLockManagerState);
