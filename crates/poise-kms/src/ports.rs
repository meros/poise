//! What is plugged into a card, and what the card can do.

use drm::control::{Mode, connector, crtc};

/// A place to plug in a monitor, with what the kernel knows of the one that is there.
#[derive(Debug, Clone)]
pub struct Port {
    pub id: connector::Handle,
    /// As sway has it: `DP-2`.
    pub name: String,
    pub connected: bool,
    pub modes: Vec<Mode>,
    /// Width and height of the glass.
    pub millimetres: Option<(u32, u32)>,
    /// The screens that can drive it, the best first.
    pub screens: Vec<crtc::Handle>,
    /// The one that does now.
    pub screen: Option<crtc::Handle>,
    /// Whether the cable carries the picture. `None`: the driver does not say.
    pub link_good: Option<bool>,
    /// It can wait for a frame (variable refresh rate).
    pub varies: bool,
    /// How the monitor describes itself.
    pub edid: Option<Vec<u8>>,
}

/// What a card's driver says of itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct About {
    /// The driver's name. Empty: it does not say.
    pub driver: String,
    /// The size of the pointer's own layer.
    pub pointer: (u32, u32),
    /// It can show a frame in the middle of a refresh.
    pub tears: bool,
}
