//! The session lock (`ext-session-lock-v1`) and its surfaces.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use poise_math::{Point, Rect};
use poise_shell::Event;
use poise_types::{OutputId, SurfaceId};
use smithay::reexports::wayland_protocols::ext::session_lock::v1::server::ext_session_lock_manager_v1::ExtSessionLockManagerV1;
use smithay::reexports::wayland_protocols::ext::session_lock::v1::server::ext_session_lock_surface_v1::ExtSessionLockSurfaceV1;
use smithay::reexports::wayland_protocols::ext::session_lock::v1::server::ext_session_lock_v1::{self, ExtSessionLockV1};
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, DataInit, Dispatch, DisplayHandle, Resource, delegate_dispatch, delegate_global_dispatch};
use smithay::utils::{Logical, Point as SmithayPoint, SERIAL_COUNTER, Serial};
use smithay::wayland::compositor::{
    BufferAssignment, SurfaceAttributes, SurfaceData, add_pre_commit_hook, with_states,
};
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

/// On a lock surface that `poise-host` replays, until its client answers this Poise itself.
///
/// The picture of a lock surface must have the size that its client acked last, or the client is
/// disconnected. In a replay the host acks for the client, and then sends the picture that the
/// client drew for the last Poise. After a change of scale, mode or transform that picture has
/// another size, and so do the frames that the client sent before it heard of this Poise. They are
/// taken as they are: the screen stays locked, and around a smaller picture it shows what a lock
/// without a picture shows.
#[derive(Default)]
struct ReplayedLockSurface {
    /// The last configure that the host acked. Another one is acked by the client, and from there
    /// on the protocol holds.
    acked_by_host: Option<Serial>,
    /// The buffer of the commit that Smithay is checking.
    aside: Option<BufferAssignment>,
}

impl ReplayedLockSurface {
    fn with<T>(states: &SurfaceData, f: impl FnOnce(&mut Self) -> T) -> Option<T> {
        let this = states.data_map.get::<Mutex<Self>>()?;
        Some(f(&mut this.lock().unwrap_or_else(PoisonError::into_inner)))
    }

    /// Before Smithay's check: put a new buffer aside, so that its size is not looked at. That a
    /// configure was acked, and that the buffer is not taken away, is still checked.
    fn put_aside(surface: &WlSurface, returning: bool) {
        with_states(surface, |states| {
            let acked = acked_configure(states);
            Self::with(states, |this| {
                if returning || this.acked_by_host.is_none() {
                    this.acked_by_host = acked;
                }
                if this.acked_by_host != acked {
                    return;
                }
                let mut attributes = states.cached_state.get::<SurfaceAttributes>();
                let buffer = &mut attributes.pending().buffer;
                if matches!(buffer, Some(BufferAssignment::NewBuffer(_))) {
                    this.aside = buffer.take();
                }
            });
        });
    }

    /// After Smithay's check.
    fn put_back(surface: &WlSurface) {
        with_states(surface, |states| {
            if let Some(buffer) = Self::with(states, |this| this.aside.take()).flatten() {
                let mut attributes = states.cached_state.get::<SurfaceAttributes>();
                attributes.pending().buffer = Some(buffer);
            }
        });
    }
}

/// The configure that was acked last on a lock surface.
fn acked_configure(states: &SurfaceData) -> Option<Serial> {
    let attributes = states.data_map.get::<Mutex<_>>()?;
    let mut attributes = attributes.lock().unwrap_or_else(PoisonError::into_inner);
    // Smithay does not export the type of these attributes. This never runs: it says which they are.
    let _ = |lock: &LockSurface| lock.get_pending_state(&mut attributes);
    attributes.configure_serial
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
        /// It held already, with a lock client that died.
        held: bool,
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

    /// Whether the next Poise has to start locked if this one ended now.
    #[must_use]
    pub fn holds(&self) -> bool {
        matches!(self, Self::Locked { .. } | Self::Locking { held: true, .. })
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
            // One without a screen can have had the keyboard.
            self.keep_keyboard_on_lock();
            return;
        }
        self.cut_lock_fade("a lock surface is gone");
        self.forget_content(&surface.id());
        self.keep_keyboard_on_lock();
        self.scene.damage.mark_full();
        self.sync_scene(0.0);
    }

    fn drop_lock_surfaces(&mut self) {
        if let Some(surfaces) = self.session_lock.surfaces_mut() {
            for (_, entry) in surfaces.drain() {
                self.scene.surfaces.remove(entry.surface_id);
            }
        }
    }

    /// The keyboard is on a lock surface that shows, if there is one: a toolkit drops keys for
    /// another. That of the screen with the focus comes first.
    pub(super) fn keep_keyboard_on_lock(&mut self) {
        let Some(surfaces) = self.session_lock.surfaces() else {
            return;
        };
        let alive = |s: &&TrackedLockSurface| s.lock_surface.wl_surface().is_alive();
        let now = self.seat.get_keyboard().and_then(|k| k.current_focus());
        let all = || surfaces.values().filter(alive);
        if now.is_some_and(|now| all().any(|s| *s.lock_surface.wl_surface() == now)) {
            return;
        }
        let focused = self.focused_output().or(self.primary_output_id);
        let next = all().min_by_key(|s| (Some(s.output_id) != focused, s.output_id));
        let next = next.map(|s| s.lock_surface.wl_surface().clone());
        self.set_lock_keyboard_focus(next);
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
        self.cancel_app_drag();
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
        // Without an owner it was only asked for, in the last Poise.
        let held = self.session_lock.holds() && self.session_lock.owner().is_some();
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
                held,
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
        // The client may not have heard yet that the screen is gone. It is told a size, so that it
        // does not wait for one, and the surface shows nowhere.
        let screen = self.clients.screen(&output);
        let Some(output_id) = screen.or(self.primary_output_id) else {
            warn!("ext-session-lock-v1 surface requested without any screen");
            return;
        };

        let wl_surface = surface.wl_surface().clone();
        let sid = self.ensure_surface_id(&wl_surface);
        let scale = f64::from(self.output_scale(output_id));
        self.set_surface_preferred_scale(&wl_surface, scale);

        let rect = self
            .output_rect_for(output_id)
            .unwrap_or_else(|| self.output_rect());
        let (_, _, w, h) = rect.to_i32_rounded();
        surface.with_pending_state(|state| {
            state.size = Some((w.max(1) as u32, h.max(1) as u32).into());
        });
        surface.send_configure();
        if screen.is_none() {
            debug!("an ext-session-lock-v1 surface for a screen that is gone");
            return;
        }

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
        } else {
            self.keep_keyboard_on_lock();
        }
        self.move_pointer_to_lock_surface();
        self.scene.damage.mark_full();
        self.sync_scene(0.0);
    }
}

/// Stands in for this part of Smithay's `delegate_session_lock!`: a replayed lock surface needs
/// [`ReplayedLockSurface`].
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
        let replayed = match &request {
            ext_session_lock_v1::Request::GetLockSurface { surface, .. }
                if state.is_returning(client) =>
            {
                Some(surface.clone())
            }
            _ => None,
        };
        // Hooks run in the order they are added: these two go around the one that Smithay adds.
        if let Some(surface) = &replayed {
            with_states(surface, |states| {
                states
                    .data_map
                    .insert_if_missing_threadsafe(|| Mutex::new(ReplayedLockSurface::default()));
            });
            add_pre_commit_hook::<Self, _>(surface, |state, _, surface| {
                let returning = surface.client().is_some_and(|c| state.is_returning(&c));
                ReplayedLockSurface::put_aside(surface, returning);
            });
        }
        <SessionLockManagerState as Dispatch<ExtSessionLockV1, SessionLockState, Self>>::request(
            state, client, lock, request, data, display, data_init,
        );
        if let Some(surface) = &replayed {
            add_pre_commit_hook::<Self, _>(surface, |_, _, surface| {
                ReplayedLockSurface::put_back(surface);
            });
        }
    }
}

delegate_global_dispatch!(PoiseState: [ExtSessionLockManagerV1: SessionLockManagerGlobalData] => SessionLockManagerState);
delegate_dispatch!(PoiseState: [ExtSessionLockManagerV1: ()] => SessionLockManagerState);
delegate_dispatch!(PoiseState: [ExtSessionLockSurfaceV1: ExtLockSurfaceUserData] => SessionLockManagerState);
