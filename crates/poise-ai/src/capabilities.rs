//! Capability-scoped session permissions for `POISE_AI_SOCK`.

use serde::{Deserialize, Serialize};

/// Individual capability flags enforced on every `POISE_AI_SOCK` RPC request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    ReadTree,
    CaptureWindow,
    ArrangeWindows,
    Spawn,
    Annotate,
}

impl Capability {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReadTree => "read_tree",
            Self::CaptureWindow => "capture_window",
            Self::ArrangeWindows => "arrange_windows",
            Self::Spawn => "spawn",
            Self::Annotate => "annotate",
        }
    }
}

/// Explicit per-session capability grant mask.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentCapabilities {
    #[serde(default)]
    pub read_tree: bool,
    #[serde(default)]
    pub capture_window: bool,
    #[serde(default)]
    pub arrange_windows: bool,
    #[serde(default)]
    pub spawn: bool,
    #[serde(default)]
    pub annotate: bool,
}

impl Default for AgentCapabilities {
    fn default() -> Self {
        Self::full()
    }
}

impl AgentCapabilities {
    /// Full local-session capabilities (default for authenticated local Unix socket peers).
    #[must_use]
    pub const fn full() -> Self {
        Self {
            read_tree: true,
            capture_window: true,
            arrange_windows: true,
            spawn: true,
            annotate: true,
        }
    }

    /// Read-only inspection + visual capture without layout mutation or command spawning.
    #[must_use]
    pub const fn read_only() -> Self {
        Self {
            read_tree: true,
            capture_window: true,
            arrange_windows: false,
            spawn: false,
            annotate: false,
        }
    }

    /// Minimal empty capability set.
    #[must_use]
    pub const fn none() -> Self {
        Self {
            read_tree: false,
            capture_window: false,
            arrange_windows: false,
            spawn: false,
            annotate: false,
        }
    }

    #[must_use]
    pub const fn has(&self, cap: Capability) -> bool {
        match cap {
            Capability::ReadTree => self.read_tree,
            Capability::CaptureWindow => self.capture_window,
            Capability::ArrangeWindows => self.arrange_windows,
            Capability::Spawn => self.spawn,
            Capability::Annotate => self.annotate,
        }
    }

    /// Attenuate `self` by intersecting with `requested` (a session can narrow its permissions,
    /// never escalate beyond its granted ceiling).
    #[must_use]
    pub const fn attenuate(&self, requested: Self) -> Self {
        Self {
            read_tree: self.read_tree && requested.read_tree,
            capture_window: self.capture_window && requested.capture_window,
            arrange_windows: self.arrange_windows && requested.arrange_windows,
            spawn: self.spawn && requested.spawn,
            annotate: self.annotate && requested.annotate,
        }
    }

    /// Verify that `cap` is enabled, returning a human-readable error message otherwise.
    pub fn require(&self, cap: Capability) -> Result<(), String> {
        if self.has(cap) {
            Ok(())
        } else {
            Err(format!(
                "session lacks required capability `{}`",
                cap.as_str()
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attenuation_only_narrows_permissions() {
        let ro = AgentCapabilities::read_only();
        let attempted = ro.attenuate(AgentCapabilities::full());
        assert_eq!(attempted, ro);
        assert!(attempted.require(Capability::ReadTree).is_ok());
        assert!(attempted.require(Capability::CaptureWindow).is_ok());
        assert!(attempted.require(Capability::ArrangeWindows).is_err());
        assert!(attempted.require(Capability::Spawn).is_err());
        assert!(attempted.require(Capability::Annotate).is_err());
    }
}
