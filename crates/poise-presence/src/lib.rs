//! How agents show on windows: status halos and badges, provenance pulses, and the spotlight's
//! raise, as [`StyleOverrides`] for the desktop. The shell owns this; the look only sees borders,
//! halos, badges, pulses and raises, never the word "agent". See `docs/ENGINE_AND_SHELL.md`.

mod status;

use std::collections::BTreeMap;

use poise_desktop::{Badge, Halo, Pulse, StyleOverrides};
use poise_math::Oklch;
use poise_scene::SpotlightConfig;
use poise_wm::{WindowId, WmState};
use serde::{Deserialize, Serialize};

pub use status::AgentStatus;

/// How long a provenance pulse takes to fade, unless the config says otherwise.
pub const DEFAULT_PROVENANCE_PULSE_MS: u64 = 1_200;

/// The border of a window with an agent status is at least this wide.
const STATUS_BORDER: f32 = 3.0;

/// What an agent did to a window, shown by a short pulse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProvenanceKind {
    /// Captured or looked at the window.
    Capture,
    /// Moved, resized or otherwise arranged it.
    Arrange,
    /// Sent it input.
    Input,
}

impl ProvenanceKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Capture => "capture",
            Self::Arrange => "arrange",
            Self::Input => "input",
        }
    }

    #[must_use]
    pub const fn pulse_oklch(self) -> Oklch {
        match self {
            Self::Capture => Oklch::new(0.89, 0.16, 200.0, 1.0),
            Self::Arrange => Oklch::new(0.86, 0.17, 155.0, 1.0),
            Self::Input => Oklch::new(0.87, 0.19, 300.0, 1.0),
        }
    }
}

/// A pulse on one window that fades out by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProvenancePulse {
    pub window: WindowId,
    pub kind: ProvenanceKind,
    pub started_ms: u64,
    pub duration_ms: u64,
}

impl ProvenancePulse {
    /// From 1 when it starts to 0 when it is over.
    #[must_use]
    pub fn intensity_at(&self, now_ms: u64) -> f32 {
        if self.duration_ms == 0 || now_ms < self.started_ms {
            return 0.0;
        }
        let elapsed = now_ms - self.started_ms;
        if elapsed >= self.duration_ms {
            return 0.0;
        }
        let t = (elapsed as f32) / (self.duration_ms as f32);
        (1.0 - t).powf(1.5).clamp(0.0, 1.0)
    }

    #[must_use]
    pub fn is_active_at(&self, now_ms: u64) -> bool {
        self.intensity_at(now_ms) > 0.005
    }
}

/// The pulses that run, and how the shell styles windows that agents work in.
#[derive(Debug, Clone)]
pub struct Presence {
    pub pulse_duration_ms: u64,
    pulses: BTreeMap<WindowId, ProvenancePulse>,
}

impl Default for Presence {
    fn default() -> Self {
        Self {
            pulse_duration_ms: DEFAULT_PROVENANCE_PULSE_MS,
            pulses: BTreeMap::new(),
        }
    }
}

impl Presence {
    /// Start a pulse on `window` that takes [`Self::pulse_duration_ms`].
    pub fn trigger(&mut self, window: WindowId, kind: ProvenanceKind, now_ms: u64) {
        let duration = self.pulse_duration_ms.max(1);
        self.trigger_with_duration(window, kind, now_ms, duration);
    }

    pub fn trigger_with_duration(
        &mut self,
        window: WindowId,
        kind: ProvenanceKind,
        now_ms: u64,
        duration_ms: u64,
    ) {
        self.pulses.insert(
            window,
            ProvenancePulse {
                window,
                kind,
                started_ms: now_ms,
                duration_ms,
            },
        );
    }

    /// The pulse on `window` and how strong it is, while it shows.
    #[must_use]
    pub fn active_pulse(&self, window: WindowId, now_ms: u64) -> Option<(ProvenancePulse, f32)> {
        let pulse = self.pulses.get(&window).copied()?;
        let intensity = pulse.intensity_at(now_ms);
        (intensity > 0.005).then_some((pulse, intensity))
    }

    #[must_use]
    pub fn active_pulse_windows(&self, now_ms: u64) -> Vec<WindowId> {
        self.pulses
            .values()
            .filter(|p| p.is_active_at(now_ms))
            .map(|p| p.window)
            .collect()
    }

    /// Drop what is over, and what is on windows that are gone.
    pub fn prune(&mut self, wm: &WmState, now_ms: u64) {
        self.pulses
            .retain(|w, p| p.is_active_at(now_ms) && wm.window_to_node.contains_key(w));
    }

    /// Whether the styles change over time on a window that is on screen: a breathing status or
    /// a pulse. While so, take [`Self::styles`] every frame.
    #[must_use]
    pub fn is_animated(&self, wm: &WmState, now_ms: u64) -> bool {
        let pulsing = self
            .pulses
            .values()
            .any(|p| p.is_active_at(now_ms) && wm.is_window_visible(p.window));
        pulsing
            || wm.window_to_node.keys().any(|&w| {
                wm.is_window_visible(w) && status_of(wm, w).is_some_and(AgentStatus::is_animated)
            })
    }

    /// What the shell sets for single windows: status borders, halos and badges, pulses, and the
    /// raise of what the spotlight shows. Windows without any of these are missing.
    #[must_use]
    pub fn styles(
        &self,
        wm: &WmState,
        spotlight: &SpotlightConfig,
        now_ms: u64,
    ) -> BTreeMap<WindowId, StyleOverrides> {
        let mut styles: BTreeMap<WindowId, StyleOverrides> = BTreeMap::new();
        for (&window, &node) in &wm.window_to_node {
            let Some(meta) = wm.containers.get(&node).and_then(|c| c.as_leaf()) else {
                continue;
            };
            let Some(status) = AgentStatus::from_annotation(&meta.annotation) else {
                continue;
            };
            let accent = status.border_oklch(now_ms);
            let (expand, opacity) = status.halo_extent(now_ms);
            let label = meta
                .annotation
                .badge
                .as_deref()
                .or(meta.annotation.status.as_deref())
                .unwrap_or_default();
            let style = styles.entry(window).or_default();
            style.min_border = Some(STATUS_BORDER);
            style.accent = Some(accent);
            style.halo = Some(Halo {
                color: accent,
                expand,
                opacity,
                rim: status.contrast_rim(),
            });
            style.badge = Some(Badge {
                text: label.to_string(),
                fill: status.glass_fill(),
                dot: status.dot_oklch(now_ms),
                asks: matches!(status, AgentStatus::NeedsApproval | AgentStatus::Error),
            });
        }
        for pulse in self.pulses.values() {
            let intensity = pulse.intensity_at(now_ms);
            if intensity > 0.005 && wm.window_to_node.contains_key(&pulse.window) {
                styles.entry(pulse.window).or_default().pulse = Some(Pulse {
                    color: pulse.kind.pulse_oklch(),
                    intensity,
                });
            }
        }
        if spotlight.is_active() {
            // A workspace that only peeks in beside the one shown keeps its order, and so does
            // what is inside of something fullscreen.
            for (&window, &node) in &wm.window_to_node {
                let shown = wm
                    .containers
                    .get(&node)
                    .is_some_and(|c| wm.is_workspace_shown(c.workspace));
                let covers = wm.fullscreen_ancestor(node).is_some();
                if shown && !covers && spotlight.touches_window(window) {
                    styles.entry(window).or_default().raise = true;
                }
            }
        }
        styles
    }
}

fn status_of(wm: &WmState, window: WindowId) -> Option<AgentStatus> {
    let node = wm.window_to_node.get(&window)?;
    let meta = wm.containers.get(node)?.as_leaf()?;
    AgentStatus::from_annotation(&meta.annotation)
}

#[cfg(test)]
mod tests {
    use poise_math::Rect;
    use poise_wm::{AgentAnnotation, WmCommand};

    use super::*;

    fn annotated(status: &str) -> (WmState, WindowId) {
        let mut wm = WmState::new();
        wm.add_output("O0", Rect::new(0.0, 0.0, 800.0, 600.0), 1.0);
        let (w, _) = wm.open_window("a", "a");
        let _ = wm.apply(WmCommand::AnnotateWindow {
            window: w,
            annotation: AgentAnnotation {
                status: Some(status.to_string()),
                ..AgentAnnotation::default()
            },
        });
        (wm, w)
    }

    #[test]
    fn a_status_becomes_a_border_halo_and_badge() {
        let (wm, w) = annotated("needs_approval");
        let styles = Presence::default().styles(&wm, &SpotlightConfig::default(), 0);
        let style = &styles[&w];
        assert_eq!(style.min_border, Some(3.0));
        assert_eq!(style.accent, Some(Oklch::new(0.82, 0.17, 74.0, 1.0)));
        assert!(style.halo.and_then(|h| h.rim).is_some());
        assert_eq!(
            style.badge.as_ref().map(|b| b.text.as_str()),
            Some("needs_approval")
        );
        assert!(!style.raise);
        assert!(!Presence::default().is_animated(&wm, 0));
    }

    #[test]
    fn pulses_fade_and_spotlight_raises() {
        let (wm, w) = annotated("working");
        let mut presence = Presence::default();
        presence.trigger_with_duration(w, ProvenanceKind::Capture, 100, 1000);
        let spotlight = SpotlightConfig {
            enabled: true,
            focus_windows: vec![w],
            ..SpotlightConfig::default()
        };
        let styles = presence.styles(&wm, &spotlight, 100);
        assert_eq!(styles[&w].pulse.map(|p| p.intensity), Some(1.0));
        assert!(styles[&w].raise);
        assert!(presence.is_animated(&wm, 100));
        let later = presence.styles(&wm, &SpotlightConfig::default(), 1200);
        assert!(later[&w].pulse.is_none());
        assert!(presence.active_pulse(w, 1200).is_none());
    }
}
