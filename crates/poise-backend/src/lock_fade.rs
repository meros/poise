//! `lock_fade on|off [<ms>]`: the lock screen fades over the live desktop.
//!
//! As in the owner's SwayFX (`swayfx-lock-crossfade.patch`), the lock client (swaypplet's locker)
//! runs the fade: it arms it with the command just before it locks, and ramps the
//! `wp_alpha_modifier_v1` multiplier of its surfaces from 0 to 1, and back before it unlocks.
//! Poise keeps the desktop in the scene meanwhile and draws the lock over it at that alpha
//! (`poise_scene::session_lock_fade_overrides`). A client that did not arm gets a cut.
//!
//! # What a fade may show, and when
//!
//! Only the picture fades. From the lock request on the session is locked for everything else:
//! input, capture and IPC. The desktop is on screen
//!
//! - before the lock is confirmed: `locked` waits until every lit output has shown a frame
//!   without the desktop, as `ext-session-lock-v1` asks;
//! - after it, only once the client that holds the lock lowers its alpha, which it could follow
//!   with an unlock anyway.
//!
//! Everything unexpected cuts to the lock: no frame soon after the request, a fade past its
//! deadline, a lock surface that goes away, an output that goes on or off, a pause of the
//! session (suspend, VT switch). After a cut the desktop stays hidden until the client has been
//! at full alpha again.
//!
//! # Sleep
//!
//! Poise does not watch for a coming suspend. On the way in none is needed: swaypplet holds its
//! sleep inhibitor until `locked`. On the way out nothing holds a suspend back, so one that falls
//! into the few hundred milliseconds of the fade can leave the desktop on screen. That is the
//! desktop of somebody who has just authenticated, and the unlock follows with or without a fade.

use std::time::{Duration, Instant};

use poise_scene::SurfaceId;
use poise_types::OutputId;
use serde_json::json;
use smithay::reexports::wayland_server::Resource;
use smithay::wayland::compositor::get_parent;
use tracing::info;

use crate::state::{PoiseState, SessionLockStatus};

/// How long `lock_fade on` waits for its lock request.
const ARM_VALID: Duration = Duration::from_secs(5);
/// The deadline of a fade when the client names none.
const DEFAULT_LIMIT: Duration = Duration::from_secs(1);
const MAX_LIMIT_MS: u64 = 60_000;
/// How long the desktop may stand still after the request before every screen has a lock frame.
/// SwayFX's 250 ms was too short for the first lock of a session on a laptop with two screens: at
/// least one screen had no lock frame by then, and the lock cut in instead of fading.
const FIRST_FRAME_LIMIT: Duration = Duration::from_millis(500);

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// No fade was armed for this lock, or there is no lock.
    #[default]
    Off,
    /// The lock comes in over the desktop.
    In,
    /// Every lit output is at full alpha; the desktop is hidden.
    Held,
    /// The client fades out before it unlocks.
    Out,
    /// Something went wrong; the desktop is hidden.
    Cut,
}

#[derive(Debug, Default)]
pub(crate) struct LockFade {
    armed: Option<(Instant, Duration)>,
    phase: Phase,
    limit: Duration,
    /// When the running fade is cut.
    until: Option<Instant>,
    first_frame_by: Option<Instant>,
    /// The outputs that were lit when the fade began.
    outputs: Vec<OutputId>,
    /// Instead of [`FIRST_FRAME_LIMIT`], for tests: `HeadlessConfig::lock_first_frame_limit`.
    pub(crate) first_frame_limit: Option<Duration>,
}

impl LockFade {
    const fn runs(&self) -> bool {
        matches!(self.phase, Phase::In | Phase::Out)
    }

    fn enter(&mut self, phase: Phase, outputs: Vec<OutputId>) {
        self.phase = phase;
        self.until = self.runs().then(|| Instant::now() + self.limit);
        self.first_frame_by = None;
        self.outputs = outputs;
    }

    pub(crate) fn end(&mut self) {
        *self = Self {
            first_frame_limit: self.first_frame_limit,
            ..Self::default()
        };
    }

    /// For `poisectl debug dump`.
    pub(crate) const fn phase_name(&self) -> &'static str {
        match self.phase {
            Phase::Off => "off",
            Phase::In => "in",
            Phase::Held => "held",
            Phase::Out => "out",
            Phase::Cut => "cut",
        }
    }
}

/// `on|off [<ms>]`: the limit to arm with, or `None` to disarm.
fn parse(args: &str) -> Result<Option<Duration>, String> {
    const USAGE: &str = "expected 'lock_fade on|off [<timeout_ms>]'";
    let words: Vec<&str> = args.split_whitespace().collect();
    let (switch, limit) = match words[..] {
        [switch] => (switch, 0),
        [switch, ms] => match ms.parse::<u64>() {
            Ok(ms) if ms <= MAX_LIMIT_MS => (switch, ms),
            _ => return Err(format!("expected a timeout of 0 to {MAX_LIMIT_MS} ms")),
        },
        _ => return Err(USAGE.to_owned()),
    };
    match switch.to_ascii_lowercase().as_str() {
        "on" | "yes" | "true" | "enable" => Ok(Some(if limit == 0 {
            DEFAULT_LIMIT
        } else {
            Duration::from_millis(limit)
        })),
        "off" | "no" | "false" | "disable" => Ok(None),
        _ => Err(USAGE.to_owned()),
    }
}

impl PoiseState {
    pub(crate) fn lock_fade_command(&mut self, args: &str) -> String {
        match parse(args) {
            Ok(limit) => {
                self.lock_fade.armed = limit.map(|l| (Instant::now(), l));
                json!([{ "success": true }]).to_string()
            }
            Err(error) => {
                json!([{ "success": false, "parse_error": true, "error": error }]).to_string()
            }
        }
    }

    /// Whether the lock covers the desktop completely. False without a lock, and while one fades.
    pub(crate) fn lock_hides_desktop(&self) -> bool {
        self.is_session_locked() && !self.lock_fade.runs()
    }

    /// Whether every screen has shown the lock and nothing else, and still does. Until then each
    /// locked frame is drawn whole.
    pub(crate) fn lock_covers_screens(&self) -> bool {
        matches!(self.session_lock, SessionLockStatus::Locked { .. }) && self.lock_hides_desktop()
    }

    /// Whether `surface` belongs to the desktop that the lock hides: what it commits is kept for
    /// the unlock, and nothing is drawn for it.
    pub(crate) fn hidden_by_lock(&self, surface: SurfaceId) -> bool {
        if !self.lock_hides_desktop() {
            return false;
        }
        let Some(mut root) = self.surface_id_to_wl.get(&surface).cloned() else {
            return false;
        };
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        let root = self.surface_to_id.get(&root.id());
        !self
            .session_lock
            .surfaces()
            .is_some_and(|locks| locks.values().any(|l| Some(&l.surface_id) == root))
    }

    /// The alpha the client gave its lock surface; 0 before it has drawn.
    pub(crate) fn lock_surface_alpha(&self, surface: SurfaceId) -> f32 {
        self.scene
            .surfaces
            .get(surface)
            .filter(|s| s.live_buffer.is_some())
            .map_or(0.0, |s| s.alpha_multiplier)
    }

    fn lit_outputs(&self) -> Vec<OutputId> {
        let mut lit: Vec<OutputId> = self
            .outputs
            .keys()
            .copied()
            .filter(|&o| self.output_power(o))
            .collect();
        lit.sort_unstable_by_key(|o| o.0);
        lit
    }

    /// A new lock takes the armed fade, if it `may` (it covers the desktop, not an older lock).
    pub(crate) fn start_lock_fade(&mut self, may: bool) {
        let armed = self.lock_fade.armed.take();
        self.lock_fade.end();
        let Some((at, limit)) = armed.filter(|_| may) else {
            return;
        };
        let lit = self.lit_outputs();
        if at.elapsed() > ARM_VALID || lit.is_empty() {
            return;
        }
        self.lock_fade.limit = limit;
        self.lock_fade.enter(Phase::In, lit);
        let first_frame = self.lock_fade.first_frame_limit;
        let first_frame = first_frame.unwrap_or(FIRST_FRAME_LIMIT).min(limit);
        self.lock_fade.first_frame_by = Some(Instant::now() + first_frame);
    }

    /// Hide the desktop now if a fade shows it.
    pub(crate) fn cut_lock_fade(&mut self, why: &str) {
        if self.lock_fade.runs() {
            info!("session lock: {why}, cutting to the lock screen");
            self.set_lock_fade_phase(Phase::Cut, Vec::new());
        }
    }

    fn set_lock_fade_phase(&mut self, phase: Phase, outputs: Vec<OutputId>) {
        self.lock_fade.enter(phase, outputs);
        // Frames from before this may have the desktop on them: a lock not yet confirmed waits
        // for later ones.
        if let SessionLockStatus::Locking { since, .. } = &mut self.session_lock {
            *since = Instant::now();
        }
        self.scene.damage.mark_full();
    }

    /// Take the fade to where the lock surfaces, the outputs and the clock say it is. Whether the
    /// desktop was hidden or shown by that.
    pub(crate) fn step_lock_fade(&mut self) -> bool {
        if self.lock_fade.phase == Phase::Off {
            return false;
        }
        let lit = self.lit_outputs();
        // `None`: an output without a drawn lock surface.
        let alphas: Vec<Option<f32>> = lit
            .iter()
            .map(|o| {
                let surface = self.session_lock.surfaces()?.get(o)?.surface_id;
                self.scene.surfaces.get(surface)?.live_buffer?;
                Some(self.lock_surface_alpha(surface))
            })
            .collect();
        let drawn = !lit.is_empty() && alphas.iter().all(Option::is_some);
        let opaque = drawn && alphas.iter().flatten().all(|&a| a >= 1.0);
        let now = Instant::now();
        match self.lock_fade.phase {
            Phase::In | Phase::Out | Phase::Cut if opaque => {
                let was_shown = self.lock_fade.runs();
                self.set_lock_fade_phase(Phase::Held, Vec::new());
                was_shown
            }
            Phase::Held
                if drawn
                    && !opaque
                    && matches!(self.session_lock, SessionLockStatus::Locked { .. }) =>
            {
                self.set_lock_fade_phase(Phase::Out, lit);
                true
            }
            Phase::In | Phase::Out => {
                let late = |at: Option<Instant>| at.is_some_and(|at| now >= at);
                if drawn {
                    self.lock_fade.first_frame_by = None;
                }
                let why = if lit != self.lock_fade.outputs {
                    "an output went on or off during the fade"
                } else if late(self.lock_fade.until) {
                    "the fade is past its deadline"
                } else if late(self.lock_fade.first_frame_by) {
                    "no lock frame in time"
                } else {
                    return false;
                };
                self.cut_lock_fade(why);
                true
            }
            _ => false,
        }
    }

    /// When a running fade must be looked at again if nothing else happens.
    pub(crate) fn lock_fade_wakeup(&self, now: Instant) -> Option<Duration> {
        [self.lock_fade.until, self.lock_fade.first_frame_by]
            .into_iter()
            .flatten()
            .min()
            .map(|at| at.saturating_duration_since(now))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_command_takes_what_swayfx_takes() {
        assert_eq!(parse(" on 1300"), Ok(Some(Duration::from_millis(1300))));
        assert_eq!(parse(" on"), Ok(Some(DEFAULT_LIMIT)));
        assert_eq!(parse(" enable 0"), Ok(Some(DEFAULT_LIMIT)));
        assert_eq!(parse(" off"), Ok(None));
        for bad in ["", " maybe", " on x", " on -1", " on 60001", " on 1 2"] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }
}
