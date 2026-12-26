//! Drop-in i3/Sway IPC (`SWAYSOCK`) wire protocol, serializers, and client/server helpers.
//!
//! Zero Wayland, Smithay, or GPU dependencies.

pub mod client;
pub mod features;
pub mod protocol;
pub mod server;
mod sway_text;
pub mod types;

pub use client::IpcClient;
pub use protocol::{EventType, IPC_MAGIC, IpcError, IpcMessage, MessageType};
pub use server::{IpcCommandOutcome, IpcRouter, IpcSessionInfo};
pub use sway_text::sway_text;
pub use types::{
    CommandReply, DrawnFrame, DrawnFrames, IpcInput, IpcOutput, IpcOutputMode, IpcRect, IpcSeat,
    IpcTreeNode, IpcVersion, IpcWindowProperties, IpcWorkspace, SubscribeReply, apply_drawn,
};
