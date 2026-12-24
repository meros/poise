//! How agents show on windows: the border and badge of a status and the spotlight's raise, as
//! [`StyleOverrides`] for the desktop, and what agents did to windows lately, for
//! `poise_inspect_visuals`. The shell owns this; the look only sees borders, badges and raises,
//! never the word "agent". See `docs/ENGINE_AND_SHELL.md`.

mod status;

use std::collections::BTreeMap;

use poise_desktop::{Badge, StyleOverrides};
use poise_scene::SpotlightConfig;
use poise_wm::{WindowId, WmState};
use serde::{Deserialize, Serialize};

pub use status::AgentStatus;

/// How long a provenance pulse takes to fade, unless the config says otherwise.
pub const DEFAULT_PROVENANCE_PULSE_MS: u64 = 1_200;

/// The border of a window with an agent status is at least this wide.
const STATUS_BORDER: f32 = 3.0;

/// What an agent did to a window. No look draws it; `poise_inspect_visuals` tells it.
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
}

/// Something an agent did to one window, for as long as it counts as just now.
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

    /// What the shell sets for single windows: the border and the badge of a status, and the raise
    /// of what the spotlight shows. Windows without any of these are missing. Nothing in it changes
    /// with time alone, so the look need not run again while an agent works.
    #[must_use]
    pub fn styles(
        &self,
        wm: &WmState,
        spotlight: &SpotlightConfig,
    ) -> BTreeMap<WindowId, StyleOverrides> {
        let mut styles: BTreeMap<WindowId, StyleOverrides> = BTreeMap::new();
        for (&window, &node) in &wm.window_to_node {
            let Some(meta) = wm.containers.get(&node).and_then(|c| c.as_leaf()) else {
                continue;
            };
            let Some(status) = AgentStatus::from_annotation(&meta.annotation) else {
                continue;
            };
            let label = meta
                .annotation
                .badge
                .as_deref()
                .or(meta.annotation.status.as_deref())
                .unwrap_or_default();
            let style = styles.entry(window).or_default();
            style.min_border = Some(STATUS_BORDER);
            style.badge = Some(Badge {
                text: label.to_string(),
                hue: status.hue(),
                asks: matches!(status, AgentStatus::NeedsApproval | AgentStatus::Error),
            });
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
    fn a_status_becomes_a_border_and_a_badge() {
        let (wm, w) = annotated("needs_approval");
        let styles = Presence::default().styles(&wm, &SpotlightConfig::default());
        let style = &styles[&w];
        assert_eq!(style.min_border, Some(3.0));
        assert_eq!(
            style.badge.as_ref().map(|b| b.text.as_str()),
            Some("needs_approval")
        );
        assert!(!style.raise);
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
        let styles = presence.styles(&wm, &spotlight);
        assert_eq!(presence.active_pulse(w, 100).map(|(_, i)| i), Some(1.0));
        assert!(styles[&w].raise);
        assert!(presence.active_pulse(w, 1200).is_none());
    }
}
