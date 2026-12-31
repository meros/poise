//! `poise-host ctl`: the socket, its commands and the answers.

use serde_json::{Value, json};

use super::Host;
use crate::control::Lock;
use crate::ipc::Relay;
use crate::sys;
use crate::wire::{Conn, FdCount, Link};

const MAX_ADMINS: usize = 16;

impl Host {
    pub(super) fn accept_admin(&mut self) {
        let Ok((sock, _)) = self.admin_listener.accept() else {
            return;
        };
        let ours = sys::peer(&sock).is_ok_and(|p| p.uid == sys::uid());
        if ours
            && self.admins.len() < MAX_ADMINS
            && let Ok(conn) = Conn::new(sock, FdCount::default())
        {
            self.last_id += 1;
            self.admins.insert(self.last_id, conn);
        }
    }

    pub(super) fn read_admin(&mut self, id: u64) {
        let Some(conn) = self.admins.get_mut(&id) else {
            return;
        };
        let link = conn.read();
        while let Some(conn) = self.admins.get_mut(&id) {
            match conn.next_frame(1024 * 1024) {
                Ok(Some(frame)) => {
                    let request = serde_json::from_slice(&frame).unwrap_or(Value::Null);
                    self.admin_request(id, &request);
                }
                Ok(None) => break,
                Err(_) => {
                    self.admins.remove(&id);
                }
            }
        }
        if link == Link::Closed {
            self.admins.remove(&id);
        }
    }

    pub(super) fn answer(&mut self, admin: Option<u64>, value: &Value) {
        if let Some(conn) = admin.and_then(|id| self.admins.get_mut(&id)) {
            conn.send_frame(value.to_string().as_bytes(), vec![]);
        }
    }

    fn admin_request(&mut self, id: u64, request: &Value) {
        let reply = match request["cmd"].as_str() {
            Some("status") => Some(self.status()),
            Some("switch") => self
                .start_switch(id, request)
                .err()
                .map(|why| json!({"ok": false, "error": why})),
            Some("vt") => self.admin_vt(id, request),
            Some("session") => Some(self.admin_session(request)),
            _ => Some(json!({"ok": false, "error": "unknown command"})),
        };
        if let Some(reply) = reply {
            self.answer(Some(id), &reply);
        }
    }

    /// `None`: the answer comes when the seat has done it.
    fn admin_vt(&mut self, id: u64, request: &Value) -> Option<Value> {
        let vt = request["vt"].as_i64().and_then(|v| i32::try_from(v).ok());
        let error = match (&mut self.seat, vt) {
            (None, _) => "the host does not own the seat".to_owned(),
            (_, None) => "vt needs a number".to_owned(),
            (Some(seat), Some(vt)) => seat.switch_vt(Some(id), vt).err()?,
        };
        Some(json!({"ok": false, "error": error}))
    }

    fn admin_session(&mut self, request: &Value) -> Value {
        let active = request["active"].as_bool();
        match (&mut self.seat, active) {
            (None, _) => json!({"ok": false, "error": "the host does not own the seat"}),
            (_, None) => json!({"ok": false, "error": "session needs away or back"}),
            (Some(seat), Some(active)) => match if request["untold"] == true {
                seat.simulate_untold(active)
            } else {
                seat.simulate(active)
            } {
                Ok(()) => json!({"ok": true}),
                Err(e) => json!({"ok": false, "error": e}),
            },
        }
    }

    fn status(&self) -> Value {
        let p = self.poise.as_ref();
        json!({
            "ok": true,
            "host_pid": std::process::id(),
            "host_version": env!("CARGO_PKG_VERSION"),
            "wayland_display": self.display_name,
            "x_display": self.x11.as_ref().map(|x| x.display.name()),
            "satellite_pid": self.x11.as_ref().and_then(|x| x.pid),
            "generation": self.generation,
            "poise_pid": p.map(|p| p.pid),
            "ready": p.is_some_and(|p| p.ready.is_some() && p.settled),
            "locked": self.lock_state() != Lock::Unlocked,
            "lock": self.lock_state(),
            "switching": self.switch.is_some(),
            "command": self.current.command,
            "given": self.current.given,
            "ipc_clients": self.ipc.as_ref().map(Relay::clients),
            "previous": self.previous.as_ref().map(|b| &b.command),
            "last_freeze_ms": self.last_move.map(|d| d.as_millis() as u64),
            "seat": self.seat.as_ref().map(|s| {
                let (cards, inputs) = s.counts();
                json!({"name": s.name(), "active": s.active(), "cards": cards, "inputs": inputs})
            }),
            "apps": self.apps.values().map(|a| json!({
                "id": a.info.id,
                "pid": a.info.pid,
                "sandboxed": a.info.sandbox.is_some(),
                "objects": a.objects(),
                "fds": a.held.get(),
            })).collect::<Vec<_>>(),
        })
    }
}
