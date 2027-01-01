//! The programs that Poise starts by itself: those of the shell's start (`startup`), and those that are
//! started before anybody asks for them (`poise_keep_ready`, `ready`).
//!
//! A terminal takes some hundred milliseconds to start, and its shell as long again. For each
//! command in [`EngineConfig::keep_ready`](poise_shell::config::EngineConfig::keep_ready) Poise
//! starts the program ahead of time and does not map its window: like any toplevel that has not
//! mapped, no layout, list or client knows of it. When the command runs, that window opens instead
//! of a new process, and a moment later the next one starts.
//!
//! A window belongs to a command by its process, so the program must open its window itself, not
//! ask one that runs already to do it.

use poise_types::SurfaceId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;

use crate::state::PoiseState;

mod ready;
mod startup;

#[derive(Debug, Default)]
pub(crate) struct Programs {
    startup: startup::Startup,
    ready: ready::Ready,
}

impl Programs {
    /// What the next Poise of a live switch must know of those that are ready.
    pub(crate) fn told(&self) -> Vec<(String, i32)> {
        self.ready.told()
    }

    /// The shell wants `command` to run. Gives it back when it may run at once: what it starts with
    /// waits for the backend to say that it is time ([`PoiseState::run_startup_commands`]).
    pub(crate) fn hold(&mut self, command: String) -> Option<String> {
        self.startup.hold(command)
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

/// `pid`, the process that started it, and so on.
fn family(pid: Option<i32>) -> impl Iterator<Item = i32> {
    std::iter::successors(pid, |pid| crate::activation::parent_of(*pid)).take_while(|pid| *pid > 1)
}

impl PoiseState {
    /// Start the shell once (`Shell::start`). The programs it asks to start wait for
    /// [`Self::run_startup_commands`].
    pub(crate) fn start_shell(&mut self) {
        if self.programs.startup.begin() {
            self.call_shell(|shell, me, fx| shell.start(me, fx));
            self.programs.startup.shell_started();
        }
    }

    /// Spawn what the shell asked to start when it started (the config's `exec` and
    /// `exec_always`), with the Sway/Wayland session env, on the first start of a session.
    pub fn run_startup_commands(&mut self) {
        self.start_shell();
        self.start_keep_ready();
        let commands = self.programs.startup.take();
        if !self.is_first_start() {
            return;
        }
        for cmd in commands {
            self.spawn_command(&cmd);
        }
    }

    /// The last Poise had started these. Their windows are on their way back.
    pub(crate) fn restore_keep_ready(&mut self, told: Vec<(String, i32)>) {
        self.set_keep_ready();
        let now = self.now_ms();
        for pid in self.programs.ready.restore(told, now) {
            end(pid);
        }
    }

    /// The commands to keep ready are those of the config.
    pub(crate) fn set_keep_ready(&mut self) {
        let now = self.now_ms();
        let commands = &self.engine_config.keep_ready;
        for gone in self.programs.ready.set(commands, now) {
            let window = gone.surface.filter(|s| self.pending_toplevels.contains(s));
            match (window, gone.pid) {
                (Some(surface), _) => self.clients.close_toplevel(surface),
                (None, Some(pid)) if runs(pid) => end(pid),
                _ => {}
            }
        }
    }

    /// The session has started, so the programs may.
    pub(crate) fn start_keep_ready(&mut self) {
        self.set_keep_ready();
        let now = self.now_ms();
        self.programs.ready.begin(now);
    }

    pub(crate) fn next_keep_ready(&self) -> Option<std::time::Duration> {
        let due = self.programs.ready.next()?;
        Some(std::time::Duration::from_millis(
            due.saturating_sub(self.now_ms()),
        ))
    }

    /// Start the programs that are due.
    pub(crate) fn tick_keep_ready(&mut self) {
        let now = self.now_ms();
        while let Some(due) = self.programs.ready.due(now) {
            let pid = self.spawn_with(&due.command, &[]);
            let pid = pid.and_then(|p| i32::try_from(p).ok());
            self.programs.ready.started(&due, pid);
        }
    }

    /// `command` runs: whether a window that is ready opens for it. It opens after this call to
    /// the shell ([`Self::open_ready_windows`]).
    pub(crate) fn use_ready_window(
        &mut self,
        command: &str,
        place: Option<&poise_shell::Place>,
    ) -> bool {
        let now = self.now_ms();
        let can_open = |surface| {
            let content = self.scene.surfaces.get(surface);
            self.pending_toplevels.contains(&surface)
                && content.is_some_and(|s| s.live_buffer.is_some())
        };
        let ready = &mut self.programs.ready;
        ready.open(command, place, now, can_open, runs)
    }

    /// Open the windows whose command ran, where it ran.
    pub(crate) fn open_ready_windows(&mut self) {
        for (sid, place) in self.programs.ready.take_opening() {
            if !self.pending_toplevels.remove(&sid) {
                continue;
            }
            let Some(surface) = self.clients.surfaces.object(sid).cloned() else {
                continue;
            };
            self.ensure_surface_id(&surface);
            let token = self.start_token(place);
            self.token_for_window(&surface, token);
            self.open_toplevel(&surface, sid, None);
            // It drew long ago, for another size, and may wait to draw what came since.
            if let Some(&window) = self.surface_to_window.get(&sid) {
                self.let_draw_now(window);
            }
        }
    }

    /// Whether the toplevel of `surface`, which has a picture and would map now, is one to keep
    /// ready.
    pub(crate) fn stays_ready(&mut self, surface: &WlSurface) -> bool {
        let name = self.clients.surfaces.name(surface);
        let family = family(self.client_pid(surface));
        self.programs.ready.keeps(name, family)
    }

    /// The window `surface` is gone. When it was one that is ready, another one starts.
    pub(crate) fn forget_ready_window(&mut self, surface: SurfaceId) {
        let now = self.now_ms();
        self.programs.ready.forget(surface, now);
    }
}
