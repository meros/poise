//! What a swipe does while it follows the fingers (`poise_follow`): the lines of the config, and
//! Poise's own swipes where it has none.

use poise_input::{GestureDirection, GestureKind};
use serde::{Deserialize, Deserializer, Serialize};

use crate::PoiseConfig;
use crate::bindings::GestureBinding;

/// The two ways a swipe can go. Each goes there and back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Axis {
    Horizontal,
    Vertical,
}

impl Axis {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Horizontal => "horizontal",
            Self::Vertical => "vertical",
        }
    }

    /// Whether a swipe that way goes along it.
    #[must_use]
    pub const fn has(self, direction: GestureDirection) -> bool {
        match self {
            Self::Horizontal => {
                matches!(direction, GestureDirection::Left | GestureDirection::Right)
            }
            Self::Vertical => matches!(direction, GestureDirection::Up | GestureDirection::Down),
        }
    }
}

/// What follows the fingers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Follow {
    /// The workspaces of the output, sideways.
    Workspace,
    /// The overview opens and closes.
    Overview,
    /// The strip of a workspace whose layout scrolls. Elsewhere it is no use of a swipe.
    Strip,
}

impl Follow {
    pub const ALL: [Self; 3] = [Self::Workspace, Self::Overview, Self::Strip];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Workspace => "workspace",
            Self::Overview => "overview",
            Self::Strip => "strip",
        }
    }

    /// The swipe it can follow.
    #[must_use]
    pub const fn axis(self) -> Axis {
        match self {
            Self::Workspace | Self::Strip => Axis::Horizontal,
            Self::Overview => Axis::Vertical,
        }
    }
}

/// `bindgesture swipe:<fingers>:<axis> poise_follow <what>...`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwipeFollow {
    pub fingers: u32,
    pub axis: Axis,
    /// The first of these that there is a use for follows the fingers. Empty after an
    /// `unbindgesture`: Poise has no use for the swipe.
    pub follow: Vec<Follow>,
}

/// Numbers of fingers, or one number, as TOML files have from before there could be more. `0` is none.
pub(crate) fn one_or_more<'de, D: Deserializer<'de>>(from: D) -> Result<Vec<u32>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Fingers {
        One(u32),
        More(Vec<u32>),
    }
    let fingers = match Fingers::deserialize(from)? {
        Fingers::One(n) => vec![n],
        Fingers::More(all) => all,
    };
    Ok(fingers.into_iter().filter(|n| *n > 0).collect())
}

/// Whether the binding runs on a swipe with so many fingers along `axis`.
fn runs_on(binding: &GestureBinding, fingers: u32, axis: Axis) -> bool {
    let along = binding.directions.is_empty() || binding.directions.iter().any(|d| axis.has(*d));
    binding.kind == GestureKind::Swipe && binding.fingers.is_none_or(|n| n == fingers) && along
}

impl PoiseConfig {
    /// What follows a swipe with so many fingers along `axis`, the first choice first: a line of
    /// the config, or Poise's own when no line of the config is about such a swipe.
    #[must_use]
    pub fn swipe_follow(&self, fingers: u32, axis: Axis) -> Vec<Follow> {
        let mut lines = self.swipe_follows.iter();
        if let Some(line) = lines.find(|s| s.fingers == fingers && s.axis == axis) {
            return line.follow.clone();
        }
        let mut bindings = self.gesture_bindings.iter();
        if fingers == 0 || bindings.any(|b| runs_on(b, fingers, axis)) {
            return Vec::new();
        }
        [
            (fingers == self.strip_swipe_fingers, Follow::Strip),
            (fingers == self.workspace_swipe_fingers, Follow::Workspace),
            (
                self.overview_swipe_fingers.contains(&fingers),
                Follow::Overview,
            ),
        ]
        .into_iter()
        .filter(|(on, what)| *on && what.axis() == axis)
        .map(|(_, what)| what)
        .collect()
    }
}
