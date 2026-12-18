use std::io::{ErrorKind, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

use poise_ipc::{EventType, IpcError, IpcMessage, IpcRouter};
use poise_wm::WmEvent;
use tracing::{debug, warn};

struct Subscriber {
    stream: UnixStream,
    events: Vec<EventType>,
}

/// Non-blocking `SWAYSOCK` Unix socket server polled from the compositor's event loop.
pub struct IpcServer {
    socket_path: PathBuf,
    listener: UnixListener,
    subscribers: Vec<Subscriber>,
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
            subscribers: Vec::new(),
        })
    }

    #[must_use]
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Accept and read all immediately available IPC requests without holding any borrow on `PoiseState`.
    pub fn drain_requests(&self) -> Vec<(UnixStream, IpcMessage)> {
        let mut requests = Vec::new();
        loop {
            match self.listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(250)));
                    let _ = stream.set_write_timeout(Some(std::time::Duration::from_millis(250)));
                    match IpcMessage::read_from(&mut stream) {
                        Ok(msg) => requests.push((stream, msg)),
                        Err(IpcError::Io(e))
                            if matches!(
                                e.kind(),
                                ErrorKind::UnexpectedEof
                                    | ErrorKind::WouldBlock
                                    | ErrorKind::TimedOut
                            ) => {}
                        Err(err) => debug!("ipc read error: {err}"),
                    }
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(err) => {
                    warn!("ipc accept error: {err}");
                    break;
                }
            }
        }
        requests
    }

    pub fn register_subscriber(&mut self, stream: UnixStream, events: Vec<EventType>) {
        let _ = stream.set_nonblocking(true);
        self.subscribers.push(Subscriber { stream, events });
    }

    /// Broadcast `WmEvent`s to all connected `SUBSCRIBE` clients, pruning closed sockets.
    pub fn broadcast(&mut self, events: &[WmEvent]) {
        if self.subscribers.is_empty() || events.is_empty() {
            return;
        }
        let encoded: Vec<(EventType, Vec<u8>)> = events
            .iter()
            .filter_map(IpcRouter::encode_wm_event)
            .map(|(ty, msg)| (ty, msg.encode()))
            .collect();
        if encoded.is_empty() {
            return;
        }

        self.subscribers.retain_mut(|sub| {
            for (ty, bytes) in &encoded {
                if sub.events.contains(ty) && sub.stream.write_all(bytes).is_err() {
                    return false;
                }
            }
            let _ = sub.stream.flush();
            let mut probe = [0u8; 1];
            match sub.stream.read(&mut probe) {
                Ok(0) => false,
                Ok(_) => true,
                Err(e) if e.kind() == ErrorKind::WouldBlock => true,
                Err(_) => false,
            }
        });
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.socket_path);
    }
}
