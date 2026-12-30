//! The messages between Poise and the host, on a socket that the host hands to Poise at start.
//!
//! Frames are a length and JSON; descriptors travel with the frame. Both sides ignore fields and
//! messages they do not know, so a host and a Poise from different builds work together.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::table::Interface;

/// Raised only for a change that the other side cannot ignore. 2: the host may own the seat
/// (libseat) and hand out its devices; a Poise of version 1 would open the seat itself.
pub const PROTOCOL: u32 = 2;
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
    /// Open a device of the seat (a DRM card or an evdev node). Answered by `DeviceOpened` with
    /// the same `id`, with the descriptor in that frame.
    OpenDevice {
        id: u64,
        path: String,
    },
    /// Poise does not use this device any more. A DRM card stays open in the host for the next
    /// Poise unless it is `gone` (unplugged).
    CloseDevice {
        path: String,
        #[serde(default)]
        gone: bool,
    },
    /// Switch to another VT (Ctrl+Alt+Fn).
    SwitchVt {
        vt: i32,
    },
    /// When the welcome said `relays_ipc`: `path` is the session's `SWAYSOCK`, which the host has,
    /// and Poise listens on `listens` for the connections that the host makes for its clients.
    IpcSocket {
        path: String,
        listens: String,
    },
    /// Poise has stopped using the devices after `Pause`.
    Paused,
    /// With a test seat (libseat's noop backend): act as if the session went away or came back.
    TestSession {
        active: bool,
    },
    #[serde(other)]
    Unknown,
}

/// The seat, when the host owns it (`poise-host --seat`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeatInfo {
    /// The libseat seat name, such as `seat0`.
    pub name: String,
    /// The session has the devices now; when false, wait for `Activate`.
    pub active: bool,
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

/// How the last Poise ended.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ended {
    /// The host asked it to, for a switch.
    Asked,
    Crashed,
    /// It did not answer, and the host stopped it.
    Hung,
    /// There was none, or this side does not know the word.
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Welcome {
    pub protocol: u32,
    /// 1 for the first Poise of the session.
    pub generation: u32,
    /// No Poise of this session was ready before: run the startup commands.
    #[serde(default)]
    pub first: bool,
    /// The last Poise ended because the host asked it to, for a switch. Otherwise it crashed or
    /// hung, or this is the way back from a build that did. Also `false` from an older host.
    #[serde(default)]
    pub after_switch: bool,
    /// More than `after_switch` says. `Unknown` from an older host.
    #[serde(default)]
    pub ended: Ended,
    /// How many Poises of this session crashed or hung in the last ten minutes.
    #[serde(default)]
    pub bad_ends: u32,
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
    /// The host owns the seat: open devices with `OpenDevice`, not with libseat.
    #[serde(default)]
    pub seat: Option<SeatInfo>,
    /// The host can have `SWAYSOCK` and keep its clients over a switch: answer with `IpcSocket`.
    #[serde(default)]
    pub relays_ipc: bool,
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
    /// The answer to `OpenDevice`; on success the frame carries the descriptor.
    DeviceOpened {
        id: u64,
        path: String,
        #[serde(default)]
        error: Option<String>,
    },
    /// The session goes away (VT switch, suspend): stop using the devices, then say `Paused`.
    Pause,
    /// The session is back: the devices may be used again.
    Activate,
    #[serde(other)]
    Unknown,
}
