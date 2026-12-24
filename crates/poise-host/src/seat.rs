//! The seat: the libseat session, the devices opened on it, and the session going away (another
//! VT, suspend) and coming back.
//!
//! The host owns the seat so that a Poise can end without taking the devices with it. A DRM card
//! is opened once and kept for the whole session: every Poise gets the same open file, so the
//! frame that the last one showed stays on the screen. Input devices belong to one Poise: when it
//! ends they are closed, so the next one starts with fresh descriptors and no stale events.
//!
//! No GPU code here: the host only opens, keeps and closes files.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::io;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use crate::sys::log;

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

/// libseat, or a stand-in for tests.
pub trait Backend {
    /// Opens a device; returns a key for `close` and the descriptor, which the host owns.
    ///
    /// # Errors
    /// libseat refused.
    fn open(&mut self, path: &Path) -> io::Result<(u64, OwnedFd)>;
    /// # Errors
    /// libseat refused; the descriptor is closed by the caller anyway.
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
        let mut this = Self {
            seat,
            events,
            devices: HashMap::new(),
            next: 0,
            test,
        };
        // The first `Enable` comes with the first dispatch.
        let _ = this.seat.dispatch(0);
        Ok(this)
    }
}

impl Backend for LibSeat {
    fn open(&mut self, path: &Path) -> io::Result<(u64, OwnedFd)> {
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
        match self.devices.remove(&key) {
            Some(device) => self
                .seat
                .close_device(device)
                .map_err(|e| io::Error::from_raw_os_error(e.0)),
            None => Ok(()),
        }
    }

    fn disable(&mut self) -> io::Result<()> {
        self.seat
            .disable()
            .map_err(|e| io::Error::from_raw_os_error(e.0))
    }

    fn switch_session(&mut self, vt: i32) -> io::Result<()> {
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

/// What the host must do after a seat event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tell {
    /// Send `Pause` to Poise and call `paused` when it answers (or at `deadline`).
    Pause,
    /// Send `Activate` to Poise.
    Activate,
}

pub struct Seat {
    backend: Box<dyn Backend>,
    rules: Rules,
    devices: BTreeMap<PathBuf, Device>,
    state: State,
    name: String,
    /// Events from `TestSession`, handled like libseat's.
    simulated: Vec<Event>,
}

impl Seat {
    pub fn new(mut backend: Box<dyn Backend>, rules: Rules) -> Self {
        let name = backend.name();
        let mut seat = Self {
            backend,
            rules,
            devices: BTreeMap::new(),
            // libseat enables the seat right away when it can; until then it is not ours.
            state: State::Paused,
            name,
            simulated: Vec::new(),
        };
        let events = seat.backend.dispatch();
        for event in events {
            if event == Event::Enable {
                seat.state = State::Active;
            }
        }
        seat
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

    /// The host still has the devices: active, or asked to give them back and not yet done.
    #[must_use]
    pub fn holds_devices(&self) -> bool {
        !matches!(self.state, State::Paused)
    }

    pub fn poll_fd(&mut self) -> Option<RawFd> {
        self.backend.poll_fd()
    }

    /// Open `path` for Poise. Returns a descriptor of the host's open file, to send.
    ///
    /// # Errors
    /// The device is not allowed, the session is away, or libseat refused.
    pub fn open(&mut self, path: &str) -> Result<OwnedFd, String> {
        let path = self.check(Path::new(path))?;
        if !self.active() {
            return Err("the session is not active".into());
        }
        if let Some(device) = self.devices.get(&path) {
            // A card stays open for every Poise, which all share it. An input device is one
            // Poise's and opened once: a second copy would be revoked with the first.
            if device.kind == Kind::Input {
                return Err("already open".into());
            }
            return device.fd.try_clone().map_err(|e| e.to_string());
        }
        let kind = Kind::of(&path).ok_or("not a seat device")?;
        let (key, fd) = self
            .backend
            .open(&path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        let copy = fd.try_clone().map_err(|e| e.to_string());
        self.devices.insert(path, Device { kind, key, fd });
        copy
    }

    /// Poise does not use `path` any more. A card stays for the next Poise unless it is gone.
    pub fn close(&mut self, path: &str, gone: bool) {
        let path = std::fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path));
        let keep = self
            .devices
            .get(&path)
            .is_some_and(|d| d.kind == Kind::Drm && !gone);
        if !keep && let Some(device) = self.devices.remove(&path) {
            self.release(device);
        }
    }

    /// The Poise that used the input devices has ended.
    pub fn poise_gone(&mut self) {
        self.close_inputs();
        if matches!(self.state, State::Pausing(_)) {
            self.paused();
        }
    }

    /// Paths of the cards the host holds.
    #[must_use]
    pub fn cards(&self) -> Vec<(PathBuf, RawFd)> {
        self.devices
            .iter()
            .filter(|(_, d)| d.kind == Kind::Drm)
            .map(|(p, d)| (p.clone(), d.fd.as_raw_fd()))
            .collect()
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

    /// Read libseat (and simulated events). `poise` is whether a welcomed Poise runs that must be
    /// told; returns what to tell it.
    pub fn dispatch(&mut self, poise: bool, now: Instant) -> Vec<Tell> {
        let mut events = self.backend.dispatch();
        events.append(&mut self.simulated);
        let mut tell = Vec::new();
        for event in events {
            match (event, self.state) {
                (Event::Disable, State::Active) => {
                    if poise {
                        self.state = State::Pausing(now + PAUSE_LIMIT);
                        tell.push(Tell::Pause);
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
                    tell.push(Tell::Activate);
                }
                _ => {}
            }
        }
        tell
    }

    /// Poise says it has stopped using the devices. Counts only while the host waits for that:
    /// a `Paused` at any other time must not give the seat away.
    pub fn poise_paused(&mut self) {
        if matches!(self.state, State::Pausing(_)) {
            self.paused();
        }
    }

    /// Poise has stopped using the devices, or did not answer in time: let the session go.
    pub fn paused(&mut self) {
        if self.state == State::Paused {
            return;
        }
        self.state = State::Paused;
        if let Err(e) = self.backend.disable() {
            log(&format!("seat: cannot let the session go: {e}"));
        }
        // logind revokes them now anyway; libinput opens them again on return.
        self.close_inputs();
    }

    /// When a pause must end without Poise's answer.
    #[must_use]
    pub fn deadline(&self) -> Option<Instant> {
        match self.state {
            State::Pausing(until) => Some(until),
            _ => None,
        }
    }

    pub fn timers(&mut self, now: Instant) {
        if self.deadline().is_some_and(|d| d <= now) {
            log("seat: Poise did not stop using the devices in time; letting the session go");
            self.paused();
        }
    }

    /// # Errors
    /// libseat refused.
    pub fn switch_vt(&mut self, vt: i32) -> Result<(), String> {
        if !(1..=63).contains(&vt) {
            return Err(format!("no VT {vt}"));
        }
        self.backend.switch_session(vt).map_err(|e| e.to_string())
    }

    /// Act as if libseat said the session went away or came back. Only with the noop backend.
    ///
    /// # Errors
    /// The seat is a real one.
    pub fn simulate(&mut self, active: bool) -> Result<(), String> {
        if !self.backend.is_test() {
            return Err("only with LIBSEAT_BACKEND=noop".into());
        }
        self.simulated.push(if active {
            Event::Enable
        } else {
            Event::Disable
        });
        Ok(())
    }

    /// Simulated events wait: `dispatch` must run even when libseat has nothing.
    #[must_use]
    pub fn has_simulated(&self) -> bool {
        !self.simulated.is_empty()
    }

    fn close_inputs(&mut self) {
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

    fn release(&mut self, device: Device) {
        if let Err(e) = self.backend.close(device.key) {
            log(&format!("seat: cannot close a device: {e}"));
        }
        drop(device.fd);
    }

    fn check(&self, path: &Path) -> Result<PathBuf, String> {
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
        Ok(path)
    }
}

impl Drop for Seat {
    fn drop(&mut self) {
        let devices = std::mem::take(&mut self.devices);
        for device in devices.into_values() {
            self.release(device);
        }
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

    #[derive(Default)]
    struct Log {
        opened: Vec<PathBuf>,
        closed: Vec<u64>,
        disabled: u32,
        switched: Vec<i32>,
        events: Vec<Event>,
    }

    struct Fake(Rc<RefCell<Log>>, u64);

    impl Backend for Fake {
        fn open(&mut self, path: &Path) -> io::Result<(u64, OwnedFd)> {
            self.0.borrow_mut().opened.push(path.to_owned());
            self.1 += 1;
            Ok((self.1, std::fs::File::open("/dev/null")?.into()))
        }
        fn close(&mut self, key: u64) -> io::Result<()> {
            self.0.borrow_mut().closed.push(key);
            Ok(())
        }
        fn disable(&mut self) -> io::Result<()> {
            self.0.borrow_mut().disabled += 1;
            Ok(())
        }
        fn switch_session(&mut self, vt: i32) -> io::Result<()> {
            self.0.borrow_mut().switched.push(vt);
            Ok(())
        }
        fn name(&mut self) -> String {
            "seat-test".into()
        }
        fn poll_fd(&mut self) -> Option<RawFd> {
            None
        }
        fn dispatch(&mut self) -> Vec<Event> {
            std::mem::take(&mut self.0.borrow_mut().events)
        }
        fn is_test(&self) -> bool {
            true
        }
    }

    fn seat() -> (Seat, Rc<RefCell<Log>>) {
        let log = Rc::new(RefCell::new(Log {
            events: vec![Event::Enable],
            ..Log::default()
        }));
        (
            Seat::new(Box::new(Fake(Rc::clone(&log), 0)), Rules::default()),
            log,
        )
    }

    /// Devices are real paths that exist on every machine; `check` canonicalises them.
    /// `/dev/null` is not a seat device, so these tests use `insert` to stand in for `open`.
    fn insert(seat: &mut Seat, path: &str, kind: Kind) {
        let (key, fd) = seat.backend.open(Path::new(path)).unwrap();
        seat.devices
            .insert(PathBuf::from(path), Device { kind, key, fd });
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
        assert!(seat.open("/dev/null").is_err());
        assert!(seat.open("/etc/passwd").is_err());
        assert!(seat.open("/nonexistent/card0").is_err());
        assert!(log.borrow().opened.is_empty());
    }

    #[test]
    fn allowed_cards_only() {
        let (mut seat, _) = seat();
        seat.rules.cards = vec![PathBuf::from("/dev/dri/card9")];
        // card0 exists on most machines; never opened when not allowed.
        if Path::new("/dev/dri/card0").exists() {
            let err = seat.open("/dev/dri/card0").unwrap_err();
            assert!(err.contains("not an allowed card"), "{err}");
        }
    }

    #[test]
    fn a_card_stays_for_the_next_poise_inputs_do_not() {
        let (mut seat, log) = seat();
        insert(&mut seat, "/dev/dri/card1", Kind::Drm);
        insert(&mut seat, "/dev/input/event3", Kind::Input);
        insert(&mut seat, "/dev/input/event4", Kind::Input);
        seat.close("/dev/dri/card1", false);
        assert_eq!(seat.counts(), (1, 2));
        seat.poise_gone();
        assert_eq!(seat.counts(), (1, 0));
        assert_eq!(log.borrow().closed, vec![2, 3]);
        seat.close("/dev/dri/card1", true);
        assert_eq!(seat.counts(), (0, 0));
    }

    #[test]
    fn an_unplugged_input_device_is_closed_and_a_card_when_poise_says_it_is_gone() {
        let (mut seat, log) = seat();
        insert(&mut seat, "/dev/input/event9999", Kind::Input);
        insert(&mut seat, "/dev/dri/card9999", Kind::Drm);
        // libinput closes a device that went away as it closes any other.
        seat.close("/dev/input/event9999", false);
        assert_eq!(seat.counts(), (1, 0));
        seat.close("/dev/dri/card9999", true);
        assert_eq!(seat.counts(), (0, 0));
        assert_eq!(log.borrow().closed.len(), 2);
    }

    #[test]
    fn pause_waits_for_poise_then_lets_go() {
        let (mut seat, log) = seat();
        assert!(seat.active());
        insert(&mut seat, "/dev/input/event3", Kind::Input);
        let now = Instant::now();
        log.borrow_mut().events.push(Event::Disable);
        assert_eq!(seat.dispatch(true, now), vec![Tell::Pause]);
        assert!(!seat.active());
        assert_eq!(log.borrow().disabled, 0, "not before Poise answers");
        seat.paused();
        assert_eq!(log.borrow().disabled, 1);
        assert_eq!(seat.counts(), (0, 0));
        log.borrow_mut().events.push(Event::Enable);
        assert_eq!(seat.dispatch(true, now), vec![Tell::Activate]);
        assert!(seat.active());
    }

    #[test]
    fn a_stray_paused_does_not_give_the_seat_away() {
        let (mut seat, log) = seat();
        seat.poise_paused();
        assert!(seat.active());
        assert_eq!(log.borrow().disabled, 0);
    }

    #[test]
    fn pause_lets_go_when_poise_does_not_answer() {
        let (mut seat, log) = seat();
        let now = Instant::now();
        log.borrow_mut().events.push(Event::Disable);
        seat.dispatch(true, now);
        seat.timers(now + PAUSE_LIMIT / 2);
        assert_eq!(log.borrow().disabled, 0);
        seat.timers(now + PAUSE_LIMIT);
        assert_eq!(log.borrow().disabled, 1);
        seat.paused();
        assert_eq!(log.borrow().disabled, 1, "acknowledged once");
    }

    #[test]
    fn pause_without_poise_or_when_it_dies() {
        let (mut seat, log) = seat();
        let now = Instant::now();
        log.borrow_mut().events.push(Event::Disable);
        assert!(seat.dispatch(false, now).is_empty());
        assert_eq!(log.borrow().disabled, 1);
        log.borrow_mut().events.push(Event::Enable);
        seat.dispatch(false, now);
        log.borrow_mut().events.push(Event::Disable);
        seat.dispatch(true, now);
        seat.poise_gone();
        assert_eq!(log.borrow().disabled, 2);
        assert!(
            seat.open("/dev/dri/card0").is_err(),
            "nothing opens while away"
        );
    }

    #[test]
    fn enabled_again_before_poise_answered() {
        let (mut seat, log) = seat();
        let now = Instant::now();
        log.borrow_mut()
            .events
            .extend([Event::Disable, Event::Enable]);
        assert_eq!(seat.dispatch(true, now), vec![Tell::Pause, Tell::Activate]);
        assert_eq!(log.borrow().disabled, 1);
        assert!(seat.active());
        assert_eq!(seat.deadline(), None);
    }

    #[test]
    fn simulated_session_and_vt() {
        let (mut seat, log) = seat();
        seat.simulate(false).unwrap();
        assert!(seat.has_simulated());
        assert_eq!(seat.dispatch(true, Instant::now()), vec![Tell::Pause]);
        assert!(seat.switch_vt(0).is_err());
        seat.switch_vt(2).unwrap();
        assert_eq!(log.borrow().switched, vec![2]);
    }
}
