//! How an agent peek is shown. The peek itself is a mode of the shell (`poise-shell-i3`); the
//! style stays here because a key binding names it.

use serde::{Deserialize, Serialize};

/// Presentation layout for non-destructive zero-copy Agent Peek overlays.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentPeekStyle {
    /// Floating Picture-in-Picture mirror card in the upper-right corner.
    #[default]
    Pip,
    /// Right-edge vertical split mirror panel.
    Split,
}

impl AgentPeekStyle {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pip => "pip",
            Self::Split => "split",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "pip" | "card" | "floating" => Some(Self::Pip),
            "split" | "side" | "right" => Some(Self::Split),
            _ => None,
        }
    }
}
