//! The client's side of `SWAYSOCK`, for `poisectl` and the tests.

use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use crate::protocol::{IpcError, IpcMessage, MessageType};

/// Synchronous Unix-socket client for `SWAYSOCK` (used by `poisectl` and `poise-harness`).
pub struct IpcClient {
    stream: UnixStream,
}

impl IpcClient {
    /// Connect with the 5 s read and write timeout real clients (`poisectl`) use.
    pub fn connect(path: impl AsRef<Path>) -> Result<Self, IpcError> {
        Self::connect_with_timeout(path, Duration::from_secs(5))
    }

    /// Connect with another read and write timeout (the test harness waits longer).
    pub fn connect_with_timeout(
        path: impl AsRef<Path>,
        timeout: Duration,
    ) -> Result<Self, IpcError> {
        let stream = UnixStream::connect(path)?;
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout))?;
        Ok(Self { stream })
    }

    pub fn connect_env() -> Result<Self, IpcError> {
        let path = std::env::var("SWAYSOCK").map_err(|_| IpcError::MissingSocketEnv)?;
        Self::connect(path)
    }

    pub fn send(&mut self, msg_type: MessageType, payload: &[u8]) -> Result<IpcMessage, IpcError> {
        let req = IpcMessage::new(msg_type, payload.to_vec());
        req.write_to(&mut self.stream)?;
        IpcMessage::read_from(&mut self.stream)
    }

    pub fn run_command(&mut self, command: &str) -> Result<String, IpcError> {
        let reply = self.send(MessageType::RunCommand, command.as_bytes())?;
        Ok(reply.payload_str()?.to_string())
    }

    /// Look inside Poise: the state that `what` names, as JSON. `dump` is the whole desktop
    /// (`poisectl debug dump`); `overview`, `visuals`, `layers`, `glass`, `v2`, `color` and `input`
    /// are for tests, and can change at any time.
    pub fn inspect(&mut self, what: &str) -> Result<String, IpcError> {
        let reply = self.send(MessageType::PoiseInspect, what.as_bytes())?;
        let text = reply.payload_str()?;
        // Poise 0.9 and older had commands for this. After an upgrade the Poise that runs can
        // still be one of these.
        let unknown = serde_json::from_str::<serde_json::Value>(text).is_ok_and(|reply| {
            let error = reply["error"].as_str().unwrap_or_default();
            error.starts_with("unsupported IPC message type")
        });
        if unknown {
            return self.run_command(&match what {
                "dump" => "poise_debug_dump".to_string(),
                _ => format!("poise_inspect_{what}"),
            });
        }
        Ok(text.to_string())
    }

    pub fn get_tree_json(&mut self) -> Result<String, IpcError> {
        let reply = self.send(MessageType::GetTree, &[])?;
        Ok(reply.payload_str()?.to_string())
    }

    pub fn get_workspaces_json(&mut self) -> Result<String, IpcError> {
        let reply = self.send(MessageType::GetWorkspaces, &[])?;
        Ok(reply.payload_str()?.to_string())
    }

    pub fn get_outputs_json(&mut self) -> Result<String, IpcError> {
        let reply = self.send(MessageType::GetOutputs, &[])?;
        Ok(reply.payload_str()?.to_string())
    }

    pub fn subscribe(&mut self, events: &[&str]) -> Result<String, IpcError> {
        let payload = serde_json::to_vec(events)?;
        let reply = self.send(MessageType::Subscribe, &payload)?;
        Ok(reply.payload_str()?.to_string())
    }

    pub fn next_event(&mut self) -> Result<IpcMessage, IpcError> {
        IpcMessage::read_from(&mut self.stream)
    }
}
