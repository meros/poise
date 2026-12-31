//! The seat: the libseat session, the devices opened on it, and the session going away (another
//! VT, suspend) and coming back.
//!
//! The host owns the seat so that a Poise can end without taking the devices with it. A DRM card
//! is opened once and kept for the whole session: every Poise gets the same open file, so the
//! frame that the last one showed stays on the screen. Input devices belong to one Poise: when it
//! ends they are closed, so the next one starts with fresh descriptors and no stale events.
//!
//! No GPU code here: the host only opens, keeps and closes files. libseat itself is called from a
//! thread ([`worker`]), so nothing here waits: what a call brings comes back as a [`Tell`].

mod worker;

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::io;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use crate::sys::log;
use worker::{Done, Job, Worker};

/// How long Poise may take to stop using the devices before the host lets the session go anyway.
pub const PAUSE_LIMIT: Duration = Duration::from_secs(1);

/// What libseat says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Enable,
    Disable,
}

/// The kinds of device the host opens. Nothing else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Drm,
    Input,
}

impl Kind {
    #[must_use]
    pub fn of(path: &Path) -> Option<Self> {
        let name = path.to_str()?;
        let rest = |prefix: &str| {
            name.strip_prefix(prefix)
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        };
        if rest("/dev/dri/card") {
            Some(Self::Drm)
        } else if rest("/dev/input/event") {
            Some(Self::Input)
        } else {
            None
        }
    }
}

/// libseat, or a stand-in for tests. Runs in the worker's thread, where a call may wait.
pub trait Backend {
    /// Opens a device; returns a key for `close` and the descriptor, which the host owns.
    ///
    /// # Errors
    /// libseat refused.
    fn open(&mut self, path: &Path) -> io::Result<(u64, OwnedFd)>;
    /// # Errors
    /// libseat refused; the caller closes the descriptor after this anyway.
    fn close(&mut self, key: u64) -> io::Result<()>;
    /// Acknowledges a `Disable`.
    ///
    /// # Errors
    /// libseat refused.
    fn disable(&mut self) -> io::Result<()>;
    /// # Errors
    /// libseat refused.
    fn switch_session(&mut self, vt: i32) -> io::Result<()>;
    fn name(&mut self) -> String;
    /// The descriptor to poll, if there is one.
    fn poll_fd(&mut self) -> Option<RawFd>;
    /// Reads what is waiting, without blocking.
    fn dispatch(&mut self) -> Vec<Event>;
    /// libseat's noop backend: no VT, so the session can only go away when a test says so.
    fn is_test(&self) -> bool;
}

/// The real thing.
pub struct LibSeat {
    seat: libseat::Seat,
    events: Rc<RefCell<Vec<Event>>>,
    devices: HashMap<u64, libseat::Device>,
    next: u64,
    test: bool,
    /// Tests: a logind that takes so long for each call.
    slow: Duration,
}

impl LibSeat {
    /// Opens the seat, as a session of the user that runs the host.
    ///
    /// # Errors
    /// There is no seat to open (no logind or seatd, or another session has it).
    pub fn open() -> io::Result<Self> {
        let events = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&events);
        let seat = libseat::Seat::open(move |_, event| {
            sink.borrow_mut().push(match event {
                libseat::SeatEvent::Enable => Event::Enable,
                libseat::SeatEvent::Disable => Event::Disable,
            });
        })
        .map_err(|e| {
            io::Error::other(format!(
                "cannot open the seat (is logind or seatd running?): {e}"
            ))
        })?;
        let test = std::env::var("LIBSEAT_BACKEND").is_ok_and(|b| b == "noop");
        let slow = std::env::var("POISE_TEST_SLOW_SEAT").ok().filter(|_| test);
        let slow = slow.and_then(|ms| ms.parse().ok()).unwrap_or(0);
        let mut this = Self {
            seat,
            events,
            devices: HashMap::new(),
            next: 0,
            test,
            slow: Duration::from_millis(slow),
        };
        // The first `Enable` comes with the first dispatch.
        let _ = this.seat.dispatch(0);
        Ok(this)
    }

    fn logind_answers(&self) {
        if !self.slow.is_zero() {
            std::thread::sleep(self.slow);
        }
    }
}

impl Backend for LibSeat {
    fn open(&mut self, path: &Path) -> io::Result<(u64, OwnedFd)> {
        self.logind_answers();
        let device = self
            .seat
            .open_device(&path)
            .map_err(|e| io::Error::from_raw_os_error(e.0))?;
        // libseat hands the descriptor over: `close_device` does not close it.
        // SAFETY: the descriptor is open and nobody else owns it.
        let fd = unsafe { OwnedFd::from_raw_fd(device.as_fd().as_raw_fd()) };
        self.next += 1;
        self.devices.insert(self.next, device);
        Ok((self.next, fd))
    }

    fn close(&mut self, key: u64) -> io::Result<()> {
        self.logind_answers();
        match self.devices.remove(&key) {
            Some(device) => self
                .seat
                .close_device(device)
                .map_err(|e| io::Error::from_raw_os_error(e.0)),
            None => Ok(()),
        }
    }

    fn disable(&mut self) -> io::Result<()> {
        self.logind_answers();
        self.seat
            .disable()
            .map_err(|e| io::Error::from_raw_os_error(e.0))
    }

    fn switch_session(&mut self, vt: i32) -> io::Result<()> {
        self.logind_answers();
        self.seat
            .switch_session(vt)
            .map_err(|e| io::Error::from_raw_os_error(e.0))
    }

    fn name(&mut self) -> String {
        self.seat.name().to_owned()
    }

    fn poll_fd(&mut self) -> Option<RawFd> {
        self.seat.get_fd().ok().map(|fd| fd.as_raw_fd())
    }

    fn dispatch(&mut self) -> Vec<Event> {
        if let Err(e) = self.seat.dispatch(0) {
            log(&format!("seat: {e}"));
        }
        std::mem::take(&mut *self.events.borrow_mut())
    }

    fn is_test(&self) -> bool {
        self.test
    }
}

/// Which devices the host may open, besides being a DRM card or an evdev node.
#[derive(Debug, Clone, Default)]
pub struct Rules {
    /// When not empty, the only DRM cards allowed (canonical paths).
    pub cards: Vec<PathBuf>,
    /// When set, only devices that udev puts on this seat (`ID_SEAT`, `seat0` when unset).
    pub udev_seat: Option<String>,
}

struct Device {
    kind: Kind,
    key: u64,
    fd: OwnedFd,
}

/// The session's state as the host sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Active,
    /// libseat asked for the devices back; Poise was told and has until then to say `Paused`.
    Pausing(Instant),
    Paused,
}

/// What the host must do.
#[derive(Debug)]
pub enum Tell {
    /// Send `Pause` to Poise; it answers, or [`Seat::timers`] ends the wait.
    Pause,
    /// Send `Activate` to Poise.
    Activate,
    /// The answer to Poise's request `id`.
    Opened {
        id: u64,
        path: PathBuf,
        result: Result<OwnedFd, String>,
    },
    /// The answer to [`Seat::switch_vt`].
    SwitchedVt {
        admin: Option<u64>,
        result: Result<(), String>,
    },
}

/// A device that libseat is asked for.
struct Opening {
    token: u64,
    kind: Kind,
    /// Poise's request that waits for it.
    id: Option<u64>,
    /// Keep it when it comes. An input device that nobody waits for any more goes back.
    keep: bool,
    /// Asked for again after it was given up: libseat opens a device once, so this one goes back
    /// first.
    again: Option<u64>,
}

pub struct Seat {
    worker: Worker,
    test: bool,
    rules: Rules,
    devices: BTreeMap<PathBuf, Device>,
    opening: BTreeMap<PathBuf, Opening>,
    last_token: u64,
    state: State,
    /// How many `Pause` Poise has not answered. A slow Poise answers the first after the host
    /// has let go and the session is back; that must not count for the next one.
    unanswered: u32,
    /// Jobs that make the screens dark: no Poise starts before they are done.
    blanking: u32,
    name: String,
    /// Events from `TestSession`, handled like libseat's.
    simulated: Vec<Event>,
    /// Answers that need no libseat.
    tells: Vec<Tell>,
}

impl Seat {
    /// `open` makes the backend, in the thread that will use it.
    ///
    /// # Errors
    /// The seat cannot be opened.
    pub fn new<B: Backend + 'static>(
        open: impl FnOnce() -> io::Result<B> + Send + 'static,
        rules: Rules,
    ) -> io::Result<Self> {
        let (worker, facts) = Worker::start(open)?;
        let mut seat = Self {
            worker,
            test: facts.test,
            rules,
            devices: BTreeMap::new(),
            opening: BTreeMap::new(),
            last_token: 0,
            // libseat enables the seat right away when it can; until then it is not ours.
            state: State::Paused,
            unanswered: 0,
            blanking: 0,
            name: facts.name,
            simulated: Vec::new(),
            tells: Vec::new(),
        };
        for done in seat.worker.done() {
            if matches!(done, Done::Event(Event::Enable)) {
                seat.state = State::Active;
            }
        }
        Ok(seat)
    }

    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The devices may be used now.
    #[must_use]
    pub fn active(&self) -> bool {
        self.state == State::Active
    }

    /// A Poise may start: the devices may be used, and nothing is about to make the screens dark.
    #[must_use]
    pub fn may_start(&self) -> bool {
        self.active() && self.blanking == 0
    }

    /// The host still has the devices: active, or asked to give them back and not yet done.
    #[must_use]
    pub fn holds_devices(&self) -> bool {
        !matches!(self.state, State::Paused)
    }

    /// Readable when [`Self::dispatch`] has something to do.
    #[must_use]
    pub fn poll_fd(&self) -> RawFd {
        self.worker.raw_fd()
    }

    /// What libseat is asked now, and for how long already.
    #[must_use]
    pub fn doing(&self) -> Option<(&'static str, Duration)> {
        self.worker.doing()
    }

    /// Open `path` for Poise's request `id`. `None`: the answer comes as [`Tell::Opened`].
    /// Otherwise a descriptor of the host's open file, to send, or why there is none: the device
    /// is not allowed, or the session is away.
    pub fn open(&mut self, id: u64, path: &str) -> Option<Result<OwnedFd, String>> {
        match self.check(Path::new(path)) {
            Ok((path, kind)) => self.open_checked(id, path, kind),
            Err(e) => Some(Err(e)),
        }
    }

    fn open_checked(
        &mut self,
        id: u64,
        path: PathBuf,
        kind: Kind,
    ) -> Option<Result<OwnedFd, String>> {
        if !self.active() {
            return Some(Err("the session is not active".into()));
        }
        if let Some(device) = self.devices.get(&path) {
            // A card stays open for every Poise, which all share it. An input device is one
            // Poise's and opened once: a second copy would be revoked with the first.
            if device.kind == Kind::Input {
                return Some(Err("already open".into()));
            }
            return Some(device.fd.try_clone().map_err(|e| e.to_string()));
        }
        match self.opening.get_mut(&path) {
            // Poise asks again because the first answer took too long for it.
            Some(opening) if opening.keep => opening.id = Some(id),
            Some(opening) => opening.again = Some(id),
            None => self.ask(id, path, kind),
        }
        None
    }

    fn ask(&mut self, id: u64, path: PathBuf, kind: Kind) {
        self.last_token += 1;
        let token = self.last_token;
        self.worker.submit(Job::Open {
            token,
            path: path.clone(),
        });
        let opening = Opening {
            token,
            kind,
            id: Some(id),
            keep: true,
            again: None,
        };
        self.opening.insert(path, opening);
    }

    fn opened(&mut self, token: u64, result: io::Result<(u64, OwnedFd)>) {
        let path = self.opening.iter().find(|(_, o)| o.token == token);
        let Some(path) = path.map(|(p, _)| p.clone()) else {
            return;
        };
        let Some(opening) = self.opening.remove(&path) else {
            return;
        };
        let result = match result {
            Ok((key, fd)) if opening.keep => {
                let copy = fd.try_clone().map_err(|e| e.to_string());
                let kind = opening.kind;
                self.devices.insert(path.clone(), Device { kind, key, fd });
                copy
            }
            Ok((key, fd)) => {
                self.worker.submit(Job::Close { key, fd });
                Err("given up".into())
            }
            Err(e) => Err(format!("{}: {e}", path.display())),
        };
        if let Some(id) = opening.id {
            self.tells.push(Tell::Opened {
                id,
                path: path.clone(),
                result,
            });
        }
        if let Some(id) = opening.again
            && let Some(result) = self.open_checked(id, path.clone(), opening.kind)
        {
            self.tells.push(Tell::Opened { id, path, result });
        }
    }

    /// Nobody waits for this device any more.
    fn give_up(&mut self, path: &Path, why: &str) {
        let Some(opening) = self.opening.get_mut(path) else {
            return;
        };
        opening.keep = false;
        for id in [opening.id.take(), opening.again.take()] {
            self.tells.extend(id.map(|id| Tell::Opened {
                id,
                path: path.to_owned(),
                result: Err(why.into()),
            }));
        }
    }

    /// Poise does not use `path` any more. A card stays for the next Poise unless it is gone.
    pub fn close(&mut self, path: &str, gone: bool) {
        let path = std::fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path));
        let closes = |kind: Kind| kind == Kind::Input || gone;
        if self.opening.get(&path).is_some_and(|o| closes(o.kind)) {
            self.give_up(&path, "closed");
        }
        if self.devices.get(&path).is_some_and(|d| closes(d.kind))
            && let Some(device) = self.devices.remove(&path)
        {
            self.release(device);
        }
    }

    /// The Poise that used the input devices has ended.
    pub fn poise_gone(&mut self) {
        self.close_inputs();
        for opening in self.opening.values_mut() {
            opening.id = None;
        }
        // Nobody is left to hear them.
        self.tells.retain(|t| !matches!(t, Tell::Opened { .. }));
        self.unanswered = 0;
        if matches!(self.state, State::Pausing(_)) {
            self.paused();
        }
    }

    /// Make the screens dark once the process `pid` is gone. Later calls to libseat, and the next
    /// Poise, wait for that; the host does not.
    pub fn blank(&mut self, pid: i32) {
        let cards: Vec<(PathBuf, OwnedFd)> = self
            .devices
            .iter()
            .filter(|(_, d)| d.kind == Kind::Drm)
            .filter_map(|(p, d)| Some((p.clone(), d.fd.try_clone().ok()?)))
            .collect();
        if !cards.is_empty() {
            self.blanking += 1;
            self.worker.submit(Job::Blank { pid, cards });
        }
    }

    /// Number of open devices of each kind, for `ctl status`.
    #[must_use]
    pub fn counts(&self) -> (usize, usize) {
        let drm = self
            .devices
            .values()
            .filter(|d| d.kind == Kind::Drm)
            .count();
        (drm, self.devices.len() - drm)
    }

    /// What libseat (and simulated events) brought. `poise` is whether a welcomed Poise runs that
    /// must be told; returns what to tell it.
    pub fn dispatch(&mut self, poise: bool, now: Instant) -> Vec<Tell> {
        let mut done = self.worker.done();
        done.extend(self.simulated.drain(..).map(Done::Event));
        for done in done {
            self.take(done, poise, now);
        }
        std::mem::take(&mut self.tells)
    }

    fn take(&mut self, done: Done, poise: bool, now: Instant) {
        match done {
            Done::Event(event) => self.event(event, poise, now),
            Done::Opened { token, result } => self.opened(token, result),
            Done::SwitchedVt { admin, result } => {
                self.tells.push(Tell::SwitchedVt { admin, result });
            }
            Done::Blanked => self.blanking = self.blanking.saturating_sub(1),
            #[cfg(test)]
            Done::Mark => {}
        }
    }

    fn event(&mut self, event: Event, poise: bool, now: Instant) {
        match (event, self.state) {
            (Event::Disable, State::Active) => {
                if poise {
                    self.state = State::Pausing(now + PAUSE_LIMIT);
                    self.unanswered += 1;
                    self.tells.push(Tell::Pause);
                } else {
                    self.paused();
                }
            }
            (Event::Enable, State::Paused | State::Pausing(_)) => {
                if matches!(self.state, State::Pausing(_)) {
                    // Enabled again before Poise answered: it is told both, in order.
                    self.paused();
                }
                self.state = State::Active;
                self.tells.push(Tell::Activate);
            }
            _ => {}
        }
    }

    /// Poise says it has stopped using the devices. Counts only while the host waits for that, and
    /// only as the answer to the last `Pause`: at any other time it must not give the seat away.
    pub fn poise_paused(&mut self) {
        self.unanswered = self.unanswered.saturating_sub(1);
        if self.unanswered == 0 && matches!(self.state, State::Pausing(_)) {
            self.paused();
        }
    }

    /// Poise has stopped using the devices, or did not answer in time: let the session go.
    fn paused(&mut self) {
        if self.state == State::Paused {
            return;
        }
        self.state = State::Paused;
        self.worker.submit(Job::Disable);
        // logind revokes them now anyway; libinput opens them again on return.
        self.close_inputs();
    }

    /// When something must happen without an event: a pause ends without Poise's answer, or an
    /// answer waits to be given.
    #[must_use]
    pub fn deadline(&self, now: Instant) -> Option<Instant> {
        if self.has_waiting() {
            return Some(now);
        }
        match self.state {
            State::Pausing(until) => Some(until),
            _ => None,
        }
    }

    /// Whether [`Self::dispatch`] must run although libseat has nothing.
    #[must_use]
    pub fn has_waiting(&self) -> bool {
        !self.simulated.is_empty() || !self.tells.is_empty()
    }

    pub fn timers(&mut self, now: Instant) {
        if matches!(self.state, State::Pausing(until) if until <= now) {
            log("seat: Poise did not stop using the devices in time; letting the session go");
            self.paused();
        }
    }

    /// Ask for another VT. The answer comes as [`Tell::SwitchedVt`], with `admin`.
    ///
    /// # Errors
    /// There is no such VT.
    pub fn switch_vt(&mut self, admin: Option<u64>, vt: i32) -> Result<(), String> {
        if !(1..=63).contains(&vt) {
            return Err(format!("no VT {vt}"));
        }
        self.worker.submit(Job::SwitchVt { admin, vt });
        Ok(())
    }

    /// Act as if libseat said the session went away or came back. Only with the noop backend.
    ///
    /// # Errors
    /// The seat is a real one.
    pub fn simulate(&mut self, active: bool) -> Result<(), String> {
        if !self.test {
            return Err("only with LIBSEAT_BACKEND=noop".into());
        }
        self.simulated.push(if active {
            Event::Enable
        } else {
            Event::Disable
        });
        Ok(())
    }

    /// What logind does to the devices at a console switch, without a word of it: when the session is
    /// in front again before logind looks, nobody hears of the switch. Only with the noop backend.
    ///
    /// # Errors
    /// The seat is a real one, or the kernel refused.
    pub fn simulate_untold(&mut self, active: bool) -> Result<(), String> {
        if !self.test {
            return Err("only with LIBSEAT_BACKEND=noop".into());
        }
        for (path, device) in &self.devices {
            match device.kind {
                Kind::Drm => crate::kms::set_master(device.fd.as_fd(), active),
                // Back: a revoked one stays so, only a new one works.
                Kind::Input if active => Ok(()),
                Kind::Input => crate::sys::revoke_input(device.fd.as_fd()),
            }
            .map_err(|e| format!("{}: {e}", path.display()))?;
        }
        Ok(())
    }

    fn close_inputs(&mut self) {
        let coming: Vec<PathBuf> = self
            .opening
            .iter()
            .filter(|(_, o)| o.kind == Kind::Input)
            .map(|(p, _)| p.clone())
            .collect();
        for path in coming {
            self.give_up(&path, "the session went away");
        }
        let inputs: Vec<PathBuf> = self
            .devices
            .iter()
            .filter(|(_, d)| d.kind == Kind::Input)
            .map(|(p, _)| p.clone())
            .collect();
        for path in inputs {
            if let Some(device) = self.devices.remove(&path) {
                self.release(device);
            }
        }
    }

    fn release(&self, device: Device) {
        let Device { key, fd, .. } = device;
        self.worker.submit(Job::Close { key, fd });
    }

    fn check(&self, path: &Path) -> Result<(PathBuf, Kind), String> {
        let path = std::fs::canonicalize(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let kind =
            Kind::of(&path).ok_or_else(|| format!("{} is not a seat device", path.display()))?;
        if kind == Kind::Drm && !self.rules.cards.is_empty() && !self.rules.cards.contains(&path) {
            return Err(format!("{} is not an allowed card", path.display()));
        }
        if let Some(want) = &self.rules.udev_seat {
            let seat = udev_seat(&path).unwrap_or_else(|| "seat0".into());
            if &seat != want {
                return Err(format!("{} is on {seat}, not {want}", path.display()));
            }
        }
        Ok((path, kind))
    }
}

impl Drop for Seat {
    fn drop(&mut self) {
        let devices = std::mem::take(&mut self.devices);
        for device in devices.into_values() {
            self.release(device);
        }
        self.worker.finish();
    }
}

/// The udev seat of a device node, from udev's database.
fn udev_seat(path: &Path) -> Option<String> {
    let rdev = std::fs::metadata(path).ok()?.rdev();
    let data = std::fs::read_to_string(format!(
        "/run/udev/data/c{}:{}",
        libc::major(rdev),
        libc::minor(rdev)
    ))
    .ok()?;
    seat_in_udev_data(&data)
}

/// `ID_SEAT` in a udev database entry, `seat0` when it has none.
#[must_use]
pub fn seat_in_udev_data(data: &str) -> Option<String> {
    Some(
        data.lines()
            .find_map(|l| l.strip_prefix("E:ID_SEAT="))
            .unwrap_or("seat0")
            .to_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct Log {
        opened: Vec<PathBuf>,
        closed: Vec<u64>,
        disabled: u32,
        switched: Vec<i32>,
        events: Vec<Event>,
        /// How long logind takes for each call.
        slow: Duration,
    }

    struct Fake(Arc<Mutex<Log>>, u64);

    impl Fake {
        fn call(&self) -> std::sync::MutexGuard<'_, Log> {
            let slow = self.0.lock().unwrap().slow;
            std::thread::sleep(slow);
            self.0.lock().unwrap()
        }
    }

    impl Backend for Fake {
        fn open(&mut self, path: &Path) -> io::Result<(u64, OwnedFd)> {
            self.1 += 1;
            self.call().opened.push(path.to_owned());
            Ok((self.1, std::fs::File::open("/dev/null")?.into()))
        }
        fn close(&mut self, key: u64) -> io::Result<()> {
            self.call().closed.push(key);
            Ok(())
        }
        fn disable(&mut self) -> io::Result<()> {
            self.call().disabled += 1;
            Ok(())
        }
        fn switch_session(&mut self, vt: i32) -> io::Result<()> {
            self.call().switched.push(vt);
            Ok(())
        }
        fn name(&mut self) -> String {
            "seat-test".into()
        }
        fn poll_fd(&mut self) -> Option<RawFd> {
            None
        }
        fn dispatch(&mut self) -> Vec<Event> {
            std::mem::take(&mut self.0.lock().unwrap().events)
        }
        fn is_test(&self) -> bool {
            true
        }
    }

    type Shared = Arc<Mutex<Log>>;

    fn seat() -> (Seat, Shared) {
        let log = Arc::new(Mutex::new(Log {
            events: vec![Event::Enable],
            ..Log::default()
        }));
        let fake = Fake(Arc::clone(&log), 0);
        (Seat::new(|| Ok(fake), Rules::default()).unwrap(), log)
    }

    /// Let the worker do all that was asked and hear of `events`, then dispatch as the host does.
    fn turn(seat: &mut Seat, log: &Shared, poise: bool, events: &[Event]) -> Vec<Tell> {
        log.lock().unwrap().events.extend(events);
        seat.worker.submit(Job::Mark);
        // Events that came with the last job are told right after it.
        seat.worker.submit(Job::Mark);
        let mut marks = 0;
        while marks < 2 {
            match seat.worker.wait_done() {
                Done::Mark => marks += 1,
                done => seat.take(done, poise, Instant::now()),
            }
        }
        seat.dispatch(poise, Instant::now())
    }

    fn said(tells: &[Tell]) -> Vec<&'static str> {
        tells
            .iter()
            .map(|t| match t {
                Tell::Pause => "pause",
                Tell::Activate => "activate",
                Tell::Opened { result: Ok(_), .. } => "opened",
                Tell::Opened { result: Err(_), .. } => "refused",
                Tell::SwitchedVt { .. } => "vt",
            })
            .collect()
    }

    /// Devices are real paths that exist on every machine; `check` canonicalises them.
    /// `/dev/null` is not a seat device, so these tests go in behind the check.
    fn ask(seat: &mut Seat, id: u64, path: &str, kind: Kind) -> Option<Result<OwnedFd, String>> {
        seat.open_checked(id, PathBuf::from(path), kind)
    }

    fn insert(seat: &mut Seat, log: &Shared, path: &str, kind: Kind) {
        assert!(ask(seat, 0, path, kind).is_none());
        assert_eq!(said(&turn(seat, log, true, &[])), ["opened"]);
    }

    #[test]
    fn kinds() {
        assert_eq!(Kind::of(Path::new("/dev/dri/card1")), Some(Kind::Drm));
        assert_eq!(Kind::of(Path::new("/dev/input/event12")), Some(Kind::Input));
        assert_eq!(Kind::of(Path::new("/dev/dri/renderD128")), None);
        assert_eq!(Kind::of(Path::new("/dev/dri/card")), None);
        assert_eq!(Kind::of(Path::new("/dev/dri/card1/../card0")), None);
        assert_eq!(Kind::of(Path::new("/dev/input/mice")), None);
        assert_eq!(Kind::of(Path::new("/etc/shadow")), None);
    }

    #[test]
    fn udev_seat_from_database() {
        assert_eq!(
            seat_in_udev_data("S:dri/by-path\nE:ID_SEAT=seat-vkms\nG:seat\n").unwrap(),
            "seat-vkms"
        );
        assert_eq!(seat_in_udev_data("E:ID_PATH=x\n").unwrap(), "seat0");
    }

    #[test]
    fn refuses_what_is_not_a_seat_device() {
        let (mut seat, log) = seat();
        for path in ["/dev/null", "/etc/passwd", "/nonexistent/card0"] {
            assert!(matches!(seat.open(1, path), Some(Err(_))), "{path}");
        }
        turn(&mut seat, &log, true, &[]);
        assert!(log.lock().unwrap().opened.is_empty());
    }

    #[test]
    fn allowed_cards_only() {
        let (mut seat, _) = seat();
        seat.rules.cards = vec![PathBuf::from("/dev/dri/card9")];
        // card0 exists on most machines; never opened when not allowed.
        if Path::new("/dev/dri/card0").exists() {
            let err = seat.open(1, "/dev/dri/card0").unwrap().unwrap_err();
            assert!(err.contains("not an allowed card"), "{err}");
        }
    }

    #[test]
    fn a_card_stays_for_the_next_poise_inputs_do_not() {
        let (mut seat, log) = seat();
        insert(&mut seat, &log, "/dev/dri/card1", Kind::Drm);
        insert(&mut seat, &log, "/dev/input/event3", Kind::Input);
        insert(&mut seat, &log, "/dev/input/event4", Kind::Input);
        seat.close("/dev/dri/card1", false);
        assert_eq!(seat.counts(), (1, 2));
        seat.poise_gone();
        assert_eq!(seat.counts(), (1, 0));
        turn(&mut seat, &log, false, &[]);
        assert_eq!(log.lock().unwrap().closed, [2, 3]);
        // The next one gets the card at once.
        assert!(matches!(
            ask(&mut seat, 1, "/dev/dri/card1", Kind::Drm),
            Some(Ok(_))
        ));
        seat.close("/dev/dri/card1", true);
        assert_eq!(seat.counts(), (0, 0));
    }

    #[test]
    fn an_unplugged_input_device_is_closed_and_a_card_when_poise_says_it_is_gone() {
        let (mut seat, log) = seat();
        insert(&mut seat, &log, "/dev/input/event9999", Kind::Input);
        insert(&mut seat, &log, "/dev/dri/card9999", Kind::Drm);
        // libinput closes a device that went away as it closes any other.
        seat.close("/dev/input/event9999", false);
        assert_eq!(seat.counts(), (1, 0));
        seat.close("/dev/dri/card9999", true);
        assert_eq!(seat.counts(), (0, 0));
        turn(&mut seat, &log, true, &[]);
        assert_eq!(log.lock().unwrap().closed.len(), 2);
    }

    #[test]
    fn pause_waits_for_poise_then_lets_go() {
        let (mut seat, log) = seat();
        assert!(seat.active());
        insert(&mut seat, &log, "/dev/input/event3", Kind::Input);
        assert_eq!(
            said(&turn(&mut seat, &log, true, &[Event::Disable])),
            ["pause"]
        );
        assert!(!seat.active());
        turn(&mut seat, &log, true, &[]);
        assert_eq!(log.lock().unwrap().disabled, 0, "not before Poise answers");
        seat.poise_paused();
        turn(&mut seat, &log, true, &[]);
        assert_eq!(log.lock().unwrap().disabled, 1);
        assert_eq!(seat.counts(), (0, 0));
        assert_eq!(
            said(&turn(&mut seat, &log, true, &[Event::Enable])),
            ["activate"]
        );
        assert!(seat.active());
    }

    #[test]
    fn a_stray_paused_does_not_give_the_seat_away() {
        let (mut seat, log) = seat();
        seat.poise_paused();
        assert!(seat.active());
        turn(&mut seat, &log, true, &[]);
        assert_eq!(log.lock().unwrap().disabled, 0);
    }

    #[test]
    fn pause_lets_go_when_poise_does_not_answer() {
        let (mut seat, log) = seat();
        let before = Instant::now();
        turn(&mut seat, &log, true, &[Event::Disable]);
        let end = seat.deadline(before).unwrap();
        assert!(end >= before + PAUSE_LIMIT && end <= Instant::now() + PAUSE_LIMIT);
        seat.timers(end - PAUSE_LIMIT / 2);
        assert!(seat.holds_devices());
        seat.timers(end);
        seat.timers(end);
        turn(&mut seat, &log, true, &[]);
        assert_eq!(log.lock().unwrap().disabled, 1, "acknowledged once");
        assert!(!seat.holds_devices());
    }

    /// The order on a loaded computer: the pause is sent, the limit runs out, the session is back,
    /// goes away again, and only now Poise answers the first pause.
    #[test]
    fn a_late_answer_does_not_count_for_the_next_pause() {
        let (mut seat, log) = seat();
        turn(&mut seat, &log, true, &[Event::Disable]);
        seat.timers(Instant::now() + PAUSE_LIMIT);
        assert!(!seat.holds_devices());
        let tells = turn(&mut seat, &log, true, &[Event::Enable, Event::Disable]);
        assert_eq!(said(&tells), ["activate", "pause"]);
        seat.poise_paused();
        assert!(seat.holds_devices(), "Poise still draws");
        seat.poise_paused();
        assert!(!seat.holds_devices());
        turn(&mut seat, &log, true, &[Event::Enable]);
        assert!(seat.active());
        // A late answer after the session is back changes nothing, and the next pause works.
        seat.poise_paused();
        assert!(seat.active());
        turn(&mut seat, &log, true, &[Event::Disable]);
        seat.poise_paused();
        assert!(!seat.holds_devices());
    }

    #[test]
    fn pause_without_poise_or_when_it_dies() {
        let (mut seat, log) = seat();
        assert!(turn(&mut seat, &log, false, &[Event::Disable]).is_empty());
        turn(&mut seat, &log, false, &[Event::Enable]);
        assert_eq!(log.lock().unwrap().disabled, 1);
        turn(&mut seat, &log, true, &[Event::Disable]);
        seat.poise_gone();
        turn(&mut seat, &log, false, &[]);
        assert_eq!(log.lock().unwrap().disabled, 2);
        assert!(
            matches!(ask(&mut seat, 1, "/dev/dri/card0", Kind::Drm), Some(Err(_))),
            "nothing opens while away"
        );
    }

    #[test]
    fn enabled_again_before_poise_answered() {
        let (mut seat, log) = seat();
        let tells = turn(&mut seat, &log, true, &[Event::Disable, Event::Enable]);
        assert_eq!(said(&tells), ["pause", "activate"]);
        turn(&mut seat, &log, true, &[]);
        assert_eq!(log.lock().unwrap().disabled, 1);
        assert!(seat.active());
        assert_eq!(seat.deadline(Instant::now()), None);
    }

    #[test]
    fn simulated_session_and_vt() {
        let (mut seat, log) = seat();
        seat.simulate(false).unwrap();
        assert!(seat.has_waiting());
        assert_eq!(said(&seat.dispatch(true, Instant::now())), ["pause"]);
        assert!(seat.switch_vt(None, 0).is_err());
        seat.switch_vt(Some(4), 2).unwrap();
        let tells = turn(&mut seat, &log, true, &[]);
        assert!(matches!(
            tells[..],
            [Tell::SwitchedVt {
                admin: Some(4),
                result: Ok(())
            }]
        ));
        assert_eq!(log.lock().unwrap().switched, [2]);
    }

    /// What happened on 30 December: logind is slow, every input device is closed, and the session
    /// goes away in the middle. The host must neither wait nor miss it.
    #[test]
    fn a_slow_logind_holds_neither_the_host_nor_the_news() {
        const SLOW: Duration = Duration::from_millis(300);
        let (mut seat, log) = seat();
        for i in 0..8 {
            insert(
                &mut seat,
                &log,
                &format!("/dev/input/event{i}"),
                Kind::Input,
            );
        }
        log.lock().unwrap().slow = SLOW;
        let began = Instant::now();
        seat.switch_vt(None, 3).unwrap();
        for i in 0..8 {
            seat.close(&format!("/dev/input/event{i}"), false);
        }
        assert!(ask(&mut seat, 1, "/dev/input/event9", Kind::Input).is_none());
        log.lock().unwrap().events.push(Event::Disable);
        assert!(began.elapsed() < SLOW, "nothing of this waits");
        let (what, _) = loop {
            if let Some(doing) = seat.doing().filter(|(what, _)| *what != "mark") {
                break doing;
            }
            std::thread::yield_now();
        };
        assert!(
            what.contains("console") || what.contains("closing"),
            "{what}"
        );
        let tells = loop {
            let tells = seat.dispatch(true, Instant::now());
            if said(&tells).contains(&"pause") {
                break tells;
            }
            assert!(began.elapsed() < SLOW * 5, "heard after the call it was in");
            std::thread::sleep(Duration::from_millis(5));
        };
        drop(tells);
        log.lock().unwrap().slow = Duration::ZERO;
    }

    #[test]
    fn a_device_that_came_too_late_goes_back() {
        let (mut seat, log) = seat();
        let path = "/dev/input/event3";
        assert!(ask(&mut seat, 1, path, Kind::Input).is_none());
        // Poise gave up on it and asks once more: libseat opens a device only once.
        seat.close(path, false);
        assert!(ask(&mut seat, 2, path, Kind::Input).is_none());
        // The second answer may come in the first turn already.
        let mut tells = turn(&mut seat, &log, true, &[]);
        tells.extend(turn(&mut seat, &log, true, &[]));
        assert_eq!(said(&tells), ["refused", "opened"]);
        assert!(matches!(tells[0], Tell::Opened { id: 1, .. }));
        assert!(matches!(tells[1], Tell::Opened { id: 2, .. }));
        assert_eq!(log.lock().unwrap().closed, [1]);
        assert_eq!(seat.counts(), (0, 1));
    }

    #[test]
    fn a_card_that_the_last_poise_asked_for_is_there_for_the_next() {
        let (mut seat, log) = seat();
        assert!(ask(&mut seat, 1, "/dev/dri/card1", Kind::Drm).is_none());
        assert!(ask(&mut seat, 2, "/dev/input/event1", Kind::Input).is_none());
        seat.poise_gone();
        let tells = turn(&mut seat, &log, false, &[]);
        assert!(tells.is_empty(), "nobody asks any more: {tells:?}");
        assert_eq!(seat.counts(), (1, 0));
        turn(&mut seat, &log, false, &[]);
        assert_eq!(log.lock().unwrap().closed, [2]);
    }

    /// Making the screens dark waits for the driver; the next Poise waits for it, not the host.
    #[test]
    fn no_poise_starts_before_the_screens_are_dark() {
        let (mut seat, log) = seat();
        insert(&mut seat, &log, "/dev/dri/card1", Kind::Drm);
        let mut poise = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap();
        let began = Instant::now();
        seat.blank(poise.id() as i32);
        assert!(began.elapsed() < Duration::from_millis(300));
        assert!(seat.active() && !seat.may_start());
        poise.kill().unwrap();
        turn(&mut seat, &log, false, &[]);
        assert!(seat.may_start());
        poise.wait().unwrap();
    }
}
