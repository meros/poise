//! The messages of sway's IPC: their numbers, the events, and how one is written on the wire.

use std::io::{Read, Write};

use thiserror::Error;

pub const IPC_MAGIC: &[u8; 6] = b"i3-ipc";
pub const EVENT_MASK: u32 = 0x8000_0000;

/// i3/Sway IPC request/reply message types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum MessageType {
    RunCommand = 0,
    GetWorkspaces = 1,
    Subscribe = 2,
    GetOutputs = 3,
    GetTree = 4,
    GetMarks = 5,
    GetBarConfig = 6,
    GetVersion = 7,
    GetBindingModes = 8,
    GetConfig = 9,
    SendTick = 10,
    Sync = 11,
    GetBindingState = 12,
    GetInputs = 100,
    GetSeats = 101,
    /// Poise's own: look inside Poise, for tests and bug reports ([`crate::IpcClient::inspect`]).
    /// Far from the numbers that sway gives out.
    PoiseInspect = 0x1000,
}

impl MessageType {
    #[must_use]
    pub fn from_raw(raw: u32) -> Option<Self> {
        match raw {
            0 => Some(Self::RunCommand),
            1 => Some(Self::GetWorkspaces),
            2 => Some(Self::Subscribe),
            3 => Some(Self::GetOutputs),
            4 => Some(Self::GetTree),
            5 => Some(Self::GetMarks),
            6 => Some(Self::GetBarConfig),
            7 => Some(Self::GetVersion),
            8 => Some(Self::GetBindingModes),
            9 => Some(Self::GetConfig),
            10 => Some(Self::SendTick),
            11 => Some(Self::Sync),
            12 => Some(Self::GetBindingState),
            100 => Some(Self::GetInputs),
            101 => Some(Self::GetSeats),
            0x1000 => Some(Self::PoiseInspect),
            _ => None,
        }
    }
}

/// i3/Sway IPC asynchronous subscription event types (bit 31 set on the wire).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum EventType {
    Workspace = EVENT_MASK,
    Output = EVENT_MASK | 1,
    Mode = EVENT_MASK | 2,
    Window = EVENT_MASK | 3,
    BarConfigUpdate = EVENT_MASK | 4,
    Binding = EVENT_MASK | 5,
    Shutdown = EVENT_MASK | 6,
    Tick = EVENT_MASK | 7,
    BarStateUpdate = EVENT_MASK | 20,
    Input = EVENT_MASK | 21,
    /// Poise's own: the overview opened or closed. Far from the numbers that sway gives out.
    PoiseOverview = EVENT_MASK | 0x1000,
    /// Poise's own: the config was read, with or without errors.
    PoiseConfig = EVENT_MASK | 0x1001,
    /// Poise's own: pins came, went or moved.
    PoisePins = EVENT_MASK | 0x1002,
    /// Poise's own: what a command did, in words for a panel to show.
    PoiseNews = EVENT_MASK | 0x1003,
}

impl EventType {
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "workspace" => Some(Self::Workspace),
            "output" => Some(Self::Output),
            "mode" => Some(Self::Mode),
            "window" => Some(Self::Window),
            "barconfig_update" => Some(Self::BarConfigUpdate),
            "binding" => Some(Self::Binding),
            "shutdown" => Some(Self::Shutdown),
            "tick" => Some(Self::Tick),
            "bar_state_update" => Some(Self::BarStateUpdate),
            "input" => Some(Self::Input),
            "poise_overview" => Some(Self::PoiseOverview),
            "poise_config" => Some(Self::PoiseConfig),
            "poise_pins" => Some(Self::PoisePins),
            "poise_news" => Some(Self::PoiseNews),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IpcMessage {
    pub msg_type: u32,
    pub payload: Vec<u8>,
}

impl IpcMessage {
    #[must_use]
    pub fn new(msg_type: MessageType, payload: impl Into<Vec<u8>>) -> Self {
        Self {
            msg_type: msg_type as u32,
            payload: payload.into(),
        }
    }

    #[must_use]
    pub fn event(event_type: EventType, payload: impl Into<Vec<u8>>) -> Self {
        Self {
            msg_type: event_type as u32,
            payload: payload.into(),
        }
    }

    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let len = self.payload.len() as u32;
        let mut buf = Vec::with_capacity(14 + self.payload.len());
        buf.extend_from_slice(IPC_MAGIC);
        buf.extend_from_slice(&len.to_le_bytes());
        buf.extend_from_slice(&self.msg_type.to_le_bytes());
        buf.extend_from_slice(&self.payload);
        buf
    }

    /// As [`Self::encode`], for JSON that goes to a client: spelled as sway spells it
    /// ([`crate::sway_text()`]).
    #[must_use]
    pub fn encode_for_client(&self) -> Vec<u8> {
        let flat = [
            MessageType::Subscribe,
            MessageType::SendTick,
            MessageType::Sync,
        ];
        let mut payload = crate::sway_text(&self.payload);
        // Sway writes these by hand, without spaces inside the braces.
        if flat.iter().any(|kind| *kind as u32 == self.msg_type)
            && payload.starts_with(b"{ ")
            && payload.ends_with(b" }")
        {
            payload.remove(payload.len() - 2);
            payload.remove(1);
        }
        Self {
            msg_type: self.msg_type,
            payload,
        }
        .encode()
    }

    pub fn write_to<W: Write>(&self, writer: &mut W) -> Result<(), IpcError> {
        writer.write_all(&self.encode())?;
        writer.flush()?;
        Ok(())
    }

    pub fn read_from<R: Read>(reader: &mut R) -> Result<Self, IpcError> {
        let mut header = [0u8; 14];
        reader.read_exact(&mut header)?;
        if &header[..6] != IPC_MAGIC {
            return Err(IpcError::InvalidMagic);
        }
        let len = u32::from_le_bytes([header[6], header[7], header[8], header[9]]) as usize;
        if len > 16 * 1024 * 1024 {
            return Err(IpcError::PayloadTooLarge(len));
        }
        let msg_type = u32::from_le_bytes([header[10], header[11], header[12], header[13]]);
        let mut payload = vec![0u8; len];
        reader.read_exact(&mut payload)?;
        Ok(Self { msg_type, payload })
    }

    pub fn payload_str(&self) -> Result<&str, IpcError> {
        std::str::from_utf8(&self.payload).map_err(|_| IpcError::InvalidUtf8)
    }
}

#[derive(Debug, Error)]
pub enum IpcError {
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid i3-ipc magic header")]
    InvalidMagic,
    #[error("ipc payload too large ({0} bytes)")]
    PayloadTooLarge(usize),
    #[error("ipc payload is not valid UTF-8")]
    InvalidUtf8,
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("SWAYSOCK environment variable is not set")]
    MissingSocketEnv,
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn i3_ipc_wire_frame_roundtrip() {
        let msg = IpcMessage::new(MessageType::RunCommand, b"split v".to_vec());
        let wire = msg.encode();
        assert_eq!(&wire[..6], b"i3-ipc");
        assert_eq!(u32::from_le_bytes(wire[6..10].try_into().unwrap()), 7);
        assert_eq!(u32::from_le_bytes(wire[10..14].try_into().unwrap()), 0);
        let decoded = IpcMessage::read_from(&mut Cursor::new(wire)).expect("decode");
        assert_eq!(decoded, msg);
    }
}
