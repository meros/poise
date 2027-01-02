//! Pure per-output frame health accounting and the hard-wired emergency exit chord.
//!
//! It knows of the kernel only `Refusal`, so all of it is tested without a card.

use std::collections::BTreeMap;
use std::fmt;
use std::time::{Duration, Instant};

use poise_kms::Refusal;
use serde::Serialize;

use poise_kms::screen::wants_less;

/// A page flip that has not produced a VBlank after this long is treated as lost (GPU hang,
/// reset, suspend/resume race). The presenter is reset so the output keeps rendering.
pub const FLIP_TIMEOUT: Duration = Duration::from_millis(500);

/// Frame-time and VBlank counters for one KMS output, exposed through `poisectl debug dump`.
#[derive(Debug, Clone, Default, Serialize)]
pub struct OutputStats {
    /// Frames handed to KMS (atomic commit / page flip succeeded).
    pub frames_presented: u64,
    pub direct_scanout_frames: u64,
    /// Frames that were drawn while something fullscreen filled the output, by why its picture
    /// did not go straight to the screen (`ScanoutDemotionReason::as_str`).
    pub scanout_refused: BTreeMap<&'static str, u64>,
    pub composited_frames: u64,
    /// Cursor-plane-only atomic flips (no primary plane GLES3 re-composite).
    pub cursor_only_flips: u64,
    /// Page-flip completion events received.
    pub vblanks: u64,
    /// Flips shown later than the first vblank after the frame was ready: the kernel's flip
    /// timestamp is more than [`MISSED_AFTER`] refresh periods after the GPU finished (or after
    /// the commit, if later), all on `CLOCK_MONOTONIC`. Without a kernel timestamp, judged by
    /// when the event was handled, after the commit.
    pub missed_vblanks: u64,
    /// Flips that no wait of Poise's made late, but whose frame the GPU finished only after the
    /// refresh that followed the commit: the screen showed the frame before once more. A screen
    /// that animates at half its rate shows here, and not in `missed_vblanks`.
    pub gpu_late_flips: u64,
    /// Flips whose event Poise handled more than half a refresh period after the kernel's time of
    /// the flip: the loop was busy or not woken, the screen was not late.
    pub late_flip_events: u64,
    /// From commit to the end of the GPU's work, moving average and largest, in milliseconds.
    pub avg_gpu_ms: f32,
    pub max_gpu_ms: f32,
    /// Flips judged by the kernel's timestamp (the rest by when their event was handled).
    pub kernel_timed_flips: u64,
    /// Of those, flips whose readiness came from the GPU fence's signal time (the rest from the
    /// commit: direct scanout without an acquire point, cursor-only flips, no fence exported).
    pub gpu_timed_flips: u64,
    /// Flips while variable refresh was active: not judged as missed.
    pub vrr_flips: u64,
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
    /// Where that time went, for frames with a new picture.
    pub steps: StepTimes,
    /// Last commit-to-flip latency, in milliseconds (kernel timestamp when there is one).
    pub last_flip_latency_ms: f32,
    /// Counts since the last health log line (`take_interval`).
    pub interval: IntervalStats,
    #[serde(skip)]
    flip_submitted_at: Option<Instant>,
    /// The commit's time on `CLOCK_MONOTONIC`, the clock of the kernel's flip timestamps.
    #[serde(skip)]
    flip_submitted_mono: Option<Duration>,
    /// The outstanding flip was already late at the last check.
    #[serde(skip)]
    flip_was_late: bool,
    /// After a busy commit, the output waits until a flip on its device completes or this time.
    #[serde(skip)]
    busy_until: Option<Instant>,
}

/// How long one part of a frame took on the processor, in milliseconds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct StepTime {
    /// Moving average.
    pub avg_ms: f32,
    pub max_ms: f32,
    /// Frames that had this part.
    pub frames: u64,
}

impl StepTime {
    pub fn add(&mut self, took: Duration) {
        let ms = took.as_secs_f32() * 1000.0;
        self.max_ms = self.max_ms.max(ms);
        self.avg_ms = if self.frames == 0 {
            ms
        } else {
            self.avg_ms * 0.9 + ms * 0.1
        };
        self.frames += 1;
    }
}

/// The parts of a frame: what goes on which plane, drawing it, and asking the kernel to show it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct StepTimes {
    pub plan: StepTime,
    /// With the import of the clients' buffers. The GPU goes on after it (`avg_gpu_ms`).
    pub draw: StepTime,
    pub show: StepTime,
}

/// A flip is missed when the kernel shows it more than this many refresh periods after the frame
/// was ready (the GPU's render fence signaled, or the commit if that was later): the first vblank
/// after that moment is at most one period away, and the tenth on top is slack for timestamp
/// jitter and the commit's own latching. GPU time is not counted as a miss.
pub const MISSED_AFTER: f32 = 1.1;

/// What one health log interval saw, so a line says what happened in it and not since start.
#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct IntervalStats {
    pub frames: u64,
    pub vblanks: u64,
    pub missed: u64,
    pub gpu_late: u64,
    pub late_events: u64,
    /// The longest that the GPU worked on a frame after its commit, in milliseconds.
    pub max_gpu_ms: f32,
    /// The slowest frame of the interval (CPU time in `render_and_present`), in milliseconds.
    pub max_frame_ms: f32,
    /// The first frame of the interval, in milliseconds: after an idle spell it pays for what
    /// was freed (blur targets, textures), so it is shown apart from the slowest.
    pub first_frame_ms: Option<f32>,
}

impl OutputStats {
    /// The counts since the last call, and a fresh interval.
    pub fn take_interval(&mut self) -> IntervalStats {
        std::mem::take(&mut self.interval)
    }

    /// When the frame in flight was committed, on `CLOCK_MONOTONIC`.
    #[must_use]
    pub const fn submitted_at(&self) -> Option<Duration> {
        self.flip_submitted_mono
    }

    /// Record CPU time spent producing one frame.
    pub fn record_frame_time(&mut self, elapsed: Duration) {
        let ms = elapsed.as_secs_f32() * 1000.0;
        self.last_frame_ms = ms;
        self.max_frame_ms = self.max_frame_ms.max(ms);
        self.interval.max_frame_ms = self.interval.max_frame_ms.max(ms);
        self.interval.first_frame_ms.get_or_insert(ms);
        self.avg_frame_ms = if self.avg_frame_ms == 0.0 {
            ms
        } else {
            self.avg_frame_ms * 0.9 + ms * 0.1
        };
    }

    /// A frame was queued on KMS at `now` (`mono` on `CLOCK_MONOTONIC`).
    pub fn record_submit(&mut self, now: Instant, mono: Duration, direct_scanout: bool) {
        self.frames_presented += 1;
        self.interval.frames += 1;
        self.flip_submitted_mono = Some(mono);
        if direct_scanout {
            self.direct_scanout_frames += 1;
        } else {
            self.composited_frames += 1;
        }
        self.flip_submitted_at = Some(now);
        self.flip_was_late = false;
        self.busy_until = None;
    }

    /// A frame with something fullscreen was drawn, because of `why`.
    pub fn record_scanout_refused(&mut self, why: &'static str) {
        *self.scanout_refused.entry(why).or_default() += 1;
    }

    /// `why:frames` of [`Self::scanout_refused`], most frames first; `-` without any.
    #[must_use]
    pub fn scanout_refused_line(&self) -> String {
        let mut all: Vec<_> = self.scanout_refused.iter().collect();
        if all.is_empty() {
            return "-".to_owned();
        }
        all.sort_by_key(|(_, n)| std::cmp::Reverse(**n));
        let parts: Vec<String> = all.iter().map(|(why, n)| format!("{why}:{n}")).collect();
        parts.join(",")
    }

    /// A cursor-plane-only atomic update was queued on KMS at `now` (primary FB unchanged).
    pub fn record_cursor_only_submit(&mut self, now: Instant, mono: Duration) {
        self.frames_presented += 1;
        self.interval.frames += 1;
        self.flip_submitted_mono = Some(mono);
        self.cursor_only_flips += 1;
        self.flip_submitted_at = Some(now);
        self.flip_was_late = false;
        self.busy_until = None;
    }

    /// The flip's event was handled at `now`; `kernel` is the flip's own timestamp and
    /// `gpu_done` when the frame's fence signaled, both on `CLOCK_MONOTONIC` when known.
    /// `vblank` is how long the mode's vertical blank lasts (`mode_vblank`); `None` while variable
    /// refresh is active, where a late frame stretches the refresh and no flip is judged missed
    /// (they are counted in `vrr_flips`).
    /// `refresh_mhz` is the mode's refresh rate. Returns `true` when the flip missed its vblank.
    pub fn record_vblank(
        &mut self,
        now: Instant,
        kernel: Option<Duration>,
        gpu_done: Option<Duration>,
        vblank: Option<Duration>,
        refresh_mhz: u32,
    ) -> bool {
        self.vblanks += 1;
        self.interval.vblanks += 1;
        let submitted_mono = self.flip_submitted_mono.take();
        let Some(submitted) = self.flip_submitted_at.take() else {
            return false;
        };
        let period = refresh_period(refresh_mhz);
        let handled = now.saturating_duration_since(submitted);
        let (latency, missed) = match (kernel, submitted_mono) {
            (Some(flip), Some(commit)) => {
                self.kernel_timed_flips += 1;
                let latency = flip.saturating_sub(commit);
                if let Some(done) = gpu_done {
                    self.gpu_timed_flips += 1;
                    let ms = done.saturating_sub(commit).as_secs_f32() * 1000.0;
                    self.avg_gpu_ms += (ms - self.avg_gpu_ms) * 0.1;
                    self.max_gpu_ms = self.max_gpu_ms.max(ms);
                    self.interval.max_gpu_ms = self.interval.max_gpu_ms.max(ms);
                }
                let ready = gpu_done.map_or(commit, |done| done.max(commit));
                // The kernel stamps the start of scanout; the flip was latched a blank earlier.
                let missed = match vblank {
                    Some(vblank) => {
                        let latched = flip.saturating_sub(vblank);
                        let late =
                            |since| latched.saturating_sub(since) > period.mul_f32(MISSED_AFTER);
                        let missed = late(ready);
                        if !missed && late(commit) {
                            self.gpu_late_flips += 1;
                            self.interval.gpu_late += 1;
                        }
                        missed
                    }
                    None => {
                        self.vrr_flips += 1;
                        false
                    }
                };
                if handled.saturating_sub(latency) > period / 2 {
                    self.late_flip_events += 1;
                    self.interval.late_events += 1;
                }
                (latency, missed)
            }
            _ => (handled, handled > period.mul_f32(1.5)),
        };
        self.last_flip_latency_ms = latency.as_secs_f32() * 1000.0;
        if missed {
            self.missed_vblanks += 1;
            self.interval.missed += 1;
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
        self.flip_submitted_mono = None;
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

    /// When to try a busy commit again. Nothing ends this wait but a frame that the kernel takes or a
    /// flip, so the event loop wakes up for it only while the output has something to show.
    #[must_use]
    pub fn busy_retry_in(&self, now: Instant) -> Option<Duration> {
        self.busy_until.map(|t| t.saturating_duration_since(now))
    }
}

/// Why a frame is not on its way to the screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameError {
    /// `sets_mode`: the frame was to set a mode, so that may be what was refused.
    Refused { refusal: Refusal, sets_mode: bool },
    /// It could not be drawn.
    Other(String),
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused {
                refusal,
                sets_mode: false,
            } => write!(f, "commit refused: {refusal}"),
            Self::Refused {
                refusal,
                sets_mode: true,
            } => write!(f, "commit with a mode refused: {refusal}"),
            Self::Other(why) => f.write_str(why),
        }
    }
}

impl From<String> for FrameError {
    fn from(why: String) -> Self {
        Self::Other(why)
    }
}

impl FrameError {
    /// The commit before is not done.
    #[must_use]
    pub const fn is_busy(&self) -> bool {
        let Self::Refused { refusal, .. } = self else {
            return false;
        };
        matches!(refusal, Refusal::Busy)
    }

    /// Whether this tells nothing of the frame: the same one may be shown later.
    #[must_use]
    pub const fn says_nothing(&self) -> bool {
        let Self::Refused { refusal, .. } = self else {
            return false;
        };
        matches!(refusal, Refusal::Busy | Refusal::Away | Refusal::Gone)
    }

    /// Whether the card refused a frame that sets a mode, and may take a simpler one.
    #[must_use]
    pub const fn refuses_mode(&self) -> bool {
        matches!(self, Self::Refused { refusal, sets_mode: true } if wants_less(*refusal))
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_step_counts_the_frames_that_had_it() {
        let mut step = StepTime::default();
        step.add(Duration::from_millis(4));
        assert_eq!((step.avg_ms, step.max_ms, step.frames), (4.0, 4.0, 1));
        step.add(Duration::from_millis(2));
        assert!((step.avg_ms - 3.8).abs() < 1e-4 && step.avg_ms < step.max_ms);
        assert_eq!((step.max_ms, step.frames), (4.0, 2));
    }

    #[test]
    fn only_a_refused_state_asks_for_another_mode() {
        let refused = |refusal, sets_mode| FrameError::Refused { refusal, sets_mode };
        for errno in [22, 28, 34] {
            assert!(refused(Refusal::Kernel(errno), true).refuses_mode());
            assert!(!refused(Refusal::Kernel(errno), false).refuses_mode());
        }
        assert!(
            !refused(Refusal::Kernel(12), true).refuses_mode(),
            "no memory"
        );
        for later in [Refusal::Busy, Refusal::Away, Refusal::Gone] {
            let err = refused(later, true);
            assert!(err.says_nothing() && !err.refuses_mode());
            assert_eq!(err.is_busy(), later == Refusal::Busy);
        }
        let drawing = FrameError::Other("gles bind failed: (os error 22)".to_string());
        assert!(!drawing.refuses_mode() && !drawing.says_nothing());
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
        stats.held_busy(now, period);
        stats.record_submit(now + period, Duration::from_secs(1), false);
        assert_eq!(
            stats.busy_retry_in(now + period),
            None,
            "the kernel took the next try: nothing waits for it any more"
        );
    }

    #[test]
    fn refresh_period_values() {
        assert_eq!(refresh_period(60_000).as_micros(), 16_666);
        assert_eq!(refresh_period(120_000).as_micros(), 8_333);
        assert_eq!(refresh_period(0), refresh_period(60_000));
    }

    #[test]
    fn scanout_refusals_are_told_most_frequent_first() {
        let mut s = OutputStats::default();
        assert_eq!(s.scanout_refused_line(), "-");
        for why in ["alpha", "subsurfaces", "subsurfaces"] {
            s.record_scanout_refused(why);
        }
        assert_eq!(s.scanout_refused_line(), "subsurfaces:2,alpha:1");
    }

    #[test]
    fn vblank_on_time_is_not_missed() {
        let mut s = OutputStats::default();
        let t0 = Instant::now();
        s.record_submit(t0, Duration::ZERO, false);
        assert!(!s.record_vblank(
            t0 + Duration::from_millis(16),
            None,
            None,
            Some(Duration::ZERO),
            60_000
        ));
        assert_eq!(s.missed_vblanks, 0);
        assert_eq!(s.vblanks, 1);
        assert_eq!(s.composited_frames, 1);
    }

    #[test]
    fn late_vblank_counts_as_missed() {
        let mut s = OutputStats::default();
        let t0 = Instant::now();
        s.record_submit(t0, Duration::ZERO, true);
        assert!(s.record_vblank(
            t0 + Duration::from_millis(30),
            None,
            None,
            Some(Duration::ZERO),
            60_000
        ));
        assert_eq!(s.missed_vblanks, 1);
        assert_eq!(s.direct_scanout_frames, 1);
    }

    #[test]
    fn vblank_without_submit_is_counted_but_not_missed() {
        let mut s = OutputStats::default();
        assert!(!s.record_vblank(Instant::now(), None, None, Some(Duration::ZERO), 60_000));
        assert_eq!(s.vblanks, 1);
    }

    #[test]
    fn flip_timeout_detection_and_reset() {
        let mut s = OutputStats::default();
        let t0 = Instant::now();
        assert!(!s.flip_timed_out(t0));
        s.record_submit(t0, Duration::ZERO, false);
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
        s.record_submit(t0, Duration::ZERO, false);
        assert!(!s.flip_timed_out(t0 + Duration::from_millis(524)));
        s.record_vblank(
            t0 + Duration::from_millis(525),
            None,
            None,
            Some(Duration::ZERO),
            60_000,
        );
        s.record_submit(t0 + Duration::from_millis(526), Duration::ZERO, false);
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
    fn cursor_only_submit_tracks_cursor_flips_without_counting_composited_frames() {
        let mut s = OutputStats::default();
        let t0 = Instant::now();
        s.record_submit(t0, Duration::ZERO, false);
        assert!(!s.record_vblank(
            t0 + Duration::from_millis(16),
            None,
            None,
            Some(Duration::ZERO),
            60_000
        ));
        s.record_cursor_only_submit(t0 + Duration::from_millis(17), Duration::ZERO);
        assert!(!s.record_vblank(
            t0 + Duration::from_millis(32),
            None,
            None,
            Some(Duration::ZERO),
            60_000
        ));
        assert_eq!(s.frames_presented, 2);
        assert_eq!(s.composited_frames, 1);
        assert_eq!(s.cursor_only_flips, 1);
        assert_eq!(s.vblanks, 2);
    }

    #[test]
    fn a_flip_on_time_by_the_kernel_is_not_missed_when_its_event_is_handled_late() {
        let mut s = OutputStats::default();
        let t0 = Instant::now();
        let m0 = Duration::from_secs(100);
        s.record_submit(t0, m0, false);
        // The kernel flipped 10 ms after the commit; the loop got to the event 40 ms after it.
        let kernel = m0 + Duration::from_millis(10);
        assert!(!s.record_vblank(
            t0 + Duration::from_millis(40),
            Some(kernel),
            None,
            Some(Duration::ZERO),
            60_000
        ));
        assert_eq!(s.missed_vblanks, 0);
        assert_eq!(s.late_flip_events, 1);
        assert_eq!(s.kernel_timed_flips, 1);
        assert!((s.last_flip_latency_ms - 10.0).abs() < 0.01);
    }

    #[test]
    fn a_flip_the_kernel_put_on_a_later_vblank_is_missed_even_when_handled_at_once() {
        let mut s = OutputStats::default();
        let t0 = Instant::now();
        let m0 = Duration::from_secs(100);
        s.record_submit(t0, m0, true);
        // Two periods at 60 Hz: the flip skipped a vblank.
        let kernel = m0 + Duration::from_micros(33_300);
        assert!(s.record_vblank(
            t0 + Duration::from_millis(34),
            Some(kernel),
            None,
            Some(Duration::ZERO),
            60_000
        ));
        assert_eq!(s.missed_vblanks, 1);
        assert_eq!(s.late_flip_events, 0);
        assert_eq!(s.interval.missed, 1);
    }

    #[test]
    fn a_flip_a_full_period_after_its_commit_is_on_time() {
        // A commit just after a vblank waits almost a full period for the next one.
        let mut s = OutputStats::default();
        let t0 = Instant::now();
        let m0 = Duration::from_secs(5);
        s.record_submit(t0, m0, false);
        let kernel = m0 + Duration::from_micros(16_600);
        assert!(!s.record_vblank(
            t0 + Duration::from_millis(17),
            Some(kernel),
            None,
            Some(Duration::ZERO),
            60_000
        ));
    }

    #[test]
    fn the_interval_counts_start_again_after_each_log_line() {
        let mut s = OutputStats::default();
        let t0 = Instant::now();
        s.record_frame_time(Duration::from_millis(9));
        s.record_frame_time(Duration::from_millis(2));
        s.record_submit(t0, Duration::from_secs(1), false);
        s.record_vblank(
            t0,
            Some(Duration::from_secs(1) + Duration::from_millis(40)),
            None,
            Some(Duration::ZERO),
            60_000,
        );
        let first = s.take_interval();
        assert_eq!(first.frames, 1);
        assert_eq!(first.missed, 1);
        assert_eq!(first.first_frame_ms, Some(9.0));
        assert!((first.max_frame_ms - 9.0).abs() < 0.01);

        s.record_frame_time(Duration::from_millis(3));
        let second = s.take_interval();
        assert_eq!(second.frames, 0);
        assert_eq!(second.missed, 0);
        assert_eq!(second.first_frame_ms, Some(3.0));
        assert!((second.max_frame_ms - 3.0).abs() < 0.01);
        // The lifetime counters keep counting.
        assert_eq!(s.missed_vblanks, 1);
        assert!((s.max_frame_ms - 9.0).abs() < 0.01);
    }

    #[test]
    fn gpu_time_is_not_a_miss_but_a_ready_frame_shown_a_vblank_late_is() {
        // 120 Hz: a period is 8.33 ms.
        let t0 = Instant::now();
        let commit = Duration::from_secs(50);
        let flip = commit + Duration::from_micros(14_700);

        // The GPU took 6.4 ms: the first vblank after it was ready is the one it landed on.
        let mut s = OutputStats::default();
        s.record_submit(t0, commit, false);
        let done = Some(commit + Duration::from_micros(6_400));
        assert!(!s.record_vblank(t0, Some(flip), done, Some(Duration::ZERO), 120_000));
        // The refresh in between showed the frame before again, and that is said.
        assert_eq!((s.gpu_late_flips, s.interval.gpu_late), (1, 1));
        assert!((s.max_gpu_ms - 6.4).abs() < 0.01);

        // The frame was ready 1 ms after the commit, before the vblank at about 8 ms, and was
        // shown at the one after.
        let mut s = OutputStats::default();
        s.record_submit(t0, commit, false);
        let done = Some(commit + Duration::from_millis(1));
        assert!(s.record_vblank(t0, Some(flip), done, Some(Duration::ZERO), 120_000));
        assert_eq!(s.gpu_late_flips, 0);

        // A fence time before the commit (it signaled early) counts from the commit.
        let mut s = OutputStats::default();
        s.record_submit(t0, commit, false);
        let done = Some(commit - Duration::from_millis(3));
        assert!(!s.record_vblank(
            t0,
            Some(commit + Duration::from_millis(9)),
            done,
            Some(Duration::ZERO),
            120_000
        ));
    }

    #[test]
    fn a_long_vertical_blank_is_not_counted_as_a_miss() {
        // eDP-1 here: 60 Hz as the 120 Hz timing with an 8.85 ms blank. The event comes at the
        // latch, the timestamp at the start of scanout.
        let blank = Duration::from_micros(8_854);
        let t0 = Instant::now();
        let commit = Duration::from_secs(10);
        let done = Some(commit + Duration::from_micros(3_500));
        let flip = commit + Duration::from_micros(15_700) + blank;
        let mut s = OutputStats::default();
        s.record_submit(t0, commit, false);
        assert!(!s.record_vblank(t0, Some(flip), done, Some(blank), 60_000));
        // One period later than that, it was missed.
        let mut s = OutputStats::default();
        s.record_submit(t0, commit, false);
        let late = flip + Duration::from_micros(16_667);
        assert!(s.record_vblank(t0, Some(late), done, Some(blank), 60_000));
    }

    #[test]
    fn under_variable_refresh_no_flip_is_judged_missed() {
        let t0 = Instant::now();
        let commit = Duration::from_secs(3);
        let mut s = OutputStats::default();
        s.record_submit(t0, commit, false);
        let late = commit + Duration::from_millis(40);
        assert!(!s.record_vblank(t0, Some(late), Some(commit), None, 60_000));
        assert_eq!(s.vrr_flips, 1);
        assert_eq!(s.missed_vblanks, 0);
    }
}
