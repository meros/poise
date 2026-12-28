//! Which look draws the desktop.

use serde::{Deserialize, Serialize};

/// The look that draws the desktop (`docs/internals/ENGINE_AND_SHELL.md`, contract 2).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase", try_from = "String")]
pub enum LookKind {
    /// A ring on the focused window, shadows under what is loose, glass for what is not a window
    /// (`docs/LOOK_EDGE.md`).
    #[default]
    Edge,
    /// Grey frames, blue title bars and no motion, in the style of early 1990s desktops.
    Retro,
}

impl LookKind {
    /// The look with this name. `win31` and `windows31` are what [`Self::Retro`] was called until
    /// 0.9.1; they go on working in a config, as a command and in the state of a live switch. `fx`, the SwayFX look that Poise had until 0.9, is
    /// [`Self::Edge`], with a warning in the log: an old config, command line or state must not
    /// stop a login or a live switch.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "edge" => Some(Self::Edge),
            "retro" | "win31" | "windows31" => Some(Self::Retro),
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
            Self::Retro => "retro",
        }
    }

    /// The name that builds up to 0.9.0 know too, for the state that a live switch hands over:
    /// `poise-host ctl back` can start such a build.
    #[must_use]
    pub const fn handover_name(self) -> &'static str {
        match self {
            Self::Edge => "edge",
            Self::Retro => "win31",
        }
    }
}

impl TryFrom<String> for LookKind {
    type Error = String;

    fn try_from(name: String) -> Result<Self, String> {
        Self::parse(&name).ok_or_else(|| format!("unknown look {name:?}; expected edge or retro"))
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
        let written = [LookKind::Edge, LookKind::Retro].map(|l| serde_json::to_string(&l).unwrap());
        assert_eq!(written, ["\"edge\"", "\"retro\""]);
    }

    #[test]
    fn the_old_names_of_retro_are_read_as_retro() {
        for name in ["retro", "Retro", "win31", "WIN31", "windows31"] {
            assert_eq!(LookKind::parse(name), Some(LookKind::Retro), "{name}");
        }
        for look in [LookKind::Edge, LookKind::Retro] {
            assert_eq!(LookKind::parse(look.as_str()), Some(look));
            assert_eq!(LookKind::parse(look.handover_name()), Some(look));
        }
    }
}
