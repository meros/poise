//! What an agent says it is doing in a window, and how the i3 shell shows it: the colours of the
//! border, halo, dot, badge glass and rim. The presence styles and the shell's agent HUD both
//! read it.

use poise_desktop::Rim;
use poise_math::Oklch;
use poise_wm::AgentAnnotation;
use serde::{Deserialize, Serialize};

/// What an agent says it is doing in a window, read from its [`AgentAnnotation`]. How that looks
/// is the shell's business; the look never sees it. Moved here from `poise-wm` with the modes in
/// v0.8 step 6d: the WM keeps only the annotation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentStatus {
    Working,
    /// Waits for a person to approve something.
    NeedsApproval,
    Done,
    /// Failed or blocked.
    Error,
    /// Watches, or an annotation without a known status.
    Observing,
}

impl AgentStatus {
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "working" | "running" | "in_progress" | "busy" | "active" => Some(Self::Working),
            "needs_approval" | "approval" | "waiting" | "pending" | "review" => {
                Some(Self::NeedsApproval)
            }
            "done" | "complete" | "completed" | "ready" | "success" | "ok" | "checked" => {
                Some(Self::Done)
            }
            "error" | "failed" | "fail" | "blocked" => Some(Self::Error),
            "observing" | "watching" | "inspecting" | "peek" => Some(Self::Observing),
            _ => None,
        }
    }

    /// `None` without an annotation; an annotation without a known status is `Observing`.
    #[must_use]
    pub fn from_annotation(annotation: &AgentAnnotation) -> Option<Self> {
        if annotation.is_empty() {
            return None;
        }
        annotation
            .status
            .as_deref()
            .and_then(Self::parse)
            .or(Some(Self::Observing))
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::NeedsApproval => "needs_approval",
            Self::Done => "done",
            Self::Error => "error",
            Self::Observing => "observing",
        }
    }

    /// Whether how it looks changes over time.
    #[must_use]
    pub const fn is_animated(self) -> bool {
        matches!(self, Self::Working | Self::Observing)
    }
}

/// How a status looks: the shell's colours.
impl AgentStatus {
    /// Breathing in `[0, 1]` at `now_ms`; `0.5` for a status that does not breathe.
    #[must_use]
    pub fn breath_phase(self, now_ms: u64) -> f32 {
        let period_secs = match self {
            Self::Working => 2.4_f32,
            Self::Observing => 3.2_f32,
            _ => return 0.5,
        };
        let t = (now_ms as f32) / 1000.0;
        ((t * std::f32::consts::TAU / period_secs).sin() * 0.5 + 0.5).clamp(0.0, 1.0)
    }

    /// Colour of the border and the halo.
    #[must_use]
    pub fn border_oklch(self, now_ms: u64) -> Oklch {
        match self {
            Self::Working => {
                let p = self.breath_phase(now_ms);
                Oklch::new(0.68 + 0.16 * p, 0.13 + 0.05 * p, 195.0, 1.0)
            }
            Self::NeedsApproval => Oklch::new(0.82, 0.17, 74.0, 1.0),
            Self::Done => Oklch::new(0.76, 0.16, 152.0, 1.0),
            Self::Error => Oklch::new(0.67, 0.21, 25.0, 1.0),
            Self::Observing => {
                let p = self.breath_phase(now_ms);
                Oklch::new(0.70 + 0.08 * p, 0.12 + 0.03 * p, 275.0, 1.0)
            }
        }
    }

    /// Colour of the dot in the badge and in a title slot.
    #[must_use]
    pub fn dot_oklch(self, now_ms: u64) -> Oklch {
        let base = self.border_oklch(now_ms);
        Oklch::new(
            (base.l + 0.08).min(0.94),
            (base.c + 0.02).min(0.24),
            base.h,
            1.0,
        )
    }

    /// sRGB tint of the badge's glass.
    #[must_use]
    pub const fn glass_fill(self) -> [u8; 3] {
        match self {
            Self::Working => [0x0d, 0x22, 0x2b],
            Self::NeedsApproval => [0x2c, 0x20, 0x0d],
            Self::Done => [0x0e, 0x26, 0x1b],
            Self::Error => [0x2c, 0x11, 0x16],
            Self::Observing => [0x19, 0x17, 0x30],
        }
    }

    /// A line on the frame that stands out, for what needs a person.
    #[must_use]
    pub fn contrast_rim(self) -> Option<Rim> {
        let rim = |color, thickness, highlight| {
            Some(Rim {
                color,
                thickness,
                highlight,
            })
        };
        match self {
            Self::NeedsApproval => rim(Oklch::new(0.92, 0.15, 82.0, 0.96), 2.2, 0.34),
            Self::Error => rim(Oklch::new(0.78, 0.20, 22.0, 0.90), 1.8, 0.24),
            _ => None,
        }
    }

    /// How far the halo reaches out, and how strong it is, at `now_ms`.
    #[must_use]
    pub fn halo_extent(self, now_ms: u64) -> (f32, f32) {
        let phase = self.breath_phase(now_ms);
        match self {
            Self::Working => (2.5 + 1.5 * phase, 0.30 + 0.24 * phase),
            Self::NeedsApproval => (3.5, 0.52),
            Self::Done => (2.5, 0.38),
            Self::Error => (3.2, 0.50),
            Self::Observing => (2.0 + 0.8 * phase, 0.26 + 0.12 * phase),
        }
    }
}
