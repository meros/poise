//! When a window keeps the screen awake by rule.

use serde::{Deserialize, Serialize};

/// `inhibit_idle`: while what is so, the window keeps the screen awake. As in sway.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InhibitIdle {
    /// It has the focus.
    Focus,
    /// It, or a container it is in, is fullscreen and can be seen.
    Fullscreen,
    /// It is there, seen or not.
    Open,
    /// It can be seen.
    Visible,
}

impl InhibitIdle {
    #[must_use]
    pub fn parse(word: &str) -> Option<Self> {
        let all = [Self::Focus, Self::Fullscreen, Self::Open, Self::Visible];
        all.into_iter().find(|mode| mode.name() == word)
    }

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Focus => "focus",
            Self::Fullscreen => "fullscreen",
            Self::Open => "open",
            Self::Visible => "visible",
        }
    }
}
