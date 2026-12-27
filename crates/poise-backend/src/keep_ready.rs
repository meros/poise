//! Programs that are started before anybody asks for them (`poise_keep_ready`).
//!
//! A terminal takes some hundred milliseconds to start, and its shell as long again. For each
//! command in [`EngineConfig::keep_ready`](poise_shell::config::EngineConfig::keep_ready) Poise
//! starts the program ahead of time and does not map its window: like any toplevel that has not
//! mapped, no layout, list or client knows of it. When the command runs, that window opens instead
//! of a new process, and a moment later the next one starts.
//!
//! A window belongs to a command by its process, so the program must open its window itself, not
//! ask one that runs already to do it.

use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::backend::ObjectId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use tracing::{info, warn};

use crate::state::PoiseState;

/// The next one starts so long after a window opened, to leave the processor to that window.
const NEXT_AFTER_MS: u64 = 1_000;

/// At the start of a session the other programs go first.
const FIRST_AFTER_MS: u64 = 2_000;

/// A program that ends sooner than this without being used is not started again.
const LEAST_LIFE_MS: u64 = 10_000;

/// One program that is kept ready.
#[derive(Debug, Default)]
struct Kept {
    command: String,
    /// When to start it, in `now_ms`.
    start_at: Option<u64>,
    started_at: u64,
    pid: Option<i32>,
    /// Its window, once that has something to show.
    surface: Option<ObjectId>,
}

#[derive(Debug, Default)]
pub(crate) struct KeepReady {
    /// Programs may start: the startup commands have run.
    on: bool,
    kept: Vec<Kept>,
    /// Windows whose command ran, and where they open.
    opening: Vec<(ObjectId, Option<poise_shell::Place>)>,
}

impl KeepReady {
    /// What the next Poise of a live switch must know: each command and its process.
    pub(crate) fn told(&self) -> Vec<(String, i32)> {
        let kept = self.kept.iter();
        kept.filter_map(|k| Some((k.command.clone(), k.pid?)))
            .collect()
    }

    fn restore(&mut self, told: Vec<(String, i32)>, now: u64) {
        for (command, pid) in told {
            let mut waiting = self.kept.iter_mut();
            let Some(kept) = waiting.find(|k| k.command == command && k.pid.is_none()) else {
                end(pid);
                continue;
            };
            kept.pid = Some(pid);
            kept.start_at = None;
            kept.started_at = now;
        }
    }
}

/// Ask a program that Poise started to end.
fn end(pid: i32) {
    // SAFETY: kill takes plain values. Poise started `pid` and it opened no window.
    unsafe {
        libc::kill(pid, libc::SIGTERM);
    }
}

fn runs(pid: i32) -> bool {
    std::path::Path::new("/proc").join(pid.to_string()).exists()
}

impl PoiseState {
    /// The last Poise had started these. Their windows are on their way back.
    pub(crate) fn restore_keep_ready(&mut self, told: Vec<(String, i32)>) {
        let commands = self.engine_config.keep_ready.clone();
        self.set_keep_ready(&commands);
        let now = self.now_ms();
        self.keep_ready.restore(told, now);
    }

    /// The commands to keep ready are now `commands`. One that is named twice has two windows.
    pub(crate) fn set_keep_ready(&mut self, commands: &[String]) {
        let mut old = std::mem::take(&mut self.keep_ready.kept);
        let soon = self.keep_ready.on.then(|| self.now_ms());
        for command in commands {
            let known = old.iter().position(|k| k.command == *command);
            let kept = known.map_or_else(
                || Kept {
                    command: command.clone(),
                    start_at: soon,
                    ..Kept::default()
                },
                |at| old.remove(at),
            );
            self.keep_ready.kept.push(kept);
        }
        for gone in old {
            let window = gone.surface.and_then(|s| self.pending_toplevels.get(&s));
            match (window, gone.pid) {
                (Some(toplevel), _) => toplevel.send_close(),
                (None, Some(pid)) if runs(pid) => end(pid),
                _ => {}
            }
        }
    }

    /// The session has started, so the programs may.
    pub(crate) fn start_keep_ready(&mut self) {
        let commands = self.engine_config.keep_ready.clone();
        self.set_keep_ready(&commands);
        self.keep_ready.on = true;
        let first = self.now_ms() + FIRST_AFTER_MS;
        for kept in &mut self.keep_ready.kept {
            if kept.pid.is_none() {
                kept.start_at = Some(first);
            }
        }
    }

    pub(crate) fn next_keep_ready(&self) -> Option<std::time::Duration> {
        let due = self
            .keep_ready
            .kept
            .iter()
            .filter_map(|k| k.start_at)
            .min()?;
        Some(std::time::Duration::from_millis(
            due.saturating_sub(self.now_ms()),
        ))
    }

    /// Start the programs that are due.
    pub(crate) fn tick_keep_ready(&mut self) {
        let now = self.now_ms();
        for at in 0..self.keep_ready.kept.len() {
            let kept = &mut self.keep_ready.kept[at];
            if kept.start_at.is_none_or(|due| due > now) {
                continue;
            }
            kept.start_at = None;
            kept.started_at = now;
            let command = kept.command.clone();
            let pid = self.spawn_with(&command, &[]);
            self.keep_ready.kept[at].pid = pid.and_then(|p| i32::try_from(p).ok());
        }
    }

    /// `command` runs: whether a window that is ready opens for it. It opens after this call to
    /// the shell ([`Self::open_ready_windows`]).
    pub(crate) fn use_ready_window(
        &mut self,
        command: &str,
        place: Option<&poise_shell::Place>,
    ) -> bool {
        let next = self.now_ms() + NEXT_AFTER_MS;
        let command = command.trim();
        for kept in &mut self.keep_ready.kept {
            if kept.command != command {
                continue;
            }
            let ready = kept.surface.as_ref().is_some_and(|key| {
                let sid = self
                    .pending_toplevels
                    .get(key)
                    .and_then(|t| self.surface_to_id.get(&t.wl_surface().id()));
                let surface = sid.and_then(|sid| self.scene.surfaces.get(*sid));
                surface.is_some_and(|s| s.live_buffer.is_some())
            });
            if ready && let Some(surface) = kept.surface.take() {
                info!(command, "opening the window that is ready");
                kept.pid = None;
                kept.start_at = Some(next);
                self.keep_ready.opening.push((surface, place.cloned()));
                return true;
            }
            // It ended before it had a window.
            if kept.pid.is_some_and(|pid| !runs(pid)) {
                kept.pid = None;
                kept.start_at = Some(next);
            }
        }
        false
    }

    /// Open the windows whose command ran, where it ran.
    pub(crate) fn open_ready_windows(&mut self) {
        for (key, place) in std::mem::take(&mut self.keep_ready.opening) {
            let Some(toplevel) = self.pending_toplevels.remove(&key) else {
                continue;
            };
            let surface = toplevel.wl_surface().clone();
            let sid = self.ensure_surface_id(&surface);
            let token = self.start_token(place);
            self.token_for_window(&surface, token);
            self.open_toplevel(&surface, toplevel, sid, None);
            // It drew long ago, for another size, and may wait to draw what came since.
            if let Some(&window) = self.surface_to_window.get(&key) {
                self.let_draw_now(window);
            }
        }
    }

    /// Whether the toplevel of `surface`, which has a picture and would map now, is one to keep
    /// ready. Only the first window of a program is.
    pub(crate) fn stays_ready(&mut self, surface: &WlSurface) -> bool {
        if self.keep_ready.kept.is_empty() {
            return false;
        }
        let key = surface.id();
        let mut kept = self.keep_ready.kept.iter();
        if kept.any(|k| k.surface.as_ref() == Some(&key)) {
            return true;
        }
        let mut pid = self.client_pid(surface);
        while let Some(p) = pid.filter(|p| *p > 1) {
            let mut kept = self.keep_ready.kept.iter_mut();
            if let Some(kept) = kept.find(|k| k.pid == Some(p)) {
                if kept.surface.is_some() {
                    return false;
                }
                info!(command = %kept.command, "a window is ready");
                kept.surface = Some(key);
                return true;
            }
            pid = crate::activation::parent_of(p);
        }
        false
    }

    /// The toplevel of `key` is gone. When it was one that is ready, another one starts.
    pub(crate) fn forget_ready_window(&mut self, key: &ObjectId) {
        let now = self.now_ms();
        let mut kept = self.keep_ready.kept.iter_mut();
        let Some(kept) = kept.find(|k| k.surface.as_ref() == Some(key)) else {
            return;
        };
        kept.surface = None;
        kept.pid = None;
        if now.saturating_sub(kept.started_at) >= LEAST_LIFE_MS {
            kept.start_at = Some(now + NEXT_AFTER_MS);
        } else {
            warn!(
                command = %kept.command,
                "closed its window at once, so none is kept ready until the config is read again"
            );
        }
    }
}
