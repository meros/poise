//! The messages between Poise and the host, on a socket that the host hands to Poise at start.
//!
//! Frames are a length and JSON; descriptors travel with the frame. Both sides ignore fields and
//! messages they do not know, so a host and a Poise from different builds work together.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::table::Interface;

/// Raised only for a change that the other side cannot ignore.
pub const PROTOCOL: u32 = 1;
/// A frame larger than this ends the connection. A table of all protocols is about 100 kB.
pub const MAX_FRAME: usize = 16 * 1024 * 1024;

/// How X11 support should run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Xwayland {
    /// Path of `xwayland-satellite`; `None` disables X11.
    #[serde(default)]
    pub satellite: Option<String>,
    /// Start it now, not at the first X11 client.
    #[serde(default)]
    pub force: bool,
}

/// The first message, from Poise.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Hello {
    pub protocol: u32,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub interfaces: Vec<Interface>,
    #[serde(default)]
    pub xwayland: Xwayland,
    /// Version of the snapshots that this Poise reads and writes.
    #[serde(default)]
    pub snapshot_format: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FromPoise {
    Hello(Hello),
    /// The compositor runs: its outputs are up and it takes input.
    Ready,
    /// The last serial used, so that the next Poise goes on above it.
    Serial {
        serial: u32,
    },
    /// The window manager state. The host keeps it without looking inside.
    Snapshot {
        data: Value,
    },
    /// The screen was locked or unlocked. The host starts the next Poise accordingly.
    Locked {
        locked: bool,
    },
    Pong {
        id: u64,
    },
    /// The user logs out. Any other end of Poise counts as a crash.
    Quit,
    #[serde(other)]
    Unknown,
}

/// What `wp_security_context_v1` says about a sandboxed app.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sandbox {
    #[serde(default)]
    pub engine: Option<String>,
    #[serde(default)]
    pub app_id: Option<String>,
    #[serde(default)]
    pub instance_id: Option<String>,
}

/// Whether the session was locked when the last Poise went away.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Lock {
    #[default]
    Unlocked,
    /// An app asked for a lock and was not yet told that it holds.
    Pending,
    Locked,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Welcome {
    pub protocol: u32,
    /// 1 for the first Poise of the session.
    pub generation: u32,
    /// No Poise of this session was ready before: run the startup commands.
    #[serde(default)]
    pub first: bool,
    pub wayland_display: String,
    /// Use only serials above this.
    pub serial: u32,
    /// Age of the session, so that event times go on.
    pub uptime_ms: u64,
    #[serde(default)]
    pub lock: Lock,
    #[serde(default)]
    pub snapshot: Option<Value>,
    /// `DISPLAY` for apps.
    #[serde(default)]
    pub x_display: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientInfo {
    /// Stays the same over a switch.
    pub id: u64,
    pub pid: i32,
    pub uid: u32,
    pub gid: u32,
    #[serde(default)]
    pub sandbox: Option<Sandbox>,
    /// This is xwayland-satellite.
    #[serde(default)]
    pub xwayland: bool,
    /// The host replays objects on this connection before the app speaks itself.
    #[serde(default)]
    pub replay: bool,
    /// With `replay`: the app holds the screen lock, or has asked for it.
    #[serde(default)]
    pub lock: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FromHost {
    Welcome(Welcome),
    /// The two sides cannot work together.
    Refused {
        reason: String,
    },
    /// An app; its connection comes with this frame.
    Client(ClientInfo),
    /// Sent before the surfaces are created again: new protocol id to the one in the last Poise.
    Surfaces {
        client: u64,
        ids: Vec<(u32, u32)>,
    },
    /// The replay on this connection is done (or has failed).
    Replayed {
        client: u64,
    },
    /// All apps are back.
    Settled,
    Ping {
        id: u64,
    },
    #[serde(other)]
    Unknown,
}
