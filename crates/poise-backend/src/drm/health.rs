//! Pure per-output frame health accounting and the hard-wired emergency exit chord.
//!
//! Kept free of DRM/Smithay types so it is unit-testable without hardware.

use std::time::{Duration, Instant};

use serde::Serialize;

/// A page flip that has not produced a VBlank after this long is treated as lost (GPU hang,
/// reset, suspend/resume race). The presenter is reset so the output keeps rendering.
pub const FLIP_TIMEOUT: Duration = Duration::from_millis(500);

/// Frame-time and VBlank counters for one KMS output, exposed through `poisectl debug dump`.
#[derive(Debug, Clone, Default, Serialize)]
pub struct OutputStats {
    /// Frames handed to KMS (atomic commit / page flip succeeded).
    pub frames_presented: u64,
    pub direct_scanout_frames: u64,
    pub composited_frames: u64,
    /// Cursor-plane-only atomic flips (no primary plane GLES3 re-composite).
    pub cursor_only_flips: u64,
    /// Page-flip completion events received.
    pub vblanks: u64,
    /// Flips that completed later than 1.5 refresh periods after submission.
    pub missed_vblanks: u64,
    /// Flips that never completed within [`FLIP_TIMEOUT`] and were force-reset.
    pub flip_timeouts: u64,
    /// `render_and_present` errors (failed commits, failed renders). Busy commits are not
    /// counted here.
    pub present_errors: u64,
    /// Commits the kernel refused with `EBUSY` because a commit before it, on this CRTC or one
    /// it pulls in, was not done yet. The frame is kept and tried again (see [`Self::held_busy`]).
    pub busy_commits: u64,
    /// Surfaces composited as a dark placeholder because their texture was not uploaded yet.
    /// Must stay 0: each one is a window that flashed for a frame.
    pub missing_textures: u64,
    /// CPU time spent in the last `render_and_present`, in milliseconds.
    pub last_frame_ms: f32,
    /// Exponential moving average of the frame CPU time.
    pub avg_frame_ms: f32,
    pub max_frame_ms: f32,
    /// Last submit-to-VBlank latency, in milliseconds.
    pub last_flip_latency_ms: f32,
    #[serde(skip)]
    flip_submitted_at: Option<Instant>,
    /// The outstanding flip was already late at the last check.
    #[serde(skip)]
    flip_was_late: bool,
    /// After a busy commit, the output waits until a flip on its device completes or this time.
    #[serde(skip)]
    busy_until: Option<Instant>,
}

impl OutputStats {
    /// Record CPU time spent producing one frame.
    pub fn record_frame_time(&mut self, elapsed: Duration) {
        let ms = elapsed.as_secs_f32() * 1000.0;
        self.last_frame_ms = ms;
        self.max_frame_ms = self.max_frame_ms.max(ms);
        self.avg_frame_ms = if self.avg_frame_ms == 0.0 {
            ms
        } else {
            self.avg_frame_ms * 0.9 + ms * 0.1
        };
    }

    /// A frame was queued on KMS at `now`.
    pub fn record_submit(&mut self, now: Instant, direct_scanout: bool) {
        self.frames_presented += 1;
        if direct_scanout {
            self.direct_scanout_frames += 1;
        } else {
            self.composited_frames += 1;
        }
        self.flip_submitted_at = Some(now);
        self.flip_was_late = false;
    }

    /// A cursor-plane-only atomic update was queued on KMS at `now` (primary FB unchanged).
    pub fn record_cursor_only_submit(&mut self, now: Instant) {
        self.frames_presented += 1;
        self.cursor_only_flips += 1;
        self.flip_submitted_at = Some(now);
        self.flip_was_late = false;
    }

    /// The flip completed at `now`. `refresh_mhz` is the mode's refresh rate.
    /// Returns `true` when the flip missed its VBlank.
    pub fn record_vblank(&mut self, now: Instant, refresh_mhz: u32) -> bool {
        self.vblanks += 1;
        let Some(submitted) = self.flip_submitted_at.take() else {
            return false;
        };
        let latency = now.saturating_duration_since(submitted);
        self.last_flip_latency_ms = latency.as_secs_f32() * 1000.0;
        let missed = latency > refresh_period(refresh_mhz).mul_f32(1.5);
        if missed {
            self.missed_vblanks += 1;
        }
        missed
    }

    /// `true` when a submitted flip has been outstanding longer than [`FLIP_TIMEOUT`]. Ask once
    /// per turn of the event loop: the flip must be late on two turns. After a turn that took
    /// longer than the timeout (slow frame on another output), its event may only be unread.
    pub fn flip_timed_out(&mut self, now: Instant) -> bool {
        let late = self
            .flip_submitted_at
            .is_some_and(|t| now.saturating_duration_since(t) > FLIP_TIMEOUT);
        std::mem::replace(&mut self.flip_was_late, late) && late
    }

    /// Forget the outstanding flip (after a timeout reset or a VT switch).
    pub fn clear_pending_flip(&mut self, timed_out: bool) {
        if timed_out {
            self.flip_timeouts += 1;
        }
        self.flip_submitted_at = None;
    }

    /// Count a present error; returns `true` when it should be logged (first, then every 120th)
    /// so a broken output cannot flood the journal at the refresh rate.
    pub fn record_present_error(&mut self) -> bool {
        self.present_errors += 1;
        self.present_errors == 1 || self.present_errors % 120 == 0
    }

    /// The kernel refused the commit with `EBUSY`. Drawing the frame again at the next
    /// dispatch would only be refused again, and each try paid for a whole frame: wait for a
    /// flip on the device to complete, or for one refresh period if none is coming. Returns
    /// whether to log it (the first one, then one in 120).
    pub fn held_busy(&mut self, now: Instant, period: Duration) -> bool {
        self.busy_commits += 1;
        self.busy_until = Some(now + period);
        self.busy_commits == 1 || self.busy_commits % 120 == 0
    }

    /// A flip completed on this output's device: whatever was busy may be done.
    pub const fn vblank_on_device(&mut self) {
        self.busy_until = None;
    }

    /// Whether the output may try to present now (not waiting after a busy commit).
    #[must_use]
    pub fn ready(&self, now: Instant) -> bool {
        self.busy_until.is_none_or(|t| now >= t)
    }

    /// When the event loop must wake up to try a busy commit again.
    #[must_use]
    pub fn busy_retry_in(&self, now: Instant) -> Option<Duration> {
        self.busy_until.map(|t| t.saturating_duration_since(now))
    }
}

/// Whether a failed commit was refused with `EBUSY` (a commit before it is not done).
#[must_use]
pub fn is_busy_error(err: &str) -> bool {
    err.contains("(os error 16)")
}

/// Refresh period for a refresh rate in mHz (defaults to 60 Hz when unknown).
#[must_use]
pub fn refresh_period(refresh_mhz: u32) -> Duration {
    let mhz = if refresh_mhz == 0 {
        60_000
    } else {
        refresh_mhz
    };
    Duration::from_nanos(1_000_000_000_000 / u64::from(mhz))
}

// evdev key codes (linux/input-event-codes.h).
const KEY_ESC: u32 = 1;
const KEY_LEFTCTRL: u32 = 29;
const KEY_LEFTSHIFT: u32 = 42;
const KEY_RIGHTSHIFT: u32 = 54;
const KEY_LEFTALT: u32 = 56;
const KEY_RIGHTCTRL: u32 = 97;
const KEY_RIGHTALT: u32 = 100;

/// Tracks raw modifier state to detect the hard-wired emergency exit chord
/// **Ctrl+Alt+Shift+Escape**, independent of the keymap, config, client grabs or a wedged
/// window manager.
#[derive(Debug, Clone, Copy, Default)]
pub struct EmergencyChord {
    ctrl: u8,
    alt: u8,
    shift: u8,
}

impl EmergencyChord {
    /// Feed one evdev key event. Returns `true` when Escape is pressed with Ctrl+Alt+Shift held.
    pub fn feed(&mut self, evdev_code: u32, pressed: bool) -> bool {
        let slot = match evdev_code {
            KEY_LEFTCTRL | KEY_RIGHTCTRL => Some(&mut self.ctrl),
            KEY_LEFTALT | KEY_RIGHTALT => Some(&mut self.alt),
            KEY_LEFTSHIFT | KEY_RIGHTSHIFT => Some(&mut self.shift),
            _ => None,
        };
        if let Some(count) = slot {
            *count = if pressed {
                count.saturating_add(1).min(2)
            } else {
                count.saturating_sub(1)
            };
            return false;
        }
        pressed && evdev_code == KEY_ESC && self.ctrl > 0 && self.alt > 0 && self.shift > 0
    }

    /// Forget held modifiers (keys released while the session was paused never arrive).
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_ebusy_is_a_busy_commit() {
        assert!(is_busy_error(
            "drm page_flip failed: DRM access error: Page flip commit failed on device \
             `Some(\"/dev/dri/card0\")` (Device or resource busy (os error 16))"
        ));
        assert!(!is_busy_error(
            "drm page_flip failed: Invalid argument (os error 22)"
        ));
        assert!(!is_busy_error("render failed: (os error 160)"));
    }

    #[test]
    fn a_busy_output_waits_for_a_vblank_or_one_refresh() {
        let now = Instant::now();
        let period = refresh_period(60_000);
        let mut stats = OutputStats::default();
        assert!(stats.ready(now));
        stats.held_busy(now, period);
        assert_eq!(stats.busy_commits, 1);
        assert_eq!(stats.present_errors, 0, "a busy commit is not an error");
        assert!(!stats.ready(now), "no redraw on every dispatch");
        assert_eq!(stats.busy_retry_in(now), Some(period));
        assert!(
            stats.ready(now + period),
            "nothing came: try again after one refresh"
        );
        stats.held_busy(now, period);
        stats.vblank_on_device();
        assert!(
            stats.ready(now),
            "a flip completed on the device: try again now"
        );
        assert_eq!(stats.busy_retry_in(now), None);
    }

    #[test]
    fn refresh_period_values() {
        assert_eq!(refresh_period(60_000).as_micros(), 16_666);
        assert_eq!(refresh_period(120_000).as_micros(), 8_333);
        assert_eq!(refresh_period(0), refresh_period(60_000));
    }

    #[test]
    fn vblank_on_time_is_not_missed() {
        let mut s = OutputStats::default();
        let t0 = Instant::now();
        s.record_submit(t0, false);
        assert!(!s.record_vblank(t0 + Duration::from_millis(16), 60_000));
        assert_eq!(s.missed_vblanks, 0);
        assert_eq!(s.vblanks, 1);
        assert_eq!(s.composited_frames, 1);
    }

    #[test]
    fn late_vblank_counts_as_missed() {
        let mut s = OutputStats::default();
        let t0 = Instant::now();
        s.record_submit(t0, true);
        assert!(s.record_vblank(t0 + Duration::from_millis(30), 60_000));
        assert_eq!(s.missed_vblanks, 1);
        assert_eq!(s.direct_scanout_frames, 1);
    }

    #[test]
    fn vblank_without_submit_is_counted_but_not_missed() {
        let mut s = OutputStats::default();
        assert!(!s.record_vblank(Instant::now(), 60_000));
        assert_eq!(s.vblanks, 1);
    }

    #[test]
    fn flip_timeout_detection_and_reset() {
        let mut s = OutputStats::default();
        let t0 = Instant::now();
        assert!(!s.flip_timed_out(t0));
        s.record_submit(t0, false);
        assert!(!s.flip_timed_out(t0 + Duration::from_millis(100)));
        assert!(!s.flip_timed_out(t0 + Duration::from_millis(600)));
        assert!(s.flip_timed_out(t0 + Duration::from_millis(601)));
        s.clear_pending_flip(true);
        assert_eq!(s.flip_timeouts, 1);
        assert!(!s.flip_timed_out(t0 + Duration::from_secs(5)));
    }

    #[test]
    fn flip_is_not_lost_when_only_its_event_is_unread() {
        // 2026-12-20 18:59:19: a 524 ms frame on DP-3 right after the flip of eDP-1.
        let mut s = OutputStats::default();
        let t0 = Instant::now();
        s.record_submit(t0, false);
        assert!(!s.flip_timed_out(t0 + Duration::from_millis(524)));
        s.record_vblank(t0 + Duration::from_millis(525), 60_000);
        s.record_submit(t0 + Duration::from_millis(526), false);
        assert!(!s.flip_timed_out(t0 + Duration::from_millis(1100)));
    }

    #[test]
    fn frame_time_ema_and_max() {
        let mut s = OutputStats::default();
        s.record_frame_time(Duration::from_millis(4));
        s.record_frame_time(Duration::from_millis(14));
        assert!((s.last_frame_ms - 14.0).abs() < 0.01);
        assert!((s.max_frame_ms - 14.0).abs() < 0.01);
        assert!((s.avg_frame_ms - 5.0).abs() < 0.01);
    }

    #[test]
    fn present_errors_are_rate_limited() {
        let mut s = OutputStats::default();
        let logged: Vec<bool> = (0..240).map(|_| s.record_present_error()).collect();
        assert_eq!(logged.iter().filter(|b| **b).count(), 3);
        assert!(logged[0] && logged[119] && logged[239]);
    }

    #[test]
    fn emergency_chord_requires_all_modifiers() {
        let mut c = EmergencyChord::default();
        assert!(!c.feed(KEY_ESC, true));
        c.feed(KEY_LEFTCTRL, true);
        c.feed(KEY_LEFTALT, true);
        assert!(!c.feed(KEY_ESC, true));
        c.feed(KEY_RIGHTSHIFT, true);
        assert!(c.feed(KEY_ESC, true));
        assert!(!c.feed(KEY_ESC, false));
        c.feed(KEY_RIGHTSHIFT, false);
        assert!(!c.feed(KEY_ESC, true));
    }

    #[test]
    fn emergency_chord_reset_forgets_modifiers() {
        let mut c = EmergencyChord::default();
        for k in [KEY_RIGHTCTRL, KEY_RIGHTALT, KEY_LEFTSHIFT] {
            c.feed(k, true);
        }
        c.reset();
        assert!(!c.feed(KEY_ESC, true));
    }

    #[test]
    fn cursor_only_submit_tracks_cursor_flips_without_counting_composited_frames() {
        let mut s = OutputStats::default();
        let t0 = Instant::now();
        s.record_submit(t0, false);
        assert!(!s.record_vblank(t0 + Duration::from_millis(16), 60_000));
        s.record_cursor_only_submit(t0 + Duration::from_millis(17));
        assert!(!s.record_vblank(t0 + Duration::from_millis(32), 60_000));
        assert_eq!(s.frames_presented, 2);
        assert_eq!(s.composited_frames, 1);
        assert_eq!(s.cursor_only_flips, 1);
        assert_eq!(s.vblanks, 2);
    }
}
