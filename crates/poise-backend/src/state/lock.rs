//! The screens while the session is locked: what shows the lock on each of them, and who gets the
//! keys.
//!
//! Whether it is locked, and who can unlock it, is for `poise_wayland` to say ([`Clients::is_locked`]).
//! That changes before anything here runs.
//!
//! [`Clients::is_locked`]: poise_wayland::Clients::is_locked

use std::collections::BTreeMap;
use std::time::Instant;

use poise_math::{Point, Rect};
use poise_shell::Event;
use poise_types::{OutputId, SurfaceId};
use poise_wayland::{LockEvent, NewPicture};
use smithay::backend::renderer::buffer_dimensions;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point as SmithayPoint, SERIAL_COUNTER};
use smithay::wayland::compositor::{BufferAssignment, SurfaceAttributes, with_states};
use smithay::wayland::selection::data_device::set_data_device_focus;
use smithay::wayland::selection::primary_selection::set_primary_focus;
use smithay::wayland::viewporter::ViewportCachedState;
use tracing::{debug, info, warn};

use super::PoiseState;

/// The lock on the screens.
#[derive(Debug)]
pub struct LockScreens {
    /// The surface that shows it on a screen. One without shows that it is locked and no more.
    pub(crate) surfaces: BTreeMap<OutputId, SurfaceId>,
    /// From when on a frame can count as one without the desktop.
    pub(crate) since: Instant,
}

impl LockScreens {
    pub(super) fn new() -> Self {
        Self {
            surfaces: BTreeMap::new(),
            since: Instant::now(),
        }
    }

    pub(crate) fn shows(&self, surface: SurfaceId) -> bool {
        self.surfaces.values().any(|s| *s == surface)
    }

    /// The screen that `surface` shows the lock on.
    pub(crate) fn screen_of(&self, surface: SurfaceId) -> Option<OutputId> {
        let mut all = self.surfaces.iter();
        all.find(|(_, s)| **s == surface).map(|(o, _)| *o)
    }
}

fn size_of(rect: Rect) -> (u32, u32) {
    let (_, _, w, h) = rect.to_i32_rounded();
    (w.max(1) as u32, h.max(1) as u32)
}

/// What `surface` is about to commit.
fn new_picture(surface: &WlSurface) -> NewPicture {
    with_states(surface, |states| {
        let stretched = states
            .cached_state
            .get::<ViewportCachedState>()
            .pending()
            .dst;
        let mut attributes = states.cached_state.get::<SurfaceAttributes>();
        let attributes = attributes.pending();
        match &attributes.buffer {
            None => NewPicture::Same,
            Some(BufferAssignment::Removed) => NewPicture::Empty,
            Some(BufferAssignment::NewBuffer(buffer)) => {
                let size = buffer_dimensions(buffer).map(|size| {
                    let turn = attributes.buffer_transform.into();
                    stretched.unwrap_or_else(|| size.to_logical(attributes.buffer_scale, turn))
                });
                NewPicture::Sized(size.map(|s| (s.w as u32, s.h as u32)))
            }
        }
    })
}

impl PoiseState {
    #[must_use]
    pub fn is_session_locked(&self) -> bool {
        self.clients.is_locked()
    }

    pub(crate) fn lock_event(&mut self, event: LockEvent) {
        match event {
            LockEvent::Asked { was_open } => self.session_is_locked(was_open),
            LockEvent::Surface { surface, screen } => self.lock_surface_came(surface, screen),
            LockEvent::SurfaceGone { surface } => self.lock_surface_gone(surface),
            LockEvent::Unlocked => self.session_is_open(),
        }
    }

    fn session_is_locked(&mut self, was_open: bool) {
        if was_open {
            info!("session lock: asked for; hiding the desktop");
        } else {
            warn!("session lock: another lock client takes over");
        }
        self.lock_screens.since = Instant::now();
        // Only from the desktop: after a lock client that died nothing may show through.
        self.start_lock_fade(was_open);
        self.cancel_app_drag();
        self.sync_world_lock();
        // First of all, so that the shell can give up what the pointer holds.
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
        self.drop_lock_surfaces();
        self.set_lock_keyboard_focus(None);
        self.move_pointer_to_lock_surface();
        self.scene.damage.mark_full();
        self.sync_scene(0.0);
    }

    fn session_is_open(&mut self) {
        info!("session lock: unlocked; the desktop is back");
        self.let_go_of_screen_input();
        self.drop_lock_surfaces();
        self.lock_fade.end();
        self.sync_world_lock();
        self.deliver(&Event::LockChanged);
        self.scene.damage.mark_full();
        self.refresh_keyboard_focus();
        self.sync_scene(0.0);
        self.return_pointer_from_lock_surface();
    }

    fn lock_surface_came(&mut self, surface: SurfaceId, screen: Option<OutputId>) {
        let Some(object) = self.clients.surfaces.object(surface).cloned() else {
            return;
        };
        // The client may not have heard yet that the screen is gone. It is told a size, so that it
        // does not wait for one, and the surface shows nowhere.
        let Some(sized_as) = screen.or(self.primary_output_id) else {
            warn!("session lock: a surface, and no screen for it");
            return;
        };
        self.ensure_surface_id(&object);
        self.set_surface_preferred_scale(&object, f64::from(self.output_scale(sized_as)));
        let rect = self
            .output_rect_for(sized_as)
            .unwrap_or_else(|| self.output_rect());
        self.clients.resize_lock_surface(surface, size_of(rect));
        let Some(screen) = screen else {
            debug!("session lock: a surface for a screen that is gone");
            return;
        };

        let shown = &mut self.lock_screens.surfaces;
        shown.retain(|_, s| *s != surface);
        shown.insert(screen, surface);
        if self.focused_output().or(self.primary_output_id) == Some(screen) {
            self.set_lock_keyboard_focus(Some(object));
        } else {
            self.keep_keyboard_on_lock();
        }
        self.move_pointer_to_lock_surface();
        self.scene.damage.mark_full();
        self.sync_scene(0.0);
    }

    /// `surface` shows no lock any more. The session stays locked: a lock client that dies must
    /// never reveal the desktop, so its screen shows the lock without a picture instead.
    pub(super) fn lock_surface_gone(&mut self, surface: SurfaceId) {
        if !self.is_session_locked() {
            return;
        }
        let shown = self.lock_screens.shows(surface);
        self.lock_screens.surfaces.retain(|_, s| *s != surface);
        if shown {
            self.cut_lock_fade("a lock surface is gone");
            let object = self.clients.surfaces.object(surface).map(Resource::id);
            if let Some(object) = object {
                self.forget_content(&object);
            }
        }
        // One without a screen can have had the keyboard.
        self.keep_keyboard_on_lock();
        if shown {
            self.scene.damage.mark_full();
            self.sync_scene(0.0);
        }
    }

    /// `surface` is about to commit.
    pub(super) fn check_lock_surface(&self, surface: &WlSurface) {
        if self.is_session_locked()
            && let Some(id) = self.clients.surfaces.id(surface)
        {
            self.clients.check_lock_surface(id, new_picture);
        }
    }

    /// Every screen shows the lock and nothing else. Backends call [`Self::confirm_session_lock`],
    /// which decides when.
    pub(crate) fn confirm_session_lock_presented(&mut self) {
        self.clients.screens_covered();
        info!("session lock: confirmed locked");
        self.sync_world_lock();
    }

    pub(super) fn reconfigure_lock_surface(&mut self, output_id: OutputId, rect: Rect) {
        if let Some(surface) = self.lock_screens.surfaces.get(&output_id) {
            self.clients.resize_lock_surface(*surface, size_of(rect));
        }
    }

    fn drop_lock_surfaces(&mut self) {
        for surface in std::mem::take(&mut self.lock_screens.surfaces).into_values() {
            self.scene.surfaces.remove(surface);
        }
    }

    /// The keyboard is on a lock surface that shows, if there is one: a toolkit drops keys for
    /// another. That of the screen with the focus comes first.
    pub(super) fn keep_keyboard_on_lock(&mut self) {
        if !self.is_session_locked() {
            return;
        }
        let objects = &self.clients.surfaces;
        let shown = self.lock_screens.surfaces.iter();
        let shown: Vec<_> = shown
            .filter_map(|(screen, s)| Some((*screen, objects.object(*s)?)))
            .filter(|(_, object)| object.is_alive())
            .collect();
        let now = self.seat.get_keyboard().and_then(|k| k.current_focus());
        if now.is_some_and(|now| shown.iter().any(|(_, object)| **object == now)) {
            return;
        }
        let focused = self.focused_output().or(self.primary_output_id);
        let next = shown
            .iter()
            .min_by_key(|(screen, _)| (Some(*screen) != focused, *screen));
        let next = next.map(|(_, object)| (*object).clone());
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
        let screen = self.output_at(pos).or(self.primary_output_id)?;
        let surface = self.lock_screens.surfaces.get(&screen)?;
        let rect = self.output_rect_for(screen)?;
        Some((
            self.clients.surfaces.object(*surface)?.clone(),
            SmithayPoint::from((f64::from(rect.x), f64::from(rect.y))),
        ))
    }
}
