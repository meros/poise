use std::collections::{BTreeSet, VecDeque};
use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

use poise_ipc::{DrawnFrames, EventType, IpcError, IpcMessage, IpcRouter};
use poise_shell::{FdWatch, WatchToken};
use poise_wm::{WmEvent, WmState};
use tracing::{debug, warn};

const IPC_MAGIC: &[u8; 6] = b"i3-ipc";
const IPC_HEADER_LEN: usize = 14;
/// Upper bound on queued outbound bytes per IPC client before disconnecting a stalled peer.
const MAX_OUTBOUND_BYTES: usize = 16 * 1024 * 1024;
/// Compact the outbound buffer once the consumed prefix exceeds this threshold.
const COMPACT_THRESHOLD: usize = 64 * 1024;

/// Persistent connected IPC client with non-blocking read and outbound write queues so clients like
/// `swayipc` can reuse one Unix socket across arbitrary sequential requests without ever stalling
/// Wayland input or KMS page flips.
///
/// Like Sway, a client that subscribed to events keeps sending ordinary requests on the same
/// socket (i3ipc libraries and `swaymsg -t subscribe -m` rely on it).
pub struct IpcClient {
    pub stream: UnixStream,
    buf: Vec<u8>,
    out_buf: Vec<u8>,
    out_offset: usize,
    events: Vec<EventType>,
    eof_read: bool,
    loop_token: Option<(WatchToken, bool)>,
}

impl IpcClient {
    fn new(stream: UnixStream) -> Self {
        let _ = stream.set_nonblocking(true);
        Self {
            stream,
            buf: Vec::new(),
            out_buf: Vec::new(),
            out_offset: 0,
            events: Vec::new(),
            eof_read: false,
            loop_token: None,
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

    /// Number of bytes still queued waiting for socket writability.
    #[must_use]
    pub fn pending_write_bytes(&self) -> usize {
        self.out_buf.len().saturating_sub(self.out_offset)
    }

    /// `true` while bytes remain in the non-blocking outbound queue.
    #[must_use]
    pub fn has_pending_writes(&self) -> bool {
        self.out_offset < self.out_buf.len()
    }

    /// Enqueue `bytes` into the per-client outbound buffer and flush as much as possible without
    /// blocking. Returns an error only if the peer closed/errored or exceeded the backlog cap.
    pub fn enqueue_bytes(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        if self.pending_write_bytes().saturating_add(bytes.len()) > MAX_OUTBOUND_BYTES {
            return Err(std::io::Error::new(
                ErrorKind::WriteZero,
                "ipc client outbound queue overflow",
            ));
        }
        self.out_buf.extend_from_slice(bytes);
        self.flush_writes().map(|_| ())
    }

    /// Drain queued outbound bytes non-blockingly. Returns `Ok(true)` when fully flushed,
    /// `Ok(false)` when the kernel socket buffer is full (`WouldBlock`), or `Err` on fatal I/O.
    pub fn flush_writes(&mut self) -> std::io::Result<bool> {
        while self.out_offset < self.out_buf.len() {
            match self.stream.write(&self.out_buf[self.out_offset..]) {
                Ok(0) => {
                    return Err(std::io::Error::new(
                        ErrorKind::WriteZero,
                        "ipc peer closed during write",
                    ));
                }
                Ok(n) => {
                    self.out_offset += n;
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    if self.out_offset >= COMPACT_THRESHOLD {
                        self.out_buf.drain(..self.out_offset);
                        self.out_offset = 0;
                    }
                    return Ok(false);
                }
                Err(err) => return Err(err),
            }
        }
        self.out_buf.clear();
        self.out_offset = 0;
        Ok(true)
    }

    /// Queue a framed IPC reply and flush non-blockingly (never blocks the compositor loop).
    pub fn write_reply(&mut self, msg: &IpcMessage) -> Result<(), IpcError> {
        let encoded = msg.encode();
        self.enqueue_bytes(&encoded).map_err(IpcError::Io)
    }

    /// Try to read available bytes without blocking. Returns `false` if the peer closed/errored.
    fn pump_read(&mut self) -> bool {
        if self.eof_read {
            return false;
        }
        let mut chunk = [0u8; 4096];
        loop {
            match self.stream.read(&mut chunk) {
                Ok(0) => {
                    self.eof_read = true;
                    return false;
                }
                Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == ErrorKind::WouldBlock => return true,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(err) => {
                    debug!("ipc read error: {err}");
                    self.eof_read = true;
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

    fn detach_loop(&mut self, handle: Option<&FdWatch>) {
        if let (Some(h), Some((tok, _))) = (handle, self.loop_token.take()) {
            h.unwatch(tok);
        }
    }

    fn sync_loop_interest(&mut self, handle: &FdWatch) {
        let want_write = self.has_pending_writes();
        if let Some((_, cur_write)) = self.loop_token
            && cur_write == want_write
        {
            return;
        }
        if let Some((old_tok, _)) = self.loop_token.take() {
            handle.unwatch(old_tok);
        }
        if let Some(tok) = handle.watch(self.stream.as_fd(), want_write) {
            self.loop_token = Some((tok, want_write));
        }
    }
}

/// Event-driven non-blocking `SWAYSOCK` Unix socket server, woken by the engine's loop
/// (`poise_shell::FdWatcher`).
pub struct IpcServer {
    socket_path: PathBuf,
    listener: UnixListener,
    clients: Vec<IpcClient>,
    /// Clients waiting for the engine's reply to a command, oldest first: each with that
    /// command and what it sent after it.
    parked: VecDeque<(IpcClient, IpcMessage, VecDeque<IpcMessage>)>,
    loop_handle: Option<FdWatch>,
    listener_token: Option<WatchToken>,
    /// What [`Self::note_without_effect`] logged.
    without_effect: BTreeSet<&'static str>,
}

impl IpcServer {
    /// Log what in `commands` is read and has no effect, once each. Whether there was anything
    /// new.
    pub(super) fn note_without_effect(&mut self, commands: &str) -> bool {
        let mut new = false;
        for found in poise_wm::without_effect(commands) {
            if self.without_effect.insert(found.what) {
                warn!("command `{}` {found}", found.what);
                new = true;
            }
        }
        new
    }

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
            parked: VecDeque::new(),
            loop_handle: None,
            listener_token: None,
            without_effect: BTreeSet::new(),
        })
    }

    /// Register the listener (and all future client sockets) with the engine's loop (`poise_shell::FdWatcher`)
    /// so the compositor sleeps with zero polling when idle and wakes immediately on IPC traffic.
    pub fn attach_loop(&mut self, handle: FdWatch) {
        if let (Some(old_h), Some(tok)) = (self.loop_handle.as_ref(), self.listener_token.take()) {
            old_h.unwatch(tok);
        }
        if let Some(tok) = handle.watch(self.listener.as_fd(), false) {
            self.listener_token = Some(tok);
        }
        for client in &mut self.clients {
            client.sync_loop_interest(&handle);
        }
        self.loop_handle = Some(handle);
    }

    /// Synchronize what the loop watches each client for (`READ` vs `BOTH`) with outbound write queues.
    pub fn sync_loop_sources(&mut self) {
        let Some(handle) = self.loop_handle.clone() else {
            return;
        };
        for client in &mut self.clients {
            client.sync_loop_interest(&handle);
        }
    }

    /// Flush queued outbound bytes for all connected clients, dropping peers whose sockets errored.
    pub fn flush_pending_writes(&mut self) {
        let handle = self.loop_handle.clone();
        self.clients.retain_mut(|client| {
            if client.has_pending_writes() && client.flush_writes().is_err() {
                debug!("dropping ipc client after non-blocking write failure");
                client.detach_loop(handle.as_ref());
                return false;
            }
            if client.eof_read && !client.has_pending_writes() {
                client.detach_loop(handle.as_ref());
                return false;
            }
            if let Some(h) = handle.as_ref() {
                client.sync_loop_interest(h);
            }
            true
        });
    }

    #[must_use]
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Accept new IPC clients and drain all ready framed messages from persistent clients.
    pub fn drain_requests(&mut self) -> Vec<(IpcClient, Vec<IpcMessage>)> {
        let handle = self.loop_handle.clone();
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    let mut client = IpcClient::new(stream);
                    if let Some(h) = handle.as_ref() {
                        client.sync_loop_interest(h);
                    }
                    self.clients.push(client);
                }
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
            if client.has_pending_writes() && client.flush_writes().is_err() {
                client.detach_loop(handle.as_ref());
                continue;
            }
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
                client.detach_loop(handle.as_ref());
                continue;
            }
            if !msgs.is_empty() {
                ready.push((client, msgs));
            } else if alive || client.has_pending_writes() {
                if let Some(h) = handle.as_ref() {
                    client.sync_loop_interest(h);
                }
                idle.push(client);
            } else {
                client.detach_loop(handle.as_ref());
            }
        }
        self.clients = idle;
        ready
    }

    /// Return a persistent client connection back to the idle pool after replying.
    pub fn return_client(&mut self, mut client: IpcClient) {
        if client.eof_read && !client.has_pending_writes() {
            client.detach_loop(self.loop_handle.as_ref());
            return;
        }
        if let Some(h) = self.loop_handle.as_ref() {
            client.sync_loop_interest(h);
        }
        self.clients.push(client);
    }

    /// Explicitly detach a client's loop registration when dropping it outside `drain_requests`.
    /// Keep `client` until the engine replies to `command` ([`super::engine_reply`]).
    pub(super) fn park(
        &mut self,
        client: IpcClient,
        command: IpcMessage,
        rest: VecDeque<IpcMessage>,
    ) {
        self.parked.push_back((client, command, rest));
    }

    /// The client that waits longest for the engine.
    pub(super) fn unpark(&mut self) -> Option<(IpcClient, IpcMessage, VecDeque<IpcMessage>)> {
        self.parked.pop_front()
    }

    pub fn drop_client(&self, mut client: IpcClient) {
        client.detach_loop(self.loop_handle.as_ref());
    }

    /// Number of connected clients subscribed to `event` (diagnostics and tests).
    #[must_use]
    pub fn subscriber_count(&self, event: EventType) -> usize {
        self.clients
            .iter()
            .filter(|c| c.is_subscribed(event))
            .count()
    }

    /// Whether any client subscribed to an event.
    #[must_use]
    pub fn has_subscribers(&self) -> bool {
        self.clients.iter().any(|c| !c.events.is_empty())
    }

    /// Whether [`Self::broadcast`] of `events` reports what is drawn to anyone: a client
    /// subscribed, and an event carries a window or workspace node.
    #[must_use]
    pub fn needs_drawn(&self, events: &[WmEvent]) -> bool {
        self.has_subscribers() && IpcRouter::events_carry_nodes(events)
    }

    /// Broadcast `WmEvent`s to every client subscribed to their event type using each client's
    /// non-blocking outbound queue, dropping only peers whose socket errored or overflowed.
    /// `drawn` is what the look draws ([`poise_ipc::IpcSessionInfo::drawn`]).
    pub fn broadcast(&mut self, events: &[WmEvent], wm: &WmState, drawn: Option<&DrawnFrames>) {
        if events.is_empty() || !self.has_subscribers() {
            return;
        }
        let encoded: Vec<(EventType, Vec<u8>)> = IpcRouter::encode_wm_events(events, wm, drawn)
            .into_iter()
            .map(|(ty, msg)| (ty, msg.encode()))
            .collect();
        self.send_encoded(&encoded);
    }

    fn send_encoded(&mut self, encoded: &[(EventType, Vec<u8>)]) {
        if encoded.is_empty() {
            return;
        }
        let handle = self.loop_handle.clone();
        self.clients.retain_mut(|client| {
            for (ty, bytes) in encoded {
                if client.is_subscribed(*ty) && client.enqueue_bytes(bytes).is_err() {
                    debug!("dropping ipc subscriber that cannot keep up");
                    client.detach_loop(handle.as_ref());
                    return false;
                }
            }
            if let Some(h) = handle.as_ref() {
                client.sync_loop_interest(h);
            }
            true
        });
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        let shutdown = IpcRouter::shutdown_event().encode();
        self.send_encoded(&[(EventType::Shutdown, shutdown)]);
        let handle = self.loop_handle.take();
        if let (Some(h), Some(tok)) = (handle.as_ref(), self.listener_token.take()) {
            h.unwatch(tok);
        }
        for client in &mut self.clients {
            client.detach_loop(handle.as_ref());
        }
        for (client, _, _) in &mut self.parked {
            client.detach_loop(handle.as_ref());
        }
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use poise_ipc::MessageType;

    use super::*;

    #[test]
    fn a_command_without_effect_is_noted_once() {
        let path = std::env::temp_dir().join(format!("poise-noted-{}.sock", std::process::id()));
        let mut server = IpcServer::bind(&path).expect("bind");
        assert!(!server.note_without_effect("border none; floating enable"));
        assert!(server.note_without_effect("[app_id=x] opacity 0.5"));
        assert!(!server.note_without_effect("opacity 0.7"), "said before");
        assert!(server.note_without_effect("opacity 1, border pixel 4"));
        assert_eq!(server.without_effect.len(), 2);
        drop(server);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn non_blocking_write_reply_queues_on_backpressure_and_drains_cleanly() {
        let (server_stream, mut peer_stream) = UnixStream::pair().expect("unix stream pair");
        let mut client = IpcClient::new(server_stream);

        // Send large replies without reading on `peer_stream` until the kernel socket buffer fills
        // up and `WouldBlock` queues bytes in `out_buf`. Must never block!
        let payload = vec![b'x'; 64 * 1024];
        let msg = IpcMessage::new(MessageType::GetTree, payload);
        let encoded_len = msg.encode().len();
        let mut sent_count = 0usize;
        let started = Instant::now();
        while !client.has_pending_writes() && sent_count < 128 {
            client
                .write_reply(&msg)
                .expect("write_reply must succeed non-blockingly");
            sent_count += 1;
        }
        assert!(
            started.elapsed() < std::time::Duration::from_millis(100),
            "write_reply blocked instead of queueing non-blockingly: {:?}",
            started.elapsed()
        );
        assert!(
            client.has_pending_writes(),
            "expected outbound queue to buffer bytes once socket buffer filled"
        );

        // Drain on the peer side while flushing the outbound queue.
        let expected_total = sent_count * encoded_len;
        peer_stream.set_nonblocking(true).unwrap();
        let mut received = 0usize;
        let mut scratch = [0u8; 32 * 1024];
        for _ in 0..2048 {
            loop {
                match peer_stream.read(&mut scratch) {
                    Ok(0) => break,
                    Ok(n) => received += n,
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(err) => panic!("peer read failed: {err}"),
                }
            }
            if client.has_pending_writes() {
                client.flush_writes().expect("flush queued bytes");
            }
            if received == expected_total && !client.has_pending_writes() {
                break;
            }
        }
        assert!(!client.has_pending_writes());
        assert_eq!(received, expected_total);
    }
}
