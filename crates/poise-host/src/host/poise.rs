//! The Poise that runs: starting it, what it says, whether it still answers, and what comes after
//! it.

use std::collections::{BTreeSet, VecDeque};
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::process::Command;
use std::rc::Rc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::{Build, GRACE, Host, STOP_LIMIT, Switch, Trial, send};
use crate::app::{App, Effect, End};
use crate::control::{
    Ended, FromHost, FromPoise, Hello, Lock, MAX_FRAME, PROTOCOL, SeatInfo, Welcome,
};
use crate::diagnose;
use crate::seat::{Seat, Tell};
use crate::sys::{self, log};
use crate::table::Table;
use crate::wire::{Conn, FdCount, HeldFd, Link};

const NEVER_WORKED: i32 = 3;

/// Exit codes, see the usage text in `cli.rs`.
const CRASHED: i32 = 1;

/// Failed starts in a row of one build.
const MAX_FAILURES: u32 = 4;

const PING_EVERY: Duration = Duration::from_secs(5);

/// A Poise that waits in the kernel cannot be stopped, and the next one could not have the screen
/// either: after a sleep, on a loaded computer, a call to the graphics driver has taken 14 s. It
/// gets this many times the limit.
const HELD_BY_KERNEL: u32 = 3;

/// How often to look at such a Poise again.
const LOOK_AGAIN: Duration = Duration::from_secs(1);

/// How long a crash or a hang counts ([`Welcome::bad_ends`]).
pub(super) const BAD_ENDS: Duration = Duration::from_secs(600);

const MOVE_LIMIT: Duration = Duration::from_secs(15);

/// How long a restarted Poise may take until it is ready, and the apps until they are moved.
const START_LIMIT: Duration = Duration::from_secs(60);

/// Serials that Poise may have used since it last told.
const SERIAL_MARGIN: u32 = 10_000;

pub(super) struct Poise {
    pub(super) pid: i32,
    /// `pid` may belong to another program by now.
    reaped: bool,
    pub(super) conn: Conn,
    started: Instant,
    /// Its hello was accepted.
    pub(super) welcomed: bool,
    pub(super) ready: Option<Instant>,
    /// Apps that are being moved to it.
    pub(super) moving: BTreeSet<u64>,
    /// Those of `moving` whose turn has not come ([`Host::suspects`]).
    pub(super) waiting: VecDeque<u64>,
    /// The turn of the last of `suspects` began.
    turn: Option<Instant>,
    pub(super) settled: bool,
    /// Id of the last ping.
    ping: u64,
    /// Pings that are not answered: id and when it was sent.
    asked: VecDeque<(u64, Instant)>,
    /// The last answer.
    pong: Instant,
    /// The last word of any kind. A Poise that says something works, whatever became of a ping.
    heard: Instant,
    /// How long the host itself stood still since then.
    excused: Duration,
    /// It is over the limit but held by the kernel; look again then.
    look_again: Option<Instant>,
    /// When the last ping that it answered was sent: it was not ending then.
    pub(super) alive: Option<Instant>,
    /// Format of the snapshots it reads and writes.
    snapshot_format: u32,
    quit: bool,
    /// Where it listens for the clients of `SWAYSOCK`.
    pub(super) ipc: Option<PathBuf>,
    /// Asked to stop; killed at this time.
    pub(super) stopping: Option<Instant>,
}

impl Poise {
    /// A ping is not answered.
    pub(super) fn owes_answer(&self) -> bool {
        !self.asked.is_empty()
    }

    fn says(&mut self, now: Instant) {
        self.heard = now;
        self.excused = Duration::ZERO;
        self.look_again = None;
    }

    /// The one of the suspects that is moved now, while no other app is.
    fn on_trial(&self) -> Option<u64> {
        let mut moved = self.moving.iter().filter(|id| !self.waiting.contains(id));
        let id = moved.next().filter(|_| self.turn.is_some())?;
        moved.next().is_none().then_some(*id)
    }

    /// Since when it should have answered. `None` when it owes nothing or still starts.
    fn silent_since(&self) -> Option<Instant> {
        // One that was sent while it started is answered when it gets to it.
        let (_, sent) = self.asked.front()?;
        Some((*sent).max(self.ready?).max(self.heard) + self.excused)
    }
}

impl Host {
    pub(super) fn start_poise(&mut self) {
        self.restart_at = None;
        let spawned = self.spawn();
        match spawned {
            Ok(poise) => {
                log(&format!(
                    "started {} (pid {})",
                    self.current.command.join(" "),
                    poise.pid
                ));
                self.poise = Some(poise);
            }
            Err(e) => {
                log(&format!("cannot start {}: {e}", self.current.command[0]));
                self.poise_failed();
            }
        }
    }

    fn spawn(&self) -> io::Result<Poise> {
        let (ours, theirs) = UnixStream::pair()?;
        let mut cmd = Command::new(&self.current.command[0]);
        cmd.args(&self.current.command[1..])
            .arg("--host-fd")
            .arg(theirs.as_raw_fd().to_string());
        sys::prepare_child(&mut cmd, self.child_files, Some(theirs.as_raw_fd()));
        let child = cmd.spawn()?;
        let now = Instant::now();
        Ok(Poise {
            pid: i32::try_from(child.id()).unwrap_or(0),
            reaped: false,
            conn: Conn::new(ours, FdCount::default())?,
            started: now,
            welcomed: false,
            ready: None,
            moving: BTreeSet::new(),
            waiting: VecDeque::new(),
            turn: None,
            settled: false,
            ping: 0,
            asked: VecDeque::new(),
            alive: None,
            pong: now,
            heard: now,
            excused: Duration::ZERO,
            look_again: None,
            snapshot_format: 0,
            quit: false,
            ipc: None,
            stopping: None,
        })
    }

    pub(super) fn read_poise(&mut self) {
        let Some(p) = &mut self.poise else { return };
        let link = p.conn.read();
        self.poise_frames();
        if link == Link::Closed {
            self.poise_gone();
        }
    }

    fn poise_frames(&mut self) {
        loop {
            let Some(p) = &mut self.poise else { return };
            match p.conn.next_frame(MAX_FRAME) {
                Ok(None) => return,
                Ok(Some(frame)) => match serde_json::from_slice(&frame) {
                    Ok(message) => self.on_message(message),
                    Err(e) => log(&format!("cannot read a message from Poise: {e}")),
                },
                Err(e) => {
                    log(&format!("bad frame from Poise: {e}"));
                    self.kill_poise();
                    return;
                }
            }
        }
    }

    fn on_message(&mut self, message: FromPoise) {
        let Some(p) = &mut self.poise else { return };
        p.says(Instant::now());
        let seat_message = matches!(
            message,
            FromPoise::OpenDevice { .. }
                | FromPoise::CloseDevice { .. }
                | FromPoise::SwitchVt { .. }
                | FromPoise::Paused
                | FromPoise::TestSession { .. }
        );
        if seat_message && !p.welcomed {
            log("Poise used the seat before saying hello; ignored");
            return;
        }
        match message {
            FromPoise::Hello(hello) => self.hello(hello),
            FromPoise::Ready => {
                self.was_ready = true;
                p.ready = p.ready.or_else(|| Some(Instant::now()));
                self.connect_ipc();
            }
            FromPoise::Serial { serial } => self.serial = serial,
            FromPoise::Snapshot { data } => {
                // Before that, windows are missing in it.
                if p.settled {
                    let format = p.snapshot_format;
                    self.snapshots.insert(format, data);
                    for app in self.apps.values_mut() {
                        app.snapshot_taken(format);
                    }
                }
            }
            FromPoise::Locked { locked } => self.locked = locked,
            FromPoise::Pong { id } => {
                if let Some((_, sent)) = p.asked.iter().find(|(asked, _)| *asked == id) {
                    p.pong = Instant::now();
                    p.alive = Some(*sent);
                    p.asked.retain(|(asked, _)| *asked > id);
                }
            }
            FromPoise::Quit => p.quit = true,
            FromPoise::OpenDevice { id, path } => self.open_device(id, path),
            FromPoise::CloseDevice { path, gone } => {
                if let Some(seat) = &mut self.seat {
                    seat.close(&path, gone);
                }
            }
            FromPoise::SwitchVt { vt } => {
                if let Some(Err(e)) = self.seat.as_mut().map(|s| s.switch_vt(None, vt)) {
                    log(&format!("cannot switch to VT {vt}: {e}"));
                }
            }
            FromPoise::IpcSocket { path, listens } => {
                self.ipc_socket(path.into(), listens.into());
            }
            FromPoise::Paused => {
                if let Some(seat) = &mut self.seat {
                    seat.poise_paused();
                }
            }
            FromPoise::TestSession { active } => {
                if let Some(Err(e)) = self.seat.as_mut().map(|s| s.simulate(active)) {
                    log(&format!("test session switch refused: {e}"));
                }
            }
            FromPoise::Unknown => {}
        }
    }

    fn open_device(&mut self, id: u64, path: String) {
        let opened = match &mut self.seat {
            Some(seat) => seat.open(id, &path),
            None => Some(Err(
                "the host does not own the seat (start it with --seat)".into()
            )),
        };
        if let Some(opened) = opened {
            self.device_opened(id, path, opened);
        }
    }

    fn device_opened(&mut self, id: u64, path: String, opened: Result<OwnedFd, String>) {
        let Some(p) = &mut self.poise else { return };
        let (fds, error) = match opened {
            Ok(fd) => (vec![HeldFd::new(fd, &FdCount::default())], None),
            Err(error) => {
                log(&format!("refused to open {path} for Poise: {error}"));
                (vec![], Some(error))
            }
        };
        send(
            &mut p.conn,
            &FromHost::DeviceOpened { id, path, error },
            fds,
        );
    }

    pub(super) fn seat_events(&mut self) {
        let welcomed = self.poise.as_ref().is_some_and(|p| p.welcomed);
        let Some(seat) = &mut self.seat else { return };
        for tell in seat.dispatch(welcomed, Instant::now()) {
            let message = match tell {
                Tell::Pause => {
                    log("the session goes away; Poise lets go of the devices");
                    FromHost::Pause
                }
                Tell::Activate => {
                    log("the session is back");
                    FromHost::Activate
                }
                Tell::Opened { id, path, result } => {
                    self.device_opened(id, path.to_string_lossy().into_owned(), result);
                    continue;
                }
                Tell::SwitchedVt { admin, result } => {
                    if let Err(e) = &result {
                        log(&format!("cannot switch the VT: {e}"));
                    }
                    let reply = match result {
                        Ok(()) => json!({"ok": true}),
                        Err(e) => json!({"ok": false, "error": e}),
                    };
                    self.answer(admin, &reply);
                    continue;
                }
            };
            if let Some(p) = self.poise.as_mut().filter(|p| p.welcomed) {
                send(&mut p.conn, &message, vec![]);
            }
        }
    }

    /// Poise ended while a lock was asked for and not yet shown: the frame on the screen may show
    /// the desktop until the next Poise draws, which can take seconds. Take the planes off.
    fn blank_for_lock(&mut self, pid: libc::pid_t) {
        if self.lock_state() != Lock::Pending {
            return;
        }
        // While pausing the host still holds the devices; only once paused they are gone.
        if let Some(seat) = self.seat.as_mut().filter(|s| s.holds_devices()) {
            seat.blank(pid);
        }
    }

    /// Poise may run: without a seat always, with one while the session has the devices.
    pub(super) fn seat_active(&self) -> bool {
        self.seat.as_ref().is_none_or(Seat::active)
    }

    /// The next Poise may start now.
    pub(super) fn may_start(&self) -> bool {
        self.seat.as_ref().is_none_or(Seat::may_start)
    }

    pub(super) fn lock_state(&self) -> Lock {
        if self.locked {
            Lock::Locked
        } else if self.apps.values().any(App::wants_lock) {
            Lock::Pending
        } else {
            Lock::Unlocked
        }
    }

    fn hello(&mut self, hello: Hello) {
        if self.poise.as_ref().is_none_or(|p| p.welcomed) {
            return;
        }
        let table = if hello.protocol == PROTOCOL {
            Table::new(hello.interfaces)
        } else {
            Err(format!(
                "host speaks version {PROTOCOL}, Poise {}; log in again to update the host",
                hello.protocol
            ))
        };
        let table = match table {
            Ok(mut table) => {
                if let Some(old) = &self.table {
                    table.keep_from(old);
                }
                Rc::new(table)
            }
            Err(reason) => {
                log(&format!("refused Poise {}: {reason}", hello.version));
                if let Some(p) = &mut self.poise {
                    send(&mut p.conn, &FromHost::Refused { reason }, vec![]);
                    let _ = p.conn.flush();
                }
                self.kill_poise();
                return;
            }
        };
        self.table = Some(table);
        self.prepare_x11(&hello.xwayland);
        self.generation += 1;
        let welcome = Welcome {
            protocol: PROTOCOL,
            generation: self.generation,
            first: !self.was_ready,
            after_switch: self.after_switch,
            ended: if self.after_switch {
                Ended::Asked
            } else {
                self.ended
            },
            bad_ends: u32::try_from(self.recent_bad_ends()).unwrap_or(u32::MAX),
            wayland_display: self.display_name.clone(),
            serial: self.serial.wrapping_add(SERIAL_MARGIN),
            uptime_ms: self.now_ms(),
            lock: self.lock_state(),
            snapshot: self.snapshots.get(&hello.snapshot_format).cloned(),
            x_display: self.x11.as_ref().map(|x| x.display.name()),
            seat: self.seat.as_ref().map(|s| SeatInfo {
                name: s.name().to_owned(),
                active: s.active(),
            }),
            relays_ipc: true,
        };
        // A second crash before the next report must not go back.
        self.serial = welcome.serial;
        let Some(p) = &mut self.poise else { return };
        p.welcomed = true;
        p.snapshot_format = hello.snapshot_format;
        send(&mut p.conn, &FromHost::Welcome(welcome), vec![]);
        let format = hello.snapshot_format;
        let ids: Vec<u64> = self.apps.keys().copied().collect();
        for id in ids {
            if let Some(app) = self.apps.get_mut(&id) {
                app.use_snapshot(format);
            }
            if self.suspects.contains(&id) {
                if let Some(p) = &mut self.poise {
                    p.moving.insert(id);
                    p.waiting.push_back(id);
                }
            } else {
                self.connect_app(id);
            }
        }
        self.next_suspect();
        self.check_settled();
        if hello.xwayland.force {
            self.start_satellite();
        }
    }

    /// Once all others are there, move the suspects, one at a time.
    pub(super) fn next_suspect(&mut self) {
        while let Some(p) = &mut self.poise
            && p.moving.len() == p.waiting.len()
            && let Some(id) = p.waiting.pop_front()
        {
            p.turn = Some(Instant::now());
            self.connect_app(id);
        }
    }

    pub(super) fn kill_poise(&self) {
        if let Some(p) = self.poise.as_ref().filter(|p| !p.reaped) {
            sys::kill(p.pid, libc::SIGKILL);
        }
    }

    /// Poise has ended, or its end of the control socket has.
    pub(super) fn poise_gone(&mut self) {
        self.poise_ended(false);
    }

    fn recent_bad_ends(&mut self) -> usize {
        self.bad_ends.retain(|t| t.elapsed() < BAD_ENDS);
        self.bad_ends.len()
    }

    /// `hung`: the host stopped it because it did not answer.
    fn poise_ended(&mut self, hung: bool) {
        // Its last words are still in the sockets, among them the last snapshot.
        while let Some(p) = &mut self.poise {
            let link = p.conn.read();
            self.poise_frames();
            if link == Link::Closed || !self.poise.as_ref().is_some_and(|p| p.conn.hung_up()) {
                break;
            }
        }
        // One that lives and has closed its socket gave up by itself: after a panic it still writes
        // its log. The signal that ends it now is ours and says nothing about it.
        let gave_up = |p: &Poise| !p.reaped && p.conn.hung_up() && !diagnose::is_ending(p.pid);
        let gave_up = self.poise.as_ref().is_some_and(gave_up);
        self.kill_poise();
        let Some(p) = self.poise.take() else { return };
        self.after_switch = p.stopping.is_some();
        // Before the seat lets go: while it is pausing the host still holds the cards.
        self.blank_for_lock(p.pid);
        if let Some(seat) = &mut self.seat {
            seat.poise_gone();
        }
        if let Some(relay) = &mut self.ipc {
            relay.poise_gone();
        }
        self.gone_at = Some(Instant::now());
        self.lost.clear();
        let now_ms = self.now_ms() as u32;
        // Below the first serial of the next Poise.
        let serial = self.serial.wrapping_add(SERIAL_MARGIN - 1);
        let mut failed = Vec::new();
        for (id, app) in &mut self.apps {
            app.now_ms = now_ms;
            app.serial = serial;
            let result = catch_unwind(AssertUnwindSafe(|| {
                let last = loop {
                    match app.read_up() {
                        Ok(()) if app.up.as_ref().is_some_and(Conn::hung_up) => {}
                        other => break other,
                    }
                };
                app.detach();
                match last {
                    Err(end @ End::Fault(_)) => Err(end),
                    _ => Ok(()),
                }
            }));
            match result {
                Ok(Ok(())) => {}
                Ok(Err(end)) => failed.push((*id, end)),
                Err(_) => failed.push((*id, End::Fault("internal error".into()))),
            }
        }
        let effects: Vec<(u64, Vec<Effect>)> = self
            .apps
            .iter_mut()
            .map(|(id, app)| (*id, std::mem::take(&mut app.effects)))
            .collect();
        for (id, effects) in effects {
            for effect in effects {
                self.apply(id, effect);
            }
        }
        for (id, end) in failed {
            self.remove_app(id, &end);
        }
        let good = p
            .ready
            .is_some_and(|r| r.elapsed() >= self.options.probation)
            && p.settled;
        self.was_good |= good;
        if p.quit {
            log("Poise ended the session");
            self.exit = Some(0);
            return;
        }
        if p.stopping.is_none() {
            self.ended = if hung { Ended::Hung } else { Ended::Crashed };
            self.bad_ends.push(Instant::now());
            // A request that is sent again may be what ended it.
            if let Some(id) = p.on_trial().filter(|_| !hung) {
                self.on_trial = Some(Trial {
                    pid: p.pid,
                    app: id,
                    gave_up,
                });
            }
            if !p.moving.is_empty() {
                self.suspects.clone_from(&p.moving);
            }
        }
        if p.stopping.is_some() || !self.seat_active() {
            // Asked for, or the session went away under it: not a failure. While the session is
            // away the next one starts when it comes back.
            self.restart_at = Some(Instant::now());
            return;
        }
        log(&format!(
            "Poise (pid {}) ended after {:.1} s",
            p.pid,
            p.started.elapsed().as_secs_f32()
        ));
        if good {
            self.failures = 0;
            self.restart_at = Some(Instant::now());
        } else {
            self.poise_failed();
        }
    }

    /// The current build did not get as far as running well.
    fn poise_failed(&mut self) {
        self.after_switch = false;
        if let Some(switch) = self.switch.take() {
            log("the new build failed; going back to the old one");
            let failed = std::mem::replace(&mut self.current, switch.from);
            self.failures = 0;
            self.restart_at = Some(Instant::now());
            self.answer(
                switch.admin,
                &json!({"ok": false, "fell_back": true, "failed": failed.command}),
            );
            return;
        }
        self.failures += 1;
        if self.failures >= MAX_FAILURES {
            let Some(previous) = self.previous.take() else {
                log("Poise does not start; ending the session");
                self.exit = Some(if self.was_good { CRASHED } else { NEVER_WORKED });
                return;
            };
            log("Poise does not start; trying the build before it");
            self.current = previous;
            self.failures = 0;
        }
        let wait = [0, 200, 1000, 2000][self.failures.min(3) as usize];
        self.restart_at = Some(Instant::now() + Duration::from_millis(wait));
    }

    pub(super) fn reap(&mut self) {
        for (pid, status) in sys::reap() {
            if self.poise.as_ref().is_some_and(|p| p.pid == pid) {
                log(&format!("Poise: {}", sys::describe(status)));
                if let Some(p) = &mut self.poise {
                    p.reaped = true;
                }
                self.poise_gone();
            }
            if let Some(trial) = self.on_trial.take_if(|t| t.pid == pid)
                && (trial.gave_up || sys::failed(status))
            {
                self.drop_culprit(trial.app);
            }
            self.satellite_ended(pid, status);
        }
    }

    /// Poise ended while it took this app back, and so did the one before: the next one would too,
    /// until the session is over.
    fn drop_culprit(&mut self, id: u64) {
        let Some(app) = self.apps.get_mut(&id) else {
            return;
        };
        let end = app.drop_as_culprit();
        self.remove_app(id, &end);
        // The next one has a new chance.
        self.failures = 0;
        self.restart_at = self.restart_at.map(|_| Instant::now());
    }

    const fn on_probation(&self) -> bool {
        self.switch.is_some() || self.failures > 0
    }

    /// When a build that is on probation counts as good.
    pub(super) fn probation_end(&self, p: &Poise) -> Option<Instant> {
        let counts = self.on_probation() && p.settled && p.stopping.is_none();
        p.ready
            .filter(|_| counts)
            .map(|r| r + self.options.probation)
    }

    /// When Poise must be ready and have all apps.
    pub(super) fn start_deadline(&self, p: &Poise) -> Option<Instant> {
        if !self.seat_active() {
            // Nothing can be shown while the session is away.
            return None;
        }
        match p.ready {
            None => {
                let limit = if self.switch.is_some() {
                    self.options.switch_limit
                } else if self.was_ready {
                    START_LIMIT
                } else {
                    self.options.start_limit
                };
                Some(p.started + limit)
            }
            Some(ready) => {
                let since = p.turn.map_or(ready, |t| t.max(ready));
                (!p.settled).then_some(since + MOVE_LIMIT)
            }
        }
    }

    pub(super) fn ping_interval(&self) -> Duration {
        PING_EVERY.min(self.options.hang_limit / 2)
    }

    pub(super) fn check_poise(&mut self, now: Instant) {
        let Some(p) = &self.poise else { return };
        if p.stopping.is_some_and(|t| now >= t) {
            self.kill_poise();
            self.poise_gone();
            return;
        }
        if self.start_deadline(p).is_some_and(|t| now >= t) {
            if p.ready.is_some() {
                // Poise runs. Give up on the apps that did not arrive, not on all of them.
                let late = p.moving.iter().filter(|id| !p.waiting.contains(id));
                for id in late.copied().collect::<Vec<_>>() {
                    self.remove_app(id, &End::Upstream("replay took too long".into()));
                }
                self.check_settled();
            } else {
                log("Poise did not become ready in time");
                self.kill_poise();
                self.poise_gone();
                if !self.was_ready {
                    // Another try would only keep the screen black for as long again.
                    self.exit = Some(NEVER_WORKED);
                }
            }
            return;
        }
        if self.probation_end(p).is_some_and(|t| now >= t) {
            self.failures = 0;
            if let Some(switch) = self.switch.take() {
                self.previous = Some(switch.from);
                let took = self.last_move.map_or(0, |d| d.as_millis() as u64);
                self.answer(switch.admin, &json!({"ok": true, "freeze_ms": took}));
            }
        }
        let overdue = self.lost.values().any(|t| now >= *t + GRACE)
            || self
                .ipc
                .as_ref()
                .is_some_and(|r| r.lost_until().any(|t| now >= t));
        if overdue && self.poise.as_ref().is_some_and(|p| !p.owes_answer()) {
            self.ping(now);
        }
        self.check_answers(now);
    }

    /// When to ask Poise again, or to see whether it still does not answer.
    pub(super) fn next_look(&self, p: &Poise) -> Option<Instant> {
        if self.options.hang_limit.is_zero() || p.ready.is_none() {
            return None;
        }
        let interval = self.ping_interval();
        let ask = p.asked.back().map_or(p.pong, |(_, sent)| *sent) + interval;
        let limit = p
            .silent_since()
            .map(|t| p.look_again.unwrap_or(t + self.options.hang_limit));
        Some(limit.map_or(ask, |t| t.min(ask)))
    }

    fn check_answers(&mut self, now: Instant) {
        let limit = self.options.hang_limit;
        let interval = self.ping_interval();
        let still = self.pace.take_still();
        let Some(p) = self.poise.as_mut().filter(|p| p.ready.is_some()) else {
            return;
        };
        if limit.is_zero() {
            return;
        }
        // The time that the host itself stood still is not Poise's.
        p.excused += still;
        let over = |p: &Poise| p.silent_since().is_some_and(|t| now >= t + limit);
        if over(p) && p.look_again.is_none_or(|t| now >= t) {
            // Its answer may be here, not read yet.
            self.read_poise();
            if let Some(p) = self.poise.as_ref().filter(|p| over(p)) {
                let silent = now.saturating_duration_since(p.silent_since().unwrap_or(now));
                let held = diagnose::held_by_kernel(p.pid) && silent < limit * HELD_BY_KERNEL;
                self.does_not_answer(silent, held);
                return;
            }
        }
        // A question can get lost on the way, so it is asked again while there is no answer.
        let ask = |p: &Poise| now >= p.asked.back().map_or(p.pong, |(_, sent)| *sent) + interval;
        if self.poise.as_ref().is_some_and(ask) {
            self.ping(now);
        }
    }

    /// Log where both sides stand, for whoever wants to know later, and stop Poise unless the
    /// kernel holds it.
    fn does_not_answer(&mut self, silent: Duration, held: bool) {
        let Some(p) = &mut self.poise else { return };
        if p.look_again.is_none() {
            log(&format!(
                "Poise (pid {}) has said nothing for {:.1} s, {} questions wait, {} bytes of buffers hold what it has not read, {} bytes are not sent",
                p.pid,
                silent.as_secs_f32(),
                p.asked.len(),
                diagnose::unread(p.conn.raw_fd()).map_or("?".into(), |n| n.to_string()),
                p.conn.queued(),
            ));
            log(&format!(
                "Poise: {}; {}",
                diagnose::threads(p.pid),
                diagnose::memory(p.pid)
            ));
            let own = i32::try_from(std::process::id()).unwrap_or(0);
            let seat = self.seat.as_ref().and_then(Seat::doing).map_or_else(
                || "the seat waits for nothing".to_owned(),
                |(what, d)| format!("the seat is {what} for {} ms", d.as_millis()),
            );
            log(&format!(
                "the host: {}; longest turn {}; {seat}; {}",
                diagnose::memory(own),
                self.pace.take_longest(),
                diagnose::load()
            ));
        }
        let Some(p) = &mut self.poise else { return };
        if held {
            if p.look_again.is_none() {
                log("the kernel holds Poise; waiting for it");
            }
            p.look_again = Some(Instant::now() + LOOK_AGAIN);
            return;
        }
        log("Poise does not answer; restarting it");
        self.kill_poise();
        self.poise_ended(true);
    }

    /// Ask Poise for a sign of life.
    fn ping(&mut self, now: Instant) {
        if let Some(p) = &mut self.poise {
            p.ping += 1;
            p.asked.push_back((p.ping, now));
            send(&mut p.conn, &FromHost::Ping { id: p.ping }, vec![]);
        }
    }

    /// Replace Poise: by `command`, by the build before this one (`back`), or by the same build.
    pub(super) fn start_switch(&mut self, admin: u64, request: &Value) -> Result<(), String> {
        // A lock that holds is handed on, as after a crash. One that is not shown yet must not wait
        // for another Poise: the screen may still show the desktop.
        if self.lock_state() == Lock::Pending {
            return Err("the screen is being locked; try again when it is".into());
        }
        if self.switch.is_some() {
            return Err("a switch is already running".into());
        }
        if !self
            .poise
            .as_ref()
            .is_some_and(|p| p.ready.is_some() && p.settled)
        {
            return Err("Poise is still starting".into());
        }
        let next = if request["back"].as_bool() == Some(true) {
            self.previous
                .clone()
                .ok_or("there is no earlier build in this session")?
        } else if let Some(command) = request["command"].as_array() {
            let command: Option<Vec<String>> = command
                .iter()
                .map(|v| v.as_str().map(ToOwned::to_owned))
                .collect();
            let command = command.filter(|c| !c.is_empty()).ok_or("bad command")?;
            Build::new(&command)
        } else {
            // The same command, looked up again: a rebuilt or upgraded Poise.
            Build::new(&self.current.given)
        };
        log(&format!("switching to {}", next.command.join(" ")));
        self.switch = Some(Switch {
            from: std::mem::replace(&mut self.current, next),
            admin: Some(admin),
        });
        self.failures = 0;
        self.stop_poise();
        Ok(())
    }

    pub(super) fn stop_poise(&mut self) {
        if let Some(p) = &mut self.poise {
            p.stopping = Some(Instant::now() + STOP_LIMIT);
            sys::kill(p.pid, libc::SIGTERM);
        }
    }
}
