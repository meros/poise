//! Which look draws the desktop.

use serde::{Deserialize, Serialize};

/// The look that draws the desktop (`docs/ENGINE_AND_SHELL.md`, contract 2).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase", try_from = "String")]
pub enum LookKind {
    /// A ring on the focused window, shadows under what is loose, glass for what is not a window
    /// (`docs/LOOK_EDGE.md`).
    #[default]
    Edge,
    /// Grey frames, blue title bars and no motion, as Windows 3.1.
    Win31,
}

impl LookKind {
    /// The look with this name. `fx`, the SwayFX look that Poise had until 0.9, is
    /// [`Self::Edge`], with a warning in the log: an old config, command line or state must not
    /// stop a login or a live switch.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "edge" => Some(Self::Edge),
            "win31" | "windows31" => Some(Self::Win31),
            "fx" | "swayfx" => {
                tracing::warn!("the look {name:?} is gone: using edge");
                Some(Self::Edge)
            }
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Edge => "edge",
            Self::Win31 => "win31",
        }
    }
}

impl TryFrom<String> for LookKind {
    type Error = String;

    fn try_from(name: String) -> Result<Self, String> {
        Self::parse(&name).ok_or_else(|| format!("unknown look {name:?}; expected edge or win31"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_old_look_is_read_as_edge_and_never_written() {
        for old in ["fx", "FX", "swayfx"] {
            assert_eq!(LookKind::parse(old), Some(LookKind::Edge));
            let json = format!("\"{old}\"");
            assert_eq!(
                serde_json::from_str::<LookKind>(&json).ok(),
                Some(LookKind::Edge)
            );
        }
        assert!(serde_json::from_str::<LookKind>("\"cde\"").is_err());
        // Names that the builds with the old look know too: `ctl back` hands them over.
        let written = [LookKind::Edge, LookKind::Win31].map(|l| serde_json::to_string(&l).unwrap());
        assert_eq!(written, ["\"edge\"", "\"win31\""]);
    }
}
