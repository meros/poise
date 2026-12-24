//! What a locked session refuses, and when a lock may be confirmed.

use std::fmt;
use std::time::{Duration, Instant};

use poise_scene::SceneOverride;
use poise_types::LayerPlane;
use smithay::input::pointer::{CursorImageStatus, MotionEvent};
use smithay::utils::SERIAL_COUNTER;
use tracing::warn;

use crate::state::{PoiseState, SessionLockStatus};

/// How long an output that cannot present (failing flips) may hold back `locked`. Lock screens
/// and suspend scripts wait for it, so a broken output must not keep the machine awake.
pub const LOCK_CONFIRM_TIMEOUT: Duration = Duration::from_secs(2);

/// Something that reads or drives windows was asked for while the session is locked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionLocked(&'static str);

impl fmt::Display for SessionLocked {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} refused: the session is locked", self.0)
    }
}

impl std::error::Error for SessionLocked {}

/// Whether an output holds back the confirmation of a lock requested at `since`: it can show
/// something (is not dark), and the frame on it, rendered at `on_screen`, is not from after that.
pub(crate) fn holds_back_lock(
    since: Instant,
    can_show_content: bool,
    on_screen: Option<Instant>,
) -> bool {
    can_show_content && on_screen.is_none_or(|rendered| rendered < since)
}

impl PoiseState {
    /// What the locked scene shows (`poise_scene::lock`): each output's lock surface with the
    /// `session-lock` glass, over that output's wallpaper and nothing else of the desktop.
    pub(crate) fn session_lock_overrides(&self) -> Vec<SceneOverride> {
        let mut locks: Vec<_> = self
            .session_lock
            .surfaces()
            .into_iter()
            .flatten()
            .filter_map(|(&output, entry)| Some((entry.surface_id, self.output_rect_for(output)?)))
            .collect();
        locks.sort_by_key(|&(surface, _)| surface);
        // Background-plane layer surfaces are the wallpaper (mpvpaper), which SwayFX shows
        // under its lock too (`lock_wallpaper`). Nothing above that plane comes back.
        let mut backdrops: Vec<_> = self
            .layer_surfaces
            .values()
            .filter(|l| l.mapped && l.layer == LayerPlane::Background && !l.rect.is_empty())
            .map(|l| (l.id, l.surface_id, l.rect))
            .collect();
        backdrops.sort_by_key(|&(id, ..)| id);
        let backdrops: Vec<_> = backdrops.into_iter().map(|(_, s, r)| (s, r)).collect();
        if !self.lock_hides_desktop() {
            let locks: Vec<_> = locks
                .into_iter()
                .map(|(surface, rect)| (surface, rect, self.lock_surface_alpha(surface)))
                .collect();
            return poise_scene::session_lock_fade_overrides(&locks, &backdrops);
        }
        poise_scene::session_lock_overrides(&locks, &backdrops)
    }

    /// The one check for what must not happen behind the lock screen: window capture and input
    /// injected into windows, whoever asks. (Wayland screen capture delivers black instead.)
    pub fn refuse_while_locked(&self, what: &'static str) -> Result<(), SessionLocked> {
        if self.is_session_locked() {
            return Err(SessionLocked(what));
        }
        Ok(())
    }

    /// From when on a frame shows nothing but the lock that still waits for its confirmation: the
    /// request, or the end of the fade over the desktop. `None` while that fade runs.
    #[must_use]
    pub fn session_locking_since(&self) -> Option<Instant> {
        if !self.lock_hides_desktop() {
            return None;
        }
        match &self.session_lock {
            SessionLockStatus::Locking { since, .. } => Some(*since),
            _ => None,
        }
    }

    /// Send `locked` for a pending lock if its frame is `shown` on every output, or if that has
    /// taken longer than [`LOCK_CONFIRM_TIMEOUT`].
    pub fn confirm_session_lock(&mut self, shown: bool) {
        if self.step_lock_fade() {
            // The frame that was `shown` may have the desktop on it.
            self.sync_scene(0.0);
            return;
        }
        let Some(since) = self.session_locking_since() else {
            return;
        };
        if !shown {
            if since.elapsed() < LOCK_CONFIRM_TIMEOUT {
                return;
            }
            warn!("an output did not present the lock screen in time; confirming the lock anyway");
        }
        self.confirm_session_lock_presented();
    }

    /// Take the pointer from the window it is over (and end a drag or held button there), so that
    /// clicks and scrolling without a motion first do not reach it. Call once locked.
    pub(crate) fn move_pointer_to_lock_surface(&mut self) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let event = MotionEvent {
            location: (f64::from(self.pointer_pos.x), f64::from(self.pointer_pos.y)).into(),
            serial: SERIAL_COUNTER.next_serial(),
            time: self.now_ms() as u32,
        };
        if pointer.is_grabbed() {
            // Ending a drag-and-drop grab drops on what it is over, so first move it off.
            pointer.motion(self, None, &event);
            pointer.unset_grab(self, event.serial, event.time);
        }
        // The window's own cursor image goes too.
        self.cursor_status = CursorImageStatus::default_named();
        self.cursor_dirty = true;
        let focus = self.lock_surface_focus_at(self.pointer_pos);
        pointer.motion(self, focus, &event);
        pointer.frame(self);
    }

    /// After the unlock the pointer is over the window under it again, without waiting for a
    /// motion. Call once the scene shows the windows.
    ///
    /// The mouse did not move, so the shell hears of no motion: with `focus_follows_mouse` one
    /// would take the keyboard from the window that had it before the lock.
    pub(crate) fn return_pointer_from_lock_surface(&mut self) {
        self.cursor_status = CursorImageStatus::default_named();
        self.cursor_dirty = true;
        self.idle_notifier_state.notify_activity(&self.seat);
        self.rebase_pointer();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_shown(since: Instant, outputs: &[(bool, Option<Instant>)]) -> bool {
        outputs
            .iter()
            .all(|&(lit, frame)| !holds_back_lock(since, lit, frame))
    }

    #[test]
    fn lock_waits_for_a_later_frame_on_every_output() {
        let since = Instant::now();
        let old = since.checked_sub(Duration::from_millis(16)).unwrap();
        let new = since + Duration::from_millis(16);

        // The flip of a frame that was already in flight when the lock came.
        assert!(!all_shown(since, &[(true, Some(old))]));
        // One output is not enough.
        assert!(!all_shown(since, &[(true, Some(new)), (true, Some(old))]));
        // An output that was just enabled has not shown anything yet.
        assert!(!all_shown(since, &[(true, Some(new)), (true, None)]));
        assert!(all_shown(since, &[(true, Some(new)), (true, Some(new))]));
    }

    #[test]
    fn dark_and_removed_outputs_do_not_hold_the_lock() {
        let since = Instant::now();
        let old = since.checked_sub(Duration::from_millis(16)).unwrap();
        assert!(all_shown(since, &[]));
        assert!(all_shown(since, &[(false, None)]));
        assert!(all_shown(since, &[(true, Some(since)), (false, Some(old))]));
    }
}
