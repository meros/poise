//! Which look draws the desktop.

use serde::{Deserialize, Serialize};

/// The look that draws the desktop (`docs/ENGINE_AND_SHELL.md`, contract 2).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LookKind {
    /// Borders, blur, shadows and springs, as SwayFX.
    Fx,
    /// Grey frames, blue title bars and no motion, as Windows 3.1.
    Win31,
    /// A ring on the focused window, shadows under what is loose, glass for what is not a window
    /// (`docs/LOOK_EDGE.md`).
    #[default]
    Edge,
}

impl LookKind {
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "fx" | "swayfx" => Some(Self::Fx),
            "win31" | "windows31" => Some(Self::Win31),
            "edge" => Some(Self::Edge),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fx => "fx",
            Self::Win31 => "win31",
            Self::Edge => "edge",
        }
    }
}
