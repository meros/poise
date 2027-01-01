//! The sockets that Flatpak hands over (`wp_security_context_v1`): who connects there is in a sandbox
//! and sees less ([`is_unsandboxed`](crate::desktop_compat::is_unsandboxed)).

use std::fs::File;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::UnixListener;
use std::sync::Arc;

use calloop::generic::Generic;
use calloop::{Interest, LoopHandle, Mode, PostAction};
use poise_wayland::{Handed, Sandbox, SandboxEvent};
use tracing::{info, warn};

use crate::state::{PoiseClientState, PoiseState};

impl PoiseState {
    pub(crate) fn sandbox_event(&mut self, event: SandboxEvent) {
        let SandboxEvent::Opened {
            listener: Handed(listener),
            end: Handed(end),
            sandbox,
        } = event;
        let (engine, app_id) = (&sandbox.engine, &sandbox.app_id);
        info!(?engine, ?app_id, "an app opens a sandbox");
        if let Err(err) = listen(&self.loop_handle, listener.into(), end, sandbox) {
            warn!("no sandbox: {err}");
        }
    }

    /// Everyone who waits at `listener` is a client now.
    fn take_in(&mut self, listener: &UnixListener, sandbox: &Sandbox) {
        loop {
            let stream = match listener.accept() {
                Ok((stream, _)) => stream,
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => return,
                Err(err) => {
                    warn!("nobody was let into the sandbox: {err}");
                    return;
                }
            };
            let data = PoiseClientState {
                sandbox: Some(sandbox.clone()),
                ..PoiseClientState::connected_on(&stream)
            };
            if let Err(err) = self.display_handle.insert_client(stream, Arc::new(data)) {
                warn!("failed to insert sandboxed client: {err}");
            }
        }
    }
}

/// Take in who connects to `listener`, until `end` can be read or is closed.
fn listen(
    handle: &LoopHandle<'static, PoiseState>,
    listener: UnixListener,
    end: OwnedFd,
    sandbox: Sandbox,
) -> io::Result<()> {
    let end = File::from(end);
    let kind = end.metadata()?.file_type();
    if !kind.is_fifo() && !kind.is_socket() {
        let wrong = "close_fd is neither a pipe nor a socket";
        return Err(io::Error::new(io::ErrorKind::InvalidInput, wrong));
    }
    listener.set_nonblocking(true)?;
    let source = Generic::new(listener, Interest::READ, Mode::Level);
    let connects = handle.insert_source(source, move |_, listener, state| {
        state.take_in(listener, &sandbox);
        Ok(PostAction::Continue)
    });
    let connects = connects.map_err(|err| io::Error::from(err.error))?;
    let source = Generic::new(end, Interest::READ, Mode::Level);
    let ended = handle.insert_source(source, move |_, _, state| {
        state.loop_handle.remove(connects);
        Ok(PostAction::Remove)
    });
    if let Err(err) = ended {
        handle.remove(connects);
        return Err(err.error.into());
    }
    Ok(())
}
