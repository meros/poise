//! Variable refresh rate on one KMS output.
//!
//! The rule is the output's [`AdaptiveSync`] setting. Its default, `fullscreen`, varies the rate
//! only while something fullscreen covers the output (as GNOME's Mutter does). On the desktop the
//! gain is small and the price is not: frames there are rare and uneven, which an OLED shows as
//! brightness flicker, and Intel's driver keeps panel self refresh off for as long as VRR is on.

use std::time::{Duration, Instant};

use poise_types::AdaptiveSync;
use smithay::backend::drm::DrmSurface;
use tracing::{debug, info, warn};

/// How long a pointer move may wait for the content's next frame while the rate varies: one frame
/// at 30 Hz, about the longest a panel goes without a refresh, so waiting costs no extra one.
const CURSOR_WAIT: Duration = Duration::from_nanos(1_000_000_000 / 30);

/// VRR state of one output. Whether it is on is [`Self::active`].
#[derive(Debug, Default)]
pub struct Vrr {
    pub setting: AdaptiveSync,
    active: bool,
    /// KMS refused it. Not asked again until the setting or the mode changes, or the output
    /// stops wanting it (the fullscreen window left).
    refused: bool,
    /// When the last frame with new content was submitted.
    content_at: Option<Instant>,
}

impl Vrr {
    pub fn new(setting: AdaptiveSync) -> Self {
        Self {
            setting,
            ..Self::default()
        }
    }

    #[must_use]
    pub const fn active(&self) -> bool {
        self.active
    }

    #[must_use]
    pub const fn refused(&self) -> bool {
        self.refused
    }

    /// The setting or the mode changed: a refusal no longer counts.
    pub const fn configure(&mut self, setting: AdaptiveSync) {
        self.setting = setting;
        self.refused = false;
    }

    /// Whether to run at a variable rate now.
    fn wants(&mut self, covered_by_fullscreen: bool) -> bool {
        let wanted = self.setting.wanted(covered_by_fullscreen);
        if !wanted {
            self.refused = false;
        }
        wanted && !self.refused
    }

    /// Put the wanted state into the frame about to be committed. Returns `true` when VRR was
    /// turned on or off. A refusal leaves the output at its fixed rate, never dark.
    pub fn update(&mut self, surface: &DrmSurface, name: &str, covered: bool) -> bool {
        let on = self.wants(covered);
        if surface.vrr_enabled() != on {
            let modeset_anyway = surface.commit_pending();
            match surface.use_vrr(on) {
                // Entering fullscreen must not blank the screen for a modeset.
                Ok(())
                    if on
                        && self.setting != AdaptiveSync::Always
                        && !modeset_anyway
                        && surface.commit_pending() =>
                {
                    info!(output = %name, "adaptive sync would need a modeset; it stays off");
                    self.refuse(surface, name);
                }
                Ok(()) => debug!(output = %name, on, "adaptive sync"),
                Err(err) if on => {
                    warn!(output = %name, "adaptive sync refused, the rate stays fixed: {err}");
                    self.refused = true;
                }
                Err(err) => debug!(output = %name, "adaptive sync does not turn off: {err}"),
            }
        }
        let was = std::mem::replace(&mut self.active, surface.vrr_enabled());
        was != self.active
    }

    /// A frame failed to commit (not busy). If VRR was on, it may be the reason: the next try goes
    /// without it. Returns `true` when it was turned off.
    pub fn commit_failed(&mut self, surface: &DrmSurface, name: &str) -> bool {
        if !self.active {
            return false;
        }
        warn!(output = %name, "a frame failed with adaptive sync on; trying without it");
        self.refuse(surface, name);
        self.active = surface.vrr_enabled();
        !self.active
    }

    fn refuse(&mut self, surface: &DrmSurface, name: &str) {
        self.refused = true;
        if let Err(err) = surface.use_vrr(false) {
            warn!(output = %name, "adaptive sync does not turn off: {err}");
        }
    }

    /// A frame with new content was submitted at `now`.
    pub const fn content_submitted(&mut self, now: Instant) {
        self.content_at = Some(now);
    }

    /// How long a frame that only moves the pointer must still wait. While the rate varies, each
    /// commit is a refresh of its own, so a mouse at 1000 Hz over a 24 fps video would run the
    /// panel at full rate and disturb the video's pace. The move goes out with the video's next
    /// frame instead, or after [`CURSOR_WAIT`]. Over still content it never waits.
    #[must_use]
    pub fn cursor_wait(&self, now: Instant) -> Option<Duration> {
        if !self.active {
            return None;
        }
        CURSOR_WAIT
            .checked_sub(now.saturating_duration_since(self.content_at?))
            .filter(|left| !left.is_zero())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_varies_the_rate_only_under_fullscreen() {
        let mut vrr = Vrr::new(AdaptiveSync::default());
        assert!(!vrr.wants(false));
        assert!(vrr.wants(true));
        vrr.configure(AdaptiveSync::Off);
        assert!(!vrr.wants(true));
        vrr.configure(AdaptiveSync::Always);
        assert!(vrr.wants(false));
    }

    #[test]
    fn a_refusal_holds_until_fullscreen_ends_or_the_setting_changes() {
        let mut vrr = Vrr::new(AdaptiveSync::Fullscreen);
        vrr.refused = true;
        assert!(!vrr.wants(true), "not asked again every frame");
        assert!(!vrr.wants(false));
        assert!(vrr.wants(true), "the next fullscreen window may try again");

        vrr.configure(AdaptiveSync::Always);
        vrr.refused = true;
        assert!(!vrr.wants(false));
        vrr.configure(AdaptiveSync::Always);
        assert!(vrr.wants(false));
    }

    #[test]
    fn a_pointer_move_waits_for_moving_content_only() {
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        let mut vrr = Vrr::new(AdaptiveSync::Fullscreen);
        vrr.content_submitted(t0);
        assert_eq!(vrr.cursor_wait(t0), None, "a fixed rate never holds it");

        vrr.active = true;
        assert_eq!(vrr.cursor_wait(t0 + ms(10)), Some(CURSOR_WAIT - ms(10)));
        assert_eq!(vrr.cursor_wait(t0 + ms(34)), None, "a slow client");
        assert_eq!(vrr.cursor_wait(t0 + ms(5000)), None, "still content");
        vrr.content_at = None;
        assert_eq!(vrr.cursor_wait(t0), None);
    }
}
