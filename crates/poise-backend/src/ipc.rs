use std::io::{ErrorKind, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

use poise_ipc::{EventType, IpcError, IpcMessage, IpcRouter};
use poise_wm::{WmEvent, WmState};
use tracing::{debug, warn};

const IPC_MAGIC: &[u8; 6] = b"i3-ipc";
const IPC_HEADER_LEN: usize = 14;

/// Persistent connected IPC client with non-blocking read buffer so clients like
/// `swayipc` can reuse one Unix socket across arbitrary sequential requests.
///
/// Like Sway, a client that subscribed to events keeps sending ordinary requests on the same
/// socket (i3ipc libraries and `swaymsg -t subscribe -m` rely on it).
pub struct IpcClient {
    pub stream: UnixStream,
    buf: Vec<u8>,
    events: Vec<EventType>,
}

impl IpcClient {
    fn new(stream: UnixStream) -> Self {
        let _ = stream.set_nonblocking(true);
        Self {
            stream,
            buf: Vec::new(),
            events: Vec::new(),
        }
    }

    /// Add event subscriptions (repeated `SUBSCRIBE` messages accumulate, as in Sway).
    pub fn subscribe(&mut self, events: &[EventType]) {
        for ev in events {
            if !self.events.contains(ev) {
                self.events.push(*ev);
            }
        }
    }

    #[must_use]
    pub fn is_subscribed(&self, event: EventType) -> bool {
        self.events.contains(&event)
    }

    /// Write a reply blocking briefly so large `GET_TREE` responses never truncate on `WouldBlock`.
    pub fn write_reply(&mut self, msg: &IpcMessage) -> Result<(), IpcError> {
        let _ = self.stream.set_nonblocking(false);
        let _ = self
            .stream
            .set_write_timeout(Some(std::time::Duration::from_millis(250)));
        let res = msg.write_to(&mut self.stream);
        let _ = self.stream.set_nonblocking(true);
        res
    }

    /// Try to read available bytes without blocking. Returns `false` if the peer closed/errored.
    fn pump_read(&mut self) -> bool {
        let mut chunk = [0u8; 4096];
        loop {
            match self.stream.read(&mut chunk) {
                Ok(0) => return false,
                Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == ErrorKind::WouldBlock => return true,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(err) => {
                    debug!("ipc read error: {err}");
                    return false;
                }
            }
        }
    }

    /// Pop the next complete `i3-ipc` framed message from `self.buf`, if available.
    fn pop_message(&mut self) -> Result<Option<IpcMessage>, IpcError> {
        if self.buf.len() < IPC_HEADER_LEN {
            return Ok(None);
        }
        if &self.buf[..6] != IPC_MAGIC {
            return Err(IpcError::InvalidMagic);
        }
        let len = u32::from_le_bytes(self.buf[6..10].try_into().unwrap()) as usize;
        let msg_type = u32::from_le_bytes(self.buf[10..14].try_into().unwrap());
        let total = IPC_HEADER_LEN + len;
        if self.buf.len() < total {
            return Ok(None);
        }
        let payload = self.buf[IPC_HEADER_LEN..total].to_vec();
        self.buf.drain(..total);
        Ok(Some(IpcMessage { msg_type, payload }))
    }
}

/// Non-blocking `SWAYSOCK` Unix socket server polled from the compositor's event loop.
pub struct IpcServer {
    socket_path: PathBuf,
    listener: UnixListener,
    clients: Vec<IpcClient>,
}

impl IpcServer {
    pub fn bind(path: impl AsRef<Path>) -> Result<Self, IpcError> {
        let socket_path = path.as_ref().to_path_buf();
        if socket_path.exists() {
            let _ = std::fs::remove_file(&socket_path);
        }
        if let Some(parent) = socket_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let listener = UnixListener::bind(&socket_path)?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            socket_path,
            listener,
            clients: Vec::new(),
        })
    }

    #[must_use]
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Accept new IPC clients and drain all ready framed messages from persistent clients.
    pub fn drain_requests(&mut self) -> Vec<(IpcClient, Vec<IpcMessage>)> {
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => self.clients.push(IpcClient::new(stream)),
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(err) => {
                    warn!("ipc accept error: {err}");
                    break;
                }
            }
        }

        let mut ready = Vec::new();
        let mut idle = Vec::new();
        for mut client in std::mem::take(&mut self.clients) {
            let alive = client.pump_read();
            let mut msgs = Vec::new();
            let mut protocol_ok = true;
            loop {
                match client.pop_message() {
                    Ok(Some(m)) => msgs.push(m),
                    Ok(None) => break,
                    Err(err) => {
                        debug!("ipc frame error: {err}");
                        protocol_ok = false;
                        break;
                    }
                }
            }
            if !protocol_ok {
                continue;
            }
            if !msgs.is_empty() {
                ready.push((client, msgs));
            } else if alive {
                idle.push(client);
            }
        }
        self.clients = idle;
        ready
    }

    /// Return a persistent client connection back to the idle pool after replying.
    pub fn return_client(&mut self, client: IpcClient) {
        self.clients.push(client);
    }

    /// Number of connected clients subscribed to `event` (diagnostics and tests).
    #[must_use]
    pub fn subscriber_count(&self, event: EventType) -> usize {
        self.clients
            .iter()
            .filter(|c| c.is_subscribed(event))
            .count()
    }

    /// Broadcast `WmEvent`s to every client subscribed to their event type, dropping clients
    /// whose socket is closed or full (a stuck subscriber must never stall the compositor).
    pub fn broadcast(&mut self, events: &[WmEvent], wm: &WmState) {
        if events.is_empty() || !self.clients.iter().any(|c| !c.events.is_empty()) {
            return;
        }
        let encoded: Vec<(EventType, Vec<u8>)> = events
            .iter()
            .filter_map(|ev| IpcRouter::encode_wm_event_with_state(ev, wm))
            .map(|(ty, msg)| (ty, msg.encode()))
            .collect();
        self.send_encoded(&encoded);
    }

    fn send_encoded(&mut self, encoded: &[(EventType, Vec<u8>)]) {
        if encoded.is_empty() {
            return;
        }
        self.clients.retain_mut(|client| {
            for (ty, bytes) in encoded {
                if client.is_subscribed(*ty) && client.stream.write_all(bytes).is_err() {
                    debug!("dropping ipc subscriber that cannot keep up");
                    return false;
                }
            }
            true
        });
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        let shutdown = IpcRouter::shutdown_event().encode();
        self.send_encoded(&[(EventType::Shutdown, shutdown)]);
        let _ = std::fs::remove_file(&self.socket_path);
    }
}
