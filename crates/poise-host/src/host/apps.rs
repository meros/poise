//! The apps: accepting them, and connecting them to the Poise that runs.

use std::io;
use std::os::unix::net::{UnixListener, UnixStream};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::time::{Duration, Instant};

use super::{Host, Listener, send};
use crate::app::{App, Effect, End};
use crate::control::{ClientInfo, FromHost, Sandbox};
use crate::sys::{self, log};
use crate::table::Table;
use crate::wire::{FdCount, HeldFd};

const MAX_LISTENERS: usize = 256;

impl Host {
    pub(super) fn accept(&mut self, i: usize) {
        let Some(l) = self.listeners.get_mut(i) else {
            return;
        };
        let sandbox = l.sandbox.clone();
        let sock = match l.sock.accept() {
            Ok((sock, _)) => sock,
            Err(e) => {
                let empty = matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::Interrupted
                        | io::ErrorKind::ConnectionAborted
                );
                if !empty {
                    // Out of descriptors: the socket stays readable, so wait.
                    log(&format!("cannot accept an app: {e}"));
                    l.paused_until = Some(Instant::now() + Duration::from_secs(1));
                }
                return;
            }
        };
        self.add_app(sock, sandbox);
    }

    fn add_app(&mut self, sock: UnixStream, sandbox: Option<Sandbox>) {
        let Ok(peer) = sys::peer(&sock) else { return };
        let satellite = self.x11.as_ref().and_then(|x| x.pid);
        self.last_id += 1;
        let id = self.last_id;
        let info = ClientInfo {
            id,
            pid: peer.pid,
            uid: peer.uid,
            gid: peer.gid,
            xwayland: sandbox.is_none() && satellite == Some(peer.pid),
            sandbox,
            replay: false,
            lock: false,
        };
        // Without a Poise there is no table yet; every app starts with the core one.
        let table = self
            .table
            .clone()
            .or_else(|| Table::new(Vec::new()).ok().map(Rc::new));
        let Some(table) = table else { return };
        match App::new(info, sock, table, self.max_held) {
            Ok(app) => {
                self.apps.insert(id, app);
                if self.poise.as_ref().is_some_and(|p| p.welcomed) {
                    self.connect_app(id);
                }
            }
            Err(e) => log(&format!("cannot add an app: {e}")),
        }
    }

    /// Give an app a connection to the running Poise.
    pub(super) fn connect_app(&mut self, id: u64) {
        let Some(table) = self.table.clone() else {
            return;
        };
        let (Some(app), Some(poise)) = (self.apps.get_mut(&id), self.poise.as_mut()) else {
            return;
        };
        let pair = UnixStream::pair();
        let attached = pair.and_then(|(ours, theirs)| {
            catch_unwind(AssertUnwindSafe(|| app.attach(ours, &table)))
                .unwrap_or_else(|_| Err(io::Error::other("internal error")))?;
            Ok(theirs)
        });
        match attached {
            Ok(theirs) => {
                let mut info = app.info.clone();
                info.replay = !app.is_live();
                info.lock = info.replay && app.wants_lock();
                if info.replay {
                    poise.moving.insert(id);
                }
                let fd = HeldFd::new(theirs.into(), &FdCount::default());
                send(&mut poise.conn, &FromHost::Client(info), vec![fd]);
            }
            Err(e) => self.remove_app(id, &End::Upstream(e.to_string())),
        }
    }

    /// Run `f` on an app, and then do what it asks for. An error or a panic disconnects only it.
    pub(super) fn with_app(&mut self, id: u64, f: impl FnOnce(&mut App) -> Result<(), End>) {
        let now_ms = self.now_ms() as u32;
        let Some(app) = self.apps.get_mut(&id) else {
            return;
        };
        app.now_ms = now_ms;
        let result = catch_unwind(AssertUnwindSafe(|| f(app)))
            .unwrap_or_else(|_| Err(End::Fault("internal error".into())));
        let effects = std::mem::take(&mut app.effects);
        for effect in effects {
            self.apply(id, effect);
        }
        match result {
            Ok(()) => {}
            Err(End::Upstream(why)) if why == "connection closed" => self.upstream_closed(id),
            Err(end) => self.remove_app(id, &end),
        }
    }

    pub(super) fn upstream_closed(&mut self, id: u64) {
        if self.poise.as_ref().is_some_and(|p| p.conn.hung_up()) {
            self.poise_gone();
        } else {
            self.lost.entry(id).or_insert_with(Instant::now);
        }
    }

    pub(super) fn apply(&mut self, id: u64, effect: Effect) {
        match effect {
            Effect::Listen {
                sandbox,
                listen,
                close,
            } => {
                let sock = UnixListener::from(listen);
                if self.listeners.len() < MAX_LISTENERS && sock.set_nonblocking(true).is_ok() {
                    self.listeners.push(Listener {
                        sock,
                        sandbox: Some(sandbox),
                        close: Some(close),
                        paused_until: None,
                        closed: false,
                    });
                }
            }
            Effect::Locked => self.locked = true,
            Effect::Unlocked => self.locked = false,
            Effect::Surfaces(ids) => {
                if let Some(p) = &mut self.poise {
                    send(&mut p.conn, &FromHost::Surfaces { client: id, ids }, vec![]);
                }
            }
            Effect::Replayed => self.moved(id),
            Effect::Log(text) => log(&text),
        }
    }

    /// An app has arrived at the new Poise, or will not.
    fn moved(&mut self, id: u64) {
        let Some(p) = &mut self.poise else { return };
        p.waiting.retain(|w| *w != id);
        if p.moving.remove(&id) {
            send(&mut p.conn, &FromHost::Replayed { client: id }, vec![]);
            self.next_suspect();
            self.check_settled();
        }
    }

    pub(super) fn check_settled(&mut self) {
        let Some(p) = &mut self.poise else { return };
        if p.settled || !p.welcomed || !p.moving.is_empty() {
            return;
        }
        p.settled = true;
        self.suspects.clear();
        send(&mut p.conn, &FromHost::Settled, vec![]);
        if let Some(gone) = self.gone_at.take() {
            let took = gone.elapsed();
            self.last_move = Some(took);
            log(&format!(
                "{} apps moved to the new Poise, {} ms after the old one ended",
                self.apps.len(),
                took.as_millis()
            ));
        }
        self.connect_ipc();
    }

    pub(super) fn remove_app(&mut self, id: u64, end: &End) {
        let Some(mut app) = self.apps.remove(&id) else {
            return;
        };
        self.lost.remove(&id);
        let _ = app.down.flush();
        let why = match end {
            End::Left => None,
            End::Fault(why) => Some(why),
            End::Upstream(why) => Some(why),
        };
        if let Some(why) = why {
            log(&format!(
                "app {id} (pid {}) disconnected: {why}",
                app.info.pid
            ));
        }
        drop(app);
        self.moved(id);
    }

    /// Give the IPC clients to Poise once it runs and the windows are back: before that, events
    /// would tell of every window that returns.
    pub(super) fn connect_ipc(&mut self) {
        let Some(p) = self
            .poise
            .as_ref()
            .filter(|p| p.ready.is_some() && p.settled)
        else {
            return;
        };
        match (&p.ipc, &mut self.ipc) {
            (Some(path), Some(relay)) if !relay.attached() => relay.poise_listens(path),
            // This Poise does not know the relay and has taken the path itself.
            (None, relay) => *relay = None,
            _ => {}
        }
    }
}
