//! A connected screen: what it can do, and what is known about it.

use poise_kms::pretend::{RefuseModes, When};
use poise_types::{AdaptiveSync, OutputId, OutputModeInfo, OutputTransform};

/// A mode with fewer frames a second (films) is the last choice.
const SLOW_MODE_MHZ: u32 = 29_000;

/// Everything Poise knows about one connected output ("head"), enabled or not.
#[derive(Debug, Clone, PartialEq)]
pub struct HeadInfo {
    pub name: String,
    pub make: String,
    pub model: String,
    pub serial: String,
    pub physical_mm: (i32, i32),
    pub modes: Vec<OutputModeInfo>,
    /// Current mode when enabled.
    pub current_mode: Option<OutputModeInfo>,
    pub enabled: bool,
    pub position: (i32, i32),
    pub transform: OutputTransform,
    pub scale: f64,
    /// When this head may vary its refresh rate. `Off` where it cannot.
    pub adaptive_sync: AdaptiveSync,
    /// The refresh rate varies now: `adaptive_sync` asks for it and KMS accepted it.
    pub vrr_active: bool,
    /// Scale picked when nothing configures one (DPI heuristic on DRM, 1.0 for virtual heads).
    pub auto_scale: f64,
    pub output_id: Option<OutputId>,
    pub caps: HeadCaps,
    /// Registration order (auto-layout places heads left to right in this order).
    pub order: u64,
    /// Modes that the hardware refused. The best one below them is used instead, until something
    /// changes ([`PoiseState::try_refused_modes_again`]).
    pub refused: Vec<OutputModeInfo>,
    /// The link failed with the modes in `refused`, so a plug event does not bring them back: a bad
    /// link sends one itself. Another cable or monitor does, or another list of modes.
    pub link_failed: bool,
    /// Pick the mode as for a new head, instead of keeping the one it has.
    pub choose_mode: bool,
}

impl HeadInfo {
    /// Sway output identifier (`"Make Model Serial"`).
    #[must_use]
    pub fn identifier(&self) -> String {
        format!("{} {} {}", self.make, self.model, self.serial)
            .trim()
            .to_string()
    }

    #[must_use]
    pub fn description(&self) -> String {
        format!("{} ({})", self.identifier(), self.name)
    }

    #[must_use]
    pub fn preferred_mode(&self) -> Option<OutputModeInfo> {
        self.modes
            .iter()
            .find(|m| m.preferred)
            .or_else(|| {
                self.modes
                    .iter()
                    .max_by_key(|m| (u64::from(m.width) * u64::from(m.height), m.refresh_mhz))
            })
            .copied()
    }

    /// Whether the monitor said what it is.
    #[must_use]
    pub fn is_identified(&self) -> bool {
        !(matches!(self.make.as_str(), "" | "Unknown") && self.serial.is_empty())
    }

    /// What `seen` means, which was read from the port of this head.
    #[must_use]
    pub fn reread(&self, seen: &Self) -> Reread {
        let id = |h: &Self| (h.make.clone(), h.model.clone(), h.serial.clone());
        if seen.is_identified() && id(self) != id(seen) {
            Reread::OtherMonitor
        } else if self.modes != seen.modes {
            // Also a monitor that does not say now what it is: docks lose the EDID for a moment.
            Reread::NewModes
        } else {
            Reread::Same
        }
    }

    pub(super) fn is_refused(&self, mode: &OutputModeInfo) -> bool {
        self.refused.iter().any(|r| same_mode(r, mode))
    }

    /// `want`, or the best mode below it when the hardware refused it: the same size with a lower
    /// refresh rate first, then smaller sizes. When all are refused, the last one tried.
    #[must_use]
    pub fn usable_mode(&self, want: OutputModeInfo) -> OutputModeInfo {
        if !self.is_refused(&want) {
            return want;
        }
        self.modes
            .iter()
            .filter(|m| !self.is_refused(m) && pixel_rate(m) < pixel_rate(&want))
            .max_by_key(|m| (m.refresh_mhz >= SLOW_MODE_MHZ, area(m), m.refresh_mhz))
            .or(self.refused.last())
            .copied()
            .unwrap_or(want)
    }

    /// The setting a wlr-output-management client means by on or off. "On" where it was already
    /// reported as on (a saved layout applied again) keeps the rule in use.
    #[must_use]
    pub fn adaptive_sync_asked(&self, on: bool) -> AdaptiveSync {
        if on && self.enabled && self.adaptive_sync.allowed() {
            self.adaptive_sync
        } else {
            AdaptiveSync::from(on)
        }
    }

    /// Logical size (after transform and scale) for a given mode.
    #[must_use]
    pub fn logical_size(
        mode: OutputModeInfo,
        transform: OutputTransform,
        scale: f64,
    ) -> (i32, i32) {
        let (w, h) = transform.transformed_size(mode.width, mode.height);
        let s = scale.clamp(0.25, 8.0);
        (
            (f64::from(w) / s).round().max(1.0) as i32,
            (f64::from(h) / s).round().max(1.0) as i32,
        )
    }
}

/// A connector that stays connected, read again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reread {
    Same,
    /// The same monitor with other modes: the link got faster or slower, or a dock was slow.
    NewModes,
    /// Another monitor on the same port.
    OtherMonitor,
}

/// `poise_test_refuse_modes`: pretend that the hardware takes nothing larger than this.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TestRefusal {
    pub width: u32,
    pub height: u32,
    /// Let the test pass and refuse the frame, as when screens share too little bandwidth.
    pub late: bool,
    /// With `late`: take the frame once its buffer has plainer layouts than the first try.
    pub takes_plain: bool,
}

impl TestRefusal {
    /// The same for a graphics card.
    #[must_use]
    pub const fn of_card(&self) -> RefuseModes {
        RefuseModes {
            largest: (self.width, self.height),
            when: match (self.late, self.takes_plain) {
                (false, _) => When::Test,
                (true, false) => When::Frame,
                (true, true) => When::FirstBuffer,
            },
        }
    }

    #[must_use]
    pub fn refuses(&self, mode: &OutputModeInfo) -> bool {
        area(mode) > u64::from(self.width) * u64::from(self.height)
    }
}

/// `poise_test_monitor`: pretend that this monitor is on the port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestMonitor {
    pub port: String,
    pub serial: String,
    /// It has just these modes, the preferred one first.
    pub modes: Vec<OutputModeInfo>,
}

impl TestMonitor {
    #[must_use]
    pub fn has_size(&self, (w, h): (u16, u16)) -> bool {
        let size = (u32::from(w), u32::from(h));
        self.modes.iter().any(|m| (m.width, m.height) == size)
    }
}

/// What a backend can do with a head.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HeadCaps {
    /// Accept arbitrary `WxH@R` modes (virtual heads).
    pub custom_modes: bool,
    /// Accept a different mode at all (false for a nested window sized by the host).
    pub mode_changes: bool,
    /// Bitmask of supported transforms, indexed by `OutputTransform::wl_value`.
    pub transforms: u8,
    pub adaptive_sync: bool,
    /// Entries per gamma ramp (0 = no gamma control).
    pub gamma_size: u32,
    /// HDR is switched on the connector (KMS), not just in the colour description.
    pub kms_hdr: bool,
}

impl HeadCaps {
    pub const NORMAL_ONLY: u8 = 1;
    pub const ALL_TRANSFORMS: u8 = 0xff;

    #[must_use]
    pub fn supports_transform(&self, t: OutputTransform) -> bool {
        self.transforms & (1 << t.wl_value()) != 0
    }
}

fn area(m: &OutputModeInfo) -> u64 {
    u64::from(m.width) * u64::from(m.height)
}

fn pixel_rate(m: &OutputModeInfo) -> u64 {
    area(m) * u64::from(m.refresh_mhz)
}

pub(super) fn same_mode(a: &OutputModeInfo, b: &OutputModeInfo) -> bool {
    (a.width, a.height, a.refresh_mhz) == (b.width, b.height, b.refresh_mhz)
}

/// `1920x1080@60.000Hz`, for the log.
#[must_use]
pub fn mode_name(m: &OutputModeInfo) -> String {
    let hz = f64::from(m.refresh_mhz) / 1000.0;
    format!("{}x{}@{hz:.3}Hz", m.width, m.height)
}
