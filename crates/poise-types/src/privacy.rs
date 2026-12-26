//! Whether a window may be in a shared picture of the screen (docs/PRIVATE_WINDOWS.md).

use serde::{Deserialize, Serialize};

/// `poise_private`: which pictures of the screen a window is kept out of. Each one keeps it out of
/// what the ones before it do.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum Privacy {
    /// `off`
    #[default]
    Off,
    /// `on`: of what is shared or recorded.
    On,
    /// `always`: of the user's own screenshots too.
    Always,
}

impl Privacy {
    #[must_use]
    pub const fn is_private(self) -> bool {
        !matches!(self, Self::Off)
    }

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::On => "on",
            Self::Always => "always",
        }
    }

    #[allow(clippy::trivially_copy_pass_by_ref)] // serde passes a reference
    #[must_use]
    pub const fn is_off(&self) -> bool {
        matches!(self, Self::Off)
    }
}
